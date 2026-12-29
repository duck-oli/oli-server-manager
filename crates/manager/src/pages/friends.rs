//! What the friends of the launcher get from the chosen server: whether they see
//! it, the link that lets them in, what their games are given with the server's
//! own files, and what of its settings is in their way. Every change is saved as
//! it is made; a friend takes it at their next start of the game. What is read
//! is of the server it was asked about.

mod change;
mod defaults;
mod find;
mod link;
mod list;
mod put;
mod text;

pub(crate) use link::{follow_friends, new_link_dialog};

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui_kit::{
    AnyElement, Bounds, Context, Entity, ExternalPaths, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, ScrollHandle, Styled as _,
    TestSupportExt as _, Window,
    base::ElementExt as _,
    component::{WindowExt as _, dialog::DialogId},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_core::run::RunState;
use mcsm_link::Place;
use mcsm_ui::{
    BtnStyle, IconName, TabItem, ToastId, button, card, close_toast, icon_button, reveal, switch,
    tabs, toast_room,
    tokens::{StyledText as _, color, radius, size, text as style},
};

use crate::{
    app::{AppModel, FriendsDemo, Page},
    link::chosen::{Choices, Sent},
    messages::{Notice, explain, kind_of},
    pages::files::pointer_is_back,
    shell::line,
};

pub const TITLE: &str = "런처";

/// What the tabs of the page are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Mods,
    Packs,
    Shaders,
    Defaults,
}

impl Tab {
    const EACH: [Tab; 4] = [Tab::Mods, Tab::Packs, Tab::Shaders, Tab::Defaults];

    /// Where the files of the tab go; none for the tab of the defaults.
    fn place(self) -> Option<Place> {
        match self {
            Tab::Mods => Some(Place::Mod),
            Tab::Packs => Some(Place::ResourcePack),
            Tab::Shaders => Some(Place::Shader),
            Tab::Defaults => None,
        }
    }
}

pub struct FriendsPage {
    model: Entity<AppModel>,
    server: Option<String>,
    /// The page is in front.
    shown: bool,
    /// What was chosen for friends, and what is in their way.
    choices: Option<Result<Choices, Notice>>,
    /// What friends get, which takes longer to be read.
    sent: Option<Result<Sent, Notice>>,
    /// The number of the latest reading.
    asked: u64,
    reading: bool,
    /// Something changed while it was read.
    again: bool,
    /// What the model last said of changed files, of what was pressed here and
    /// of the server's run.
    seen: (u64, u64, Option<std::mem::Discriminant<RunState>>),
    chosen: HashMap<String, Tab>,
    tab_focus: FocusHandle,
    scroll: ScrollHandle,
    /// Where the buttons that open a menu stand, by their ids.
    places: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    toast: Option<(String, ToastId)>,
    put_window: Option<DialogId>,
    /// Files are being looked at, asked about or put in.
    putting: bool,
    /// The question of whether one of them goes in, which stands open.
    question: Option<DialogId>,
    finding: Option<find::Finding>,
    defaults: defaults::Card,
}

impl FriendsPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        cx.observe_window_activation(window, |page, window, cx| {
            if page.shown && window.is_window_active() {
                page.load(window, cx);
            }
        })
        .detach();
        cx.observe_self(Self::mark_finding).detach();
        let defaults = defaults::Card::new(window, cx);
        let mut page = FriendsPage {
            model,
            server: None,
            shown: false,
            choices: None,
            sent: None,
            asked: 0,
            reading: false,
            again: false,
            seen: (0, 0, None),
            chosen: HashMap::new(),
            tab_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            places: Rc::default(),
            toast: None,
            put_window: None,
            putting: false,
            question: None,
            finding: None,
            defaults,
        };
        page.sync(window, cx);
        page
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let front = model.page() == Page::Friends;
        let selected = model.selected().filter(|item| item.view().is_some());
        let server = selected.map(|item| item.id.clone());
        let state = selected
            .and_then(|item| item.view())
            .map(|view| std::mem::discriminant(&view.state));
        let seen = (model.content_changes(), model.friends_changes(), state);
        let other = server != self.server;
        if other || !front {
            self.close_put_window(window, cx);
            // What it asked about is of the page as it was shown.
            if let Some(id) = self.question.take() {
                window.close_dialog_by_id(id, cx);
            }
        }
        if other {
            self.server = server;
            self.choices = None;
            self.sent = None;
            self.asked += 1;
            self.reading = false;
            self.again = false;
            self.finding = None;
            self.scroll = ScrollHandle::new();
            self.places.borrow_mut().clear();
            self.defaults.forget();
            // A notice does not stay over another server.
            if let Some((of, toast)) = self.toast.take() {
                if self.server.as_ref() == Some(&of) {
                    self.toast = Some((of, toast));
                } else {
                    close_toast(toast, window, cx);
                }
            }
        }
        if !front {
            self.leave_web(cx);
        }
        let opened = front && (other || !self.shown);
        self.shown = front;
        let changed = seen != self.seen;
        self.seen = seen;
        if opened || (front && changed) {
            self.load(window, cx);
        }
        if front && self.server.is_some() {
            match self.model.update(cx, |model, _| model.take_friends_demo()) {
                Some(FriendsDemo::Copied) => self.say(text::copied(true, 2), None, window, cx),
                Some(FriendsDemo::Web) => {
                    self.open_finding(window, cx);
                    self.choose_source(true, window, cx);
                    self.watch_web(cx);
                }
                None => {}
            }
        }
        if self.server.is_some() && self.model.update(cx, |model, _| model.take_renewed()) {
            self.say("새 초대 링크를 복사했습니다", None, window, cx);
        }
        cx.notify();
    }

    /// Reads what was chosen and what friends get anew.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if self.reading {
            self.again = true;
            return;
        }
        self.reading = true;
        self.asked += 1;
        let asked = self.asked;
        let changes = self.model.read(cx).friends_changes();
        let backend = self.model.read(cx).backend().clone();
        let choices = backend.choices(&server);
        let sent = backend.sent_to_friends(&server);
        cx.spawn_in(window, async move |page, cx| {
            let choices = choices.await.map_err(|error| {
                tracing::warn!(kind = kind_of(&error), "cannot read what friends get");
                explain(&error)
            });
            let _ = page.update_in(cx, |page, window, cx| {
                if page.asked == asked && !page.overtaken(changes, cx) {
                    page.choices = Some(choices);
                    page.fill_defaults(window, cx);
                    cx.notify();
                }
            });
            let sent = sent.await.map_err(|error| {
                tracing::warn!(kind = kind_of(&error), "cannot list what friends get");
                explain(&error)
            });
            let _ = page.update_in(cx, |page, window, cx| {
                if page.asked != asked {
                    return;
                }
                page.reading = false;
                if !page.overtaken(changes, cx) {
                    page.sent = Some(sent);
                    page.fill_defaults(window, cx);
                }
                if std::mem::take(&mut page.again) {
                    page.load(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether a press has overtaken a reading that was asked for at `changes`:
    /// it is not shown, and is read anew once that is saved.
    fn overtaken(&self, changes: u64, cx: &Context<Self>) -> bool {
        let model = self.model.read(cx);
        let server = self.server.as_deref();
        server.is_some_and(|server| model.friends_saving(server))
            || model.friends_changes() != changes
    }

    fn tab(&self) -> Tab {
        let chosen = self.server.as_ref().and_then(|id| self.chosen.get(id));
        chosen.copied().unwrap_or_default()
    }

    fn choose_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if let Some(server) = &self.server {
            self.chosen.insert(server.clone(), tab);
        }
        self.scroll = ScrollHandle::new();
        cx.notify();
    }

    fn choices(&self) -> Option<&Choices> {
        self.choices.as_ref()?.as_ref().ok()
    }

    fn sent(&self) -> Option<&Sent> {
        self.sent.as_ref()?.as_ref().ok()
    }

    // What is drawn

    /// Whether friends see the server, and the link that lets them in.
    fn invite_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let choices = self.choices();
        let shown = choices.is_some_and(|choices| choices.shown);
        let open = shown && choices.is_some_and(|choices| choices.way.open_to_all);
        let page = cx.entity().downgrade();
        let switch = switch("friends-shown", "친구에게 보이기", shown);
        let switch = match choices {
            Some(_) => switch.on_change(move |on, _, cx| {
                let _ = page.update(cx, |page, cx| page.show_to_friends(on, cx));
            }),
            None => switch.disabled(true),
        };
        let words = div()
            .flex_1()
            .min_w_0()
            // The switch is read by these words; they are not said twice.
            .child(div().text(style::HEADING).child("친구에게 보이기"))
            .children(open.then(|| {
                div()
                    .truncate()
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .child(line(
                        "friends-open",
                        "링크가 있으면 누구나 들어올 수 있습니다",
                    ))
            }));
        // One exchange about the link at a time.
        let renewing = self.model.read(cx).new_link_pending();
        let copy = button("friends-copy", "초대 링크 복사", BtnStyle::Primary)
            .icon(IconName::Copy)
            .disabled(renewing)
            .on_click(cx.listener(|page, _, window, cx| page.copy_link(window, cx)));
        let places = self.places.clone();
        let more = div()
            .flex_none()
            .on_prepaint(move |bounds, _, _| {
                places.borrow_mut().insert("link".to_string(), bounds);
            })
            .child(
                icon_button("friends-link-menu", IconName::Ellipsis, "초대 링크 메뉴")
                    .disabled(renewing)
                    .on_click(cx.listener(|page, _, window, cx| page.link_menu(window, cx))),
            );
        card()
            .flex()
            .flex_none()
            .items_center()
            .h(size::FRIENDS_INVITE)
            .mb(size::CARD_GAP)
            .pl(size::CONTENT_CARD_PAD_LEFT)
            .pr(size::CONTENT_CARD_PAD)
            .gap(size::USER_ROW_GAP)
            .child(switch)
            .child(words)
            .child(copy)
            .child(more)
            .into_any_element()
    }

    /// What of the server's settings keeps friends out, or their voices.
    fn warnings(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(choices) = self.choices() else {
            return Vec::new();
        };
        let warn = |id: &'static str, words: &'static str| {
            card()
                .flex()
                .flex_none()
                .items_center()
                .h(size::FRIENDS_WARN)
                .mb(size::CONTENT_GAP)
                .pl(size::CONTENT_CARD_PAD_LEFT)
                .pr(size::CONTENT_CARD_PAD)
                .gap(size::CONTENT_GAP)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text(style::HEADING)
                        .text_color(color::WAIT)
                        .child(line(id, words)),
                )
        };
        let mut warnings = Vec::new();
        if choices.way.refuses_proxies {
            let off = button("friends-proxy-off", "설정 끄기", BtnStyle::Secondary)
                .compact()
                .on_click(cx.listener(|page, _, window, cx| page.allow_proxies(window, cx)));
            let words = "prevent-proxy-connections 때문에 친구가 못 들어옵니다";
            warnings.push(warn("friends-proxy", words).child(off).into_any_element());
        }
        if choices.way.voice_host {
            let words = "voice_host 때문에 친구의 음성 채팅이 안 될 수 있습니다";
            warnings.push(warn("friends-voice", words).into_any_element());
        }
        warnings
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let counted = self.sent();
        let items: Vec<TabItem> = Tab::EACH
            .into_iter()
            .map(|tab| {
                let mut item = TabItem::new(match tab.place() {
                    Some(place) => text::name(place),
                    None => "기본 설정",
                });
                item.count = counted
                    .zip(tab.place())
                    .map(|(sent, place)| text::count(sent, place) as u32);
                item
            })
            .collect();
        let selected = Tab::EACH.iter().position(|tab| *tab == self.tab());
        let page = cx.entity().downgrade();
        let row = tabs("friends-tabs", &items, selected.unwrap_or_default())
            .name("친구에게 보낼 것")
            .track_focus(&self.tab_focus)
            .on_select(move |ix, _, cx| {
                if let Some(tab) = Tab::EACH.get(ix).copied() {
                    let _ = page.update(cx, |page, cx| page.choose_tab(tab, cx));
                }
            });
        let buttons = self.tab().place().map(|place| {
            let find = format!("{} 찾기", text::name(place));
            div()
                .flex()
                .gap(size::CONTROL_GAP)
                .child(
                    button("friends-put", "파일 넣기", BtnStyle::Secondary)
                        .icon(IconName::Upload)
                        .on_click(cx.listener(|page, _, window, cx| {
                            page.open_put_window(window, cx);
                        })),
                )
                .child(
                    button("friends-find", find, BtnStyle::Secondary)
                        .icon(IconName::Search)
                        .on_click(cx.listener(|page, _, window, cx| {
                            page.open_finding(window, cx);
                        })),
                )
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .min_h(size::CONTROL)
            .mb(size::CONTENT_TABS_BELOW)
            .gap(size::CONTENT_GAP)
            .child(div().flex_none().child(row))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_end()
                    .children(buttons),
            )
    }

    /// The line below the list: what a friend gets now.
    fn sum_line(&self) -> Option<AnyElement> {
        self.tab().place()?;
        let (now, here) = text::sum(self.sent()?);
        let said = div()
            .flex()
            .flex_none()
            .justify_between()
            .gap(size::CARD_GAP)
            .mt(size::CONTENT_GAP)
            .text(style::CAPTION)
            .text_color(color::DIM)
            .child(div().min_w_0().truncate().child(line("friends-sum", now)))
            .child(div().flex_none().child(line("friends-here", here)));
        Some(said.into_any_element())
    }

    /// What could not be read, with the way to ask again.
    fn cannot_read(&self, notice: &Notice, cx: &mut Context<Self>) -> AnyElement {
        card()
            .flex()
            .flex_col()
            .items_start()
            .gap(size::CONTENT_GAP)
            .p(size::CONTENT_CARD_PAD_LEFT)
            .child(line("friends-unreadable", notice.what.clone()))
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("friends-unreadable-fix", notice.fix.clone())),
            )
            .child(
                button("friends-again", "다시 확인", BtnStyle::Secondary)
                    .on_click(cx.listener(|page, _, window, cx| page.load(window, cx))),
            )
            .into_any_element()
    }
}

impl Render for FriendsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_none() {
            return div().into_any_element();
        }
        // What a notice would lie over ends above it.
        let under_notice = toast_room(window, cx);
        let room = reveal("friends-notice-room", under_notice, |room, _, _| {
            div().flex_none().h(room)
        });
        if let Some(view) = self.finding_view(window, cx) {
            return div()
                .size_full()
                .min_h_0()
                .flex()
                .flex_col()
                .child(div().flex_1().min_h_0().child(view))
                .child(room)
                .into_any_element();
        }
        let failed = match (&self.choices, &self.sent) {
            (Some(Err(notice)), _) | (_, Some(Err(notice))) => Some(notice.clone()),
            _ => None,
        };
        let body = match (self.tab().place(), failed) {
            (_, Some(notice)) => self.cannot_read(&notice, cx),
            (Some(place), None) => self.list(place, window, cx),
            (None, None) => self.defaults_card(cx),
        };
        let takes_files = self.tab().place().is_some() && self.choices().is_some();
        div()
            .id("friends-page")
            .test_support()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .rounded(radius::CARD)
            .when(takes_files, |this| {
                this.on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAIL))
                    .on_drop(cx.listener(|page, dropped: &ExternalPaths, window, cx| {
                        page.put_files(dropped.paths().to_vec(), window, cx);
                    }))
            })
            .child(self.invite_card(cx))
            .children(self.warnings(cx))
            .child(self.tab_bar(cx))
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
            .children(self.sum_line())
            .child(room)
            .into_any_element()
    }
}

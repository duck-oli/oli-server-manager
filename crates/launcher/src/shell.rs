//! The window of the launcher, as `docs/design/launcher.html` frames it: the rail with
//! home, the servers, the button for a link, the downloads and the settings, and the
//! page in front. What only the window holds is here: fields, places of lists, focus.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Styled as _,
    Subscription, Task, WeakEntity, Window,
    component::{WindowExt as _, dialog::DialogId},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_link::Invite;
use mcsm_ui::{
    BtnStyle, Guard, InputState, ServerRow as _, Surface, WindowButtons, arriving, card, dialog,
    fields::InputEvent,
    layer_open, reveal, text_input,
    title_bar::TitleActions,
    title_bar_with_actions, toast, toast_offers, toast_room,
    tokens::{StyledText as _, color, radius, size, text},
};

use crate::{
    app::{Launcher, Page, Tab},
    downloads::Downloads,
    line::NOT_KEPT,
    pages::{home::Home, own::Bin, server::Server},
    parts::said,
    paths::APP_NAME,
    rail::Rail,
    shown::{Id, Shown},
    win,
};

const SET_ASIDE: &str = "서버 목록이 망가졌습니다. 초대 링크를 다시 눌러 주세요.";
const NOT_A_LINK: &str = "초대 링크가 아닙니다";
/// How often it is seen whether the question is over that a link from outside waits
/// behind.
pub(crate) const BEHIND: Duration = Duration::from_millis(100);

/// Whether there is something in the window that nothing from outside may take away: a menu,
/// or a notice by which something can be taken back.
pub(crate) fn holds_back(window: &Window, cx: &App) -> bool {
    layer_open(window, cx) || toast_offers(window, cx)
}

pub struct Shell {
    pub(crate) launcher: Entity<Launcher>,
    pub(crate) rail: Rail,
    /// The server whose menu was opened last.
    pub(crate) menu_of: Option<Id>,
    /// The question whether a server goes that was opened last.
    pub(crate) asks_to_delete: Option<(Id, DialogId, WeakEntity<Bin>)>,
    pub(crate) downloads: Downloads,
    pub(crate) home: Home,
    pub(crate) server: Server,
    /// When the press began that is under way.
    pub(crate) press: Rc<Cell<Option<Instant>>>,
    /// The window of a link from outside, while it is open.
    adding: Option<Adding>,
    /// Runs while a link from outside waits behind another question.
    behind: Option<Task<()>>,
    _watching: Vec<Subscription>,
}

impl Shell {
    pub(crate) fn new(
        launcher: Entity<Launcher>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Shell {
        let downloads = Downloads::new(cx);
        let watching = vec![
            cx.observe_in(&launcher, window, |shell, _, window, cx| {
                shell.follow(window, cx);
                cx.notify();
            }),
            cx.on_focus_out(&downloads.panel, window, |shell, _, window, cx| {
                shell.focus_left_downloads(window, cx);
            }),
            // A window that was made small is seen again once it is in front.
            cx.observe_window_activation(window, |shell, window, cx| {
                let front = window.is_window_active();
                shell.launcher.update(cx, |launcher, _| {
                    if front {
                        launcher.seen_again();
                    }
                    launcher.desk().fronted(front);
                });
                match front {
                    true => shell.look_for_folders(cx),
                    false => shell.give_up_drag(cx),
                }
            }),
        ];
        cx.defer_in(window, |shell, window, cx| shell.follow(window, cx));
        Shell {
            launcher,
            rail: Rail::new(cx),
            menu_of: None,
            asks_to_delete: None,
            downloads,
            home: Home::new(window, cx),
            server: Server::new(cx),
            press: Rc::default(),
            adding: None,
            behind: None,
            _watching: watching,
        }
    }

    pub(crate) fn shown<'a>(&self, cx: &'a App) -> &'a Shown {
        self.launcher.read(cx).shown()
    }

    /// Takes in what is new: what has to be told, and what the fields hold.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (notice, asks) = self.launcher.update(cx, |launcher, _| {
            (launcher.new_notice(), launcher.take_quit_question())
        });
        match notice {
            Some((text, None)) => toast(text).show(window, cx),
            Some((text, Some(number))) => {
                let shell = cx.entity().downgrade();
                let back = move |_: &mut Window, cx: &mut App| {
                    let _ = shell.update(cx, |shell, cx| shell.take_back(number, cx));
                };
                toast(text).action("되돌리기", back).show(window, cx);
            }
            None => {}
        }
        let find = self
            .launcher
            .update(cx, |launcher, _| launcher.take_find_question());
        if let Some(find) = find {
            self.show_finding(find, window, cx);
        }
        self.follow_finding(window, cx);
        self.follow_contents(window, cx);
        if asks {
            self.ask_to_quit(window, cx);
        }
        // A menu that is open says by it what cannot be used.
        if layer_open(window, cx) {
            window.refresh();
        }
        let gone = self.asks_to_delete.take_if({
            let shown = self.launcher.read(cx).shown();
            |(of, _, _)| shown.find(of).is_none()
        });
        if let Some((_, question, _)) = gone {
            window.close_dialog_by_id(question, cx);
        }
        self.ask_anew(window, cx);
        self.follow_link(window, cx);
        self.follow_downloads(window, cx);
        self.fill_settings(window, cx);
    }

    /// The question whose folder was another by then comes once no other is open, which it
    /// would close or cover.
    fn ask_anew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let another = self.launcher.update(cx, |launcher, _| {
            launcher.has_folder_question();
            launcher.take_folder_question()
        });
        if let Some(id) = another {
            self.ask_to_delete(&id, true, window, cx);
        }
    }

    /// What was gone or came behind the window: the folders whose [열기] can be seen, and
    /// the one the friend is asked about.
    fn look_for_folders(&self, cx: &mut Context<Self>) {
        if let Some((of, _, bin)) = &self.asks_to_delete {
            let desk = self.launcher.read(cx).desk().clone();
            let _ = bin.update(cx, |bin, cx| bin.look_again(desk, of.clone(), cx));
        }
        let launcher = self.launcher.read(cx);
        let settings = match (launcher.page(), launcher.tab()) {
            (Page::Server(id), Tab::Settings) => Some(id),
            _ => None,
        };
        for id in settings.into_iter().chain(&self.menu_of) {
            launcher.desk().look_for_folder(id);
        }
    }

    fn ask_to_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            // A link from outside comes again after this question.
            let link = self.adding.take().map(|adding| adding.link);
            if let Some(link) = link {
                self.launcher
                    .update(cx, |launcher, _| launcher.keep_link(link));
            }
            window.close_all_dialogs(cx);
        }
        let launcher = self.launcher.clone();
        dialog("서버 접속이 끊깁니다. 끝낼까요?")
            .careful_action("끝내기", BtnStyle::Secondary, move |_, cx| {
                launcher.update(cx, |launcher, cx| launcher.quit(cx));
                true
            })
            .open(window, cx);
    }

    /// A notice in this window.
    pub(crate) fn say(&self, text: &'static str, cx: &mut Context<Self>) {
        let launcher = self.launcher.clone();
        // The window may be the one that is drawn or pressed just now.
        cx.defer(move |cx| launcher.update(cx, |launcher, cx| launcher.say(text, cx)));
    }

    pub(crate) fn open(&self, page: Page, cx: &mut App) {
        self.launcher
            .update(cx, |launcher, cx| launcher.go_to(page, cx));
    }

    /// The window of [+]: a field for a link. One that was copied stands there already.
    pub(crate) fn ask_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        let copied = copied.map(|text| text.trim().to_string());
        let copied = copied.filter(|text| Invite::read(text).is_some());
        let (form, _) = self.open_link(copied.unwrap_or_default(), window, cx);
        let input = form.read(cx).input.clone();
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            // What is typed or pasted takes its place.
            input.select_all(window, cx);
        });
    }

    /// Opens the window of [+] for a link from outside, or puts it into the one that is
    /// open for another such link. Nothing else is done with it before the friend presses
    /// [추가]: any web page can send one. It waits behind every other question, also
    /// behind the window of [+] that the friend has opened, behind a menu and behind a
    /// notice by which something can be taken back.
    fn follow_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.behind = None;
        if self.launcher.read(cx).link().is_none() {
            return;
        }
        self.launcher
            .update(cx, |launcher, _| launcher.link_is_seen());
        if self.adding.is_none() && (window.has_active_dialog(cx) || holds_back(window, cx)) {
            self.launcher
                .update(cx, |launcher, _| launcher.link_waits());
            self.behind = Some(cx.spawn_in(window, async move |shell, cx| {
                cx.background_executor().timer(BEHIND).await;
                let _ = shell.update_in(cx, |shell, window, cx| shell.follow_link(window, cx));
            }));
            return;
        }
        // It comes back here if it is still to be asked about.
        if self
            .launcher
            .update(cx, |launcher, cx| launcher.look_again(cx))
        {
            return;
        }
        let link = self.launcher.update(cx, |launcher, _| launcher.take_link());
        let Some(invite) = link else {
            return;
        };
        let (form, guard) = match self.adding.take() {
            // The very same again takes neither the focus nor the time.
            Some(adding) if adding.link == invite => {
                self.adding = Some(adding);
                return;
            }
            Some(adding) => (adding.form, adding.guard),
            None => self.open_link(String::new(), window, cx),
        };
        let link = invite.link();
        form.update(cx, |form, cx| {
            form.wrong = false;
            form.input
                .update(cx, |input, cx| input.set_value(link, window, cx));
            cx.notify();
        });
        guard.renew(window, cx);
        self.adding = Some(Adding {
            form,
            guard,
            link: invite,
        });
    }

    /// Opens the window for a link, with `text` in its field.
    fn open_link(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<AddLink>, Guard) {
        let input = cx.new(|cx| {
            let input = InputState::new(window, cx).placeholder("초대 링크");
            input.default_value(text)
        });
        let form = cx.new(|cx| AddLink {
            _typed: cx.subscribe(&input, AddLink::typed),
            input: input.clone(),
            wrong: false,
        });
        let guard = Guard::new(cx);
        let (body, state, answered) = (form.clone(), input, form.clone());
        let (cancelled, added) = (cx.entity().downgrade(), cx.entity().downgrade());
        let launcher = self.launcher.clone();
        dialog("링크로 추가")
            .body(move |_, _| body.clone())
            .on_cancel(move |_, cx| {
                let _ = cancelled.update(cx, |shell, _| shell.adding = None);
            })
            .guarded_action(
                move |cx| ("추가".into(), !state.read(cx).value().trim().is_empty()),
                BtnStyle::Primary,
                &guard,
                move |window, cx| {
                    let typed = answered.read(cx).input.read(cx).value();
                    let Some(invite) = Invite::read(&typed) else {
                        answered.update(cx, |form, cx| {
                            form.wrong = true;
                            cx.notify();
                            // Back to the field, to be typed anew.
                            form.input.update(cx, |input, cx| input.focus(window, cx));
                        });
                        return false;
                    };
                    let _ = added.update(cx, |shell, _| shell.adding = None);
                    launcher.update(cx, |launcher, cx| launcher.add(invite, cx));
                    true
                },
            )
            .open(window, cx);
        (form, guard)
    }

    /// Notes when a press on `control` begins, for [`Shell::began`].
    pub(crate) fn watch_press(&self, control: impl IntoElement) -> impl IntoElement {
        let (key, mouse) = (self.press.clone(), self.press.clone());
        div()
            .flex()
            .flex_none()
            .on_key_down(move |event, _, cx| {
                // A repeat is of a press that began before.
                if !event.is_held {
                    key.set(Some(cx.background_executor().now()));
                }
            })
            .on_mouse_down(gpui_kit::MouseButton::Left, move |_, _, cx| {
                mouse.set(Some(cx.background_executor().now()));
            })
            .child(control)
    }

    /// When the press began that `event` ends. One that has no beginning, as of assistive
    /// technology, begins now.
    pub(crate) fn began(&self, event: &ClickEvent, cx: &App) -> Instant {
        let now = cx.background_executor().now();
        match (event, self.press.take()) {
            (ClickEvent::Mouse(_) | ClickEvent::Keyboard(_), Some(began)) => began,
            _ => now,
        }
    }

    fn page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let unsaved = self.shown(cx).managers.iter().any(|one| one.unsaved);
        let page = self.launcher.read(cx).page().clone();
        let (is_home, set_aside) = (page == Page::Home, self.shown(cx).set_aside);
        let warning = |id: &'static str, text: &'static str, there: bool| {
            reveal(id, there.then_some(()), move |(), _, _| {
                card()
                    .flex_none()
                    .p(size::CARD_GAP)
                    .mb(size::CARD_GAP)
                    .text_color(color::WAIT)
                    .child(said(id, text))
            })
        };
        // Home without a server is another page than with one.
        let is_empty = is_home && self.shown(cx).servers().next().is_none();
        let arrived = arriving("page", (page.clone(), is_empty), window, cx);
        // What scrolls ends above a notice.
        let has_list = !is_empty && page != Page::Settings;
        let notice = toast_room(window, cx).filter(|_| has_list);
        let page = match page {
            Page::Home => self.home_page(arrived, window, cx),
            Page::Server(id) => self.server_page(&id, arrived, window, cx),
            Page::Settings => self.settings_page(arrived, cx),
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(color::MAIN)
            .rounded_tl(radius::NAV)
            .pt(size::PAGE_PAD_TOP)
            .px(size::PAGE_PAD_X)
            .pb(size::PAGE_PAD_BOTTOM)
            // Only at home, so it does not close over another page.
            .when(is_home, |this| {
                this.child(warning("set-aside", SET_ASIDE, set_aside))
            })
            .child(warning("unsaved", NOT_KEPT, unsaved))
            .child(page)
            .child(reveal("notice-room", notice, |room, _, _| {
                div().flex_none().h(room)
            }))
            .into_any_element()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Nothing of a drag stays over a window that asks, and none of one whose server is
        // gone.
        if window.has_active_dialog(cx) {
            self.give_up_drag(cx);
        }
        self.forget_what_is_gone(cx);
        let launcher = self.launcher.clone();
        let actions = TitleActions {
            close: Rc::new(move |window, cx| {
                launcher.update(cx, |launcher, cx| launcher.close_requested(window, cx));
            }),
            restore: Some(Rc::new(|_, _| win::restore_window())),
        };
        // The question before it may just have gone.
        let asks = self
            .launcher
            .update(cx, |launcher, _| launcher.has_folder_question());
        if asks && !window.has_active_dialog(cx) {
            cx.defer_in(window, |shell, window, cx| shell.ask_anew(window, cx));
        }
        let bar = title_bar_with_actions(APP_NAME.into(), WindowButtons::All, window, actions);
        let rail = self.rail(window, cx).into_any_element();
        let page = self.page(window, cx);
        let downloads = self.downloads_list(window, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(color::RAIL)
            .text(text::BODY)
            .text_color(color::TEXT)
            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                let closes = shell.downloads.open || shell.server.finding.is_some();
                if event.keystroke.key != "escape" || !closes {
                    return;
                }
                cx.stop_propagation();
                // Held on, it is the press that was answered already.
                if event.is_held {
                    return;
                }
                if shell.downloads.open {
                    shell.close_downloads(window, cx);
                } else {
                    shell.leave_finding(window, cx);
                }
            }))
            .child(bar)
            .child(div().flex_1().min_h_0().flex().child(rail).child(page))
            .children(downloads)
    }
}

/// Gives the focus to `to` after a press with the keyboard: what was pressed is gone
/// by then.
pub(crate) fn go_on_at(to: &FocusHandle, event: &ClickEvent, window: &mut Window, cx: &mut App) {
    if matches!(event, ClickEvent::Keyboard(_)) {
        to.focus(window, cx);
    }
}

/// The window of a link from outside.
struct Adding {
    form: Entity<AddLink>,
    guard: Guard,
    /// As it came, whatever stands in the field by now.
    link: Invite,
}

/// The field of the window for a link, and what is wrong with what was given.
struct AddLink {
    input: Entity<InputState>,
    wrong: bool,
    _typed: Subscription,
}

impl AddLink {
    fn typed(&mut self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        if matches!(event, InputEvent::Change) {
            self.wrong = false;
            cx.notify();
        }
    }
}

impl Render for AddLink {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let input = text_input(&self.input, "초대 링크", Surface::Card);
        match self.wrong {
            true => input.invalid(NOT_A_LINK),
            false => input,
        }
    }
}

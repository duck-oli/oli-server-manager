//! The window of the launcher, as `docs/design/launcher.html` frames it: the rail with
//! home, the servers, the button for a link, the downloads and the settings, and the
//! page in front. What only the window holds is here: fields, places of lists, focus.

use std::{cell::Cell, rc::Rc, time::Instant};

use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Styled as _,
    Subscription, WeakEntity, Window,
    component::{WindowExt as _, dialog::DialogId},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_link::Invite;
use mcsm_ui::{
    BtnStyle, InputState, Surface, WindowButtons, arriving, card, dialog,
    fields::InputEvent,
    layer_open, reveal, text_input,
    title_bar::TitleActions,
    title_bar_with_actions, toast, toast_room,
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
                if front {
                    shell.look_for_folders(cx);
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

    fn ask_to_quit(&self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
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
        let input = cx.new(|cx| {
            let input = InputState::new(window, cx).placeholder("초대 링크");
            input.default_value(copied.unwrap_or_default())
        });
        let form = cx.new(|cx| AddLink {
            _typed: cx.subscribe(&input, AddLink::typed),
            input: input.clone(),
            wrong: false,
        });
        let (body, state, answered) = (form.clone(), input.clone(), form);
        let launcher = self.launcher.clone();
        dialog("링크로 추가")
            .body(move |_, _| body.clone())
            .checked_action(
                move |cx| ("추가".into(), !state.read(cx).value().trim().is_empty()),
                BtnStyle::Primary,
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
                    launcher.update(cx, |launcher, cx| launcher.add(invite, cx));
                    true
                },
            )
            .open(window, cx);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            // What is typed or pasted takes its place.
            input.select_all(window, cx);
        });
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

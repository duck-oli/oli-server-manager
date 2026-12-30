//! The page of a server: its name and state with the big button, the one line that says
//! what stands in the way, and below them its contents and what the friend sets for it.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Div, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Pixels, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::update::LAUNCHER_SETUP;
use mcsm_link::Place;
use mcsm_ui::{
    BtnStyle, Dot, IconName, Rise as _, TabItem, arriving_in, button, card, dialog, focus_mark,
    icon, keyboard_scroll, progress_bar, spinner, status_dot, tabs, toast,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use crate::{
    app::{Page, Tab},
    line::{Act, Big, Line, Mark, line, so_far},
    pages::{contents::Contents, find::Finding, own::Settings},
    parts::{beside, chip, cut, header, picked, room, state_of},
    rail::key,
    shell::{Shell, go_on_at},
    shown::Id,
};

pub(crate) struct Server {
    /// Of the big button.
    pub(crate) go: FocusHandle,
    title: FocusHandle,
    /// There is no room for the whole name.
    title_cut: bool,
    pub(crate) contents: Contents,
    pub(crate) finding: Option<Finding>,
    /// Of the button that opens the finding.
    pub(crate) find: FocusHandle,
    /// Of the tab that is chosen.
    pub(crate) tab: FocusHandle,
    pub(crate) settings: Settings,
    /// The record of a game that is being read, and for which button. Let go, it is not
    /// waited for any more.
    reads: Option<(Id, Act, Task<()>)>,
}

impl Server {
    pub(crate) fn new(cx: &mut Context<Shell>) -> Server {
        Server {
            go: cx.focus_handle(),
            title: cx.focus_handle(),
            title_cut: false,
            contents: Contents::new(cx),
            finding: None,
            find: cx.focus_handle(),
            tab: cx.focus_handle(),
            settings: Settings::default(),
            reads: None,
        }
    }
}

pub(crate) fn name_of(place: Place) -> &'static str {
    match place {
        Place::Mod => "모드",
        Place::ResourcePack => "리소스팩",
        Place::Shader => "셰이더",
    }
}

/// Whether nothing is pressed anew by it: what is copied, shown or picked leaves the line
/// as it is.
fn stays(act: &Act) -> bool {
    matches!(
        act,
        Act::CopyName
            | Act::CopyLog
            | Act::ShowLog
            | Act::PickFile
            | Act::OpenFolder
            | Act::ChangeFolder
            | Act::GetSetup
            | Act::AddLink
    )
}

impl Shell {
    pub(crate) fn server_page(
        &mut self,
        id: &Id,
        arrived: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = line(self.shown(cx), id);
        let head = self.server_head(id, now.big, window, cx);
        let line = self.server_line(id, now, window, cx);
        let tab = self.launcher.read(cx).tab();
        // What is found has the place of the tabs. The line stays where it is.
        let finding = self.finding_view(window, cx);
        let found = arriving_in("server-finds", id.clone(), finding.is_some(), window, cx);
        let below = match finding {
            Some(finding) => vec![finding],
            None => {
                let came = arriving_in("server-tab", id.clone(), tab, window, cx);
                let shown = match tab {
                    Tab::Content(place) => self.contents_area(id, place, window, cx),
                    Tab::Settings => self.own_settings(id, window, cx),
                };
                vec![
                    self.server_tabs(id, tab, cx).into_any_element(),
                    rest()
                        .risen(came, size::ARRIVE)
                        .child(shown)
                        .into_any_element(),
                ]
            }
        };
        let below = rest().risen(found, size::ARRIVE).children(below);
        rest()
            .child(head)
            .child(
                // Each server has its own, so that nothing glides from one to another.
                rest()
                    .id(SharedString::from(format!("page-{}", key(id))))
                    .risen(arrived, size::ARRIVE)
                    .child(line)
                    .child(below),
            )
            .into_any_element()
    }

    fn server_head(
        &self,
        id: &Id,
        big: Big,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shown = self.shown(cx);
        let (name, state) = match shown.find(id) {
            Some((manager, server)) => {
                let state = state_of(shown.offline, manager, server);
                (server.name.clone(), state)
            }
            None => (String::new(), (None, "")),
        };
        let focus = &self.server.title;
        let shell = cx.entity().downgrade();
        let shown_whole = focus.is_focused(window) && window.last_input_was_keyboard();
        let room = room("title-room", window, cx);
        let title = cut("server-name", name, text::TITLE, shown_whole).within(&room, cx);
        let title = title.on_cut(move |is_cut, cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.server.title_cut = is_cut;
                cx.notify();
            });
        });
        // Only a name that is not shown whole is a stop of the keyboard, to be shown so.
        let title = div()
            .id("server-title")
            .relative()
            .min_w_0()
            .rounded(radius::BADGE)
            .when(self.server.title_cut, |this| {
                this.track_focus(&focus.clone().tab_index(0).tab_stop(true))
            })
            .child(title)
            .children(focus_mark(focus, radius::BADGE, window));
        let style = match big.can_be_pressed() {
            true => BtnStyle::Primary,
            false => BtnStyle::Secondary,
        };
        let offer = self.launcher.read(cx).offer(id);
        // What it does is part of its id: a press that began on [확인하는 중] does nothing
        // once [받고 플레이] is there.
        let go = button(
            SharedString::from(format!("go-{}-{}", key(id), big.word())),
            big.word(),
            style,
        )
        .large()
        .when(big.plays(), |go| go.icon(IconName::Play))
        .says(matches!(big, Big::Busy(_)))
        .disabled(matches!(big, Big::Dead | Big::Sizing { .. }))
        .track_focus(&self.server.go)
        .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
            let (began, again) = (shell.began(event, cx), event.click_count() > 1);
            shell.launcher.update(cx, |launcher, _| {
                launcher.press(offer.clone(), began, again)
            });
        }));
        let state = chip("server-state", state.0, state.1);
        header(
            beside(&room, size::TITLE_GAP, title, state),
            None::<AnyElement>,
            Some(self.watch_press(go)),
        )
    }

    fn server_line(
        &self,
        id: &Id,
        now: Line,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let first_is_main = now.first_is_main();
        let whole = match now.aside.is_empty() {
            true => now.text.clone(),
            false => format!("{}, {}", now.text, now.aside),
        };
        let mark = match now.mark {
            Mark::None => None,
            Mark::Fail => Some(status_dot(Dot::Fail).into_any_element()),
            Mark::Turns => Some(spinner().into_any_element()),
            Mark::Players => {
                Some(icon(IconName::Users, size::NAV_ICON, color::TEXT).into_any_element())
            }
            Mark::Bar(bytes) => {
                let part = bytes.done as f32 / bytes.total.max(1) as f32;
                let name = format!("받는 중 {}", so_far(bytes));
                let bar = progress_bar(part, name.into()).id("line-bar");
                Some(div().flex_1().child(bar).into_any_element())
            }
        };
        // Words are told stronger than numbers.
        let style = match now.mark {
            Mark::Players | Mark::Bar(_) => text::BODY,
            _ => text::HEADING,
        };
        let (first, rest) = match now.name {
            0 => (now.text.clone(), String::new()),
            name => (now.text[..name].to_string(), now.text[name..].to_string()),
        };
        // The quote after a name stays at it.
        let end = match first.len() > 1 && first.starts_with('\'') && first.ends_with('\'') {
            true => "…'",
            false => "…",
        };
        let name = cut("line-name", first, style, false)
            .of(now.text.clone())
            .ending(end);
        // Of a sentence that begins with a name only that is cut.
        let sentence = match rest.is_empty() {
            true => div().min_w_0().child(name),
            false => {
                let room = room("line-room", window, cx);
                let rest = div().id("line-end").test_support().child(rest);
                beside(&room, Pixels::ZERO, name.within(&room, cx), rest)
            }
        };
        let text = div()
            .id("line")
            .test_support()
            .role(Role::Label)
            .aria_label(SharedString::from(whole))
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(size::FILE_NAME_GAP)
            .text(style)
            .tabular()
            .children(mark)
            .child(sentence);
        let why = now.text;
        let acts = now.acts.into_iter().enumerate().map(|(at, act)| {
            let is_main = at == 0 && first_is_main;
            self.line_button(id, act, &why, is_main, cx)
        });
        let acts: Vec<AnyElement> = acts.collect();
        card()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTENT_GAP)
            .h(size::LAUNCHER_LINE)
            .pl(size::CONTENT_CARD_PAD_LEFT)
            .pr(size::CONTENT_CARD_PAD)
            .mb(size::CONTENT_GAP)
            .child(text)
            .when(!now.aside.is_empty(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .pr(size::CONTROL_GAP)
                        .text_color(color::DIM)
                        .tabular()
                        .child(now.aside),
                )
            })
            .when(!acts.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(size::CONTROL_GAP)
                        .children(acts),
                )
            })
    }

    fn line_button(
        &self,
        id: &Id,
        act: Act,
        why: &str,
        is_main: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let style = match is_main {
            true => BtnStyle::Primary,
            false => BtnStyle::Secondary,
        };
        let sign = match act {
            Act::OpenPage => Some(IconName::Globe),
            Act::PutIn => Some(IconName::Plus),
            Act::OpenFolder => Some(IconName::FolderOpen),
            _ => None,
        };
        // What it does and for whom is part of its id, so a press that began on another
        // does nothing.
        let part = SharedString::from(format!("act-{}-{}", key(id), act.key(why)));
        let shown = button(part, act.word(), style).compact();
        // The line may not have room for the whole name.
        let shown = match &act {
            Act::OpenServer(other) => {
                shown.name(format!("{} {}", self.shown(cx).name(other), act.word()))
            }
            _ => shown,
        };
        let shown = match sign {
            Some(sign) => shown.icon(sign),
            None => shown,
        };
        // One record is read at a time.
        let reads = self.server.reads.as_ref().filter(|(of, ..)| of == id);
        let shown = match (&act, reads) {
            (Act::CopyLog | Act::ShowLog, Some((_, by, _))) => shown
                .turns(act == *by, "기록을 읽는 중")
                .disabled(act != *by),
            _ => shown,
        };
        let id = id.clone();
        shown
            .on_click(cx.listener(move |shell, event, window, cx| {
                if !stays(&act) {
                    go_on_at(&shell.server.go, event, window, cx);
                }
                shell.act(&id, &act, window, cx);
            }))
            .into_any_element()
    }

    fn act(&mut self, id: &Id, act: &Act, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::AddLink => self.ask_link(window, cx),
            Act::OpenServer(other) => self.open(Page::Server(other.clone()), cx),
            Act::CopyName => {
                let player = self.shown(cx).player.as_ref();
                let name = player.map(|player| player.name.clone()).unwrap_or_default();
                cx.write_to_clipboard(ClipboardItem::new_string(name));
                toast("닉네임을 복사했습니다").show(window, cx);
                // The owner is told it next, and the line is to follow soon.
                self.launcher.read(cx).desk().act(id, act);
            }
            Act::PickFile => self.pick_file(id, cx),
            Act::CopyLog => self.read_log(id, act, window, cx, |log, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(log));
                toast("기록을 복사했습니다. 서버 주인에게 보내 주세요").show(window, cx);
            }),
            Act::ShowLog => self.read_log(id, act, window, cx, show_log),
            Act::GetSetup => cx.open_url(LAUNCHER_SETUP),
            Act::ChangeFolder => {
                // Where it is told why a folder cannot be the one.
                self.launcher
                    .update(cx, |launcher, cx| launcher.choose(Tab::Settings, cx));
                self.pick_folder(id, cx);
            }
            other => self.launcher.read(cx).desk().act(id, other),
        }
    }

    fn pick_file(&self, id: &Id, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("고르기".into()),
        });
        let (desk, id) = (self.launcher.read(cx).desk().clone(), id.clone());
        cx.spawn(async move |shell, cx| match self::picked(picked.await) {
            Ok(files) => {
                if let Some(file) = files.into_iter().next() {
                    desk.put_in(&id, Some(file));
                }
            }
            Err(said) => _ = shell.update(cx, |shell, cx| shell.say(said, cx)),
        })
        .detach();
    }

    fn read_log(
        &mut self,
        id: &Id,
        act: &Act,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(String, &mut Window, &mut App) + 'static,
    ) {
        let (desk, of) = (self.launcher.read(cx).desk().clone(), id.clone());
        let sends = *act == Act::CopyLog;
        let task = cx.spawn_in(window, async move |shell, cx| {
            let log = match sends {
                true => desk.log_to_send(&of).await,
                false => desk.log(&of).await,
            };
            let _ = shell.update_in(cx, |shell, window, cx| {
                cx.notify();
                if let Some((_, _, task)) = shell.server.reads.take() {
                    // It is this one, which is at its end.
                    task.detach();
                }
                // The friend may be elsewhere by now.
                if *shell.launcher.read(cx).page() != Page::Server(of) {
                    return;
                }
                match log.is_empty() {
                    true => toast("기록이 없습니다").show(window, cx),
                    false => then(log, window, cx),
                }
            });
        });
        self.server.reads = Some((id.clone(), act.clone(), task));
        cx.notify();
    }

    fn server_tabs(
        &mut self,
        id: &Id,
        now: Tab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let of = self.shown(cx).of.get(id);
        // There is no number while the list of the server is not known.
        let of = of.filter(|of| of.pack.is_some());
        let counts = of.map(|of| self.server.contents.lines.counts(of));
        let items = Tab::ALL.map(|tab| match tab {
            Tab::Content(place) => {
                let count = counts.map(|counts| counts[place as usize] as u32);
                TabItem::new(name_of(place)).count(count)
            }
            Tab::Settings => TabItem::new("설정"),
        });
        let at = Tab::ALL.iter().position(|tab| *tab == now).unwrap_or(0);
        let launcher = self.launcher.clone();
        let add = match now {
            Tab::Content(place) => Some(self.adding_buttons(id, place, cx)),
            Tab::Settings => None,
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTROL_GAP)
            .h(size::CONTROL)
            .mb(size::CONTENT_TABS_BELOW)
            .child(
                div().flex_1().min_w_0().child(
                    tabs("server-tabs", &items, at)
                        .track_focus(&self.server.tab)
                        .name("콘텐츠와 설정")
                        .on_select(move |at, _, cx| {
                            launcher.update(cx, |launcher, cx| launcher.choose(Tab::ALL[at], cx));
                        }),
                ),
            )
            .children(add)
    }
}

/// A column that takes the height that is left.
fn rest() -> Div {
    div().flex_1().min_h_0().flex().flex_col()
}

/// What the last game said, to be read.
fn show_log(log: String, window: &mut Window, cx: &mut App) {
    let lines: Rc<[SharedString]> = log.lines().map(|line| line.to_string().into()).collect();
    let (scroll, focus) = (ScrollHandle::new(), cx.focus_handle());
    dialog("게임 기록")
        .wide()
        .cancel_label("닫기")
        .body(move |window, _| {
            let lines = lines.iter().cloned();
            let region = div()
                .id("game-log")
                .test_support()
                .max_h(size::LAUNCHER_LOG)
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .text(text::CONSOLE)
                .children(lines.map(|line| div().w_full().child(line)));
            let region = keyboard_scroll(
                region,
                "게임 기록",
                radius::CONTROL,
                &scroll,
                &focus,
                window,
            );
            div()
                .p(size::CONTENT_CARD_PAD)
                .rounded(radius::CONTROL)
                .bg(color::MAIN)
                .child(with_scrollbar(
                    region,
                    "game-log-bar",
                    &scroll,
                    Pixels::ZERO,
                ))
        })
        .open(window, cx);
}

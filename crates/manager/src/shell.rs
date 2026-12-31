//! The window: title bar, server rail, menu, the head of a page, the list of
//! downloads and the questions. The pages themselves are in [`crate::pages`].

use std::{
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyElement, App, Context, Div, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, TestSupportExt as _, Window,
    component::{WindowExt as _, dialog::DialogId},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    APP_NAME,
    model::ServerKind,
    places::Kind,
    reach::{Held, Holder, Proto},
    run::RunState,
};
use mcsm_ui::{
    Badge, BtnStyle, Dot, IconName, Reveal, Rise as _, WindowButtons, arriving, button, card,
    dialog, glide, icon_button, nav_item, nav_menu, reveal, spinner, status_dot,
    title_bar::TitleActions,
    title_bar_with_actions,
    tokens::{StyledText as _, color, radius, size, text},
};

use crate::{
    address::CopyAddress,
    app::{
        AppModel, Content, EndAnswer, Instead, Page, Question, ServerItem, WAITS, Wanted,
        one_address,
    },
    downloads,
    eula::{self, eula_dialog},
    pages::{
        Leave, Pages, connection::words_of_astray, friends::follow_friends,
        friends::new_link_dialog, object, settings, subject,
    },
    put_off,
    rail::RailState,
    win,
};

/// The pages of the menu, in order.
const MENU: [(Page, IconName); 6] = [
    (Page::Overview, IconName::LayoutDashboard),
    (Page::Performance, IconName::Activity),
    (Page::Users, IconName::Users),
    (Page::Files, IconName::Folder),
    (Page::Content, IconName::Package),
    (Page::Settings, IconName::SlidersHorizontal),
];

/// The lower group of the menu, separated by `NAV_GROUP_GAP`.
const LOWER_MENU: [(Page, IconName); 4] = [
    (Page::Backup, IconName::Archive),
    (Page::Schedule, IconName::CalendarClock),
    (Page::Connection, IconName::Globe),
    // Only where the launcher is out.
    (Page::Friends, IconName::Rocket),
];

/// How often the time a server has been running is written anew.
const TICK: Duration = Duration::from_secs(30);

pub struct Shell {
    pub(crate) model: Entity<AppModel>,
    pages: Pages,
    /// What the row of servers keeps between two frames.
    pub(crate) rail: RailState,
    downloads_open: bool,
    downloads_focus: FocusHandle,
    /// What had the focus before the list of downloads opened.
    before_downloads: Option<FocusHandle>,
    /// The number of the question whose dialog is open.
    asked: Option<(u64, DialogId)>,
    /// The next one is asked anew, for what its first answer did not know of.
    asks_anew: bool,
    /// The number of the last question about leaving that a page was given.
    asked_to_leave: Option<u64>,
    _tick: Task<()>,
}

pub(crate) use mcsm_ui::line;

/// The body below the head, as much of it as has come.
fn came(arrived: f32, body: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .risen(arrived, size::ARRIVE)
        .child(body)
}

/// The ring of a wait whose length nobody knows, with what goes on.
pub(crate) fn waiting(id: &'static str, said: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap(size::CHIP_GAP)
        .text_color(color::DIM)
        .child(spinner())
        .child(
            div()
                .id(id)
                .test_support()
                .role(Role::Status)
                .aria_label(said)
                .child(said),
        )
}

pub(crate) fn kind_name(kind: ServerKind) -> &'static str {
    match kind {
        ServerKind::Vanilla => "Vanilla",
        ServerKind::Fabric => "Fabric",
        ServerKind::Forge => "Forge",
        ServerKind::NeoForge => "NeoForge",
        ServerKind::Quilt => "Quilt",
        ServerKind::Paper => "Paper",
        ServerKind::Spigot => "Spigot",
        ServerKind::Purpur => "Purpur",
        ServerKind::Arclight => "Arclight",
    }
}

/// How long ago `since` was, as "3시간 12분째".
pub(crate) fn lasting(since: SystemTime) -> String {
    let minutes = SystemTime::now()
        .duration_since(since)
        .unwrap_or_default()
        .as_secs()
        / 60;
    let (days, hours, minutes) = (minutes / (24 * 60), (minutes / 60) % 24, minutes % 60);
    match (days, hours, minutes) {
        (0, 0, 0) => "방금".to_string(),
        (0, 0, minutes) => format!("{minutes}분째"),
        (0, hours, minutes) => format!("{hours}시간 {minutes}분째"),
        (days, hours, _) => format!("{days}일 {hours}시간째"),
    }
}

/// A word for a state, which the color of its dot goes with.
pub(crate) fn state_word(state: Option<&RunState>) -> (&'static str, Dot) {
    match state {
        None => ("열 수 없음", Dot::Fail),
        Some(RunState::Stopped) => ("꺼짐", Dot::Off),
        Some(RunState::Starting { .. }) => ("켜는 중", Dot::Wait),
        Some(RunState::Running { .. }) => ("켜짐", Dot::Run),
        Some(RunState::Stopping { .. }) => ("끄는 중", Dot::Wait),
        Some(RunState::Crashed { .. }) => ("비정상 종료", Dot::Fail),
        Some(RunState::Left { .. }) => ("구동기 밖에서 켜져 있음", Dot::Wait),
        Some(RunState::Unknown) => ("확인하는 중", Dot::Wait),
    }
}

const LEFT_NOTE: &str = "지난번에 켠 서버라 구동기가 명령을 보낼 수 없어 여기서는 저장하고 끌 수 없습니다. \
     게임에서 stop 명령어로 끄거나, 강제로 끄세요.";

impl Shell {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_activation(window, |shell, window, cx| {
            if window.is_window_active() {
                shell
                    .model
                    .update(cx, |model, cx| model.window_returned(cx));
            } else {
                shell.give_up_drag(cx);
            }
        })
        .detach();
        cx.observe_window_visibility(window, |shell, visibility, _, cx| {
            let minimized = !visibility.is_visible();
            shell
                .model
                .update(cx, |model, cx| model.window_minimized(minimized, cx));
        })
        .detach();
        cx.observe_in(&model, window, |shell, _, window, cx| {
            shell.ask(window, cx);
            shell.ask_to_leave(window, cx);
            if shell
                .model
                .update(cx, |model, _| model.take_downloads_wanted())
                && !shell.downloads_open
            {
                shell.toggle_downloads(window, cx);
            }
            cx.notify();
        })
        .detach();
        // A question can wait from before the window.
        cx.defer_in(window, |shell, window, cx| shell.ask(window, cx));
        let tick = cx.spawn(async move |shell, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if shell.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Shell {
            pages: Pages::new(&model, window, cx),
            model,
            rail: RailState::default(),
            downloads_open: false,
            downloads_focus: cx.focus_handle(),
            before_downloads: None,
            asked: None,
            asks_anew: false,
            asked_to_leave: None,
            _tick: tick,
        }
    }

    pub(crate) fn downloads_focus(&self) -> FocusHandle {
        self.downloads_focus.clone()
    }

    pub(crate) fn downloads_open(&self) -> bool {
        self.downloads_open
    }

    pub(crate) fn model(&self) -> &Entity<AppModel> {
        &self.model
    }

    pub(crate) fn toggle_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.downloads_open {
            self.close_downloads(window, cx);
            return;
        }
        self.downloads_open = true;
        self.before_downloads = window.focused(cx);
        self.downloads_focus.focus(window, cx);
        self.model
            .update(cx, |model, cx| model.downloads_opened(cx));
        cx.notify();
    }

    pub(crate) fn close_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.downloads_open) {
            return;
        }
        if let Some(before) = self.before_downloads.take() {
            before.focus(window, cx);
        }
        cx.notify();
    }

    /// Has the page in front ask about its text that is not saved, when
    /// something is about to take the user away from it.
    fn ask_to_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let (asked, page) = (model.leaving(), model.page());
        if std::mem::replace(&mut self.asked_to_leave, asked) == asked {
            return;
        }
        let Some(asked) = asked else {
            return;
        };
        let model = self.model.clone();
        let left = move |left: Leave, window: &mut Window, cx: &mut gpui_kit::App| {
            let go = left == Leave::Go;
            model.update(cx, |model, cx| model.answer_leave(asked, go, window, cx));
        };
        self.pages.ask_to_leave(page, Box::new(left), window, cx);
    }

    /// Shows the dialog of the model's first question, and takes back one
    /// whose question is over.
    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let question = self.model.read(cx).question();
        let question = question.map(|(number, question)| (number, question.clone()));
        if self.asked.as_ref().map(|(number, _)| *number) == question.as_ref().map(|q| q.0) {
            return;
        }
        if let Some((_, id)) = self.asked.take() {
            window.close_dialog_by_id(id, cx);
        }
        let Some((number, question)) = question else {
            return;
        };
        // One dialog of consent at a time: this one waits until the page's is
        // gone, which the model is told.
        if matches!(question, Question::Eula { .. }) && window.has_active_dialog(cx) {
            return;
        }
        // The next one comes once this is gone.
        if let Question::ContentGoes { number, .. } = question
            && !AppModel::goes_stands(&self.model, number, cx)
        {
            return;
        }
        let anew = std::mem::take(&mut self.asks_anew);
        let id = self.open_dialog(number, question, anew, window, cx);
        self.asked = Some((number, id));
    }

    fn open_dialog(
        &self,
        number: u64,
        question: Question,
        anew: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DialogId {
        let shell = cx.entity().downgrade();
        let answer = {
            let model = self.model.clone();
            move |yes: bool, cx: &mut gpui_kit::App| {
                // The dialog closes itself.
                let _ = shell.update(cx, |shell, _| {
                    if shell.asked.as_ref().is_some_and(|(of, _)| *of == number) {
                        shell.asked = None;
                    }
                });
                model.update(cx, |model, cx| model.answer(number, yes, cx));
            }
        };
        // Whom the end of the app cuts off, as long as that is asked.
        let ends = matches!(question, Question::CancelDownloads | Question::Friends(_));
        let backend = self.model.read(cx).backend().clone();
        let cut_off = Rc::new(move || backend.cut_off_by_end());
        let friends = ends.then(|| follow_friends(cut_off, window, cx));
        let model = self.model.read(cx);
        let names = |ids: &mut dyn Iterator<Item = &str>| {
            let names: Vec<_> = ids.map(|id| format!("'{}'", model.name_of(id))).collect();
            let particle = names.last().map_or("", subject);
            names.join(", ") + particle
        };
        let (title, lines, cancel, yes) = match &question {
            Question::Overdue(servers) => {
                let title = match &servers[..] {
                    [one] => format!("{} 계속 기다릴까요?", model.quoted(&one.id)),
                    many => format!("서버 {}개를 계속 기다릴까요?", many.len()),
                };
                let names = names(&mut servers.iter().map(|stuck| stuck.id.as_str()));
                let mut lines = vec![
                    format!("{names} 꺼지지 않고 있습니다."),
                    "강제로 끄면 저장 안 된 내용이 사라지고 월드가 손상될 수 있습니다.".to_string(),
                ];
                for stuck in servers {
                    let Some(notice) = &stuck.failed else {
                        continue;
                    };
                    let name = model.quoted(&stuck.id);
                    lines.push(format!("{name} 강제로 끄지 못했습니다. {}", notice.what));
                    lines.push(notice.fix.clone());
                }
                (
                    title,
                    lines,
                    "계속 기다리기",
                    Some(("강제로 끄기", BtnStyle::Secondary)),
                )
            }
            // The reason first, then what is asked.
            Question::LowMemory { id, notices } => (
                format!("메모리가 부족한데 {} 켤까요?", named(model.name_of(id))),
                notices
                    .iter()
                    .flat_map(|n| [n.what.clone(), n.fix.clone()])
                    .collect(),
                "취소",
                Some(("그래도 켜기", BtnStyle::Primary)),
            ),
            Question::CancelDownloads => {
                let mut lines = vec!["새로 만들던 서버는 지웁니다.".to_string()];
                if model.held_by_copies().is_some() {
                    lines.push("복사는 마친 뒤에 끝냅니다.".to_string());
                }
                (
                    "받는 중인 파일을 취소하고 끝낼까요?".to_string(),
                    lines,
                    "계속 받기",
                    Some(("취소하고 끝내기", BtnStyle::Secondary)),
                )
            }
            Question::Friends(_) => (
                "구동기를 끝낼까요?".to_string(),
                Vec::new(),
                "취소",
                Some(("끝내기", BtnStyle::Secondary)),
            ),
            Question::Orphans(orphans) => {
                let names = names(&mut orphans.iter().map(|o| o.server_id.as_str()));
                (
                    "남아 있는 서버를 강제로 끌까요?".to_string(),
                    vec![
                        format!("지난번에 켠 {names} 아직 켜져 있습니다."),
                        "그대로 두면 구동기에서 다룰 수 없습니다. 강제로 끄면 저장하지 못한 \
                         내용이 사라지고 월드가 손상될 수 있습니다."
                            .to_string(),
                    ],
                    "그대로 두기",
                    Some(("강제로 끄기", BtnStyle::Secondary)),
                )
            }
            Question::Minimized => (
                "서버는 계속 켜져 있습니다".to_string(),
                vec!["작업 표시줄에서 다시 열 수 있습니다.".to_string()],
                "닫기",
                None,
            ),
            Question::Failed { title, notices } => (
                title.clone(),
                notices
                    .iter()
                    .flat_map(|n| [n.what.clone(), n.fix.clone()])
                    // Words of a server come without what to do about them.
                    .filter(|line| !line.is_empty())
                    .collect(),
                "닫기",
                None,
            ),
            Question::BackupNeedsRights { title, notices, .. } => (
                title.clone(),
                notices
                    .iter()
                    .flat_map(|n| [n.what.clone(), n.fix.clone()])
                    .filter(|line| !line.is_empty())
                    .collect(),
                "닫기",
                Some(("권한 허용", BtnStyle::Primary)),
            ),
            Question::NotStarted {
                title,
                notices,
                way,
                ..
            } => (
                title.clone(),
                notices
                    .iter()
                    .flat_map(|n| [n.what.clone(), n.fix.clone()])
                    .collect(),
                "닫기",
                Some((
                    match way {
                        Instead::WithoutChanges => "바꾸지 않고 켜기",
                        Instead::TakeBack(_) => "바꾼 것 되돌리기",
                    },
                    BtnStyle::Primary,
                )),
            ),
            // What it gives up is lost: Enter alone does not say yes.
            Question::ContentGoes {
                number,
                id,
                count,
                label,
            } => {
                let many = match count {
                    0 => String::new(),
                    count => format!(" {count}개"),
                };
                let name = model.name_of(id);
                let title = format!("'{name}'에 다음에 켤 때 바뀔 콘텐츠{many}가 있습니다.");
                let (label, number) = (*label, *number);
                let (refused, model) = (answer.clone(), self.model.clone());
                return dialog(title)
                    .cancel_label("취소")
                    .on_cancel(move |_, cx| refused(false, cx))
                    .careful_action(label, BtnStyle::Primary, move |_, cx| {
                        if AppModel::goes_stands(&model, number, cx) {
                            answer(true, cx);
                        }
                        true
                    })
                    .open(window, cx);
            }
            Question::PortsHeld { id, held } => (
                format!("포트가 겹치는데 {} 켤까요?", named(model.name_of(id))),
                held.iter().map(said_of_held).collect(),
                "취소",
                Some(("그래도 켜기", BtnStyle::Primary)),
            ),
            Question::AddressMoved { servers, .. } => {
                // No server is named where it is of more than one.
                let title = match servers.as_slice() {
                    [only] => format!("'{}'의 접속 주소가 바뀌었습니다", model.name_of(&only.id)),
                    _ => "접속 주소가 바뀌었습니다".to_string(),
                };
                let astray = servers
                    .iter()
                    .filter_map(|server| server.astray)
                    .map(|astray| words_of_astray(astray).to_string());
                let addresses = servers.iter().map(|server| server.address.clone());
                let mut lines: Vec<String> = Vec::new();
                for line in astray.chain(addresses) {
                    if !lines.contains(&line) {
                        lines.push(line);
                    }
                }
                let copy = one_address(servers).map(|_| ("복사", BtnStyle::Primary));
                (title, lines, "닫기", copy)
            }
            // With a dialog of its own, whose number follows who comes and goes.
            Question::NewLink => {
                let backend = model.backend().clone();
                let friends = Rc::new(move || backend.cut_off_by_new_link());
                return new_link_dialog(friends, answer, window, cx);
            }
            // With the dialog of its own, whose yes only a press gives.
            Question::Eula { id, .. } => {
                let refused = answer.clone();
                let title = format!("'{}' · {}", model.name_of(id), eula::TITLE);
                return eula_dialog()
                    .title(title)
                    .on_cancel(move |_, cx| refused(false, cx))
                    .consent("동의하고 켜기", move |_, cx| answer(true, cx))
                    .open(window, cx);
            }
        };

        let mut lines: Vec<String> = lines;
        if let Some(on) = model.end_stops_more(number) {
            lines.push(format!("켜져 있는 서버 {on}개도 끕니다."));
        }
        let on = friends.clone();
        let mut asking = dialog(title)
            .body(move |_, _| {
                let cut = on.as_ref().map(|on| {
                    let cut = on.cut_off();
                    let cut = cut.map(|on| format!("{on}명의 접속이 끊깁니다."));
                    reveal("question-cut-row", cut, |cut, _, _| {
                        line("question-cut", cut)
                    })
                    .gap(size::DIALOG_GAP)
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .text_color(color::DIM)
                    .children(
                        lines
                            .iter()
                            .enumerate()
                            .map(|(ix, text)| line(("question", ix), text.clone())),
                    )
                    .children(cut)
            })
            .cancel_label(cancel)
            .on_cancel({
                let answer = answer.clone();
                move |_, cx| answer(false, cx)
            });
        if let Some((label, style)) = yes {
            let (model, shell) = (self.model.clone(), cx.entity().downgrade());
            let given = move |window: &mut Window, cx: &mut gpui_kit::App| {
                let now = cx.background_executor().now();
                let Some(friends) = &friends else {
                    answer(true, cx);
                    return true;
                };
                // Nobody is cut off and no server is stopped that was not told of, and
                // none comes from here on.
                let others = || friends.have_just_come(now);
                let ends = model.update(cx, |model, cx| model.end_answered(number, others, cx));
                match ends {
                    EndAnswer::Ends => {
                        answer(true, cx);
                        if !model.read(cx).quitting() {
                            model.read(cx).backend().take_starts(true);
                        }
                    }
                    EndAnswer::AskedAgain => {
                        let _ = shell.update(cx, |shell, _| {
                            shell.asked = None;
                            shell.asks_anew = true;
                        });
                    }
                    EndAnswer::RunsOn => {
                        let _ = shell.update(cx, |shell, _| shell.asked = None);
                        let model = model.clone();
                        // Once this press is over, as it may take the window.
                        window.defer(cx, move |window, cx| {
                            model.update(cx, |model, cx| model.close_requested(window, cx));
                        });
                    }
                }
                true
            };
            // What was pressed for the one before is no answer to this one.
            asking = match anew {
                true => asking.careful_action(label, style, given),
                false => asking.action(label, style, given),
            };
        }
        asking.open(window, cx)
    }

    /// Has the page in front ask about what is not saved, for what is done
    /// outside of it.
    pub(crate) fn asks_first(cx: &mut Context<Self>) -> settings::AskFirst {
        let shell = cx.entity().downgrade();
        Rc::new(move |left, window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                let page = shell.model.read(cx).page();
                shell.pages.ask_to_leave(page, left, window, cx);
            });
        })
    }

    /// The menu of the chosen server, if there is one to have a menu.
    fn menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let model = self.model.read(cx);
        let page = model.page();
        let folded = model.folded();
        if !page.of_a_server() {
            return None;
        }
        let item = model.selected().filter(|item| item.unread().is_none())?;
        let config = &item.view()?.config;
        let kind = format!("{} {}", kind_name(config.kind), config.game);
        let name = item.name.clone();

        let fold = self.model.clone();
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .min_h(size::NAV_HEAD)
            .mb(size::NAV_HEAD_BELOW)
            .map(|this| {
                if folded {
                    this.justify_center()
                } else {
                    this.justify_between()
                        .pl(size::NAV_HEAD_PAD_LEFT)
                        .pr(size::NAV_HEAD_PAD_RIGHT)
                }
            })
            .when(!folded, |this| {
                this.child(
                    div()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(div().text(text::SERVER_NAME).truncate().child(name.clone()))
                        .child(
                            div()
                                .text(text::CAPTION)
                                .text_color(color::DIM)
                                .truncate()
                                .child(kind),
                        ),
                )
            })
            .child(
                icon_button(
                    "fold",
                    IconName::PanelLeft,
                    if folded {
                        "메뉴 펼치기"
                    } else {
                        "메뉴 접기"
                    },
                )
                .small()
                .on_click(move |_, _, cx| {
                    fold.update(cx, |model, cx| model.toggle_fold(cx));
                }),
            );

        let mark = glide("menu-mark", Some(page as usize));
        let items = MENU.into_iter().enumerate().map(|(ix, (to, icon))| {
            // What of the server's mods and plugins has something newer, and
            // who came and is not on its whitelist.
            let new = match to {
                Page::Content => {
                    model.backend().content_updates(&item.id) + model.pack_updates(&item.id)
                }
                Page::Users => model.asked().len(),
                _ => 0,
            };
            let badge = (new > 0).then_some(Badge::New(new as u32));
            let model = self.model.clone();
            nav_item(
                ("nav", ix),
                icon,
                Pages::title(to),
                page == to,
                badge,
                folded,
            )
            .mark(&mark)
            .on_click(move |_, _, cx| {
                model.update(cx, |model, cx| model.open(to, cx));
            })
        });
        let server_id = item.id.clone();
        let shown = LOWER_MENU
            .into_iter()
            .filter(|(to, _)| *to != Page::Friends || model.launcher_shown());
        let lower = shown.enumerate().map(|(ix, (to, icon))| {
            let badge = match to {
                Page::Schedule => {
                    let count = model.active_schedule_count(&server_id);
                    (count > 0).then_some(Badge::Count(count))
                }
                _ => None,
            };
            let model = self.model.clone();
            nav_item(
                ("nav-lower", ix),
                icon,
                Pages::title(to),
                page == to,
                badge,
                folded,
            )
            .mark(&mark)
            .on_click(move |_, _, cx| {
                model.update(cx, |model, cx| model.open(to, cx));
            })
        });
        Some(
            nav_menu("menu", folded)
                .name(format!("{name} 메뉴"))
                .mark(mark.clone())
                .child(head)
                .children(items)
                .child(
                    div()
                        .mt(size::NAV_GROUP_GAP - size::NAV_ITEM_GAP)
                        .flex()
                        .flex_col()
                        .gap(size::NAV_ITEM_GAP)
                        .children(lower),
                )
                .into_any_element(),
        )
    }

    /// The title of a page with, for a server, its state and buttons.
    fn header(&self, title: SharedString, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let model = self.model.read(cx);
        let server = model
            .page()
            .of_a_server()
            .then(|| model.selected())
            .flatten()
            .and_then(|item| Some((item.id.clone(), model.status(item)?)));
        let starting = server
            .as_ref()
            .is_some_and(|(id, _)| model.busy_starting(id));
        // One that cannot be read can only be stopped.
        let unread = model.selected().is_some_and(|item| item.unread().is_some());

        let is_home = model.page() == Page::Home;
        let chip = if is_home {
            let total = model.servers().len();
            let running = model
                .servers()
                .iter()
                .filter(|item| {
                    matches!(
                        model.status(item),
                        Some(RunState::Running { .. } | RunState::Left { .. })
                    )
                })
                .count();
            Some(
                div()
                    .h(size::CHIP)
                    .min_w_0()
                    .px(size::CHIP_PAD)
                    .flex()
                    .items_center()
                    .gap(size::CHIP_GAP)
                    .rounded(radius::CONTROL)
                    .bg(color::CARD)
                    .whitespace_nowrap()
                    .tabular()
                    .child(line("home-count", format!("{total}개, 켜짐 {running}"))),
            )
        } else {
            server.as_ref().map(|(id, state)| {
                let (word, dot) = state_word(Some(state));
                let text: SharedString = match state {
                    RunState::Starting { .. } if model.waits_as(id).is_some() => {
                        model.waits_as(id).unwrap_or_default().into()
                    }
                    RunState::Running { since } => format!("{word}, {}", lasting(*since)).into(),
                    RunState::Stopping { .. } => format!("{word}, 월드 저장하고 있습니다").into(),
                    _ => word.into(),
                };
                div()
                    .h(size::CHIP)
                    .min_w_0()
                    .px(size::CHIP_PAD)
                    .flex()
                    .items_center()
                    .gap(size::CHIP_GAP)
                    .rounded(radius::CONTROL)
                    .bg(color::CARD)
                    .whitespace_nowrap()
                    .child(status_dot(dot))
                    .child(div().min_w_0().truncate().child(line("state", text)))
            })
        };

        // One button is blue: on these pages it is the page's own.
        let plans =
            |id: &str| model.schedules_error(id).is_none() && model.schedules_of(id).is_some();
        let start = match model.page() {
            Page::Content if self.pages.on_worlds(cx) => BtnStyle::Primary,
            Page::Users | Page::Content | Page::Friends => BtnStyle::Secondary,
            Page::Backup if self.pages.backup_has_blue(cx) => BtnStyle::Secondary,
            Page::Schedule if server.as_ref().is_some_and(|(id, _)| plans(id)) => {
                BtnStyle::Secondary
            }
            _ => BtnStyle::Primary,
        };

        let actions = if is_home {
            let to_add = self.model.clone();
            Some(
                div().flex().flex_none().gap(size::ACTIONS_GAP).child(
                    button("home-add-server", "서버 추가", BtnStyle::Primary)
                        .icon(IconName::Plus)
                        .on_click(move |_, _, cx| {
                            to_add.update(cx, |model, cx| model.open(Page::AddServer, cx));
                        }),
                ),
            )
        } else {
            server.map(|(id, state)| {
                let copy = CopyAddress {
                    model: self.model.clone(),
                    server: id.clone().into(),
                };
                let (restart, power) = (self.model.clone(), self.model.clone());
                let (restart_id, power_id) = (id.clone(), id);
                let idle = state.is_off() || state == RunState::Unknown;
                let stopping = matches!(state, RunState::Stopping { .. });
                let running = matches!(state, RunState::Running { .. });
                let waits = self
                    .model
                    .read(cx)
                    .asks_rights(&Wanted::Start(power_id.clone()));
                let power_button = if idle {
                    button("power", "켜기", start)
                        .icon(IconName::Power)
                        .disabled(state == RunState::Unknown)
                        .turns(waits, WAITS)
                        .on_click(move |_, _, cx| {
                            power.update(cx, |model, cx| model.press_start(&power_id, cx));
                        })
                } else if matches!(state, RunState::Left { .. }) {
                    // There is no way to tell it to stop: the question comes back.
                    button("power", "강제로 끄기", BtnStyle::Secondary)
                        .icon(IconName::Power)
                        .on_click(move |_, _, cx| {
                            power.update(cx, |model, cx| model.ask_left(&power_id, cx));
                        })
                } else {
                    button("power", "끄기", BtnStyle::Secondary)
                        .icon(IconName::Power)
                        .disabled(stopping)
                        .on_click(move |_, window, cx| {
                            put_off::stop(&power, &power_id, window, cx);
                        })
                };
                let restart_waits = self
                    .model
                    .read(cx)
                    .asks_rights(&Wanted::Restart(restart_id.clone()));
                div()
                    .flex()
                    .flex_none()
                    .gap(size::ACTIONS_GAP)
                    .when(!unread, |this| {
                        this.child(copy).child(
                            button("restart", "다시 시작", BtnStyle::Secondary)
                                .icon(IconName::RotateCw)
                                .disabled(!running || starting)
                                .turns(restart_waits, WAITS)
                                .on_click(move |_, window, cx| {
                                    put_off::restart(&restart, &restart_id, window, cx);
                                }),
                        )
                    })
                    .child(power_button)
            })
        };

        div()
            .id("page-head")
            .test_support()
            .flex()
            .flex_none()
            .justify_between()
            .items_center()
            .gap(size::HEADER_GAP)
            // As high as its buttons where it has none, so that no page jumps.
            .min_h(size::CONTROL)
            .mb(size::HEADER_BELOW)
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(size::TITLE_GAP)
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text(text::TITLE)
                            .child(title),
                    )
                    .children(chip),
            )
            .children(actions)
    }

    /// Below the header of each page of a server that was left running: why it cannot
    /// be stopped as others are.
    fn left_note(&self, cx: &App) -> Reveal<()> {
        let model = self.model.read(cx);
        let item = model.selected();
        let state = item.and_then(|item| model.status(item));
        let left = matches!(state, Some(RunState::Left { .. })) && model.page().of_a_server();
        // Of each page and server its own, so that none closes on another.
        let server = item.map_or("", |item| item.id.as_str());
        let id = format!("left-{:?}-{server}", model.page());
        reveal(id, left.then_some(()), |(), _, _| {
            div()
                .flex_none()
                .mb(size::HEADER_BELOW)
                .text(text::CAPTION)
                .text_color(color::DIM)
                .child(line("left-note", LEFT_NOTE))
        })
    }

    /// The page. `bare` while no menu stands between it and the rail: its own
    /// corner is then the round one.
    fn main(
        &self,
        bare: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let model = self.model.read(cx);
        let page = model.page();
        // Another server is another page, too, and so is one that is made.
        let shown = (
            page,
            page.of_a_server()
                .then(|| model.selected().map(|item| item.id.clone())),
            model.watching().map(|job| job.id),
        );
        let arrived = arriving("page", shown, window, cx);
        let model = self.model.read(cx);
        let loaded = model.loaded();
        let item = model.selected();
        let broken = item.filter(|_| page.of_a_server()).and_then(|item| {
            let why = match &item.content {
                Content::Broken(notice) => Some(notice),
                Content::Server(_) => item.unread(),
            };
            why.map(|why| (item.id.clone(), item.name.clone(), why.clone()))
        });
        let going = item
            .filter(|item| page.of_a_server() && model.removing(&item.id))
            .map(|item| item.name.clone());
        let none =
            loaded && model.servers().is_empty() && (page.of_a_server() || page == Page::Home);
        let nothing_yet = !loaded && (page.of_a_server() || page == Page::Home);

        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(color::MAIN)
            .when(bare, |this| this.rounded_tl(radius::NAV))
            .pt(size::PAGE_PAD_TOP)
            .px(size::PAGE_PAD_X)
            .pb(size::PAGE_PAD_BOTTOM);

        if nothing_yet {
            return main.child(waiting("starting", "불러오는 중").flex_1());
        }
        if none {
            let to_add = self.model.clone();
            let add = button("empty-add", "서버 추가", BtnStyle::Primary)
                .icon(IconName::Plus)
                .on_click(move |_, _, cx| {
                    to_add.update(cx, |model, cx| model.open(Page::AddServer, cx));
                });
            let words = "아직 서버가 없습니다";
            let empty = crate::pages::nothing_yet("empty", words, [add.into_any_element()]);
            // As high as the page, for its words to stand in the middle of it.
            return main.child(came(arrived, empty).flex_1().min_h_0());
        }
        if let Some(name) = going {
            return main.child(self.header(name.into(), cx)).child(came(
                arrived,
                card()
                    .p(size::DIALOG_PAD)
                    .child(line("removing", "서버를 삭제하고 있습니다")),
            ));
        }
        if let Some((id, name, notice)) = broken {
            let ask_first = Shell::asks_first(cx);
            let model = &self.model;
            let buttons = settings::broken_buttons(model, &id, &name, &notice, &ask_first, cx);
            return main
                .child(self.header(name.into(), cx))
                .child(self.left_note(cx))
                .child(came(
                    arrived,
                    card()
                        .p(size::DIALOG_PAD)
                        .flex()
                        .flex_col()
                        .gap(size::DIALOG_GAP)
                        .child(line("broken-what", notice.what))
                        .child(
                            div()
                                .text_color(color::DIM)
                                .child(line("broken-fix", notice.fix)),
                        )
                        .child(buttons),
                ));
        }
        // A server that is being made heads its own page.
        let title = match model.watching() {
            Some(job) => job.title.clone().into(),
            None => SharedString::from(Pages::title(page)),
        };
        main.child(self.header(title, cx))
            .child(self.left_note(cx))
            .child(came(arrived, self.pages.view(page)).flex_1().min_h_0())
    }

    /// While the servers stop before the app ends, or its folders are moved, nothing
    /// else is offered.
    fn quitting(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let model = self.model.read(cx);
        let live = model.live().len();
        // Only what brings the window back has more to say.
        let (title, note): (String, Option<&str>) = if let Some(kind) = model.moving() {
            let title = match kind {
                Kind::Java => "Java 폴더를 옮기는 중",
                Kind::Cache => "캐시 폴더를 옮기는 중",
            };
            (title.to_string(), Some("다 옮기면 구동기가 다시 켜집니다."))
        } else if live > 0 {
            (format!("서버 {live}개를 저장하고 끄는 중"), None)
        } else if model.held_by_backups() {
            (model.backups_waited_as().to_string(), None)
        } else if let Some(title) = model.held_by_work() {
            (title.to_string(), None)
        } else {
            let what = if model.held_by_downloads() {
                "받던 파일을 정리하는 중"
            } else {
                "설정을 저장하는 중"
            };
            if model.updating() {
                let title = "새 버전으로 바꾸는 중".to_string();
                (title, Some("곧 구동기가 다시 켜집니다."))
            } else if model.restarting() {
                ("구동기를 다시 켜는 중".to_string(), None)
            } else {
                (what.to_string(), None)
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(size::DIALOG_GAP)
            .bg(color::MAIN)
            .child(div().text(text::TITLE).child(line("quitting", title)))
            .children(note.map(|note| {
                div()
                    .text_color(color::DIM)
                    .child(line("quitting-note", note))
            }))
    }
}

/// The letter on the tile of a server: the first of its name.
pub(crate) fn letter(item: &ServerItem) -> String {
    item.name.chars().take(1).collect()
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let quitting = model.quitting() || model.moving().is_some();
        // Nothing of a drag stays over these.
        if quitting || window.has_active_dialog(cx) {
            self.give_up_drag(cx);
        }
        let model = self.model.clone();
        let actions = TitleActions {
            close: std::rc::Rc::new(move |window, cx| {
                model.update(cx, |model, cx| model.close_requested(window, cx));
            }),
            restore: Some(std::rc::Rc::new(|_, _| win::restore_window())),
        };
        let bar = title_bar_with_actions(APP_NAME.into(), WindowButtons::All, window, actions);
        let body = if quitting {
            self.quitting(cx).into_any_element()
        } else {
            let rail = self.rail(window, cx);
            let menu = self.menu(cx);
            let main = self.main(menu.is_none(), window, cx);
            div()
                .size_full()
                .flex()
                .child(rail)
                .children(menu)
                .child(main)
                .into_any_element()
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(color::RAIL)
            .text(text::BODY)
            .text_color(color::TEXT)
            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                if shell.downloads_open && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    shell.close_downloads(window, cx);
                }
            }))
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
            .when(!quitting, |this| {
                this.children(downloads::list(self, window, cx))
            })
    }
}

/// A port that something else has, as it is said before a start.
/// "'참나무 마을'을", for a question that does something to it.
fn named(name: impl std::fmt::Display) -> String {
    let name = format!("'{name}'");
    format!("{name}{}", object(&name))
}

fn said_of_held(held: &Held) -> String {
    let kind = match held.proto {
        Proto::Tcp => "TCP",
        Proto::Udp => "UDP",
    };
    let who = match &held.by {
        Holder::Server(name) | Holder::Program(Some(name)) => {
            let name = format!("'{name}'");
            format!("{name}{}", subject(&name))
        }
        Holder::Program(None) => "다른 프로그램이".to_string(),
    };
    format!("{}({kind}) 포트를 {who} 쓰고 있습니다.", held.number)
}

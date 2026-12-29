//! The window in which a server is copied: the name of the new one and what
//! goes into it. The settings page and the menu of a server open the same one.
//! The EULA is asked about after it, as for a new server, and nothing is copied
//! without a yes.

use std::{cell::RefCell, collections::HashSet};

use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window, component::input::InputEvent, div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    backup::Work,
    copy::{CopyPick, CopyRequest},
    jobs::JobState,
    run::RunState,
};
use mcsm_ui::{
    BtnStyle, InputState, Surface,
    bar::format_size,
    checkbox, dialog, text_input,
    tokens::{StyledText as _, color, size, text},
};

use super::{
    SettingsPage, once,
    run::{NAME_MAX, wrong_name},
};
use crate::{
    app::{AppModel, Content},
    eula::eula_dialog,
    messages::kind_of,
    shell::line,
};

const TITLE: &str = "서버 복사";
const REMOVING: &str = "서버를 삭제하고 있습니다";
const CHECKING: &str = "서버가 켜져 있는지 확인하고 있습니다";
const LEFT: &str = "구동기 밖에서 켜져 있습니다";
const UNFINISHED: &str = "하던 일이 중간에 멈췄습니다. 구동기를 다시 켜세요";
/// Why a server that is read for a copy is neither copied nor removed.
pub(super) const COPYING: &str = "복사하는 중입니다";
const BACKING_UP: &str = "백업 작업이 끝난 뒤에 복사할 수 있습니다";
const CHANGING_CORE: &str = "코어를 바꾼 뒤에 복사할 수 있습니다";
const WORLD: &str = "인벤토리와 발전 과제 포함";
const CONTENT: &str = "모드, 플러그인과 그 설정, 데이터팩";
const PLUGINS_REMEMBER: &str =
    "플러그인이 따로 저장한 자료(땅 보호 등)에는 예전 월드의 내용이 남을 수 있습니다.";

/// One thing that can go into a copy: what its box is called, what is written
/// below it, and where it is noted.
type Part = (
    &'static str,
    &'static str,
    Option<&'static str>,
    fn(&mut CopyPick) -> &mut bool,
);

/// In the order of the window.
const PARTS: [Part; 7] = [
    ("copy-world", "월드", Some(WORLD), |pick| &mut pick.world),
    ("copy-content", "콘텐츠", Some(CONTENT), |pick| {
        &mut pick.content
    }),
    ("copy-settings", "서버 설정", None, |pick| {
        &mut pick.settings
    }),
    ("copy-ops", "관리자(OP)", None, |pick| &mut pick.ops),
    ("copy-whitelist", "화이트리스트", None, |pick| {
        &mut pick.whitelist
    }),
    ("copy-bans", "차단 목록", None, |pick| &mut pick.bans),
    ("copy-plans", "백업 설정과 예약", None, |pick| {
        &mut pick.plans
    }),
];

/// Why the server `id` cannot be copied now. One that runs can be.
pub(crate) fn not_copyable(model: &AppModel, id: &str) -> Option<String> {
    let item = model.servers().iter().find(|item| item.id == id)?;
    if model.removing(id) {
        return Some(REMOVING.to_string());
    }
    if model.is_copied(id) {
        return Some(COPYING.to_string());
    }
    match &item.content {
        Content::Broken(notice) => return Some(notice.what.clone()),
        Content::Server(_) => {
            if let Some(notice) = item.unread() {
                return Some(notice.what.clone());
            }
        }
    }
    let why = match model.status_of(id) {
        Some(RunState::Unknown) => CHECKING,
        Some(RunState::Left { .. }) => LEFT,
        _ if model.restore_unfinished(id) => UNFINISHED,
        // A backup or a restore goes on, or waits for its turn, or the server
        // gets another core: the core refuses a copy of it until that is over.
        _ => {
            let job = model.backup_job_of(id);
            let job = job.filter(|job| matches!(job.state, JobState::Active))?;
            match job.work {
                Work::Core => CHANGING_CORE,
                _ => BACKING_UP,
            }
        }
    };
    Some(why.to_string())
}

/// The name a copy begins with: that of the server with the first number from 2
/// that no server has, its front cut for both to fit.
fn copy_name(name: &str, taken: &HashSet<String>) -> String {
    let numbered = |number: u32| {
        let end = format!(" ({number})");
        let room = NAME_MAX - end.chars().count();
        let front: String = name.chars().take(room).collect();
        format!("{}{end}", front.trim_end())
    };
    // Each number gives another name, and only so many are taken.
    let free = (2..).map(numbered).find(|name| !taken.contains(name));
    free.unwrap_or_default()
}

impl SettingsPage {
    /// [서버 복사]: what is not saved is asked about first, as the copy is of
    /// what is saved.
    pub(super) fn ask_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone() else {
            return;
        };
        let model = self.model.clone();
        let then = once(move |window, cx| open_copy(&model, &id, window, cx));
        self.ask_to_leave(then, window, cx);
    }
}

/// What is chosen in the window.
struct CopyForm {
    model: Entity<AppModel>,
    from: String,
    name: Entity<InputState>,
    pick: CopyPick,
    /// The bytes of the world, once they are measured.
    world: Option<u64>,
    _heard: Subscription,
}

impl CopyForm {
    /// [복사]: asks about the EULA if the name can be used. Says whether the
    /// window is done with.
    fn ask(form: &Entity<CopyForm>, window: &mut Window, cx: &mut gpui_kit::App) -> bool {
        let this = form.read(cx);
        let name = this.name.read(cx).value().trim().to_string();
        if wrong_name(&name).is_some() {
            let input = this.name.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
            return false;
        }
        let request = CopyRequest {
            from: this.from.clone(),
            name,
            pick: this.pick,
            eula_accepted: false,
            parent_dir: None,
        };
        let model = this.model.clone();
        // Once this window is gone, so that the other one gets the focus.
        window.defer(cx, move |window, cx| {
            ask_eula(model, request, window, cx);
        });
        true
    }

    /// Asks how much there is to copy. The window does not wait for it.
    fn measure(&self, cx: &mut Context<Self>) {
        let sizes = self.model.read(cx).backend().copy_sizes(&self.from);
        let id = self.from.clone();
        cx.spawn(async move |form, cx| match sizes.await {
            Ok(sizes) => {
                let _ = form.update(cx, |form, cx| {
                    form.world = Some(sizes.world);
                    cx.notify();
                });
            }
            // The copy itself says what is wrong.
            Err(error) => {
                tracing::warn!(server = %id, kind = kind_of(&error), "cannot measure a server");
            }
        })
        .detach();
    }

    fn part(&self, part: Part, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (id, name, note, of) = part;
        let mut pick = self.pick;
        let world = self.world.filter(|bytes| *bytes > 0);
        let note = note.map(|note| match world.filter(|_| note == WORLD) {
            Some(bytes) => format!("{note}, {}", format_size(bytes)),
            None => note.to_string(),
        });
        let form = cx.entity().downgrade();
        let box_ = checkbox(id, name, *of(&mut pick)).on_change(move |on, _, cx| {
            let _ = form.update(cx, |form, cx| {
                *of(&mut form.pick) = on;
                cx.notify();
            });
        });
        match note {
            Some(note) => box_.note(note),
            None => box_,
        }
    }
}

impl Render for CopyForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wrong = wrong_name(&self.name.read(cx).value());
        let name = text_input(&self.name, "이름", Surface::Card);
        let name = match wrong {
            Some(wrong) => name.invalid(wrong),
            None => name,
        };
        let warns = !self.pick.world && self.pick.content;
        let parts: Vec<_> = PARTS.into_iter().map(|part| self.part(part, cx)).collect();
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(size::DIALOG_GAP)
                    .child(
                        div()
                            .w(size::DIALOG_LABEL)
                            .h(size::CONTROL)
                            .flex_none()
                            .flex()
                            .items_center()
                            .text(text::LABEL)
                            .child("이름"),
                    )
                    .child(div().flex_1().min_w_0().child(name)),
            )
            .child(
                div()
                    .mt(size::DIALOG_GAP)
                    .grid()
                    .grid_cols(2)
                    .gap_x(size::DIALOG_COLUMNS)
                    .children(parts),
            )
            .when(warns, |this| {
                this.child(
                    div()
                        .mt(size::DIALOG_GAP)
                        .text(text::CAPTION)
                        .text_color(color::WAIT)
                        .child(line("copy-warning", PLUGINS_REMEMBER)),
                )
            })
    }
}

/// Opens the window for copying the server `id`. Nothing is asked about one
/// that cannot be copied.
pub(crate) fn open_copy(
    model: &Entity<AppModel>,
    id: &str,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    open_with(model, id, CopyPick::default(), window, cx);
}

/// [`open_copy`] with something else ticked at first, for `--demo`.
pub(crate) fn open_with(
    model: &Entity<AppModel>,
    id: &str,
    pick: CopyPick,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    let read = model.read(cx);
    if read.quitting() || not_copyable(read, id).is_some() {
        return;
    }
    let Some(item) = read.servers().iter().find(|item| item.id == id) else {
        return;
    };
    let listed = read.servers().iter().map(|item| item.name.clone());
    let coming = read.making().map(|job| job.title.clone());
    let taken: HashSet<String> = listed.chain(coming).collect();
    let name = copy_name(&item.name, &taken);
    let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
    let form = cx.new(|cx| {
        let heard = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let form = CopyForm {
            model: model.clone(),
            from: id.to_string(),
            name: input.clone(),
            pick,
            world: None,
            _heard: heard,
        };
        form.measure(cx);
        form
    });
    let (body, asked) = (form.clone(), form);
    let cancelled = model.clone();
    dialog(TITLE)
        .wide()
        .on_cancel(move |_, cx| dialog_gone(&cancelled, cx))
        .body(move |_, _| body.clone())
        .action("복사", BtnStyle::Primary, move |window, cx| {
            CopyForm::ask(&asked, window, cx)
        })
        .open(window, cx);
    input.update(cx, |input, cx| input.focus(window, cx));
}

/// Tells the model that a window of the copy is gone, so that the shell puts up
/// a question about the EULA that waited for it.
fn dialog_gone(model: &Entity<AppModel>, cx: &mut gpui_kit::App) {
    model.update(cx, |_, cx| cx.notify());
}

/// What `--demo copy` shows of the first server of its mockup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyDemo {
    /// The window as it opens.
    Open,
    /// With the world left out.
    WorldOut,
    /// The question of the EULA.
    Eula,
    /// The list of downloads, with what the mockup has in it.
    Downloads,
}

pub fn show_copy_demo(
    model: &Entity<AppModel>,
    demo: CopyDemo,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    const SERVER: &str = "oak";
    match demo {
        CopyDemo::Open => open_copy(model, SERVER, window, cx),
        CopyDemo::WorldOut => {
            let pick = CopyPick {
                world: false,
                ..CopyPick::default()
            };
            open_with(model, SERVER, pick, window, cx);
        }
        CopyDemo::Eula => {
            let request = CopyRequest {
                from: SERVER.to_string(),
                name: "참나무 마을 (2)".to_string(),
                pick: CopyPick::default(),
                eula_accepted: false,
                parent_dir: None,
            };
            ask_eula(model.clone(), request, window, cx);
        }
        CopyDemo::Downloads => model.update(cx, |model, cx| model.want_downloads(cx)),
    }
}

/// Nothing is copied before the user's own yes to the EULA.
fn ask_eula(
    model: Entity<AppModel>,
    request: CopyRequest,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    let asked = RefCell::new(Some(request));
    let cancelled = model.clone();
    eula_dialog()
        .on_cancel(move |_, cx| dialog_gone(&cancelled, cx))
        .consent("동의하고 복사", move |_, cx| {
            // Taken out, so that it is asked for once.
            if let Some(mut request) = asked.borrow_mut().take() {
                request.eula_accepted = true;
                model.update(cx, |model, cx| model.copy_server(request, cx));
            }
        })
        .open(window, cx);
}

//! The editor of one text file, which takes the place of the list.
//!
//! A text is clean only if it is what the disk is known to have and nothing is
//! being written or read for it. While it is not, leaving the page waits: for
//! what is under way, or for the user's word.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::input::{Editor, EditorState, InputEvent, Position},
    div,
    prelude::FluentBuilder as _,
    relative,
};
use mcsm_core::{
    Error,
    files::{RelPath, TextEncoding, TextFile, check_syntax},
};
use mcsm_ui::{
    BtnStyle, button, card, dialog, toast,
    tokens::{StyledText as _, color, size, text},
};

use super::{FilesPage, Spot};
use crate::{
    backend::FilesApi,
    messages::{Notice, explain, explain_edited_since, kind_of},
    pages::{Leave, Left},
    shell::line,
};

/// The file that is open.
pub(super) struct Open {
    /// Tells it from the files opened before and after.
    number: u64,
    path: RelPath,
    server: String,
    files: Arc<dyn FilesApi>,
    /// Its own, so that undo goes no further back than this file.
    state: Entity<EditorState>,
    /// What the disk is known to have: as it was read or written last.
    file: TextFile,
    /// Whether the editor holds something else than `file`.
    dirty: bool,
    /// A save is under way, with whatever it asks.
    writing: bool,
    /// Another save was asked for meanwhile.
    again: bool,
    /// The file is being read anew.
    reading: bool,
    /// Who waits to leave it.
    leaving: Option<Leaving>,
    /// Whether it was saved, and the server ran then.
    saved: Option<bool>,
    /// Something else wrote the file, so it cannot be saved over.
    changed: bool,
    _heard: Subscription,
}

impl Open {
    /// Whether nothing is lost by leaving it.
    pub(super) fn clean(&self) -> bool {
        !self.dirty && !self.changed && !self.busy()
    }

    /// Whether it is a file of this server.
    pub(super) fn is_of(&self, server: Option<&str>) -> bool {
        server == Some(self.server.as_str())
    }

    /// Whether something is being written or read for it.
    fn busy(&self) -> bool {
        self.writing || self.reading
    }
}

/// What is done once it is known whether nothing is lost by leaving. Several
/// answers of a dialog can hold it; only the first one takes it.
#[derive(Clone)]
struct Then(Rc<Cell<Option<Left>>>);

impl Then {
    fn new(left: Left) -> Then {
        Then(Rc::new(Cell::new(Some(left))))
    }

    /// Runs it, once the work under way is over, which may hold the page.
    fn run(&self, go: Leave, window: &mut Window, cx: &mut App) {
        if let Some(left) = self.0.take() {
            window.defer(cx, move |window, cx| left(go, window, cx));
        }
    }
}

/// Someone who waits to leave the text.
struct Leaving {
    then: Then,
    /// The user is asked if the save that is under way does not succeed. Not
    /// for who began that save to leave: they stay and see why.
    ask: bool,
}

/// How a save ended.
enum End {
    Saved,
    /// The user went back to editing.
    GivenUp,
    /// The file is another one on disk.
    Changed,
    Failed(Notice),
}

impl FilesPage {
    pub(super) fn open_editor(
        &mut self,
        path: RelPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(spot), Some((server, files))) = (self.here(), self.files(cx)) else {
            return;
        };
        self.opening += 1;
        let number = self.opening;
        let read = files.read_text(path.clone());
        let done = move |page: &mut Self,
                         read: mcsm_core::Result<TextFile>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            // Not where the user has gone in the meantime.
            if page.opening != number || !page.still_at(&spot, cx) {
                return;
            }
            match read {
                Ok(file) => {
                    page.show_text(number, path, server, files, file, window, cx);
                }
                Err(Error::NotText { .. }) => {
                    let size = page.entry(path.name()).and_then(|entry| entry.size);
                    page.open_outside(path, size, window, cx);
                }
                Err(error) => {
                    tracing::warn!(kind = kind_of(&error), "cannot read a file");
                    page.fail("파일을 열지 못했습니다", vec![explain(&error)], window, cx);
                }
            }
        };
        self.then(read, done, window, cx);
    }

    /// Whether the page is in its place and shows the folder of `spot`.
    pub(super) fn still_at(&self, spot: &Spot, cx: &App) -> bool {
        self.in_place(cx) && self.shows(spot)
    }

    #[allow(clippy::too_many_arguments)]
    fn show_text(
        &mut self,
        number: u64,
        path: RelPath,
        server: String,
        files: Arc<dyn FilesApi>,
        file: TextFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = file.text.clone();
        let state = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .default_value(value)
        });
        let heard = cx.subscribe_in(&state, window, |page, state, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                let Some(open) = page.open.as_mut().filter(|open| open.state == *state) else {
                    return;
                };
                open.dirty = state.read(cx).value() != open.file.text.as_str();
                open.saved = None;
                page.tell_edited(cx);
                cx.notify();
            }
        });
        state.update(cx, |state, cx| state.focus(window, cx));
        self.rename = None;
        self.open = Some(Open {
            number,
            path,
            server,
            files,
            state,
            file,
            dirty: false,
            writing: false,
            again: false,
            reading: false,
            leaving: None,
            saved: None,
            changed: false,
            _heard: heard,
        });
        self.tell_edited(cx);
        cx.notify();
    }

    /// Tells the model whether leaving the page has to wait.
    pub(super) fn tell_edited(&self, cx: &mut Context<Self>) {
        let edited = self.open.as_ref().is_some_and(|open| !open.clean());
        self.model.update(cx, |model, _| model.set_edited(edited));
    }

    /// Closes the file, whatever it holds, and shows the folder `to`.
    fn close_editor(
        &mut self,
        to: RelPath,
        choose: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(leaving) = self.open.take().and_then(|open| open.leaving) {
            leaving.then.run(Leave::Unsaved, window, cx);
        }
        self.tell_edited(cx);
        self.go(to, choose, window, cx);
    }

    /// Closes the file and shows the folder `to`, once nothing is lost by it.
    pub(super) fn leave_editor(
        &mut self,
        to: RelPath,
        choose: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.as_ref().is_none_or(Open::clean) {
            self.close_editor(to, choose, window, cx);
            return;
        }
        let page = cx.entity().downgrade();
        let left: Left = Box::new(move |go, window, cx| {
            if go == Leave::Go {
                let _ = page.update(cx, |page, cx| page.close_editor(to, choose, window, cx));
            }
        });
        self.ask_about_text(left, window, cx);
    }

    /// Tells `left` whether nothing is lost by leaving the text: at once, when
    /// what is under way is over, or after the user was asked.
    pub(super) fn ask_about_text(
        &mut self,
        left: Left,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let then = Then::new(left);
        match &self.open {
            None => then.run(Leave::Go, window, cx),
            Some(open) if open.busy() => self.wait(Leaving { then, ask: true }, window, cx),
            Some(open) if open.clean() => then.run(Leave::Go, window, cx),
            Some(_) => self.question(then, None, window, cx),
        }
    }

    /// Of two that wait, the later one counts.
    fn wait(&mut self, leaving: Leaving, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_mut() else {
            leaving.then.run(Leave::Go, window, cx);
            return;
        };
        if let Some(before) = open.leaving.replace(leaving) {
            before.then.run(Leave::Unsaved, window, cx);
        }
    }

    /// What is to become of a text that is not clean.
    fn question(
        &mut self,
        then: Then,
        why: impl IntoIterator<Item = String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else {
            then.run(Leave::Go, window, cx);
            return;
        };
        let changed = open.changed;
        let name = open.path.name().to_string();
        let mut said = vec![format!("{name} 파일의 바꾼 내용입니다.")];
        said.extend(why);
        if changed {
            said.push("다른 곳에서 이 파일이 바뀌어 덮어쓸 수 없습니다.".into());
        }
        let page = cx.entity().downgrade();
        let title = if changed {
            "저장하지 않은 내용이 있습니다. 버릴까요?"
        } else {
            "저장하지 않은 내용이 있습니다. 저장할까요?"
        };
        let mut asked = dialog(title)
            .body(move |_, _| {
                div().text_color(color::DIM).children(
                    said.iter()
                        .enumerate()
                        .map(|(ix, text)| line(("files-line", ix), text.clone())),
                )
            })
            .cancel_label("계속 고치기")
            .on_cancel({
                let then = then.clone();
                move |window, cx| then.run(Leave::Stay, window, cx)
            })
            .action("버리기", BtnStyle::Secondary, {
                let (page, then) = (page.clone(), then.clone());
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| page.discard(window, cx));
                    then.run(Leave::Go, window, cx);
                    true
                }
            });
        if !changed {
            asked = asked.action("저장", BtnStyle::Primary, move |window, cx| {
                let then = then.clone();
                let _ = page.update(cx, |page, cx| page.save_to_leave(then, window, cx));
                true
            });
        }
        asked.open(window, cx);
    }

    /// Closes the file and gives up what it holds.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.open.as_ref().map(|open| open.path.clone()) else {
            return;
        };
        if let Some(parent) = path.parent() {
            self.close_editor(parent, Some(path.name().to_string()), window, cx);
        }
    }

    /// Saves, and then leaves if that worked.
    fn save_to_leave(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        self.wait(Leaving { then, ask: false }, window, cx);
        self.save(window, cx);
        // There was nothing to save.
        if let Some(number) = self
            .open
            .as_ref()
            .filter(|open| !open.busy())
            .map(|open| open.number)
        {
            self.end_save(number, End::Saved, window, cx);
        }
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if open.reading || open.changed {
            return;
        }
        if open.writing {
            open.again = true;
            return;
        }
        if !open.dirty {
            return;
        }
        open.writing = true;
        let number = open.number;
        let name = open.path.name().to_string();
        let value = open.state.read(cx).value().to_string();
        self.tell_edited(cx);
        cx.notify();
        // A large file takes a moment to be understood.
        let checked = cx.background_spawn(async move { (check_syntax(&name, &value), value) });
        let done = move |page: &mut Self,
                         (wrong, value): (Option<mcsm_core::config::ParseError>, String),
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            match wrong {
                Some(wrong) => page.ask_about_syntax(number, wrong.line, value, window, cx),
                None => page.write(number, value, window, cx),
            }
        };
        self.then(checked, done, window, cx);
    }

    /// The open file, if it is still the one of `number`.
    fn still_open(&mut self, number: u64) -> Option<&mut Open> {
        let mut all = self.open.iter_mut().chain(&mut self.kept);
        all.find(|open| open.number == number)
    }

    fn ask_about_syntax(
        &mut self,
        number: u64,
        wrong_line: usize,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.still_open(number) else {
            return;
        };
        let name = open.path.name().to_string();
        let page = cx.entity().downgrade();
        dialog(format!(
            "{wrong_line}번째 줄의 형식이 맞지 않습니다. 그래도 저장할까요?"
        ))
        .text(format!(
            "그대로 두면 서버가 {name} 파일을 읽지 못할 수 있습니다."
        ))
        .cancel_label("계속 고치기")
        .on_cancel({
            let page = page.clone();
            move |window, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some(open) = page.still_open(number) {
                        let at = Position::new(wrong_line.saturating_sub(1) as u32, 0);
                        open.state.update(cx, |state, cx| {
                            state.set_cursor_position(at, window, cx);
                            state.focus(window, cx);
                        });
                    }
                    page.end_save(number, End::GivenUp, window, cx);
                });
            }
        })
        .action(
            "그래도 저장",
            BtnStyle::Secondary,
            move |window, cx| {
                let value = value.clone();
                let _ = page.update(cx, |page, cx| page.write(number, value, window, cx));
                true
            },
        )
        .open(window, cx);
    }

    fn write(&mut self, number: u64, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.still_open(number) else {
            return;
        };
        let (files, path, original) = (open.files.clone(), open.path.clone(), open.file.clone());
        let server = open.server.clone();
        let gate = self.gate(&server);
        let text = value.clone();
        let written = async move {
            // After the other changes of this folder.
            let _turn = gate.lock_owned().await;
            files.write_text(path, original, text).await
        };
        let done = move |page: &mut Self,
                         written: mcsm_core::Result<TextFile>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            let running = page.running;
            let Some(open) = page.still_open(number) else {
                return;
            };
            let end = match written {
                Ok(mut file) => {
                    // As the editor holds it, which what was typed since is
                    // compared with.
                    file.text = value;
                    open.file = file;
                    open.dirty = open.state.read(cx).value() != open.file.text.as_str();
                    open.saved = (!open.dirty).then_some(running);
                    page.changed(&server, window, cx);
                    End::Saved
                }
                Err(Error::ChangedOnDisk(_)) => {
                    open.changed = true;
                    End::Changed
                }
                Err(Error::NeedsUtf8 { .. }) => {
                    page.ask_about_utf8(number, value, window, cx);
                    return;
                }
                Err(error) => {
                    tracing::warn!(kind = kind_of(&error), "cannot save a file");
                    End::Failed(explain(&error))
                }
            };
            page.end_save(number, end, window, cx);
        };
        self.then(written, done, window, cx);
    }

    fn ask_about_utf8(
        &mut self,
        number: u64,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.still_open(number) else {
            return;
        };
        let name = open.path.name().to_string();
        let notice = explain(&Error::NeedsUtf8 { name });
        let page = cx.entity().downgrade();
        dialog("UTF-8로 저장할까요?")
            .text(notice.what)
            .cancel_label("계속 고치기")
            .on_cancel({
                let page = page.clone();
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.end_save(number, End::GivenUp, window, cx);
                    });
                }
            })
            .action("UTF-8로 저장", BtnStyle::Primary, move |window, cx| {
                let value = value.clone();
                let _ = page.update(cx, |page, cx| {
                    if let Some(open) = page.still_open(number) {
                        open.file.encoding = TextEncoding::Utf8;
                    }
                    page.write(number, value, window, cx);
                });
                true
            })
            .open(window, cx);
    }

    /// The save of the file of `number` is over: what was asked for meanwhile
    /// follows, and who waited to leave is told.
    fn end_save(&mut self, number: u64, end: End, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.still_open(number) else {
            return;
        };
        open.writing = false;
        let again = std::mem::take(&mut open.again);
        // Not after the user went back to editing, or over another one's file.
        if again && matches!(end, End::Saved | End::Failed(_)) && open.dirty {
            self.save(window, cx);
            return;
        }
        let leaving = open.leaving.take();
        let clean = open.clean();
        self.tell_edited(cx);
        cx.notify();
        let why = match end {
            End::Saved => match leaving {
                Some(Leaving { then, .. }) if clean => return then.run(Leave::Go, window, cx),
                // Something was typed since: it is not to be lost.
                Some(Leaving { then, .. }) => return self.question(then, None, window, cx),
                None => return,
            },
            End::GivenUp => {
                if let Some(Leaving { then, .. }) = leaving {
                    then.run(Leave::Stay, window, cx);
                }
                return;
            }
            End::Changed => None,
            End::Failed(why) => Some(why),
        };
        match leaving {
            Some(Leaving { then, ask: true }) => {
                self.question(then, why.map(|why| why.what), window, cx)
            }
            leaving => {
                if let Some(Leaving { then, .. }) = leaving {
                    then.run(Leave::Unsaved, window, cx);
                }
                // A file that changed says so above the editor.
                if let Some(why) = why {
                    self.fail("저장하지 못했습니다", vec![why], window, cx);
                }
            }
        }
    }

    /// Takes the file as it is on disk now. The text stays until that is here,
    /// and for good if it was changed meanwhile. The editor is left as it is:
    /// made read-only, it would drop its undo steps.
    fn read_anew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_mut().filter(|open| !open.busy()) else {
            return;
        };
        open.reading = true;
        let number = open.number;
        let (files, path, server) = (open.files.clone(), open.path.clone(), open.server.clone());
        let asked_over = open.state.read(cx).value();
        let read = files.read_text(path.clone());
        self.tell_edited(cx);
        cx.notify();
        let done = move |page: &mut Self,
                         read: mcsm_core::Result<TextFile>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            let Some(open) = page.still_open(number) else {
                return;
            };
            open.reading = false;
            let leaving = open.leaving.take();
            let edited = open.state.read(cx).value() != asked_over;
            let (why, failed) = match read {
                Ok(file) if !edited => {
                    page.opening += 1;
                    page.show_text(page.opening, path, server, files, file, window, cx);
                    if let Some(leaving) = leaving {
                        leaving.then.run(Leave::Go, window, cx);
                    }
                    return;
                }
                Ok(_) => (explain_edited_since(), false),
                Err(error) => {
                    tracing::warn!(kind = kind_of(&error), "cannot read a file anew");
                    (explain(&error), true)
                }
            };
            page.tell_edited(cx);
            cx.notify();
            match leaving {
                Some(leaving) => {
                    let fix = failed.then_some(why.fix);
                    page.question(
                        leaving.then,
                        std::iter::once(why.what).chain(fix),
                        window,
                        cx,
                    );
                }
                // The text is the user's own doing: a word is enough.
                None if !failed => toast(why.what).show(window, cx),
                None => page.fail("새로 불러오지 못했습니다", vec![why], window, cx),
            }
        };
        self.then(read, done, window, cx);
    }

    fn copy_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        let value = open.state.read(cx).value().to_string();
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(value));
        toast("내용을 복사했습니다").show(window, cx);
    }

    fn on_editor_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let plain = !modifiers.shift && !modifiers.alt && !modifiers.platform;
        match event.keystroke.key.as_str() {
            "s" if modifiers.control && plain => self.save(window, cx),
            "escape" if !modifiers.control && plain => self.close_file(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Back to the folder of the file.
    fn close_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.open.as_ref().map(|open| open.path.clone()) else {
            return;
        };
        if let Some(parent) = path.parent() {
            self.leave_editor(parent, Some(path.name().to_string()), window, cx);
        }
    }

    pub(super) fn editor_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.open else {
            return div().into_any_element();
        };
        let status = if open.reading {
            "새로 불러오는 중"
        } else if open.writing {
            "저장하는 중"
        } else {
            match (open.dirty, open.saved) {
                (true, _) => "저장하지 않음",
                (false, Some(true)) => "저장했습니다. 다시 시작하면 적용됩니다",
                (false, Some(false)) => "저장했습니다",
                (false, None) => "",
            }
        };
        // Pressed during a save, it saves what was typed since after that one.
        let nothing = !open.dirty && !open.writing;
        let save = button("save", "저장", BtnStyle::Primary)
            .disabled(nothing || open.changed || open.reading)
            .on_click(cx.listener(|page, _, window, cx| page.save(window, cx)));
        let close = button("close-file", "닫기", BtnStyle::Secondary)
            // The window's own close button is called the same.
            .name("파일 닫기")
            .on_click(cx.listener(|page, _, window, cx| page.close_file(window, cx)));
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTROL_GAP)
            .mb(size::FILE_BAR_BELOW)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .child(self.crumbs(Some(open.path.name()), cx)),
            )
            .when(!status.is_empty(), |this| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(color::DIM)
                        .child(line("editor-status", status)),
                )
            })
            .child(close)
            .child(save);
        let changed = open.changed.then(|| {
            card()
                .flex_none()
                .flex()
                .items_center()
                .gap(size::CONTROL_GAP)
                .mb(size::FILE_BAR_BELOW)
                .px(size::FILE_PAD_X)
                .py(size::FILE_EMPTY_PAD)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(color::WAIT)
                        .child(line("changed", "다른 곳에서 이 파일이 바뀌었습니다")),
                )
                .child(
                    button("reload", "새로 불러오기", BtnStyle::Secondary)
                        .disabled(open.busy())
                        .on_click(cx.listener(|page, _, window, cx| page.read_anew(window, cx))),
                )
                .child(
                    button("copy-mine", "내 내용 복사", BtnStyle::Secondary)
                        .on_click(cx.listener(|page, _, window, cx| page.copy_text(window, cx))),
                )
        });
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_editor_key))
            .child(bar)
            .children(changed)
            .child(
                card()
                    .id("editor-card")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .px(size::EDITOR_PAD_X)
                    .py(size::EDITOR_PAD_Y)
                    .child(
                        Editor::new(&open.state)
                            .appearance(false)
                            .bordered(false)
                            .h(relative(1.))
                            .aria_label("파일 내용")
                            .text(text::CONSOLE),
                    ),
            )
            .into_any_element()
    }
}

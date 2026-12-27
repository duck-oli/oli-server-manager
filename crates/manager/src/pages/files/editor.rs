//! The editor of one text file, which takes the place of the list.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Styled as _, Subscription, Window,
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
    BtnStyle, button, card, dialog,
    tokens::{StyledText as _, color, size, text},
};

use super::FilesPage;
use crate::{
    backend::FilesApi,
    messages::{explain, kind_of},
    pages::Left,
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
    /// As it was read or written last.
    file: TextFile,
    dirty: bool,
    saving: bool,
    /// Whether it was saved, and the server ran then.
    saved: Option<bool>,
    /// Something else wrote the file, so it cannot be saved over.
    changed: bool,
    _heard: Subscription,
}

impl Open {
    pub(super) fn dirty(&self) -> bool {
        self.dirty
    }
}

/// What is done once a save is over, or was given up. Several answers of a
/// dialog can hold it; only the first one takes it.
#[derive(Clone, Default)]
struct Then(Rc<Cell<Option<Left>>>);

impl Then {
    fn new(left: Left) -> Then {
        Then(Rc::new(Cell::new(Some(left))))
    }

    /// Runs it, once the work under way is over, which may hold the page.
    fn run(&self, go: bool, window: &mut Window, cx: &mut App) {
        if let Some(left) = self.0.take() {
            window.defer(cx, move |window, cx| left(go, window, cx));
        }
    }
}

impl FilesPage {
    pub(super) fn open_editor(
        &mut self,
        path: RelPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((server, files)) = self.files(cx) else {
            return;
        };
        self.opening += 1;
        let number = self.opening;
        let read = files.read_text(path.clone());
        let done = move |page: &mut Self,
                         read: mcsm_core::Result<TextFile>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            if page.opening != number {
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
                let dirty = open.dirty;
                page.tell_edited(dirty, cx);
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
            saving: false,
            saved: None,
            changed: false,
            _heard: heard,
        });
        cx.notify();
    }

    fn tell_edited(&self, edited: bool, cx: &mut Context<Self>) {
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
        self.open = None;
        self.tell_edited(false, cx);
        self.go(to, choose, window, cx);
    }

    /// Closes the file and shows the folder `to`, after asking about text that
    /// is not saved.
    pub(super) fn leave_editor(
        &mut self,
        to: RelPath,
        choose: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open.as_ref().is_some_and(Open::dirty) {
            self.close_editor(to, choose, window, cx);
            return;
        }
        let page = cx.entity().downgrade();
        let left: Left = Box::new(move |go, window, cx| {
            if go {
                let _ = page.update(cx, |page, cx| page.close_editor(to, choose, window, cx));
            }
        });
        self.ask_about_text(left, window, cx);
    }

    /// Asks what is to become of text that is not saved, and tells `left`
    /// whether nothing is lost by leaving it now.
    pub(super) fn ask_about_text(
        &mut self,
        left: Left,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let then = Then::new(left);
        let Some(open) = self.open.as_ref().filter(|open| open.dirty) else {
            then.run(true, window, cx);
            return;
        };
        let name = open.path.name().to_string();
        let page = cx.entity().downgrade();
        dialog("저장하지 않은 내용이 있습니다. 저장할까요?")
            .text(format!("{name} 파일의 바꾼 내용입니다."))
            .cancel_label("계속 고치기")
            .on_cancel({
                let then = then.clone();
                move |window, cx| then.run(false, window, cx)
            })
            .action("버리기", BtnStyle::Secondary, {
                let (page, then) = (page.clone(), then.clone());
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        let parent = page.open.as_ref().and_then(|open| open.path.parent());
                        if let Some(parent) = parent {
                            let name = page.open.as_ref().map(|open| open.path.name().to_string());
                            page.close_editor(parent, name, window, cx);
                        }
                    });
                    then.run(true, window, cx);
                    true
                }
            })
            .action("저장", BtnStyle::Primary, move |window, cx| {
                let then = then.clone();
                let _ = page.update(cx, |page, cx| page.save_then(then, window, cx));
                true
            })
            .open(window, cx);
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_then(Then::default(), window, cx);
    }

    /// Saves the open file, after a question if it does not look right.
    fn save_then(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_mut() else {
            then.run(true, window, cx);
            return;
        };
        if open.saving || open.changed || !open.dirty {
            let saved = !open.saving && !open.dirty;
            then.run(saved, window, cx);
            return;
        }
        open.saving = true;
        let number = open.number;
        let name = open.path.name().to_string();
        let value = open.state.read(cx).value().to_string();
        // A large file takes a moment to be understood.
        let checked = cx.background_spawn(async move { (check_syntax(&name, &value), value) });
        let done = move |page: &mut Self,
                         (wrong, value): (Option<mcsm_core::config::ParseError>, String),
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            match wrong {
                Some(wrong) => page.ask_about_syntax(number, wrong.line, value, then, window, cx),
                None => page.write(number, value, then, window, cx),
            }
        };
        self.then(checked, done, window, cx);
        cx.notify();
    }

    /// The open file, if it is still the one of `number`.
    fn still_open(&mut self, number: u64) -> Option<&mut Open> {
        self.open.as_mut().filter(|open| open.number == number)
    }

    fn ask_about_syntax(
        &mut self,
        number: u64,
        wrong_line: usize,
        value: String,
        then: Then,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.still_open(number) else {
            then.run(false, window, cx);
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
            let (page, then) = (page.clone(), then.clone());
            move |window, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some(open) = page.still_open(number) {
                        open.saving = false;
                        let at = Position::new(wrong_line.saturating_sub(1) as u32, 0);
                        open.state.update(cx, |state, cx| {
                            state.set_cursor_position(at, window, cx);
                            state.focus(window, cx);
                        });
                        cx.notify();
                    }
                });
                then.run(false, window, cx);
            }
        })
        .action(
            "그래도 저장",
            BtnStyle::Secondary,
            move |window, cx| {
                let (value, then) = (value.clone(), then.clone());
                let _ = page.update(cx, |page, cx| page.write(number, value, then, window, cx));
                true
            },
        )
        .open(window, cx);
    }

    fn write(
        &mut self,
        number: u64,
        value: String,
        then: Then,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.still_open(number) else {
            then.run(false, window, cx);
            return;
        };
        let written = open
            .files
            .write_text(open.path.clone(), open.file.clone(), value.clone());
        let done = move |page: &mut Self,
                         written: mcsm_core::Result<TextFile>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            let running = page.running;
            let Some(open) = page.still_open(number) else {
                then.run(written.is_ok(), window, cx);
                return;
            };
            open.saving = false;
            match written {
                Ok(mut file) => {
                    // As the editor holds it, which what was typed since is
                    // compared with.
                    file.text = value;
                    open.file = file;
                    open.dirty = open.state.read(cx).value() != open.file.text.as_str();
                    open.saved = (!open.dirty).then_some(running);
                    let (dirty, server) = (open.dirty, open.server.clone());
                    page.tell_edited(dirty, cx);
                    page.changed(&server, window, cx);
                    then.run(!dirty, window, cx);
                }
                Err(Error::ChangedOnDisk(_)) => {
                    open.changed = true;
                    then.run(false, window, cx);
                }
                Err(Error::NeedsUtf8 { .. }) => {
                    page.ask_about_utf8(number, value, then, window, cx);
                }
                Err(error) => {
                    tracing::warn!(kind = kind_of(&error), "cannot save a file");
                    page.fail("저장하지 못했습니다", vec![explain(&error)], window, cx);
                    then.run(false, window, cx);
                }
            }
            cx.notify();
        };
        self.then(written, done, window, cx);
    }

    fn ask_about_utf8(
        &mut self,
        number: u64,
        value: String,
        then: Then,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.still_open(number) else {
            then.run(false, window, cx);
            return;
        };
        let name = open.path.name().to_string();
        let notice = explain(&Error::NeedsUtf8 { name });
        let page = cx.entity().downgrade();
        dialog("UTF-8로 저장할까요?")
            .text(notice.what)
            .cancel_label("계속 고치기")
            .on_cancel({
                let then = then.clone();
                move |window, cx| then.run(false, window, cx)
            })
            .action("UTF-8로 저장", BtnStyle::Primary, move |window, cx| {
                let (value, then) = (value.clone(), then.clone());
                let _ = page.update(cx, |page, cx| {
                    if let Some(open) = page.still_open(number) {
                        open.file.encoding = TextEncoding::Utf8;
                        open.saving = true;
                    }
                    page.write(number, value, then, window, cx);
                });
                true
            })
            .open(window, cx);
    }

    /// Takes the file as it is on disk now.
    fn read_anew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.open.as_ref().map(|open| open.path.clone()) else {
            return;
        };
        self.tell_edited(false, cx);
        self.open_editor(path, window, cx);
    }

    fn copy_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        let value = open.state.read(cx).value().to_string();
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(value));
        mcsm_ui::toast("내용을 복사했습니다").show(window, cx);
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
        let status = match (open.dirty, open.saved) {
            (true, _) => "저장하지 않음",
            (false, Some(true)) => "저장했습니다. 다시 시작하면 적용됩니다",
            (false, Some(false)) => "저장했습니다",
            (false, None) => "",
        };
        let save = button("save", "저장", BtnStyle::Primary)
            .disabled(!open.dirty || open.saving || open.changed)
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

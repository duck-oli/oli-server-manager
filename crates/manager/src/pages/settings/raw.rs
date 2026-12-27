//! A file as its own text, for what no form holds.

use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window,
    component::input::{Editor, EditorState, InputEvent, Position},
    div, relative,
};
use mcsm_core::config::{Document, Format, Value};
use mcsm_ui::{
    BtnStyle, button, card, dialog,
    tokens::{StyledText as _, color, size, text},
};

use super::{SettingsPage, file::secret_name};
use crate::{
    messages::{explain, kind_of},
    shell::line,
};

const BOM: char = '\u{FEFF}';

/// A parsed file warns for a complex value or a secret path with a value.
/// For other text, an uncommented line mentioning a secret is enough.
fn secret_warning(format: Format, text: &str) -> Option<&'static str> {
    let read = (format != Format::Raw)
        .then(|| Document::parse(format, text).ok())
        .flatten();
    if let Some(document) = read {
        return document
            .entries()
            .iter()
            .any(|entry| match &entry.value {
                Value::Complex => true,
                Value::Text(text) if text.is_empty() => false,
                _ => entry.path.iter().any(|key| secret_name(key)),
            })
            .then_some("이 파일에는 비밀번호가 들어 있습니다");
    }
    text.lines()
        .any(|line| {
            let line = line.trim_start();
            !line.starts_with(['#', '!']) && !line.starts_with("//") && secret_name(line)
        })
        .then_some("이 파일에는 비밀번호가 들어 있을 수 있습니다")
}

/// A file's text as an editor takes it: no mark at its start, plain line
/// breaks.
fn plain(text: &str) -> String {
    text.strip_prefix(BOM).unwrap_or(text).replace("\r\n", "\n")
}

/// What a file is read for, to be shown as text.
pub(super) enum Asked {
    /// To open it; `focus` takes the keyboard into the text.
    Open { focus: bool },
    /// To put it in the place of what is in `editor`, unless that was typed in
    /// since it held `held`.
    Anew {
        editor: Entity<EditorState>,
        held: SharedString,
    },
}

pub(super) struct Raw {
    pub(super) editor: Entity<EditorState>,
    /// The file as it was read or written last.
    original: String,
    /// The same as the editor shows it.
    shown: String,
    format: Format,
    /// Whether the text is known or suspected to hold something secret.
    warning: Option<&'static str>,
    /// Where the text is not in the right shape, after a try to save it.
    wrong: Option<String>,
    /// The file was written by another one meanwhile.
    conflict: bool,
    _heard: Subscription,
}

impl Raw {
    pub(super) fn dirty(&self, cx: &gpui_kit::App) -> bool {
        self.editor.read(cx).value() != self.shown.as_str()
    }

    /// The file as it was, and the editor's text written the way the file was.
    pub(super) fn texts(&self, cx: &gpui_kit::App) -> (String, String) {
        let mut edited = self.editor.read(cx).value().to_string();
        if self.original.contains("\r\n") {
            edited = edited.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        if self.original.starts_with(BOM) {
            edited.insert(0, BOM);
        }
        (self.original.clone(), edited)
    }

    pub(super) fn saved(&mut self, written: &str) {
        self.original = written.to_string();
        self.shown = plain(written);
        self.wrong = None;
        self.conflict = false;
    }

    /// Takes over what the file holds now, unless the user typed in it.
    pub(super) fn refresh(
        &mut self,
        written: &str,
        window: &mut Window,
        cx: &mut Context<SettingsPage>,
    ) {
        if written != self.original && !self.dirty(cx) {
            self.saved(written);
            self.undo(window, cx);
        }
    }

    pub(super) fn undo(&mut self, window: &mut Window, cx: &mut Context<SettingsPage>) {
        let shown = self.shown.clone();
        self.wrong = None;
        self.editor
            .update(cx, |editor, cx| editor.set_value(shown, window, cx));
        self.look(cx);
    }

    /// Reads the text of the editor for what is said above it.
    fn look(&mut self, cx: &gpui_kit::App) {
        self.warning = secret_warning(self.format, &self.editor.read(cx).value());
    }
}

impl SettingsPage {
    /// Reads a file to show it as text, with what the form changed in it.
    /// `focus` takes the keyboard into the text, for when what was pressed goes
    /// away with the form.
    pub(super) fn open_raw(
        &mut self,
        path: String,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((id, tab)) = self.server.clone().zip(self.tab(&path)) else {
            return;
        };
        // A text would have no place for the draft of an entry that is gone.
        if self.raws.contains_key(&path) || tab.gone || !tab.missing.is_empty() || tab.changes().1 {
            return;
        }
        // What is being written is read once that is done.
        if self.saving() {
            self.after_save.push((path, Asked::Open { focus }));
            return;
        }
        let file = tab.file.clone();
        let read = self.model.read(cx).backend().read_config(&id, &file);
        let asked = self.reading;
        cx.spawn_in(window, async move |page, cx| {
            let read = read.await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server.as_ref() == Some(&id) {
                    // From before a save, or a newer reading: asked once more.
                    if page.reading != asked {
                        page.open_raw(path, focus, window, cx);
                        return;
                    }
                    page.start_raw(path.clone(), read, window, cx);
                    if let Some(raw) = page.raws.get(&path).filter(|_| focus) {
                        raw.editor.update(cx, |editor, cx| editor.focus(window, cx));
                    }
                }
            });
        })
        .detach();
    }

    fn start_raw(
        &mut self,
        path: String,
        read: mcsm_core::Result<Document>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.raws.contains_key(&path) {
            return;
        }
        let Some(tab) = self.tab_mut(&path) else {
            return;
        };
        let document = match read {
            Ok(document) => document,
            Err(error) => {
                tracing::warn!(kind = kind_of(&error), "cannot read a settings file");
                let notice = explain(&error);
                self.failures
                    .push(format!("{} {}", notice.what, notice.fix));
                cx.notify();
                return;
            }
        };
        let format = tab.file.format;
        let lost = tab.take(document.clone());
        let original = document.text().to_string();
        let mut edited = document;
        let (changes, invalid) = tab.changes();
        if invalid
            || !tab.missing.is_empty()
            || changes
                .into_iter()
                .any(|(key, value)| edited.set(&key, value).is_err())
        {
            // The form keeps what it has; the text would not show it.
            self.note(lost);
            cx.notify();
            return;
        }
        tab.edits.clear();
        self.note(lost);
        let value = plain(edited.text());
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .default_value(value)
        });
        let heard = cx.subscribe(&editor, |page, editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(raw) = page.raws.values_mut().find(|raw| raw.editor == editor) {
                    raw.wrong = None;
                    raw.look(cx);
                }
                page.changed(cx);
            }
        });
        let warning = secret_warning(format, &editor.read(cx).value());
        self.raws.insert(
            path,
            Raw {
                editor,
                shown: plain(&original),
                original,
                format,
                warning,
                wrong: None,
                conflict: false,
                _heard: heard,
            },
        );
        self.tell(cx);
        cx.notify();
    }

    /// Back to the form. Text that is not saved is asked about first.
    pub(super) fn leave_raw(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(raw) = self.raws.get(&path) else {
            return;
        };
        if !raw.dirty(cx) {
            self.close_raw(&path, window, cx);
            return;
        }
        let page = cx.entity().downgrade();
        let (discard, discarded) = (page.clone(), path.clone());
        dialog("원문에서 바꾼 내용을 저장할까요?")
            .cancel_label("계속 고치기")
            .action("버리기", BtnStyle::Secondary, move |window, cx| {
                let _ = discard.update(cx, |page, cx| page.close_raw(&discarded, window, cx));
                true
            })
            .action("저장", BtnStyle::Primary, move |window, cx| {
                let _ = page.update(cx, |page, cx| page.save_raw_and_close(&path, window, cx));
                true
            })
            .open(window, cx);
    }

    /// Forgets the text of a file and reads the files again.
    pub(super) fn close_raw(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.raws.remove(path);
        self.failures.clear();
        self.read(window, cx);
        self.changed(cx);
    }

    /// The text as it is on the disk now, in the place of what was typed: only
    /// once it is read, so that a read that fails takes nothing.
    fn read_anew(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(raw) = self.raws.get(&path) else {
            return;
        };
        let editor = raw.editor.clone();
        let held = editor.read(cx).value();
        self.ask_anew(path, editor, held, window, cx);
    }

    /// Reads the file for `editor`, which held `held` when that was wanted.
    fn ask_anew(
        &mut self,
        path: String,
        editor: Entity<EditorState>,
        held: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving() {
            self.after_save.push((path, Asked::Anew { editor, held }));
            return;
        }
        let Some((id, tab)) = self.server.clone().zip(self.tab(&path)) else {
            return;
        };
        let file = tab.file.clone();
        let read = self.model.read(cx).backend().read_config(&id, &file);
        let asked = self.reading;
        cx.spawn_in(window, async move |page, cx| {
            let read = read.await;
            let _ = page.update_in(cx, |page, window, cx| {
                // From before a save, or a newer reading: asked once more.
                if page.reading != asked {
                    page.ask_anew(path, editor, held, window, cx);
                    return;
                }
                let Some(raw) = page.raws.get_mut(&path).filter(|raw| raw.editor == editor) else {
                    return;
                };
                match read {
                    // Typed in again meanwhile: that is not asked to go.
                    Ok(_) if editor.read(cx).value() != held => {}
                    Ok(document) => {
                        raw.saved(document.text());
                        raw.undo(window, cx);
                        editor.update(cx, |editor, cx| editor.focus(window, cx));
                        if let Some(tab) = page.tab_mut(&path) {
                            let lost = tab.take(document);
                            page.note(lost);
                        }
                        page.changed(cx);
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot read a settings file");
                        let notice = explain(&error);
                        page.failures = vec![format!("{} {}", notice.what, notice.fix)];
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Asks for the readings that waited for a save to end.
    pub(super) fn ask_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (path, asked) in std::mem::take(&mut self.after_save) {
            match asked {
                Asked::Open { focus } => self.open_raw(path, focus, window, cx),
                Asked::Anew { editor, held } => self.ask_anew(path, editor, held, window, cx),
            }
        }
    }

    /// Says where the text is wrong and puts the cursor there.
    pub(super) fn wrong_line(
        &mut self,
        path: &str,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let said = format!("{line}번째 줄의 형식이 맞지 않습니다");
        if let Some(raw) = self.raws.get_mut(path) {
            raw.wrong = Some(said.clone());
            let at = Position::new(line.saturating_sub(1) as u32, 0);
            raw.editor.update(cx, |editor, cx| {
                editor.set_cursor_position(at, window, cx);
                editor.focus(window, cx);
            });
        }
        said
    }

    pub(super) fn conflict(&mut self, path: &str) {
        if let Some(raw) = self.raws.get_mut(path) {
            raw.conflict = true;
            raw.wrong = None;
        }
    }

    pub(super) fn raw_view(&self, path: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some(raw) = self.raws.get(path) else {
            return div().into_any_element();
        };
        let gone = self.tab(path).is_some_and(|tab| tab.gone);
        let conflict = (raw.conflict && !gone).then(|| {
            let anew = path.to_string();
            let mine = raw.editor.clone();
            card()
                .flex_none()
                .flex()
                .items_center()
                .gap(size::CONTROL_GAP)
                .px(size::FILE_PAD_X)
                .py(size::FILE_EMPTY_PAD)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(color::WAIT)
                        .child(line("raw-conflict", "다른 곳에서 이 파일이 바뀌었습니다")),
                )
                .child(
                    button("reload", "새로 불러오기", BtnStyle::Secondary).on_click(cx.listener(
                        move |page, _, window, cx| {
                            page.read_anew(anew.clone(), window, cx);
                        },
                    )),
                )
                .child(
                    button("copy-mine", "내 내용 복사", BtnStyle::Secondary).on_click(
                        move |_, _, cx| {
                            let text = mine.read(cx).value().to_string();
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        },
                    ),
                )
        });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(size::FORM_GAP)
            .children(raw.warning.map(|warning| {
                div()
                    .text(text::CAPTION)
                    .text_color(color::WAIT)
                    .child(line("raw-secret", warning))
            }))
            .children(gone.then(|| self.gone_card(path, cx)))
            .children(conflict)
            .child(
                card()
                    .flex_1()
                    .min_h_0()
                    .px(size::EDITOR_PAD_X)
                    .py(size::EDITOR_PAD_Y)
                    .child(
                        Editor::new(&raw.editor)
                            .appearance(false)
                            .bordered(false)
                            .h(relative(1.))
                            .aria_label("원문")
                            .text(text::CONSOLE),
                    ),
            )
            .children(raw.wrong.clone().map(|wrong| {
                div()
                    .id("raw-wrong")
                    .test_support()
                    .role(Role::Alert)
                    .aria_label(wrong.clone())
                    .flex_none()
                    .text(text::CAPTION)
                    .text_color(color::FAIL)
                    .child(wrong)
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use mcsm_core::config::Format::{self, Properties, Raw, Toml, Yaml};

    use super::secret_warning;

    fn check(cases: &[(Format, &str)], expected: bool) {
        for &(format, text) in cases {
            assert_eq!(
                secret_warning(format, text).is_some(),
                expected,
                "{format:?} {text}"
            );
        }
    }

    #[test]
    fn a_password_that_is_set_is_seen() {
        check(
            &[
                (Properties, "rcon.password=#value"),
                (Properties, "rcon.password a"),
                (Yaml, "a:\n  secret: a"),
                (Yaml, "tokens: [a]"),
                (Yaml, "users:\n  - name: a\n    password: x\n"),
                (Yaml, "options: ~\n"),
                (Yaml, "api-token: 0x1F"),
                (Yaml, "password:\ntoken: ~\n"),
                (Yaml, "tokens: []"),
                (Toml, "[[password]]\nvalue = \"x\""),
                (Toml, "password = \"\"\"value\"\"\""),
                // Cannot be read: a mention is enough.
                (Yaml, "secret: ''\n- a\n"),
                (Toml, "password = \n"),
                (Raw, "api-token = \"\""),
                (Raw, "db { user = a, password = b }"),
                (Raw, "[[password]]"),
                (Raw, "motd = secret"),
            ],
            true,
        );
    }

    #[test]
    fn a_password_that_is_not_set_is_not() {
        check(
            &[
                (Properties, "rcon.password=\n# token=a"),
                (Properties, "motd=secret"),
                (Yaml, "secret: ''\n"),
                (Yaml, "# secret: a\nmotd: a\n"),
                (Yaml, "motd: 'token=a'\n"),
                (Toml, "password = \"\""),
                (Toml, "password = \"\"\"\"\"\""),
                (Raw, "# token = a\n// password = b\n! secret"),
            ],
            false,
        );
    }
}

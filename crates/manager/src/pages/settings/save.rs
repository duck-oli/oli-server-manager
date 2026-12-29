//! Saving: the start's settings first, then one file after the other, each on
//! its own. And the question before the page is left.
//!
//! A save is a thing of its own from the moment it is asked for: nothing in it
//! is taken from the page later, and what becomes of it counts for its server
//! and its texts only.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    AsyncWindowContext, Context, Entity, WeakEntity, Window, component::input::EditorState,
};
use mcsm_core::{
    Error,
    config::{ConfigFile, Document},
};
use mcsm_ui::{BtnStyle, dialog};

use super::{Read, SettingsPage, file::FileTab, read_files};
use crate::{
    backend::{Backend, ServerChanges},
    messages::{Notice, explain, kind_of},
    pages::Left,
};

const SAVED: &str = "저장했습니다";
const SAVED_LIVE: &str = "저장했습니다. 다시 시작하면 적용됩니다";
const GONE: &str = "파일이 없어졌습니다. 내용을 복사하거나 버리세요.";
/// How often a file is read and saved again when it changed under the save.
const ATTEMPTS: usize = 3;

/// Which server a save is of, and in which stay of the page at it.
#[derive(Clone)]
struct Of {
    server: String,
    visit: u64,
}

/// The text of one file as it was to be saved.
struct Text {
    file: ConfigFile,
    label: String,
    gone: bool,
    /// Tells the text apart from any that is opened later.
    editor: Entity<EditorState>,
    original: String,
    edited: String,
}

/// All that is to be written, as it was when the save was asked for.
struct Save {
    of: Of,
    run: Option<ServerChanges>,
    /// The tabs with changed entries: what each file was read as, and what was
    /// typed.
    files: Vec<FileTab>,
    texts: Vec<Text>,
    /// The raw view of the text is closed if it shows what was saved.
    close: bool,
}

/// What waits for the question about leaving, told only once.
#[derive(Clone)]
struct Once(Rc<Cell<Option<Left>>>);

impl Once {
    fn run(&self, go: bool, window: &mut Window, cx: &mut gpui_kit::App) {
        if let Some(left) = self.0.take() {
            left(go, window, cx);
        }
    }
}

/// Saves the changes of one file onto what it holds by then. Whether all of
/// them went in.
async fn save_file(
    page: &WeakEntity<SettingsPage>,
    backend: &Rc<dyn Backend>,
    of: &Of,
    mut tab: FileTab,
    cx: &mut AsyncWindowContext,
) -> bool {
    let (path, label) = (tab.file.path.clone(), tab.label.clone());
    for attempt in 1.. {
        let document = match backend.read_config(&of.server, &tab.file).await {
            Ok(document) => document,
            Err(error) => {
                let _ = page.update(cx, |page, cx| {
                    if tab.gone {
                        page.failed_because(of, &label, GONE, cx);
                    } else {
                        page.failed(of, &label, &error, cx);
                    }
                });
                return false;
            }
        };
        tab.take(document.clone());
        let _ = page.update(cx, |page, cx| page.read_for_save(of, &path, document, cx));
        // Checked against the kinds the entries have now.
        let (changes, _) = tab.changes();
        let sent: Vec<(Vec<String>, String)> = changes
            .iter()
            .filter_map(|(key, _)| Some((key.clone(), tab.edits.get(key)?.clone())))
            .collect();
        if !changes.is_empty() {
            match backend.save_config(&of.server, &tab.file, changes).await {
                Ok(document) => {
                    let _ = page.update(cx, |page, cx| {
                        page.file_written(of, &path, document, &sent, cx);
                    });
                }
                // Written by another one meanwhile: the changes go onto that.
                Err(Error::ChangedOnDisk(_) | Error::BadValue { .. }) if attempt < ATTEMPTS => {
                    continue;
                }
                Err(error) => {
                    let _ = page.update(cx, |page, cx| page.failed(of, &label, &error, cx));
                    return false;
                }
            }
        }
        let unsent = tab
            .unfit()
            .map(|name| format!("파일이 바뀌어 '{name}' 항목에 적은 값이 더는 맞지 않습니다."))
            .or_else(|| {
                let name = tab.missing_name()?;
                Some(format!(
                    "'{name}' 항목은 파일에 없어 저장하지 않았습니다. 복사하거나 버리세요."
                ))
            });
        if let Some(why) = unsent {
            let _ = page.update(cx, |page, cx| page.failed_because(of, &label, &why, cx));
            return false;
        }
        return true;
    }
    false
}

/// Saves the text of one file. Whether that worked.
async fn save_text(
    page: &WeakEntity<SettingsPage>,
    backend: &Rc<dyn Backend>,
    of: &Of,
    text: &Text,
    cx: &mut AsyncWindowContext,
) -> bool {
    if text.gone {
        match backend.read_config(&of.server, &text.file).await {
            // It is there again.
            Ok(document) => {
                let path = &text.file.path;
                let _ = page.update(cx, |page, cx| page.read_for_save(of, path, document, cx));
            }
            Err(_) => {
                let _ = page.update(cx, |page, cx| {
                    page.failed_because(of, &text.label, GONE, cx);
                });
                return false;
            }
        }
    }
    let (original, edited) = (text.original.clone(), text.edited.clone());
    let saved = backend
        .save_config_raw(&of.server, &text.file, original, edited)
        .await;
    page.update_in(cx, |page, window, cx| {
        cx.notify();
        let path = &text.file.path;
        // Whether the raw view the text was taken from is still there.
        let there = page
            .raws
            .get(path)
            .is_some_and(|raw| raw.editor == text.editor);
        match saved {
            Ok(document) => {
                if there && let Some(raw) = page.raws.get_mut(path) {
                    raw.saved(document.text());
                }
                page.read_for_save(of, path, document, cx);
                return true;
            }
            Err(Error::Parse { source, .. }) => {
                let as_sent = there
                    && page
                        .raws
                        .get(path)
                        .is_some_and(|raw| raw.texts(cx).1 == text.edited);
                let why = if as_sent {
                    page.open = page.open_of(path);
                    format!("{}.", page.wrong_line(path, source.line, window, cx))
                } else {
                    format!("{}번째 줄의 형식이 맞지 않습니다.", source.line)
                };
                page.failed_because(of, &text.label, &why, cx);
            }
            Err(error) => {
                if there && matches!(error, Error::ChangedOnDisk(_)) {
                    page.open = page.open_of(path);
                    page.conflict(path);
                }
                page.failed(of, &text.label, &error, cx);
            }
        }
        false
    })
    .unwrap_or(false)
}

impl SettingsPage {
    /// Whether the page still shows the stay a save was asked in.
    fn shows(&self, of: &Of) -> bool {
        self.visit == of.visit && self.server.as_ref() == Some(&of.server)
    }

    /// Takes over what a save read or wrote, if the page shows its server.
    fn read_for_save(&mut self, of: &Of, path: &str, document: Document, cx: &mut Context<Self>) {
        if self.shows(of)
            && let Some(tab) = self.tab_mut(path)
        {
            let lost = tab.take(document);
            self.note(lost);
            cx.notify();
        }
    }

    /// The same for a file of which `sent` was written.
    fn file_written(
        &mut self,
        of: &Of,
        path: &str,
        document: Document,
        sent: &[(Vec<String>, String)],
        cx: &mut Context<Self>,
    ) {
        if !self.shows(of) {
            return;
        }
        // A text opened while this was being written can say the same already.
        if let Some(raw) = self.raws.get_mut(path)
            && raw.texts(cx).1 == document.text()
        {
            raw.saved(document.text());
        }
        if let Some(tab) = self.tab_mut(path) {
            let lost = tab.written(document, sent);
            self.note(lost);
            cx.notify();
        }
    }

    fn failed(&mut self, of: &Of, label: &str, error: &Error, cx: &mut Context<Self>) {
        tracing::warn!(kind = kind_of(error), "cannot save a settings file");
        let notice = explain(error);
        self.failed_because(of, label, &format!("{} {}", notice.what, notice.fix), cx);
    }

    fn failed_because(&mut self, of: &Of, label: &str, why: &str, cx: &mut Context<Self>) {
        let said = format!("'{label}' 탭을 저장하지 못했습니다. {why}");
        self.say_failed(of, said, cx);
    }

    /// Under the page, for the stay the save was asked in; else as a message
    /// that names its server.
    fn say_failed(&mut self, of: &Of, said: String, cx: &mut Context<Self>) {
        if self.shows(of) {
            self.failures.push(said);
            cx.notify();
        } else {
            self.tell_of(of, said, cx);
        }
    }

    fn tell_of(&mut self, of: &Of, said: String, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            let title = format!("'{}'의 설정", model.name_of(&of.server));
            let notice = Notice {
                what: said,
                fix: String::new(),
            };
            model.fail(&title, vec![notice], cx);
        });
    }

    /// Saves all that is changed. `left` is told whether nothing is lost by
    /// leaving once that is done.
    pub(super) fn save(&mut self, left: Option<Left>, window: &mut Window, cx: &mut Context<Self>) {
        let done = |left: Option<Left>, go, window: &mut Window, cx: &mut Context<Self>| {
            if let Some(left) = left {
                left(go, window, cx);
            }
        };
        let Some(id) = self.server.clone() else {
            done(left, true, window, cx);
            return;
        };
        if self.saving() {
            self.waiting.extend(left.map(|left| (id, left)));
            return;
        }
        if self.invalid(cx) {
            // The field that is wrong can be on a tab that is not open.
            let tab = self
                .tabs
                .iter()
                .find(|tab| !tab.gone && tab.wrong())
                .map_or("서버 실행", |tab| tab.label.as_str());
            self.failures = vec![format!(
                "'{tab}' 탭에 잘못 적은 항목이 있어 저장하지 않았습니다"
            )];
            cx.notify();
            done(left, false, window, cx);
            return;
        }
        let run = self
            .config(cx)
            .and_then(|config| self.run.changes_of(&config));
        let files: Vec<FileTab> = self
            .tabs
            .iter()
            .filter(|tab| !tab.edits.is_empty())
            .cloned()
            .collect();
        let texts: Vec<Text> = self
            .tabs
            .iter()
            .filter_map(|tab| self.text_to_save(&tab.file.path, cx))
            .collect();
        if run.is_none() && files.is_empty() && texts.is_empty() {
            done(left, true, window, cx);
            return;
        }
        self.notes.clear();
        self.waiting.extend(left.map(|left| (id.clone(), left)));
        let save = Save {
            of: Of {
                server: id,
                visit: self.visit,
            },
            run,
            files,
            texts,
            close: false,
        };
        self.carry_out(save, window, cx);
    }

    /// The text of a file, if it was typed in.
    fn text_to_save(&self, path: &str, cx: &Context<Self>) -> Option<Text> {
        let tab = self.tab(path)?;
        let raw = self.raws.get(path).filter(|raw| raw.dirty(cx))?;
        let (original, edited) = raw.texts(cx);
        Some(Text {
            file: tab.file.clone(),
            label: tab.label.clone(),
            gone: tab.gone,
            editor: raw.editor.clone(),
            original,
            edited,
        })
    }

    fn carry_out(&mut self, save: Save, window: &mut Window, cx: &mut Context<Self>) {
        self.saves.insert(save.of.server.clone());
        self.reading += 1;
        for tab in &mut self.tabs {
            tab.saving = true;
        }
        self.said = None;
        self.failures.clear();
        self.unread = None;
        let backend = self.model.read(cx).backend().clone();
        cx.spawn_in(window, async move |page, cx| {
            let Save {
                of,
                run,
                files,
                texts,
                close,
            } = save;
            let mut ok = true;
            if let Some(changes) = run {
                let updated = backend.update(&of.server, changes.clone()).await;
                ok = updated.is_ok();
                let _ = page.update_in(cx, |page, window, cx| match updated {
                    Ok(()) => page.run_written(&of, &changes, window, cx),
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot save a server's settings");
                        let notice = explain(&error);
                        let said = format!(
                            "'서버 실행' 탭을 저장하지 못했습니다. {} {}",
                            notice.what, notice.fix
                        );
                        page.say_failed(&of, said, cx);
                    }
                });
            }
            for tab in files {
                ok &= save_file(&page, &backend, &of, tab, cx).await;
            }
            for text in &texts {
                ok &= save_text(&page, &backend, &of, text, cx).await;
            }
            let here = page.update(cx, |page, _| page.server.as_ref() == Some(&of.server));
            let read = if matches!(here, Ok(true)) {
                // Refreshes asked before or during the writes cannot settle drafts.
                Some(read_files(backend.as_ref(), &of.server).await.0)
            } else {
                None
            };
            let _ = page.update_in(cx, |page, window, cx| {
                if close && ok && page.shows(&of) {
                    page.close_saved(&texts, cx);
                }
                page.finished(&of, ok, read, window, cx);
            });
        })
        .detach();
        self.tell(cx);
        cx.notify();
    }

    /// The `server.json` of a server holds `changes` now.
    fn run_written(
        &mut self,
        of: &Of,
        changes: &ServerChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shows(of)
            && let Some(config) = self.config(cx)
        {
            self.run.written(changes, &config);
        }
        self.model.update(cx, |model, cx| {
            model.wrote_server(&of.server, changes, cx);
            model.reload(cx);
        });
        self.fill_run(window, cx);
    }

    /// Takes the raw view of a saved text away, unless something newer is in it.
    fn close_saved(&mut self, texts: &[Text], cx: &Context<Self>) {
        for text in texts {
            let path = &text.file.path;
            let saved = self
                .raws
                .get(path)
                .is_some_and(|raw| raw.editor == text.editor && !raw.dirty(cx));
            if saved {
                self.raws.remove(path);
            }
        }
    }

    /// A save has ended: what waits to leave is answered.
    fn finished(
        &mut self,
        of: &Of,
        ok: bool,
        read: Option<Read>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saves.remove(&of.server);
        let here = self.server.as_ref() == Some(&of.server);
        if here {
            for tab in &mut self.tabs {
                tab.saving = false;
            }
            if let Some(read) = read {
                self.apply(read, window, cx);
            }
        }
        if ok {
            let state = self.model.read(cx).status_of(&of.server);
            let live = state.is_some_and(|state| !state.is_off());
            let said = if live { SAVED_LIVE } else { SAVED };
            if self.shows(of) {
                self.said = Some(said);
            } else {
                self.tell_of(of, said.to_string(), cx);
            }
        }
        self.tell(cx);
        cx.notify();
        let go = ok && here && self.count(cx) == 0;
        let (answered, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|(server, _)| *server == of.server);
        self.waiting = waiting;
        for (_, left) in answered {
            left(go, window, cx);
        }
    }

    /// Saves the text of one file and goes back to its form.
    pub(super) fn save_raw_and_close(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.server.clone().filter(|_| !self.saving()) else {
            return;
        };
        let Some(text) = self.text_to_save(path, cx) else {
            return;
        };
        let save = Save {
            of: Of {
                server: id,
                visit: self.visit,
            },
            run: None,
            files: Vec::new(),
            texts: vec![text],
            close: true,
        };
        self.carry_out(save, window, cx);
    }

    /// Asks what is to become of what is not saved, and tells `left` whether
    /// nothing is lost by leaving the page now. A save under way is waited for.
    pub fn ask_to_leave(&mut self, left: Left, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.server.clone().filter(|_| self.saving()) {
            self.waiting.push((id, left));
            return;
        }
        let count = self.count(cx);
        if count == 0 {
            left(true, window, cx);
            return;
        }
        let then = Once(Rc::new(Cell::new(Some(left))));
        let page = cx.entity().downgrade();
        let discard = page.clone();
        let (kept, discarded) = (then.clone(), then.clone());
        dialog(format!(
            "저장하지 않은 항목이 {count}개 있습니다. 저장할까요?"
        ))
        .cancel_label("계속 고치기")
        .on_cancel(move |window, cx| kept.run(false, window, cx))
        .action("버리기", BtnStyle::Secondary, move |window, cx| {
            let _ = discard.update(cx, |page, cx| page.undo(window, cx));
            discarded.run(true, window, cx);
            true
        })
        .action("저장", BtnStyle::Primary, move |window, cx| {
            let then = then.clone();
            let left: Left = Box::new(move |go, window, cx| then.run(go, window, cx));
            let _ = page.update(cx, |page, cx| page.save(Some(left), window, cx));
            true
        })
        .open(window, cx);
    }
}

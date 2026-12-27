//! Saving: the start's settings first, then one file after the other, each on
//! its own. And the question before the page is left.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{AsyncWindowContext, Context, WeakEntity, Window};
use mcsm_core::{Error, config::ConfigFile};
use mcsm_ui::{BtnStyle, dialog};

use super::SettingsPage;
use crate::{
    backend::Backend,
    messages::{explain, kind_of},
    pages::Left,
};

const SAVED: &str = "저장했습니다";
const SAVED_LIVE: &str = "저장했습니다. 다시 시작하면 적용됩니다";
/// How often a file is read and saved again when it changed under the save.
const ATTEMPTS: usize = 3;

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

/// Saves the changes of one file onto what it holds now. Whether that worked.
async fn save_file(
    page: &WeakEntity<SettingsPage>,
    backend: &Rc<dyn Backend>,
    id: &str,
    file: &ConfigFile,
    cx: &mut AsyncWindowContext,
) -> bool {
    for attempt in 1.. {
        let read = backend.read_config(id, file).await;
        let changes = page.update(cx, |page, cx| match read {
            Ok(document) => {
                let tab = page.tab_mut(&file.path)?;
                let lost = tab.take(document);
                let changes = tab.changes().0;
                page.note(lost);
                Some(changes)
            }
            Err(error) => {
                page.failed(&file.path, &error);
                cx.notify();
                None
            }
        });
        let Ok(Some(changes)) = changes else {
            return false;
        };
        if changes.is_empty() {
            return true;
        }
        match backend.save_config(id, file, changes.clone()).await {
            Ok(document) => {
                let _ = page.update(cx, |page, cx| {
                    if let Some(tab) = page.tab_mut(&file.path) {
                        tab.saved(&changes);
                        let lost = tab.take(document);
                        page.note(lost);
                    }
                    cx.notify();
                });
                return true;
            }
            // Written by another one meanwhile: the changes go onto that.
            Err(Error::ChangedOnDisk(_) | Error::BadValue { .. }) if attempt < ATTEMPTS => {}
            Err(error) => {
                let _ = page.update(cx, |page, cx| {
                    page.failed(&file.path, &error);
                    cx.notify();
                });
                return false;
            }
        }
    }
    false
}

/// Saves the text of one file. Whether that worked.
async fn save_text(
    page: &WeakEntity<SettingsPage>,
    backend: &Rc<dyn Backend>,
    id: &str,
    path: &str,
    cx: &mut AsyncWindowContext,
) -> bool {
    let asked = page.read_with(cx, |page, cx| {
        let tab = page.tab(path)?;
        Some((tab.file.clone(), page.raws.get(path)?.texts(cx)))
    });
    let Ok(Some((file, (original, edited)))) = asked else {
        return false;
    };
    let saved = backend.save_config_raw(id, &file, original, edited).await;
    page.update_in(cx, |page, window, cx| {
        cx.notify();
        match saved {
            Ok(document) => {
                if let Some(raw) = page.raws.get_mut(path) {
                    raw.saved(document.text());
                }
                if let Some(tab) = page.tab_mut(path) {
                    let lost = tab.take(document);
                    page.note(lost);
                }
                return true;
            }
            Err(Error::Parse { source, .. }) => {
                page.open = Some(path.to_string());
                let said = page.wrong_line(path, source.line, window, cx);
                page.failed_because(path, &format!("{said}."));
            }
            Err(error) => {
                if matches!(error, Error::ChangedOnDisk(_)) {
                    page.open = Some(path.to_string());
                    page.conflict(path);
                }
                page.failed(path, &error);
            }
        }
        false
    })
    .unwrap_or(false)
}

impl SettingsPage {
    fn failed(&mut self, path: &str, error: &Error) {
        tracing::warn!(kind = kind_of(error), "cannot save a settings file");
        let notice = explain(error);
        self.failed_because(path, &format!("{} {}", notice.what, notice.fix));
    }

    fn failed_because(&mut self, path: &str, why: &str) {
        let label = self.tab(path).map_or(path, |tab| tab.label.as_str());
        let said = format!("'{label}' 탭을 저장하지 못했습니다. {why}");
        self.failures.push(said);
    }

    /// Saves all that is changed. `left` is told whether all of it was.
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
        if !self.saving && self.invalid(cx) {
            // The field that is wrong can be on a tab that is not open.
            let tab = self
                .tabs
                .iter()
                .find(|tab| tab.changes().1)
                .map_or("서버 실행", |tab| tab.label.as_str());
            self.failures = vec![format!(
                "'{tab}' 탭에 잘못 적은 항목이 있어 저장하지 않았습니다"
            )];
            cx.notify();
        }
        if self.saving || self.invalid(cx) {
            done(left, false, window, cx);
            return;
        }
        let run = self
            .config(cx)
            .and_then(|config| self.run.changed_config(config));
        let files: Vec<ConfigFile> = self
            .tabs
            .iter()
            .filter(|tab| !tab.edits.is_empty())
            .map(|tab| tab.file.clone())
            .collect();
        let texts: Vec<String> = self
            .tabs
            .iter()
            .map(|tab| tab.file.path.clone())
            .filter(|path| self.raws.get(path).is_some_and(|raw| raw.dirty(cx)))
            .collect();
        if run.is_none() && files.is_empty() && texts.is_empty() {
            done(left, true, window, cx);
            return;
        }
        self.saving = true;
        self.said = None;
        self.notes.clear();
        self.failures.clear();
        let backend = self.model.read(cx).backend().clone();
        cx.spawn_in(window, async move |page, cx| {
            let mut failed = false;
            if let Some(config) = run {
                let updated = backend.update(config).await;
                let _ = page.update(cx, |page, cx| match updated {
                    Ok(()) => page.model.update(cx, |model, cx| model.reload(cx)),
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot save a server's settings");
                        let notice = explain(&error);
                        page.failures.push(format!(
                            "'서버 실행' 탭을 저장하지 못했습니다. {} {}",
                            notice.what, notice.fix
                        ));
                        failed = true;
                    }
                });
            }
            for file in files {
                failed |= !save_file(&page, &backend, &id, &file, cx).await;
            }
            for path in texts {
                failed |= !save_text(&page, &backend, &id, &path, cx).await;
            }
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server.as_ref() == Some(&id) {
                    page.saving = false;
                    if !failed {
                        page.said = Some(if page.live(cx) { SAVED_LIVE } else { SAVED });
                    }
                    page.tell(cx);
                    cx.notify();
                }
                done(left, !failed, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Saves the text of one file and goes back to its form.
    pub(super) fn save_raw_and_close(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.server.clone().filter(|_| !self.saving) else {
            return;
        };
        self.saving = true;
        self.said = None;
        self.failures.clear();
        let backend = self.model.read(cx).backend().clone();
        let path = path.to_string();
        cx.spawn_in(window, async move |page, cx| {
            let saved = save_text(&page, &backend, &id, &path, cx).await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server.as_ref() == Some(&id) {
                    page.saving = false;
                    if saved {
                        page.said = Some(if page.live(cx) { SAVED_LIVE } else { SAVED });
                        page.raws.remove(&path);
                        page.read(window, cx);
                    }
                    page.tell(cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Asks what is to become of what is not saved, and tells `left` whether
    /// nothing is lost by leaving the page now.
    pub fn ask_to_leave(&mut self, left: Left, window: &mut Window, cx: &mut Context<Self>) {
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

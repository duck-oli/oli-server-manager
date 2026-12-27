//! What is done with entries: opening, a new folder, another name, the Recycle
//! Bin and back, and copying files in.

use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    AppContext as _, AsyncWindowContext, Context, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, component::input::InputEvent, div,
};
use mcsm_core::{
    Error, Result,
    files::{EntryKind, FileEntry, Guard, Imported, MAX_TEXT_BYTES, OnConflict, RelPath},
};
use mcsm_ui::{
    BtnStyle, InputState, dialog, segmented, toast,
    tokens::{color, size},
};

use super::{Batch, FilesPage, Rename, list::reason};
use crate::{
    backend::{FilesApi, Fut, Removed},
    messages::{Notice, explain, kind_of},
    open::{Place, runs},
    shell::line,
};

/// What another program or the counting of the folder has in use is tried this
/// often again, each time after this long: about two seconds.
const RETRIES: u32 = 10;
const RETRY_EVERY: Duration = Duration::from_millis(200);

/// Asks again while something is in use for a moment.
async fn patiently<T>(
    cx: &AsyncWindowContext,
    mut call: impl FnMut() -> Fut<Result<T>>,
) -> Result<T> {
    for _ in 0..RETRIES {
        match call().await {
            Err(Error::InUse { .. }) => cx.background_executor().timer(RETRY_EVERY).await,
            done => return done,
        }
    }
    call().await
}

/// What a removal is about.
#[derive(Clone)]
struct Removal {
    server: String,
    files: Arc<dyn FilesApi>,
    paths: Vec<RelPath>,
    /// The user said yes to the worlds among them.
    confirmed: bool,
    /// The names of what is locked, which stays.
    left_out: Vec<String>,
}

/// What became of a removal.
#[derive(Default)]
struct Moved {
    removed: Vec<Removed>,
    /// Where they were.
    names: Vec<String>,
    /// What the Recycle Bin does not take.
    refused: Vec<RelPath>,
    failed: Vec<Notice>,
}

impl Moved {
    fn add(&mut self, path: &RelPath, moved: Result<Removed>) {
        match moved {
            Ok(removed) => {
                self.removed.push(removed);
                self.names.push(path.name().to_string());
            }
            Err(Error::NoRecycleBin { .. }) => self.refused.push(path.clone()),
            Err(error) => self.fail(&error),
        }
    }

    fn fail(&mut self, error: &Error) {
        tracing::warn!(kind = kind_of(error), "cannot move to the Recycle Bin");
        self.failed.push(explain(error));
    }
}

/// Files that are to be copied into a folder where some of their names are
/// taken.
#[derive(Clone)]
struct Taken {
    server: String,
    files: Arc<dyn FilesApi>,
    sources: Vec<PathBuf>,
    into: RelPath,
    names: Vec<String>,
}

fn named(source: &Path) -> String {
    source
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

impl Taken {
    /// The sources that replace what has one of the names of `replaced`, one
    /// for each, and all the others.
    fn split(&self, replaced: &[String]) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut wanted: HashSet<String> = replaced.iter().map(|n| n.to_lowercase()).collect();
        self.sources
            .iter()
            .cloned()
            .partition(|source| wanted.remove(&named(source)))
    }
}

impl FilesPage {
    /// Opens what the line of `key` stands for.
    pub(super) fn activate(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let found = match &self.search {
            Some(search) => search
                .results
                .iter()
                .find(|(at, _)| at.as_str() == key)
                .cloned(),
            None => self
                .entry(key)
                .and_then(|entry| Some((self.dir.join(&entry.name).ok()?, entry.clone()))),
        };
        let Some((at, entry)) = found else {
            return;
        };
        match entry.kind {
            EntryKind::Link => {
                let name = entry.name;
                toast(format!("{name}은(는) 바로가기라서 따라가지 않습니다")).show(window, cx);
            }
            EntryKind::Dir => self.go(at, None, window, cx),
            EntryKind::Text | EntryKind::Other => {
                // A hit of a search is opened in its own folder.
                if self.search.is_some()
                    && let Some(folder) = at.parent()
                {
                    self.go(folder, Some(entry.name.clone()), window, cx);
                }
                if entry.kind == EntryKind::Text {
                    self.open_editor(at, window, cx);
                } else {
                    self.open_outside(at, entry.size, window, cx);
                }
            }
        }
    }

    /// A file the editor does not take: what runs is shown in Explorer, and
    /// anything else is opened with Windows' own program after a yes.
    pub(super) fn open_outside(
        &mut self,
        at: RelPath,
        size: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = at.name().to_string();
        if runs(&name) {
            toast("실행되는 파일이라 탐색기에서 보여줍니다").show(window, cx);
            self.open_place(Place::Show(at), window, cx);
            return;
        }
        let kind = name
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_uppercase())
            .unwrap_or_default();
        let why = if size.is_some_and(|size| size > MAX_TEXT_BYTES) {
            "5 MB가 넘어 여기에서 고칠 수 없습니다."
        } else {
            "글 파일이 아니라 여기에서 고칠 수 없습니다."
        };
        let page = cx.entity().downgrade();
        dialog(format!(
            "{name} 파일을 Windows에서 정해진 프로그램으로 열까요?"
        ))
        .body(move |_, _| {
            div()
                .text_color(color::DIM)
                .child(line(("files-line", 0usize), format!("{kind} 파일")))
                .child(line(("files-line", 1usize), why))
        })
        .action("열기", BtnStyle::Primary, move |window, cx| {
            let at = at.clone();
            let _ = page.update(cx, |page, cx| {
                page.open_place(Place::File(at), window, cx);
            });
            true
        })
        .open(window, cx);
    }

    /// Says what did not work.
    pub(super) fn fail(
        &mut self,
        title: &str,
        notices: Vec<Notice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lines: Vec<String> = notices
            .into_iter()
            .flat_map(|notice| [notice.what, notice.fix])
            .collect();
        dialog(title.to_string())
            .body(move |_, _| {
                div().text_color(color::DIM).children(
                    lines
                        .iter()
                        .enumerate()
                        .map(|(ix, text)| line(("files-line", ix), text.clone())),
                )
            })
            .cancel_label("닫기")
            .open(window, cx);
    }

    // A new folder and another name

    pub(super) fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_search(window, cx);
        let Some((server, files)) = self.files(cx) else {
            return;
        };
        let taken: HashSet<String> = self
            .entries
            .iter()
            .map(|entry| entry.name.to_lowercase())
            .collect();
        let name = std::iter::once("새 폴더".to_string())
            .chain((2..).map(|number| format!("새 폴더 {number}")))
            .find(|name| !taken.contains(name))
            .unwrap_or_default();
        let Ok(at) = self.dir.join(&name) else {
            return;
        };
        let made = files.create_dir(at);
        let done = move |page: &mut Self,
                         made: Result<()>,
                         window: &mut Window,
                         cx: &mut Context<Self>| match made {
            Ok(()) => {
                page.name_next = Some(name);
                page.changed(&server, window, cx);
            }
            Err(error) => {
                tracing::warn!(kind = kind_of(&error), "cannot make a folder");
                page.fail(
                    "폴더를 만들지 못했습니다",
                    vec![explain(&error)],
                    window,
                    cx,
                );
            }
        };
        self.then(made, done, window, cx);
    }

    /// Puts a field in the place of a name.
    pub(super) fn start_rename(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entry(name) else {
            return;
        };
        if let Guard::Locked(lock) = entry.guard {
            toast(format!("{name}: {}", reason(lock))).show(window, cx);
            return;
        }
        // Typing replaces the name and keeps the extension of a file.
        let stem = match (entry.kind, name.rfind('.')) {
            (EntryKind::Text | EntryKind::Other, Some(dot)) if dot > 0 => dot,
            _ => name.len(),
        };
        self.selection.only(name);
        let value = name.to_string();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        let heard = cx.subscribe_in(&input, window, |page, input, event, window, cx| {
            let of_this = page.rename.as_ref().is_some_and(|r| r.input == *input);
            match event {
                _ if !of_this => {}
                InputEvent::PressEnter { .. } => page.finish_rename(window, cx),
                // Going elsewhere gives it up.
                InputEvent::Blur => {
                    page.rename = None;
                    cx.notify();
                }
                InputEvent::Change | InputEvent::Focus => cx.notify(),
            }
        });
        input.update(cx, |input, cx| {
            input.set_selected_range(0..stem, cx);
            input.focus(window, cx);
        });
        self.rename = Some(Rename {
            name: name.to_string(),
            input,
            _heard: heard,
        });
        cx.notify();
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.rename.take() else {
            return;
        };
        self.focus.focus(window, cx);
        cx.notify();
        let new = rename.input.read(cx).value().trim().to_string();
        let old = rename.name;
        if new.is_empty() || new == old {
            return;
        }
        let Some(entry) = self.entry(&old) else {
            return;
        };
        if entry.guard != Guard::Confirm {
            self.rename_to(old, new, window, cx);
            return;
        }
        let page = cx.entity().downgrade();
        let title = if self.dir == RelPath::root() {
            format!("'{old}' 월드의 이름을 '{new}'(으)로 바꿀까요?")
        } else {
            format!("월드에 든 '{old}'의 이름을 '{new}'(으)로 바꿀까요?")
        };
        dialog(title)
            .text("설정의 월드 이름은 그대로라서, 서버를 켜면 없는 월드는 새로 만들어집니다.")
            .action("이름 바꾸기", BtnStyle::Primary, move |window, cx| {
                let (old, new) = (old.clone(), new.clone());
                let _ = page.update(cx, |page, cx| page.rename_to(old, new, window, cx));
                true
            })
            .open(window, cx);
    }

    fn rename_to(&mut self, old: String, new: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((server, files)) = self.files(cx) else {
            return;
        };
        let Ok(from) = self.dir.join(&old) else {
            return;
        };
        cx.spawn_in(window, async move |page, cx| {
            let renamed = patiently(cx, || files.rename(from.clone(), new.clone())).await;
            let _ = page.update_in(cx, |page, window, cx| match renamed {
                Ok(()) => {
                    page.choose = Some(new);
                    page.changed(&server, window, cx);
                }
                Err(error) => {
                    tracing::warn!(kind = kind_of(&error), "cannot rename");
                    page.fail(
                        "이름을 바꾸지 못했습니다",
                        vec![explain(&error)],
                        window,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    // The Recycle Bin

    /// Removes the line `of`, or what is chosen: all of it if `of` is among it.
    pub(super) fn remove_chosen(
        &mut self,
        of: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<FileEntry> = match of {
            Some(name) if !self.selection.contains(name) => {
                self.entry(name).cloned().into_iter().collect()
            }
            _ => {
                let chosen: Vec<FileEntry> = self
                    .entries
                    .iter()
                    .filter(|entry| self.selection.contains(&entry.name))
                    .cloned()
                    .collect();
                if chosen.is_empty() {
                    let at = self.selection.cursor().and_then(|name| self.entry(name));
                    at.cloned().into_iter().collect()
                } else {
                    chosen
                }
            }
        };
        self.remove(targets, window, cx);
    }

    fn remove(&mut self, targets: Vec<FileEntry>, window: &mut Window, cx: &mut Context<Self>) {
        let (locked, free): (Vec<FileEntry>, Vec<FileEntry>) = targets
            .into_iter()
            .partition(|entry| matches!(entry.guard, Guard::Locked(_)));
        let left_out: Vec<String> = locked.iter().map(|entry| entry.name.clone()).collect();
        if free.is_empty() {
            let why = match &locked[..] {
                [] => return,
                [one] => match one.guard {
                    Guard::Locked(lock) => format!("{}: {}", one.name, reason(lock)),
                    Guard::Free | Guard::Confirm => return,
                },
                _ => format!("{}은(는) 지울 수 없습니다", left_out.join(", ")),
            };
            toast(why).show(window, cx);
            return;
        }
        let Some((server, files)) = self.files(cx) else {
            return;
        };
        let paths = free
            .iter()
            .filter_map(|entry| self.dir.join(&entry.name).ok())
            .collect();
        let removal = Removal {
            server,
            files,
            paths,
            confirmed: false,
            left_out,
        };
        let worlds: Vec<&str> = free
            .iter()
            .filter(|entry| entry.guard == Guard::Confirm)
            .map(|entry| entry.name.as_str())
            .collect();
        if worlds.is_empty() {
            self.trash(removal, window, cx);
            return;
        }
        let worlds = worlds.join("', '");
        let title = if self.dir == RelPath::root() {
            format!("'{worlds}' 월드를 휴지통으로 보낼까요?")
        } else {
            format!("월드에 든 '{worlds}'을(를) 휴지통으로 보낼까요?")
        };
        let page = cx.entity().downgrade();
        dialog(title)
            .text("지우고 나서 서버를 켜면 없는 월드는 새로 만들어집니다.")
            .action(
                "휴지통으로 보내기",
                BtnStyle::Secondary,
                move |window, cx| {
                    let mut removal = removal.clone();
                    removal.confirmed = true;
                    let _ = page.update(cx, |page, cx| page.trash(removal, window, cx));
                    true
                },
            )
            .open(window, cx);
    }

    fn trash(&mut self, removal: Removal, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |page, cx| {
            let files = &removal.files;
            let confirmed = removal.confirmed;
            let all = patiently(cx, || files.trash(removal.paths.clone(), confirmed)).await;
            let mut moved = Moved::default();
            match all {
                Ok(removed) => {
                    moved.removed.push(removed);
                    let names = removal.paths.iter().map(|path| path.name().to_string());
                    moved.names.extend(names);
                }
                Err(Error::NoRecycleBin { .. }) if removal.paths.len() == 1 => {
                    moved.refused.extend(removal.paths.iter().cloned());
                }
                // The bin takes no more after the first it refuses, so each is
                // tried on its own.
                Err(Error::NoRecycleBin { .. }) => {
                    for path in &removal.paths {
                        let one =
                            patiently(cx, || files.trash(vec![path.clone()], confirmed)).await;
                        moved.add(path, one);
                    }
                }
                Err(error) => moved.fail(&error),
            }
            let _ = page.update_in(cx, |page, window, cx| {
                page.moved(removal, moved, window, cx);
            });
        })
        .detach();
    }

    /// Says what a removal did, and asks about what the bin does not take.
    fn moved(
        &mut self,
        removal: Removal,
        moved: Moved,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Moved {
            removed,
            names,
            refused,
            failed,
        } = moved;
        // What could not be moved may have left the folder changed all the same.
        self.changed(&removal.server, window, cx);
        if self.server.as_ref() == Some(&removal.server) && self.open.is_none() {
            self.focus.focus(window, cx);
        }
        if let Some(first) = names.first() {
            let mut said = format!("휴지통으로 보냈습니다: {first}");
            if names.len() > 1 {
                said = format!("{said} 외 {}개", names.len() - 1);
            }
            if !removal.left_out.is_empty() {
                let left = removal.left_out.join(", ");
                said = format!("{said}. {left}은(는) 지울 수 없어 남겼습니다");
            }
            self.undo = Some(Batch {
                server: removal.server.clone(),
                files: removal.files.clone(),
                removed,
            });
            let page = cx.entity().downgrade();
            toast(said)
                .action("되돌리기", move |window, cx| {
                    let _ = page.update(cx, |page, cx| page.undo_last(window, cx));
                })
                .show(window, cx);
        }
        if !failed.is_empty() {
            self.fail("휴지통으로 보내지 못했습니다", failed, window, cx);
        }
        if !refused.is_empty() {
            self.ask_delete_for_good(removal, refused, window, cx);
        }
    }

    fn ask_delete_for_good(
        &mut self,
        removal: Removal,
        refused: Vec<RelPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names = refused
            .iter()
            .map(RelPath::name)
            .collect::<Vec<_>>()
            .join(", ");
        let page = cx.entity().downgrade();
        dialog("휴지통에 넣을 수 없습니다. 완전히 지울까요?")
            .body(move |_, _| {
                div()
                    .text_color(color::DIM)
                    .child(line(("files-line", 0usize), names.clone()))
                    .child(line(
                        ("files-line", 1usize),
                        "이 드라이브의 휴지통이 받지 않습니다. 완전히 지우면 되돌릴 수 없습니다.",
                    ))
            })
            .action(
                "완전히 지우기",
                BtnStyle::Danger,
                move |window, cx| {
                    let (removal, refused) = (removal.clone(), refused.clone());
                    let _ = page.update(cx, |page, cx| {
                        page.delete_for_good(removal, refused, window, cx);
                    });
                    true
                },
            )
            .open(window, cx);
    }

    fn delete_for_good(
        &mut self,
        removal: Removal,
        refused: Vec<RelPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |page, cx| {
            let files = &removal.files;
            let deleted = patiently(cx, || {
                files.delete_for_good(refused.clone(), removal.confirmed)
            })
            .await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.changed(&removal.server, window, cx);
                if let Err(error) = deleted {
                    tracing::warn!(kind = kind_of(&error), "cannot delete for good");
                    page.fail("지우지 못했습니다", vec![explain(&error)], window, cx);
                }
            });
        })
        .detach();
    }

    /// Brings back what was moved to the Recycle Bin last.
    pub(super) fn undo_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(batch) = self.undo.take() else {
            return;
        };
        cx.spawn_in(window, async move |page, cx| {
            let mut failed = Vec::new();
            for removed in batch.removed.iter().rev() {
                let undone = patiently(cx, || batch.files.undo(removed.clone())).await;
                if let Err(error) = undone {
                    tracing::warn!(kind = kind_of(&error), "cannot bring back");
                    failed.push(explain(&error));
                }
            }
            let _ = page.update_in(cx, |page, window, cx| {
                page.changed(&batch.server, window, cx);
                if !failed.is_empty() {
                    page.fail("되돌리지 못했습니다", failed, window, cx);
                }
            });
        })
        .detach();
    }

    // Copying files in

    /// Copies `sources` into the folder that is shown, which leaves them where
    /// they are.
    pub(super) fn import(
        &mut self,
        sources: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if sources.is_empty() {
            return;
        }
        if self.importing {
            toast("파일을 넣는 중입니다. 끝난 뒤 다시 넣어 주세요").show(window, cx);
            return;
        }
        let Some((server, files)) = self.files(cx) else {
            return;
        };
        let taken = Taken {
            server,
            files,
            sources,
            into: self.dir.clone(),
            names: Vec::new(),
        };
        self.copy_in(taken, vec![(None, OnConflict::Ask)], window, cx);
    }

    /// Runs the imports of `steps` one after the other: each takes its own
    /// sources, or all of them.
    fn copy_in(
        &mut self,
        mut taken: Taken,
        steps: Vec<(Option<Vec<PathBuf>>, OnConflict)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.importing = true;
        cx.notify();
        cx.spawn_in(window, async move |page, cx| {
            let mut skipped = Vec::new();
            let mut failed = None;
            let mut conflicts = Vec::new();
            for (sources, on_conflict) in steps {
                let sources = sources.unwrap_or_else(|| taken.sources.clone());
                if sources.is_empty() {
                    continue;
                }
                let copied = patiently(cx, || {
                    taken
                        .files
                        .import(sources.clone(), taken.into.clone(), on_conflict)
                })
                .await;
                match copied {
                    Ok(Imported::Done { skipped: left, .. }) => skipped.extend(left),
                    Ok(Imported::Conflicts(names)) => conflicts = names,
                    Err(error) => {
                        failed = Some(error);
                        break;
                    }
                }
            }
            let _ = page.update_in(cx, |page, window, cx| {
                page.importing = false;
                cx.notify();
                if !conflicts.is_empty() {
                    taken.names = conflicts;
                    page.ask_about_taken(taken, window, cx);
                    return;
                }
                page.changed(&taken.server, window, cx);
                if let Some(error) = failed {
                    tracing::warn!(kind = kind_of(&error), "cannot copy files in");
                    page.fail("파일을 넣지 못했습니다", vec![explain(&error)], window, cx);
                } else if !skipped.is_empty() {
                    let left = skipped.join(", ");
                    toast(format!("바로가기는 넣지 않았습니다: {left}")).show(window, cx);
                }
            });
        })
        .detach();
    }

    /// One question for all the names that are taken.
    fn ask_about_taken(&mut self, taken: Taken, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity().downgrade();
        let apply = move |taken: Taken,
                          replaced: Vec<String>,
                          window: &mut Window,
                          cx: &mut gpui_kit::App| {
            let _ = page.update(cx, |page, cx| {
                page.replace_and_keep(taken, replaced, window, cx);
            });
        };
        if let [name] = &taken.names[..] {
            let said = format!("{name}이(가) 이미 있습니다.");
            let replaced = taken.names.clone();
            let both = taken.clone();
            let replace = apply.clone();
            dialog("같은 이름이 있습니다. 어떻게 넣을까요?")
                .body(move |_, _| {
                    div()
                        .text_color(color::DIM)
                        .child(line(("files-line", 0usize), said.clone()))
                        .child(line(
                            ("files-line", 1usize),
                            "바꾸면 있던 것은 휴지통으로 갑니다.",
                        ))
                })
                .action("바꾸기", BtnStyle::Secondary, move |window, cx| {
                    replace(taken.clone(), replaced.clone(), window, cx);
                    true
                })
                .action("둘 다 두기", BtnStyle::Primary, move |window, cx| {
                    apply(both.clone(), Vec::new(), window, cx);
                    true
                })
                .open(window, cx);
            return;
        }
        // Whether each is replaced. Keeping both loses nothing.
        let choices = Rc::new(RefCell::new(vec![false; taken.names.len()]));
        let names = taken.names.clone();
        let shown = choices.clone();
        dialog("같은 이름이 있습니다. 어떻게 넣을까요?")
            .body(move |_, _| {
                let rows = names.iter().enumerate().map(|(ix, name)| {
                    let chosen = shown.clone();
                    let replace = usize::from(shown.borrow()[ix]);
                    div()
                        .flex()
                        .items_center()
                        .gap(size::CONTROL_GAP)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(line(("files-line", ix), name.clone())),
                        )
                        .child(
                            segmented(("choice", ix), &["둘 다 두기", "바꾸기"], replace)
                                .on_select(move |option, window, _| {
                                    chosen.borrow_mut()[ix] = option == 1;
                                    window.refresh();
                                }),
                        )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .child(
                        div()
                            .text_color(color::DIM)
                            .child(line("files-taken", "바꾸면 있던 것은 휴지통으로 갑니다.")),
                    )
                    .child(
                        div()
                            .id("taken")
                            .max_h(size::MENU_MAX)
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(size::CONTROL_GAP)
                            .children(rows),
                    )
            })
            .action("넣기", BtnStyle::Primary, move |window, cx| {
                let replaced = taken
                    .names
                    .iter()
                    .zip(choices.borrow().iter())
                    .filter(|(_, replace)| **replace)
                    .map(|(name, _)| name.clone())
                    .collect();
                apply(taken.clone(), replaced, window, cx);
                true
            })
            .open(window, cx);
    }

    /// Imports with what was chosen. A world is only replaced after a yes of
    /// its own, and the folder itself says what is one: the list on the screen
    /// may be that of another, or not read yet.
    fn replace_and_keep(
        &mut self,
        taken: Taken,
        replaced: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if replaced.is_empty() {
            self.import_chosen(taken, &replaced, &[], window, cx);
            return;
        }
        let listed = taken.files.list(taken.into.clone());
        let done = move |page: &mut Self,
                         listed: Result<Vec<FileEntry>>,
                         window: &mut Window,
                         cx: &mut Context<Self>| match listed {
            Ok(entries) => {
                let worlds: Vec<String> = replaced
                    .iter()
                    .filter(|name| {
                        let lower = name.to_lowercase();
                        entries.iter().any(|entry| {
                            entry.name.to_lowercase() == lower && entry.guard == Guard::Confirm
                        })
                    })
                    .cloned()
                    .collect();
                page.import_chosen(taken, &replaced, &worlds, window, cx);
            }
            Err(error) => {
                tracing::warn!(kind = kind_of(&error), "cannot read a folder");
                page.fail("파일을 넣지 못했습니다", vec![explain(&error)], window, cx);
            }
        };
        self.then(listed, done, window, cx);
    }

    fn import_chosen(
        &mut self,
        taken: Taken,
        replaced: &[String],
        worlds: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (replacing, keeping) = taken.split(replaced);
        let steps = vec![
            (Some(replacing), OnConflict::Replace),
            (Some(keeping), OnConflict::KeepBoth),
        ];
        if worlds.is_empty() {
            self.copy_in(taken, steps, window, cx);
            return;
        }
        let worlds = worlds.join("', '");
        let page = cx.entity().downgrade();
        dialog(format!("'{worlds}' 월드를 바꿀까요?"))
            .text("있던 월드는 휴지통으로 갑니다.")
            .action("바꾸기", BtnStyle::Secondary, move |window, cx| {
                let (taken, steps) = (taken.clone(), steps.clone());
                let _ = page.update(cx, |page, cx| page.copy_in(taken, steps, window, cx));
                true
            })
            .open(window, cx);
    }
}

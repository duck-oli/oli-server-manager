//! What is done with entries: opening, a new folder, another name, the Recycle
//! Bin and back, and copying files in.
//!
//! Each belongs to the server and folder where it was begun, and one folder
//! change of a server runs at a time.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    App, AppContext as _, AsyncWindowContext, Bounds, Context, FocusHandle,
    InteractiveElement as _, ParentElement as _, Pixels, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::ElementExt as _, component::input::InputEvent, div, point,
};
use mcsm_core::{
    Error, Result,
    files::{EntryKind, FileEntry, Guard, Imported, MAX_TEXT_BYTES, OnConflict, RelPath},
    run::RunSnapshot,
};
use mcsm_ui::{
    BtnStyle, InputState, dialog,
    overlay::Dialog,
    segmented, toast,
    tokens::{StyledText as _, color, size, text},
    with_raised_scrollbar,
};
use tokio::sync::watch;

use super::{Batch, FilesPage, Life, Rename, Spot, Undoable, list::reason};
use crate::{
    backend::{Confirmed, FilesApi, Fut, Removed},
    messages::{
        Notice, explain, explain_changed_since, explain_half_import, explain_run_since, kind_of,
    },
    open::{Place, holds_data},
    shell::line,
};

/// What another program or the counting of the folder has in use is tried this
/// often again, each time after this long: about two seconds.
const RETRIES: u32 = 10;
const RETRY_EVERY: Duration = Duration::from_millis(200);

/// What a change of a folder was chosen over.
#[derive(Clone)]
struct Chosen {
    server: String,
    files: Arc<dyn FilesApi>,
    dir: RelPath,
    /// The entries of `dir` the user chose, as they were then. None for what
    /// takes nothing out of the folder.
    entries: Vec<FileEntry>,
    as_written: AsWritten,
    /// The server's state as it is at any time, and as it was when the user
    /// chose.
    state: watch::Receiver<RunSnapshot>,
    life: Life,
}

/// When the last write time must match the chosen entry.
#[derive(Clone)]
enum AsWritten {
    Ignore,
    Files,
    All,
}

/// What stands for a server being off, and which of its runs it is, now.
fn life(state: &watch::Receiver<RunSnapshot>) -> Life {
    let now = state.borrow();
    (now.state.is_off(), now.last_run)
}

/// Why something is not tried again, or not at all.
enum Stop {
    /// The server was started or stopped since the user chose.
    Run,
    /// The entry of this name is not the one that was chosen.
    Entry(String),
    /// The folder cannot be read to know.
    Unread(Notice),
}

impl Stop {
    fn why(self) -> Notice {
        match self {
            Stop::Run => explain_run_since(),
            Stop::Entry(name) => explain_changed_since(&name),
            Stop::Unread(why) => why,
        }
    }
}

impl Chosen {
    fn paths(&self) -> Vec<RelPath> {
        self.entries
            .iter()
            .filter_map(|entry| self.dir.join(&entry.name).ok())
            .collect()
    }

    /// The same, of those of these names alone.
    fn only(&self, names: &[&str]) -> Chosen {
        let mut only = self.clone();
        only.entries
            .retain(|entry| names.contains(&entry.name.as_str()));
        only
    }

    /// Whether the folder still holds what the user chose.
    async fn stands(&self) -> std::result::Result<(), Stop> {
        if self.entries.is_empty() {
            return Ok(());
        }
        let now = self.files.list(self.dir.clone()).await;
        let now = now.map_err(|error| Stop::Unread(explain(&error)))?;
        let gone = self
            .entries
            .iter()
            .find(|was| !now.iter().any(|is| self.still_the_one(was, is)));
        match gone {
            Some(was) => Err(Stop::Entry(was.name.clone())),
            None => Ok(()),
        }
    }

    /// Whether `is` is still what was chosen as `was`.
    fn still_the_one(&self, was: &FileEntry, is: &FileEntry) -> bool {
        let check_time = match self.as_written {
            AsWritten::Ignore => false,
            AsWritten::Files => was.size.is_some(),
            AsWritten::All => true,
        };
        is.name.to_lowercase() == was.name.to_lowercase()
            && is.kind == was.kind
            && is.guard == was.guard
            && (was.kind == EntryKind::Dir || is.size == was.size)
            && (!check_time || is.modified == was.modified)
    }
}

/// What became of something that was tried until it was not in use.
enum Tried<T> {
    Done(Result<T>),
    Stopped(Stop),
}

/// Asks again while something is in use for a moment. Before each new try the
/// folder is looked at again, and before the first one too where `look` says
/// that a question stood between the choice and it. The server's run is looked
/// at last, right before each call.
async fn patiently<T>(
    cx: &AsyncWindowContext,
    chosen: Option<&Chosen>,
    mut look: bool,
    mut call: impl FnMut() -> Fut<Result<T>>,
) -> Tried<T> {
    let mut left = RETRIES;
    loop {
        if let Some(chosen) = chosen {
            let stands = if look { chosen.stands().await } else { Ok(()) };
            // After the folder was read, so right before the call. It also
            // says why the guard of an entry is another one.
            if life(&chosen.state) != chosen.life {
                return Tried::Stopped(Stop::Run);
            }
            if let Err(stop) = stands {
                return Tried::Stopped(stop);
            }
        }
        match call().await {
            Err(Error::InUse { .. }) if left > 0 => {
                left -= 1;
                look = true;
                cx.background_executor().timer(RETRY_EVERY).await;
            }
            done => return Tried::Done(done),
        }
    }
}

/// What a removal is about.
#[derive(Clone)]
struct Removal {
    chosen: Chosen,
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
    fn add(&mut self, path: &RelPath, moved: Tried<Removed>) {
        match moved {
            Tried::Done(Ok(removed)) => {
                self.removed.push(removed);
                self.names.push(path.name().to_string());
            }
            Tried::Done(Err(Error::NoRecycleBin { .. })) => self.refused.push(path.clone()),
            Tried::Done(Err(error)) => self.fail(&error),
            Tried::Stopped(stop) => self.failed.push(stop.why()),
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
    /// What the user is asked about.
    choices: Vec<Choice>,
    /// The folder as it was when the user was asked.
    there: Vec<FileEntry>,
    /// The server's run when the incoming files were chosen.
    state: watch::Receiver<RunSnapshot>,
    life: Life,
}

/// One incoming file whose name is taken in the folder.
#[derive(Clone)]
struct Choice {
    /// Its place among the sources. None for what the core names otherwise than
    /// any of them, by the long name of a short one, which cannot replace.
    source: Option<usize>,
    name: String,
}

/// Scrolls `list` until `part`, with the line of the focus around it, is in it.
fn bring_in(list: &ScrollHandle, part: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let (view, part) = (
        list.bounds(),
        part.dilate(size::FOCUS_LINE + size::FOCUS_GAP),
    );
    let by = if part.top() < view.top() {
        view.top() - part.top()
    } else if part.bottom() > view.bottom() {
        view.bottom() - part.bottom()
    } else {
        return;
    };
    let offset = list.offset();
    list.set_offset(point(offset.x, offset.y + by));
    // What was laid out for this frame does not show it yet.
    window.defer(cx, |window, _| window.refresh());
}

fn named(source: &Path) -> String {
    source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn same_name(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
}

impl Taken {
    /// A choice for each source whose name stands in the folder. Sources that
    /// only have each other's name replace nothing: they are kept both.
    fn choices_of(&self, conflicts: &[String]) -> Vec<Choice> {
        let names: Vec<String> = self.sources.iter().map(|source| named(source)).collect();
        let stands = |name: &str| self.there.iter().any(|entry| same_name(&entry.name, name));
        let mut choices: Vec<Choice> = names
            .iter()
            .enumerate()
            .filter(|(_, name)| stands(name))
            .map(|(at, name)| Choice {
                source: Some(at),
                name: name.clone(),
            })
            .collect();
        choices.extend(
            conflicts
                .iter()
                .filter(|taken| !names.iter().any(|name| same_name(name, taken)))
                .map(|name| Choice {
                    source: None,
                    name: name.clone(),
                }),
        );
        choices
    }

    /// What tells the choice `of` from the others of its name: as much of the
    /// end of the folder it comes from as it takes. None for a name that only
    /// one choice has.
    fn comes_from(&self, of: usize) -> Option<String> {
        let folder = |choice: &Choice| -> Vec<String> {
            let parent = choice.source.and_then(|at| self.sources[at].parent());
            parent
                .into_iter()
                .flat_map(Path::components)
                .filter(|part| !matches!(part, Component::RootDir))
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect()
        };
        let mine = folder(&self.choices[of]);
        let others: Vec<Vec<String>> = self
            .choices
            .iter()
            .enumerate()
            .filter(|(at, other)| *at != of && same_name(&other.name, &self.choices[of].name))
            .map(|(_, other)| folder(other))
            .collect();
        if others.is_empty() || mine.is_empty() {
            return None;
        }
        let end = |parts: &[String], length: usize| {
            parts[parts.len().saturating_sub(length)..].join("\\")
        };
        let apart = (1..=mine.len()).find(|&length| {
            others
                .iter()
                .all(|other| !same_name(&end(other, length), &end(&mine, length)))
        });
        Some(match apart {
            Some(length) => end(&mine, length),
            // The same folder: nothing but the place is left.
            None => format!("{} ({})", end(&mine, mine.len()), of + 1),
        })
    }

    /// The sources at the places `replaced`, and all the others.
    fn split(&self, replaced: &[usize]) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (replacing, keeping): (Vec<_>, Vec<_>) = self
            .sources
            .iter()
            .enumerate()
            .partition(|(at, _)| replaced.contains(at));
        let paths = |of: Vec<(usize, &PathBuf)>| of.into_iter().map(|(_, p)| p.clone()).collect();
        (paths(replacing), paths(keeping))
    }

    /// Whether what stands under `name` is not what stood there when the user
    /// was asked about it.
    fn differs(&self, now: &[FileEntry], name: &str) -> bool {
        let of = |list: &[FileEntry]| {
            list.iter()
                .find(|entry| same_name(&entry.name, name))
                .map(|entry| (entry.kind, entry.size, entry.modified, entry.guard))
        };
        of(&self.there) != of(now)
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

    /// A file the editor does not take: what only holds data is opened with
    /// Windows' own program after a yes, and anything else is shown in
    /// Explorer.
    pub(super) fn open_outside(
        &mut self,
        at: RelPath,
        size: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let name = at.name().to_string();
        let kind = name
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_uppercase())
            .filter(|extension| !extension.is_empty());
        if !holds_data(&name) {
            let what = kind.map_or_else(
                || "종류를 알 수 없는 파일".to_string(),
                |kind| format!("{kind} 파일"),
            );
            toast(format!("{what}은 열지 않고 탐색기에서 보여줍니다")).show(window, cx);
            self.open_place(server, Place::Show(at), window, cx);
            return;
        }
        let kind = kind.unwrap_or_default();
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
            let (server, at) = (server.clone(), at.clone());
            let _ = page.update(cx, |page, cx| {
                page.open_place(server, Place::File(at), window, cx);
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
        Self::failure_dialog(title, notices).open(window, cx);
    }

    fn failure_dialog(title: &str, notices: Vec<Notice>) -> Dialog {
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
    }

    /// What is chosen in the folder that is shown, as it is now.
    fn chosen(&self, entries: Vec<FileEntry>, cx: &Context<Self>) -> Option<Chosen> {
        let (server, files) = self.files(cx)?;
        let state = self.state_of(&server, cx);
        Some(Chosen {
            life: life(&state),
            state,
            server,
            files,
            dir: self.dir.clone(),
            entries,
            as_written: AsWritten::Ignore,
        })
    }

    // A new folder and another name

    pub(super) fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(spot), Some((server, files))) = (self.here(), self.files(cx)) else {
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
        let Some(turn) = self.turn(&server, window, cx) else {
            return;
        };
        self.end_search(window, cx);
        let made = files.create_dir(at);
        let made = async move {
            let made = made.await;
            drop(turn);
            made
        };
        let done = move |page: &mut Self,
                         made: Result<()>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            cx.notify();
            match made {
                Ok(()) => {
                    // Named at once only where the user still is.
                    if page.still_at(&spot, cx) {
                        page.name_next = Some((spot, name));
                    }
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
        let kind = entry.kind;
        if self.refuse_while_busy(window, cx) {
            return;
        }
        // Typing replaces the name and keeps the extension of a file.
        let stem = match (kind, name.rfind('.')) {
            (EntryKind::Text | EntryKind::Other, Some(dot)) if dot > 0 => dot,
            _ => name.len(),
        };
        self.selection.only(name);
        // Nor does a file still being read for the editor open over the field.
        self.opening += 1;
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
        let Some(entry) = self.entry(&old).cloned() else {
            return;
        };
        let world = entry.guard == Guard::Confirm;
        let Some(chosen) = self.chosen(vec![entry], cx) else {
            return;
        };
        if !world {
            self.rename_to(chosen, new, false, window, cx);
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
                let (chosen, new) = (chosen.clone(), new.clone());
                let _ = page.update(cx, |page, cx| {
                    page.rename_to(chosen, new, true, window, cx);
                });
                true
            })
            .open(window, cx);
    }

    fn rename_to(
        &mut self,
        chosen: Chosen,
        new: String,
        asked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = chosen.paths().pop() else {
            return;
        };
        let Some(turn) = self.turn(&chosen.server, window, cx) else {
            return;
        };
        let spot = Spot {
            server: chosen.server.clone(),
            dir: chosen.dir.clone(),
        };
        cx.spawn_in(window, async move |page, cx| {
            let call = || chosen.files.rename(from.clone(), new.clone());
            let renamed = patiently(cx, Some(&chosen), asked, call).await;
            drop(turn);
            let _ = page.update_in(cx, |page, window, cx| {
                cx.notify();
                let why = match renamed {
                    Tried::Done(Ok(())) => {
                        if page.shows(&spot) {
                            page.choose = Some(new);
                        }
                        None
                    }
                    Tried::Done(Err(error)) => {
                        tracing::warn!(kind = kind_of(&error), "cannot rename");
                        Some(explain(&error))
                    }
                    Tried::Stopped(stop) => Some(stop.why()),
                };
                page.changed(&spot.server, window, cx);
                if let Some(why) = why {
                    page.fail("이름을 바꾸지 못했습니다", vec![why], window, cx);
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
            // Where the keyboard stands is not chosen by that alone.
            _ => self
                .entries
                .iter()
                .filter(|entry| self.selection.contains(&entry.name))
                .cloned()
                .collect(),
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
        if self.refuse_while_busy(window, cx) {
            return;
        }
        let worlds: Vec<String> = free
            .iter()
            .filter(|entry| entry.guard == Guard::Confirm)
            .map(|entry| entry.name.clone())
            .collect();
        let Some(chosen) = self.chosen(free, cx) else {
            return;
        };
        let removal = Removal {
            chosen,
            confirmed: false,
            left_out,
        };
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
        let Some(turn) = self.turn(&removal.chosen.server, window, cx) else {
            return;
        };
        cx.spawn_in(window, async move |page, cx| {
            let chosen = &removal.chosen;
            let (files, confirmed) = (&chosen.files, removal.confirmed);
            let paths = chosen.paths();
            let call = || files.trash(paths.clone(), confirmed);
            // A yes to a world stands between the choice and this.
            let all = patiently(cx, Some(chosen), confirmed, call).await;
            let mut moved = Moved::default();
            match all {
                Tried::Done(Ok(removed)) => {
                    moved.removed.push(removed);
                    let names = paths.iter().map(|path| path.name().to_string());
                    moved.names.extend(names);
                }
                Tried::Done(Err(Error::NoRecycleBin { .. })) if paths.len() == 1 => {
                    moved.refused.extend(paths.iter().cloned());
                }
                // The bin takes no more after the first it refuses, so each is
                // tried on its own.
                Tried::Done(Err(Error::NoRecycleBin { .. })) => {
                    for path in &paths {
                        let one = chosen.only(&[path.name()]);
                        let call = || files.trash(vec![path.clone()], confirmed);
                        let tried = patiently(cx, Some(&one), true, call).await;
                        moved.add(path, tried);
                    }
                }
                Tried::Done(Err(error)) => moved.fail(&error),
                Tried::Stopped(stop) => moved.failed.push(stop.why()),
            }
            drop(turn);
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
        cx.notify();
        let server = removal.chosen.server.clone();
        let spot = Spot {
            server: server.clone(),
            dir: removal.chosen.dir.clone(),
        };
        // What could not be moved may have left the folder changed all the same.
        self.changed(&server, window, cx);
        if self.still_at(&spot, cx) && self.open.is_none() {
            self.focus.focus(window, cx);
        }
        if let Some(first) = names.first() {
            let which = match names.len() - 1 {
                0 => first.to_string(),
                more => format!("{first} 외 {more}개"),
            };
            let mut said = format!("{which}: 휴지통으로 보냈습니다");
            if !removal.left_out.is_empty() {
                let left = removal.left_out.join(", ");
                said = format!("{said}. {left}은(는) 지울 수 없어 남겼습니다");
            }
            let batch: Undoable = Rc::new(RefCell::new(Batch {
                server: server.clone(),
                files: removal.chosen.files.clone(),
                removed,
            }));
            self.undos.insert(server.clone(), batch.clone());
            // The notice is of its own removal, and not shown over another
            // server.
            if self.selected_server(cx).as_ref() == Some(&server) {
                let page = cx.entity().downgrade();
                let shown = toast(said)
                    .action("되돌리기", move |window, cx| {
                        let batch = batch.clone();
                        let _ = page.update(cx, |page, cx| page.undo(batch, window, cx));
                    })
                    .show_numbered(window, cx);
                self.notice = shown.map(|id| (server, id));
            }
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
        let spot = Spot {
            server: removal.chosen.server.clone(),
            dir: removal.chosen.dir.clone(),
        };
        let elsewhere = self.elsewhere(&spot, cx);
        let page = cx.entity().downgrade();
        dialog("휴지통에 넣을 수 없습니다. 완전히 지울까요?")
            .body(move |_, _| {
                div()
                    .text_color(color::DIM)
                    .children(
                        elsewhere
                            .clone()
                            .map(|said| line(("files-line", 2usize), said)),
                    )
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
        let Some(turn) = self.turn(&removal.chosen.server, window, cx) else {
            return;
        };
        cx.spawn_in(window, async move |page, cx| {
            let names: Vec<&str> = refused.iter().map(RelPath::name).collect();
            let mut chosen = removal.chosen.only(&names);
            chosen.as_written = AsWritten::Files;
            let call = || {
                chosen
                    .files
                    .delete_for_good(refused.clone(), removal.confirmed)
            };
            let deleted = patiently(cx, Some(&chosen), true, call).await;
            drop(turn);
            let _ = page.update_in(cx, |page, window, cx| {
                cx.notify();
                page.changed(&chosen.server, window, cx);
                let why = match deleted {
                    Tried::Done(Ok(())) => return,
                    Tried::Done(Err(error)) => {
                        tracing::warn!(kind = kind_of(&error), "cannot delete for good");
                        explain(&error)
                    }
                    Tried::Stopped(stop) => stop.why(),
                };
                page.fail("지우지 못했습니다", vec![why], window, cx);
            });
        })
        .detach();
    }

    /// Brings back what was moved to the Recycle Bin last, of the server that is
    /// shown.
    pub(super) fn undo_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.server.as_ref().and_then(|id| self.undos.get(id));
        if let Some(batch) = last.cloned() {
            self.undo(batch, window, cx);
        }
    }

    /// Brings back one removal, unless that was done already.
    fn undo(&mut self, batch: Undoable, window: &mut Window, cx: &mut Context<Self>) {
        let (server, files, count) = {
            let batch = batch.borrow();
            (
                batch.server.clone(),
                batch.files.clone(),
                batch.removed.len(),
            )
        };
        if count == 0 {
            return;
        }
        let Some(turn) = self.turn(&server, window, cx) else {
            return;
        };
        cx.spawn_in(window, async move |page, cx| {
            let mut failed = Vec::new();
            // The backend decides what can be restored, including if the
            // server changes state. Leave each token available until it works.
            for index in (0..count).rev() {
                let removed = batch.borrow().removed[index].clone();
                let call = || files.undo(removed.clone());
                match patiently(cx, None, false, call).await {
                    Tried::Done(Ok(())) => {
                        batch.borrow_mut().removed.remove(index);
                    }
                    Tried::Done(Err(error)) => {
                        if let Error::LeftInRecycleBin { names } = &error
                            && let Removed::Core(undo) = &mut batch.borrow_mut().removed[index]
                        {
                            undo.retain_pending(names);
                        }
                        tracing::warn!(kind = kind_of(&error), "cannot bring back");
                        failed.push(explain(&error));
                    }
                    Tried::Stopped(stop) => failed.push(stop.why()),
                }
            }
            drop(turn);
            let entity = page.clone();
            let _ = page.update_in(cx, |page, window, cx| {
                cx.notify();
                page.changed(&server, window, cx);
                if !failed.is_empty() {
                    let mut notice = Self::failure_dialog("되돌리지 못했습니다", failed);
                    if page.selected_server(cx).as_ref() == Some(&server) {
                        notice = notice.action(
                            "되돌리기",
                            BtnStyle::Secondary,
                            move |window, cx| {
                                let batch = batch.clone();
                                let _ = entity.update(cx, |page, cx| page.undo(batch, window, cx));
                                true
                            },
                        );
                    }
                    notice.open(window, cx);
                }
            });
        })
        .detach();
    }

    // Copying files in

    /// Copies `sources` into the folder `spot`, which leaves them where they
    /// are.
    pub(super) fn import(
        &mut self,
        spot: Spot,
        files: Arc<dyn FilesApi>,
        sources: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if sources.is_empty() {
            return;
        }
        let state = self.state_of(&spot.server, cx);
        let taken = Taken {
            server: spot.server,
            files,
            sources,
            into: spot.dir,
            choices: Vec::new(),
            there: Vec::new(),
            life: life(&state),
            state,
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
        let Some(turn) = self.turn(&taken.server, window, cx) else {
            return;
        };
        self.importing = true;
        let chosen = Chosen {
            life: taken.life,
            state: taken.state.clone(),
            server: taken.server.clone(),
            files: taken.files.clone(),
            dir: taken.into.clone(),
            entries: Vec::new(),
            as_written: AsWritten::Ignore,
        };
        cx.spawn_in(window, async move |page, cx| {
            let mut added = Vec::new();
            let mut missed = Vec::new();
            let mut skipped = Vec::new();
            let mut failed = None;
            let mut conflicts = Vec::new();
            let mut anew = false;
            // The server was started or stopped while the files were copied.
            let mut since = false;
            let mut steps = steps.into_iter();
            for (sources, on_conflict) in steps.by_ref() {
                let sources = sources.unwrap_or_else(|| taken.sources.clone());
                if sources.is_empty() {
                    continue;
                }
                // What is replaced has to be what the user was asked about, at
                // every try.
                let replacing = on_conflict == OnConflict::Replace;
                let mut step = chosen.clone();
                if replacing {
                    let names: Vec<String> = sources.iter().map(|source| named(source)).collect();
                    step.entries = taken.there.clone();
                    step.entries
                        .retain(|entry| names.iter().any(|name| same_name(name, &entry.name)));
                    step.as_written = AsWritten::All;
                }
                let confirmed = Confirmed {
                    off: taken.life.0,
                    last_run: taken.life.1,
                    entries: replacing.then(|| step.entries.clone()),
                };
                let call = || {
                    let (into, confirmed) = (taken.into.clone(), confirmed.clone());
                    taken
                        .files
                        .import(sources.clone(), into, on_conflict, confirmed)
                };
                let why = match patiently(cx, Some(&step), replacing, call).await {
                    Tried::Done(Ok(Imported::Done {
                        added: new,
                        skipped: left,
                    })) => {
                        added.extend(new.iter().map(|path| path.name().to_string()));
                        skipped.extend(left);
                        continue;
                    }
                    Tried::Done(Ok(Imported::Conflicts(names))) => {
                        conflicts = names;
                        continue;
                    }
                    // It is the first step: nothing was added yet, and nothing was
                    // touched after the copying.
                    Tried::Done(Err(error @ (Error::RunSince(_) | Error::Changed { .. })))
                        if replacing =>
                    {
                        anew = true;
                        since = matches!(error, Error::RunSince(_));
                        break;
                    }
                    Tried::Done(Err(error)) => {
                        tracing::warn!(kind = kind_of(&error), "cannot copy files in");
                        explain(&error)
                    }
                    Tried::Stopped(Stop::Entry(_)) if replacing => {
                        anew = true;
                        break;
                    }
                    Tried::Stopped(stop) => stop.why(),
                };
                failed = Some(why);
                missed.extend(sources.iter().map(|source| named(source)));
                break;
            }
            for (sources, _) in steps {
                missed.extend(sources.iter().flatten().map(|source| named(source)));
            }
            // What the user is asked about is as it stands now.
            let there = if conflicts.is_empty() {
                Ok(Vec::new())
            } else {
                taken.files.list(taken.into.clone()).await
            };
            drop(turn);
            let _ = page.update_in(cx, |page, window, cx| {
                page.importing = false;
                cx.notify();
                if anew {
                    if since {
                        toast("그사이 서버가 켜지거나 꺼져서 아무것도 바꾸지 않았습니다")
                            .show(window, cx);
                        taken.life = life(&taken.state);
                    }
                    page.copy_in(taken, vec![(None, OnConflict::Ask)], window, cx);
                    return;
                }
                if !conflicts.is_empty() {
                    if life(&taken.state) != taken.life {
                        page.fail(
                            "파일을 넣지 못했습니다",
                            vec![explain_run_since()],
                            window,
                            cx,
                        );
                        return;
                    }
                    match there {
                        Ok(there) => {
                            taken.there = there;
                            taken.choices = taken.choices_of(&conflicts);
                            if taken.choices.is_empty() {
                                let both = vec![(None, OnConflict::KeepBoth)];
                                page.copy_in(taken, both, window, cx);
                            } else {
                                page.ask_about_taken(taken, window, cx);
                            }
                        }
                        Err(error) => {
                            tracing::warn!(kind = kind_of(&error), "cannot read a folder");
                            let why = vec![explain(&error)];
                            page.fail("파일을 넣지 못했습니다", why, window, cx);
                        }
                    }
                    return;
                }
                page.changed(&taken.server, window, cx);
                match failed {
                    Some(why) if added.is_empty() => {
                        page.fail("파일을 넣지 못했습니다", vec![why], window, cx);
                    }
                    Some(why) => {
                        let half = explain_half_import(&added, &missed);
                        page.fail("일부만 넣었습니다", vec![half, why], window, cx);
                    }
                    None if !skipped.is_empty() => {
                        let left = skipped.join(", ");
                        toast(format!("{left}: 바로가기라서 넣지 않았습니다")).show(window, cx);
                    }
                    None => {}
                }
            });
        })
        .detach();
    }

    /// One question for all the names that are taken.
    fn ask_about_taken(&mut self, taken: Taken, window: &mut Window, cx: &mut Context<Self>) {
        let spot = Spot {
            server: taken.server.clone(),
            dir: taken.into.clone(),
        };
        let elsewhere = self.elsewhere(&spot, cx);
        let page = cx.entity().downgrade();
        let apply = move |taken: Taken,
                          replaced: Vec<usize>,
                          window: &mut Window,
                          cx: &mut gpui_kit::App| {
            let _ = page.update(cx, |page, cx| {
                page.replace_and_keep(taken, replaced, window, cx);
            });
        };
        if let [choice] = &taken.choices[..] {
            let said = format!("{}이(가) 이미 있습니다.", choice.name);
            let replaced: Vec<usize> = choice.source.into_iter().collect();
            let both = taken.clone();
            let replace = apply.clone();
            dialog("같은 이름이 있습니다. 어떻게 넣을까요?")
                .body(move |_, _| {
                    div()
                        .text_color(color::DIM)
                        .children(
                            elsewhere
                                .clone()
                                .map(|said| line(("files-line", 2usize), said)),
                        )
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
        let picked = Rc::new(RefCell::new(vec![false; taken.choices.len()]));
        let rows: Rc<[(String, Option<String>)]> = taken
            .choices
            .iter()
            .enumerate()
            .map(|(at, choice)| (choice.name.clone(), taken.comes_from(at)))
            .collect();
        let shown = picked.clone();
        // The list goes after the line the keyboard is in.
        let scroll = ScrollHandle::new();
        let lines_of: Rc<[FocusHandle]> = rows.iter().map(|_| cx.focus_handle()).collect();
        let stood = Cell::new(None);
        // The line whose choice is still to be brought into sight: a line can
        // be taller than the list.
        let sought = Rc::new(Cell::new(None));
        dialog("같은 이름이 있습니다. 어떻게 넣을까요?")
            .body(move |window, cx| {
                let focused = lines_of
                    .iter()
                    .position(|line| line.contains_focused(window, cx));
                if stood.replace(focused) != focused
                    && let Some(at) = focused
                    && window.last_input_was_keyboard()
                {
                    scroll.scroll_to_item(at);
                    sought.set(Some(at));
                }
                let lines = rows.iter().enumerate().map(|(ix, (name, from))| {
                    let (picked, rows) = (shown.clone(), Rc::clone(&rows));
                    let replace = usize::from(shown.borrow()[ix]);
                    let from = from.as_ref().map(|folder| format!("{folder} 폴더"));
                    let of = match &from {
                        Some(from) => format!("{name}, {from}"),
                        None => name.clone(),
                    };
                    let (sought, scroll) = (sought.clone(), scroll.clone());
                    div()
                        .track_focus(&lines_of[ix])
                        .flex()
                        // As high as its words, also where the list scrolls.
                        .flex_none()
                        .items_center()
                        .gap(size::CONTROL_GAP)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(line(("files-line", ix), name.clone()))
                                .children(from.map(|from| {
                                    div()
                                        .text(text::CAPTION)
                                        .text_color(color::DIM)
                                        .child(line(("files-from", ix), from))
                                })),
                        )
                        .child(
                            div()
                                .child(
                                    segmented(("choice", ix), &["둘 다 두기", "바꾸기"], replace)
                                        .of(of)
                                        .on_select(move |option, window, _| {
                                            let mut picked = picked.borrow_mut();
                                            picked[ix] = option == 1;
                                            // Only one of a name can take its place.
                                            if option == 1 {
                                                let name = &rows[ix].0;
                                                for (other, row) in rows.iter().enumerate() {
                                                    if other != ix && same_name(&row.0, name) {
                                                        picked[other] = false;
                                                    }
                                                }
                                            }
                                            window.refresh();
                                        }),
                                )
                                .on_prepaint(move |bounds, window, cx| {
                                    if sought.get() == Some(ix) {
                                        sought.set(None);
                                        bring_in(&scroll, bounds, window, cx);
                                    }
                                }),
                        )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .children(elsewhere.clone().map(|said| {
                        div()
                            .text_color(color::DIM)
                            .child(line("files-elsewhere", said))
                    }))
                    .child(
                        div()
                            .text_color(color::DIM)
                            .child(line("files-taken", "바꾸면 있던 것은 휴지통으로 갑니다.")),
                    )
                    .child(
                        with_raised_scrollbar(
                            div()
                                .id("taken")
                                .test_support()
                                .max_h(size::MENU_MAX)
                                .overflow_y_scroll()
                                .track_scroll(&scroll)
                                .flex()
                                .flex_col()
                                .gap(size::CONTROL_GAP)
                                .pr(size::BAR_ROOM)
                                .children(lines),
                            "taken-bar",
                            &scroll,
                            Pixels::ZERO,
                        )
                        // In the margin of the window.
                        .mr(-size::BAR_ROOM),
                    )
            })
            .action("넣기", BtnStyle::Primary, move |window, cx| {
                let replaced = taken
                    .choices
                    .iter()
                    .zip(picked.borrow().iter())
                    .filter(|(_, replace)| **replace)
                    .filter_map(|(choice, _)| choice.source)
                    .collect();
                apply(taken.clone(), replaced, window, cx);
                true
            })
            .open(window, cx);
    }

    fn replace_and_keep(
        &mut self,
        taken: Taken,
        replaced: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if replaced.is_empty() {
            self.import_chosen(taken, &replaced, window, cx);
        } else {
            self.check_and_replace(taken, replaced, false, window, cx);
        }
    }

    /// Replaces only what the user was asked about: the folder is read again,
    /// and if something else stands there by now, the user is asked anew. A
    /// world is only replaced after a yes of its own, `worlds_too`.
    fn check_and_replace(
        &mut self,
        taken: Taken,
        replaced: Vec<usize>,
        worlds_too: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let listed = taken.files.list(taken.into.clone());
        let done = move |page: &mut Self,
                         listed: Result<Vec<FileEntry>>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            if life(&taken.state) != taken.life {
                page.fail(
                    "파일을 넣지 못했습니다",
                    vec![explain_run_since()],
                    window,
                    cx,
                );
                return;
            }
            let now = match listed {
                Ok(now) => now,
                Err(error) => {
                    tracing::warn!(kind = kind_of(&error), "cannot read a folder");
                    page.fail("파일을 넣지 못했습니다", vec![explain(&error)], window, cx);
                    return;
                }
            };
            let names: Vec<String> = replaced
                .iter()
                .map(|&at| named(&taken.sources[at]))
                .collect();
            if names.iter().any(|name| taken.differs(&now, name)) {
                page.copy_in(taken, vec![(None, OnConflict::Ask)], window, cx);
                return;
            }
            let worlds: Vec<&str> = names
                .iter()
                .map(String::as_str)
                .filter(|name| {
                    now.iter()
                        .any(|entry| same_name(&entry.name, name) && entry.guard == Guard::Confirm)
                })
                .collect();
            if worlds_too || worlds.is_empty() {
                page.import_chosen(taken, &replaced, window, cx);
                return;
            }
            let title = format!("'{}' 월드를 바꿀까요?", worlds.join("', '"));
            let entity = cx.entity().downgrade();
            dialog(title)
                .text("있던 월드는 휴지통으로 갑니다.")
                .action("바꾸기", BtnStyle::Secondary, move |window, cx| {
                    let (taken, replaced) = (taken.clone(), replaced.clone());
                    let _ = entity.update(cx, |page, cx| {
                        page.check_and_replace(taken, replaced, true, window, cx);
                    });
                    true
                })
                .open(window, cx);
        };
        self.then(listed, done, window, cx);
    }

    fn import_chosen(
        &mut self,
        taken: Taken,
        replaced: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (replacing, keeping) = taken.split(replaced);
        let steps = vec![
            (Some(replacing), OnConflict::Replace),
            (Some(keeping), OnConflict::KeepBoth),
        ];
        self.copy_in(taken, steps, window, cx);
    }
}

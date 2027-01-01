//! What the user has chosen on the page for adding a server. It lives as long as
//! the app, so that nothing is lost when the page or the window is left.
//!
//! Nothing here waits: what takes time is asked of the [`Backend`] and filled in
//! when it comes.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::{Context, EventEmitter, Task};
use mcsm_core::{
    Error,
    import::{Folder, Found, ImportRequest, Seen},
    install::InstallRequest,
    jobs::JobView,
    model::{ArclightLoader, JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind},
    provider::{Build, default_build},
};

use crate::{
    backend::{Backend, ParentFolder},
    messages::{Notice, explain, kind_of},
    pages::memory::{ASSUMED_MEMORY, MEMORY_STEP, MIN_MEMORY, max_memory},
};

/// As many characters as a server's folder is named with.
pub const MAX_NAME: usize = 64;

pub const KINDS: [ServerKind; 9] = [
    ServerKind::Vanilla,
    ServerKind::Fabric,
    ServerKind::Forge,
    ServerKind::NeoForge,
    ServerKind::Quilt,
    ServerKind::Paper,
    ServerKind::Spigot,
    ServerKind::Purpur,
    ServerKind::Arclight,
];

pub const LOADERS: [ArclightLoader; 3] = [
    ArclightLoader::Forge,
    ArclightLoader::NeoForge,
    ArclightLoader::Fabric,
];

/// What sets a kind apart when one is chosen, in one line.
pub fn description(kind: ServerKind) -> &'static str {
    match kind {
        ServerKind::Vanilla => "모드와 플러그인을 쓸 수 없습니다",
        ServerKind::Fabric => "Fabric 모드를 씁니다",
        ServerKind::Forge => "Forge 모드를 씁니다",
        ServerKind::NeoForge => "NeoForge 모드를 씁니다",
        ServerKind::Quilt => "Quilt 모드와 대부분의 Fabric 모드를 씁니다",
        ServerKind::Paper => "플러그인을 씁니다",
        ServerKind::Spigot => "예전부터 쓰던 플러그인 서버입니다",
        ServerKind::Purpur => "Paper에 설정을 더한 서버입니다",
        ServerKind::Arclight => "모드와 플러그인을 함께 씁니다",
    }
}

/// The memory that is proposed: more for mods, never above half of the PC's,
/// in steps of 512 MB and at least 1 GB.
pub fn suggested_memory(total_mb: u32, kind: ServerKind) -> u32 {
    let wanted = match kind {
        ServerKind::Fabric
        | ServerKind::Forge
        | ServerKind::NeoForge
        | ServerKind::Quilt
        | ServerKind::Arclight => 6144,
        ServerKind::Vanilla | ServerKind::Paper | ServerKind::Spigot | ServerKind::Purpur => 4096,
    };
    let half = total_mb / 2 / MEMORY_STEP * MEMORY_STEP;
    wanted.min(half).max(MIN_MEMORY)
}

/// The minor and patch number of a release such as `1.20.4` or `1.21-pre1`.
fn old_release(game: &str) -> Option<(u32, u32)> {
    let release = game.split('-').next()?;
    let mut numbers = release.split('.');
    if numbers.next()? != "1" {
        return None;
    }
    let minor = numbers.next()?.parse().ok()?;
    let patch = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    Some((minor, patch))
}

/// The year and week of a weekly snapshot such as `24w14a`.
fn snapshot(game: &str) -> Option<(u32, u32)> {
    let (year, rest) = game.split_once('w')?;
    let week = rest.get(..2)?;
    Some((year.parse().ok()?, week.parse().ok()?))
}

/// The Java that Mojang asks for a game version, for the screen only: what is
/// downloaded goes by what the publisher says at that time.
pub fn java_for(game: &str) -> Option<u32> {
    if let Some(release) = old_release(game) {
        return Some(match release {
            (..=16, _) => 8,
            (17, _) => 16,
            (18 | 19, _) | (20, ..=4) => 17,
            _ => 21,
        });
    }
    if let Some(week) = snapshot(game) {
        return Some(match week {
            week if week >= (24, 14) => 21,
            week if week >= (21, 44) => 17,
            week if week >= (21, 19) => 16,
            _ => 8,
        });
    }
    let year: u32 = game.split(['.', '-']).next()?.parse().ok()?;
    (year >= 26).then_some(25)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    New,
    Existing,
}

/// The Java chosen for a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Java {
    pub choice: JavaChoice,
    /// The version of a Java of this PC.
    pub major: Option<u32>,
}

impl Default for Java {
    fn default() -> Java {
        Java {
            choice: JavaChoice::Auto,
            major: None,
        }
    }
}

/// A server that is to be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewServer {
    pub kind: ServerKind,
    /// Only for Arclight.
    pub loader: ArclightLoader,
    pub test_versions: bool,
    /// Kept once it was shown, so that a newer list does not move it.
    pub game: Option<String>,
    /// The list the user chose the version from. One that was only shown goes
    /// when the list no longer has it; a chosen one stays.
    chosen_from: Option<ListKey>,
    /// `None` takes the default of the version.
    pub build: Option<String>,
    pub name: String,
    /// `None` follows what is proposed for the kind.
    pub memory: Option<u32>,
    pub java: Java,
    /// `None` is the folder of the app's settings.
    pub parent: Option<PathBuf>,
}

impl Default for NewServer {
    fn default() -> NewServer {
        NewServer {
            kind: ServerKind::Paper,
            loader: ArclightLoader::Forge,
            test_versions: false,
            game: None,
            chosen_from: None,
            build: None,
            name: String::new(),
            memory: None,
            java: Java::default(),
            parent: None,
        }
    }
}

/// A server of a folder that was made without the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Existing {
    pub dir: PathBuf,
    /// What tells the folder that was looked into.
    seen: Seen,
    /// What its files said.
    pub found: Found,
    pub kind: Option<ServerKind>,
    pub loader: Option<ArclightLoader>,
    pub game: Option<String>,
    pub test_versions: bool,
    /// What can be started: what was found, and a jar the user picked.
    pub launches: Vec<LaunchSpec>,
    pub launch: Option<usize>,
    pub name: String,
    pub memory: Option<u32>,
    pub java: Java,
    chose_kind: bool,
    chose_launch: bool,
}

impl Existing {
    fn new(dir: PathBuf, seen: Seen, found: Found) -> Existing {
        let name = dir
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        Existing {
            kind: found.kind,
            loader: found.loader,
            game: found.game.clone(),
            test_versions: false,
            launches: found.launch.clone(),
            launch: (!found.launch.is_empty()).then_some(0),
            name,
            memory: None,
            java: Java::default(),
            chose_kind: false,
            chose_launch: false,
            dir,
            seen,
            found,
        }
    }

    /// Paper and Purpur up to 1.17 look alike: such a one was told by the name
    /// of a file or by what lies beside it.
    pub fn kind_unsure(&self) -> bool {
        let alike = matches!(self.kind, Some(ServerKind::Paper | ServerKind::Purpur));
        let old = self
            .found
            .game
            .as_deref()
            .is_none_or(|game| old_release(game).is_some_and(|(minor, _)| minor < 18));
        !self.chose_kind && self.kind == self.found.kind && alike && old
    }

    /// The first of several is only a guess.
    pub fn launch_unsure(&self) -> bool {
        !self.chose_launch && self.launches.len() > 1
    }

    /// Whether all that has to be said of it is.
    fn told(&self) -> bool {
        let loader = self.kind != Some(ServerKind::Arclight) || self.loader.is_some();
        self.kind.is_some() && loader && self.game.is_some() && self.launch.is_some()
    }
}

pub enum Look {
    Looking,
    Failed(Notice),
    /// The folder keeps what it was added with before.
    Saved(Box<(Seen, ServerConfig)>),
    Server(Box<Existing>),
}

/// The folder that was chosen to be added.
pub struct Chosen {
    pub dir: PathBuf,
    pub look: Look,
}

/// What a job was made of: the choices as they were when it was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Draft {
    New(NewServer),
    Existing(Box<Existing>),
}

/// What a job was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Request {
    Install(InstallRequest),
    Import(ImportRequest),
}

#[derive(Clone)]
struct Record {
    asked: Request,
    draft: Draft,
    /// The job has ended, so the same may be asked for again.
    over: bool,
}

type ListKey = (ServerKind, Option<ArclightLoader>);
type BuildKey = (ServerKind, Option<ArclightLoader>, String);

/// A folder was added to the list without a job.
pub struct Listed {
    pub id: String,
    /// The user is still where they asked for it.
    pub show: bool,
}

/// What a dialog of Windows or a question to a Java answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Java,
    Jar,
    Parent,
    Folder,
}

/// Taken when something is asked, to tell whether the answer still belongs to
/// what is on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    field: Field,
    turn: u64,
    mode: Mode,
    looked: u64,
    /// How often that form had started anew.
    reset: u64,
}

pub struct AddForm {
    backend: Rc<dyn Backend>,
    pub mode: Mode,
    pub new: NewServer,
    pub folder: Option<Chosen>,
    /// How many folders were looked into: only the latest one counts.
    looked: u64,
    /// How many times each field was asked or set: see [`Ticket`].
    turns: [u64; 4],
    /// How often each form, by [`Mode`], started anew: what was asked for it
    /// before does not count any more.
    resets: [u64; 2],
    /// How often the folder of a new server was chosen.
    parents: u64,
    /// The Java whose version is being asked.
    java_pending: Option<Ticket>,
    /// In MB, once Windows was asked.
    memory_total: Option<u32>,
    /// The folder that was looked at for new servers, by which check, and what
    /// it is like.
    parent_seen: Option<(PathBuf, u64, Option<ParentFolder>)>,
    parent_checks: u64,
    builds_asked: Option<BuildKey>,
    /// Why builds could not be read, by what was asked for.
    builds_failed: HashMap<BuildKey, Notice>,
    /// A chosen build that the list no longer has.
    pub dropped_build: Option<String>,
    /// Why the Java picked for each form, by [`Mode`], was not taken.
    java_errors: [Option<Notice>; 2],
    /// The jar that was picked is not in the folder.
    pub jar_outside: bool,
    /// [서버 만들기] was pressed, so a missing name is said.
    pub tried: bool,
    /// The folder, by `looked`, that is being listed again.
    relisting: Option<u64>,
    pub relist_failed: Option<Notice>,
    /// What was said of the folder when it was pressed for and could not be
    /// used for lack of rights, by mode.
    refused: [Option<Notice>; 2],
    /// The folder was another one than was shown, and was looked into anew.
    pub folder_changed: bool,
    /// A dialog of Windows did not open, for that form.
    picker_errors: [bool; 2],
    records: HashMap<u64, Record>,
    _catalog: Task<()>,
}

pub struct NewServerView {
    pub builds: Option<Vec<Build>>,
    pub build: Option<Build>,
    pub parent: Option<PathBuf>,
    pub default_parent: Option<PathBuf>,
    pub can_make: bool,
    pub request: Option<(InstallRequest, NewServer)>,
}

impl EventEmitter<Listed> for AddForm {}

impl AddForm {
    pub fn new(backend: Rc<dyn Backend>, cx: &mut Context<Self>) -> AddForm {
        let total = backend.memory_total();
        cx.spawn(async move |this, cx| {
            let total = total.await;
            let _ = this.update(cx, |form, cx| {
                form.memory_total = Some(if total == 0 { ASSUMED_MEMORY } else { total });
                cx.notify();
            });
        })
        .detach();
        let mut changes = backend.catalog_changed();
        let catalog = cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        AddForm {
            backend,
            mode: Mode::New,
            new: NewServer::default(),
            folder: None,
            looked: 0,
            turns: [0; 4],
            resets: [0; 2],
            parents: 0,
            java_pending: None,
            memory_total: None,
            parent_seen: None,
            parent_checks: 0,
            builds_asked: None,
            builds_failed: HashMap::new(),
            dropped_build: None,
            java_errors: [None, None],
            jar_outside: false,
            tried: false,
            relisting: None,
            relist_failed: None,
            refused: [None, None],
            folder_changed: false,
            picker_errors: [false; 2],
            records: HashMap::new(),
            _catalog: catalog,
        }
    }

    // What the page reads

    pub fn existing(&self) -> Option<&Existing> {
        match self.folder.as_ref()?.look {
            Look::Server(ref existing) => Some(existing),
            _ => None,
        }
    }

    fn existing_mut(&mut self) -> Option<&mut Existing> {
        match self.folder.as_mut()?.look {
            Look::Server(ref mut existing) => Some(existing),
            _ => None,
        }
    }

    pub fn kind(&self) -> Option<ServerKind> {
        match self.mode {
            Mode::New => Some(self.new.kind),
            Mode::Existing => self.existing()?.kind,
        }
    }

    pub fn loader(&self) -> Option<ArclightLoader> {
        if self.kind() != Some(ServerKind::Arclight) {
            return None;
        }
        match self.mode {
            Mode::New => Some(self.new.loader),
            Mode::Existing => self.existing()?.loader,
        }
    }

    pub fn game(&self) -> Option<&str> {
        match self.mode {
            Mode::New => self.new.game.as_deref(),
            Mode::Existing => self.existing()?.game.as_deref(),
        }
    }

    pub fn test_versions(&self) -> bool {
        match self.mode {
            Mode::New => self.new.test_versions,
            Mode::Existing => self.existing().is_some_and(|e| e.test_versions),
        }
    }

    pub fn name(&self) -> &str {
        match self.mode {
            Mode::New => &self.new.name,
            Mode::Existing => self.existing().map_or("", |e| &e.name),
        }
    }

    pub fn java(&self) -> Java {
        match self.mode {
            Mode::New => self.new.java.clone(),
            Mode::Existing => self.existing().map(|e| e.java.clone()).unwrap_or_default(),
        }
    }

    /// The versions to choose from: the releases, all if asked for, and always
    /// the chosen one.
    pub fn versions(&self) -> Vec<String> {
        // A folder of an unknown kind has a version all the same.
        let kind = self.kind().unwrap_or(ServerKind::Vanilla);
        let chosen = self.game();
        let mut versions: Vec<String> = self
            .backend
            .versions(kind, self.loader())
            .items
            .into_iter()
            .filter(|v| v.stable || self.test_versions() || Some(v.id.as_str()) == chosen)
            .map(|v| v.id)
            .collect();
        if let Some(chosen) = chosen
            && !versions.iter().any(|v| v == chosen)
        {
            versions.insert(0, chosen.to_string());
        }
        versions
    }

    /// When the list of versions was read, if it has any.
    pub fn list_read_at(&self) -> Option<std::time::SystemTime> {
        let list = self.backend.versions(self.kind()?, self.loader());
        (!list.items.is_empty()).then_some(list.fetched_at)
    }

    /// The builds of the chosen version. `None`: never read.
    pub fn builds(&self) -> Option<Vec<Build>> {
        let builds = self
            .backend
            .builds(self.kind()?, self.loader(), self.game()?);
        builds.map(|builds| builds.items)
    }

    /// Why the builds of the chosen version could not be read.
    pub fn builds_failed(&self) -> Option<&Notice> {
        self.builds_failed.get(&self.build_key()?)
    }

    /// Why the Java that was picked for the form at hand was not taken.
    pub fn java_error(&self) -> Option<&Notice> {
        self.java_errors[self.mode as usize].as_ref()
    }

    /// Whether a dialog of Windows did not open for the form at hand.
    pub fn picker_error(&self) -> bool {
        self.picker_errors[self.mode as usize]
    }

    fn build_key(&self) -> Option<BuildKey> {
        Some((self.kind()?, self.loader(), self.game()?.to_string()))
    }

    pub fn memory_total(&self) -> Option<u32> {
        self.memory_total
    }

    /// The memory the server would be given, once the PC's is known.
    pub fn memory(&self) -> Option<u32> {
        let total = self.memory_total?;
        let (chosen, kind) = match self.mode {
            Mode::New => (self.new.memory, self.new.kind),
            Mode::Existing => {
                let existing = self.existing()?;
                (
                    existing.memory,
                    existing.kind.unwrap_or(ServerKind::Vanilla),
                )
            }
        };
        Some(
            chosen
                .unwrap_or_else(|| suggested_memory(total, kind))
                .clamp(MIN_MEMORY, max_memory(total)),
        )
    }

    /// The Java the server is to run with, as far as the screen can tell. For
    /// a new one it goes by the version of the game, which the core decides for
    /// itself when it installs. For a folder it is only known for the file and
    /// version it was found with.
    pub fn java_needed(&self) -> Option<u32> {
        match self.mode {
            Mode::New => java_for(self.game()?),
            Mode::Existing => {
                let existing = self.existing()?;
                let chosen = existing.launch.and_then(|at| existing.launches.get(at));
                let found = &existing.found;
                let same = chosen == found.launch.first() && existing.game == found.game;
                found.java_major.filter(|_| same)
            }
        }
    }

    /// The version the chosen Java of this PC says and the one the server needs,
    /// if it is too old for that. No new server is made then. What a folder needs
    /// is only inferred, so there it is said and no more.
    pub fn java_too_old(&self) -> Option<(u32, u32)> {
        let java = self.java();
        let own = matches!(java.choice, JavaChoice::Custom { .. });
        java.major
            .zip(self.java_needed())
            .filter(|(has, needs)| own && has < needs)
    }

    /// Whether a chosen Java has not said its version yet.
    pub fn java_checking(&self) -> bool {
        self.java_pending
            .is_some_and(|ticket| ticket.mode == self.mode && self.holds(ticket))
    }

    /// Whether the chosen version is one the newest list does not have.
    pub fn version_gone(&self) -> bool {
        let (Mode::New, Some(game)) = (self.mode, self.new.game.as_ref()) else {
            return false;
        };
        let list = self.backend.versions(self.new.kind, self.loader()).items;
        !list.is_empty() && !list.iter().any(|v| &v.id == game)
    }

    pub fn relisting(&self) -> bool {
        self.relisting == Some(self.looked)
    }

    /// What is wrong with the name, if something is.
    pub fn name_error(&self) -> Option<&'static str> {
        let name = self.name().trim();
        if name.is_empty() {
            Some("이름을 적어 주세요.")
        } else if name.chars().count() > MAX_NAME {
            Some("이름은 64자까지 적을 수 있습니다.")
        } else {
            None
        }
    }

    /// What the folder for new servers is like, once it was looked at.
    pub fn parent_is(&self) -> Option<ParentFolder> {
        self.parent_seen.as_ref()?.2
    }

    /// Whether [서버 추가] can be pressed.
    pub fn can_add(&self) -> bool {
        self.existing().is_some_and(Existing::told)
            && self.name_error().is_none()
            && self.memory().is_some()
            && !self.java_checking()
    }

    /// The build row, parent row and Create button use the same reading.
    pub fn new_server_view(
        &self,
        builds: Option<Vec<Build>>,
        default_parent: Option<PathBuf>,
    ) -> NewServerView {
        let build = builds
            .as_deref()
            .filter(|list| !list.is_empty())
            .map(|list| {
                self.new
                    .build
                    .as_ref()
                    .and_then(|chosen| list.iter().find(|build| &build.id == chosen))
                    .unwrap_or_else(|| default_build(list))
                    .clone()
            });
        let parent = self.new.parent.clone().or_else(|| default_parent.clone());
        let can_make = self.game().is_some()
            && self.memory().is_some()
            && !builds.as_ref().is_some_and(Vec::is_empty)
            && !self.java_checking()
            && self.java_too_old().is_none();
        let request = if can_make {
            self.install_request(build.as_ref(), parent.clone())
        } else {
            None
        };
        NewServerView {
            builds,
            build,
            parent,
            default_parent,
            can_make,
            request,
        }
    }

    /// The new server as the screen shows it, and the choices it was made of.
    /// The EULA is not agreed to.
    fn install_request(
        &self,
        build: Option<&Build>,
        parent_dir: Option<PathBuf>,
    ) -> Option<(InstallRequest, NewServer)> {
        if self.mode != Mode::New || self.name_error().is_some() {
            return None;
        }
        let request = InstallRequest {
            name: self.new.name.trim().to_string(),
            kind: self.new.kind,
            loader: self.loader(),
            game: self.new.game.clone()?,
            // With no build on the screen, the core takes the newest.
            build: build
                .map(|shown| shown.id.clone())
                .or_else(|| self.new.build.clone()),
            memory_mb: self.memory()?,
            java: self.new.java.choice.clone(),
            parent_dir,
            eula_accepted: false,
        };
        Some((request, self.new.clone()))
    }

    /// The folder as chosen, and the choices it was made of. The EULA is not
    /// agreed to.
    pub fn import_request(&self) -> Option<(ImportRequest, Existing)> {
        if self.mode != Mode::Existing || !self.can_add() {
            return None;
        }
        let existing = self.existing()?;
        let found = &existing.found;
        let same = existing.kind == found.kind && existing.game == found.game;
        let request = ImportRequest {
            dir: existing.dir.clone(),
            name: existing.name.trim().to_string(),
            kind: existing.kind?,
            loader: self.loader(),
            game: existing.game.clone()?,
            build: found.build.clone().filter(|_| same),
            memory_mb: self.memory()?,
            java: existing.java.choice.clone(),
            launch: existing.launches.get(existing.launch?)?.clone(),
            eula_accepted: false,
            seen: existing.seen.clone(),
        };
        Some((request, existing.clone()))
    }

    // Keeping up with what is shown

    /// Fills in what is shown before the user chooses anything, and asks for
    /// what that needs. `default_parent` is where the settings make servers.
    pub fn sync(
        &mut self,
        default_parent: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Build>> {
        if self.mode != Mode::New {
            return None;
        }
        let key = (self.new.kind, self.loader());
        let list = self.backend.versions(key.0, key.1).items;
        let kept = self.new.game.as_ref();
        if kept.is_some_and(|game| list.iter().any(|v| &v.id == game)) {
            // Chosen, and this list has it too.
            self.new.chosen_from = self.new.chosen_from.map(|_| key);
        } else if kept.is_none() || self.new.chosen_from != Some(key) {
            let latest = list.iter().find(|v| v.stable).or_else(|| list.first());
            self.new.game = latest.map(|v| v.id.clone());
            self.new.chosen_from = None;
            self.new.build = None;
        }
        let builds = self.builds();
        if let Some(builds) = &builds
            && let Some(chosen) = &self.new.build
            && !builds.iter().any(|build| &build.id == chosen)
        {
            self.dropped_build = self.new.build.take();
        }
        self.ask_builds(cx);
        let parent = self.new.parent.as_deref().or(default_parent);
        if let Some(parent) = parent
            && self
                .parent_seen
                .as_ref()
                .is_none_or(|(of, ..)| of != parent)
        {
            self.look_at_parent(parent.to_path_buf(), cx);
        }
        builds
    }

    /// Reads the builds of the chosen version anew behind the screen.
    fn ask_builds(&mut self, cx: &mut Context<Self>) {
        let key = self.build_key();
        if key.is_none() || key == self.builds_asked {
            return;
        }
        self.builds_asked = key.clone();
        let Some(key) = key else {
            return;
        };
        self.builds_failed.remove(&key);
        let read = self.backend.refresh_builds(key.0, key.1, &key.2);
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |form, cx| {
                // Kept for what was asked, whatever is shown by now.
                match read {
                    Ok(()) => {
                        form.builds_failed.remove(&key);
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot read the builds");
                        form.builds_failed.insert(key, explain(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn look_at_parent(&mut self, parent: PathBuf, cx: &mut Context<Self>) {
        let looked = self.backend.check_parent(parent.clone());
        self.parent_checks += 1;
        let check = self.parent_checks;
        self.parent_seen = Some((parent, check, None));
        cx.spawn(async move |this, cx| {
            let is = looked.await;
            let _ = this.update(cx, |form, cx| {
                if let Some((_, of, seen)) = &mut form.parent_seen
                    && *of == check
                {
                    *seen = Some(is);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads the builds once more, after that did not work.
    pub fn retry_builds(&mut self, cx: &mut Context<Self>) {
        self.builds_asked = None;
        self.ask_builds(cx);
        cx.notify();
    }

    // What the user does

    /// Starts the choices at a server's own core, for the window that changes
    /// it: it stays chosen while the list it is in lacks it, as one the user
    /// chose. No build is chosen: the newest is taken.
    pub(crate) fn start_from(
        &mut self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
        cx: &mut Context<Self>,
    ) {
        self.new.kind = kind;
        if let Some(loader) = loader {
            self.new.loader = loader;
        }
        self.new.game = Some(game.to_string());
        self.new.chosen_from = Some((kind, self.loader()));
        cx.notify();
    }

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.tried = false;
        cx.notify();
    }

    pub fn set_kind(&mut self, kind: ServerKind, cx: &mut Context<Self>) {
        match self.mode {
            Mode::New => {
                self.new.kind = kind;
                self.new.build = None;
                self.dropped_build = None;
            }
            Mode::Existing => {
                if let Some(existing) = self.existing_mut() {
                    existing.kind = Some(kind);
                    existing.chose_kind = true;
                }
            }
        }
        cx.notify();
    }

    pub fn set_loader(&mut self, loader: ArclightLoader, cx: &mut Context<Self>) {
        match self.mode {
            Mode::New => {
                self.new.loader = loader;
                self.new.build = None;
                self.dropped_build = None;
            }
            Mode::Existing => {
                if let Some(existing) = self.existing_mut() {
                    existing.loader = Some(loader);
                }
            }
        }
        cx.notify();
    }

    pub fn set_game(&mut self, game: String, cx: &mut Context<Self>) {
        match self.mode {
            Mode::New => {
                self.new.chosen_from = Some((self.new.kind, self.loader()));
                self.new.game = Some(game);
                self.new.build = None;
                self.dropped_build = None;
            }
            Mode::Existing => {
                if let Some(existing) = self.existing_mut() {
                    existing.game = Some(game);
                }
            }
        }
        cx.notify();
    }

    pub fn set_build(&mut self, build: String, cx: &mut Context<Self>) {
        self.new.build = Some(build);
        self.dropped_build = None;
        cx.notify();
    }

    pub fn set_test_versions(&mut self, on: bool, cx: &mut Context<Self>) {
        match self.mode {
            Mode::New => self.new.test_versions = on,
            Mode::Existing => {
                if let Some(existing) = self.existing_mut() {
                    existing.test_versions = on;
                }
            }
        }
        cx.notify();
    }

    pub fn set_name(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.name() == name {
            return;
        }
        match self.mode {
            Mode::New => self.new.name = name.to_string(),
            Mode::Existing => {
                if let Some(existing) = self.existing_mut() {
                    existing.name = name.to_string();
                }
            }
        }
        cx.notify();
    }

    pub fn set_memory(&mut self, mb: u32, cx: &mut Context<Self>) {
        if self.memory() == Some(mb) {
            return;
        }
        match self.mode {
            Mode::New => self.new.memory = Some(mb),
            Mode::Existing => {
                if let Some(existing) = self.existing_mut() {
                    existing.memory = Some(mb);
                }
            }
        }
        cx.notify();
    }

    /// To be taken when something is asked whose answer comes later.
    pub fn ticket(&mut self, field: Field) -> Ticket {
        self.turns[field as usize] += 1;
        self.picker_errors[self.mode as usize] = false;
        Ticket {
            field,
            turn: self.turns[field as usize],
            mode: self.mode,
            looked: self.looked,
            reset: self.resets[self.mode as usize],
        }
    }

    /// Whether nothing else was asked or set since, the form has not started
    /// anew, and a folder's answer is still for the same folder.
    pub fn holds(&self, ticket: Ticket) -> bool {
        self.turns[ticket.field as usize] == ticket.turn
            && self.resets[ticket.mode as usize] == ticket.reset
            && (ticket.mode == Mode::New || ticket.looked == self.looked)
    }

    /// What was asked before is not for this field any more.
    fn settled(&mut self, field: Field) {
        self.turns[field as usize] += 1;
    }

    /// Whether the user has changed anything here by hand. The version that the
    /// form filled in by itself is not that.
    pub(crate) fn is_begun(&self) -> bool {
        let untouched = NewServer {
            game: self.new.game.clone(),
            ..NewServer::default()
        };
        self.new != untouched || self.folder.is_some()
    }

    /// Voids what is still under way for a form that starts anew, and what was
    /// said of it.
    fn reset(&mut self, mode: Mode) {
        self.resets[mode as usize] += 1;
        self.refused[mode as usize] = None;
        self.java_errors[mode as usize] = None;
        self.picker_errors[mode as usize] = false;
        match mode {
            Mode::New => self.dropped_build = None,
            Mode::Existing => {
                self.jar_outside = false;
                self.relist_failed = None;
                self.folder_changed = false;
            }
        }
    }

    pub fn set_java(&mut self, java: Java, cx: &mut Context<Self>) {
        self.settled(Field::Java);
        self.java_pending = None;
        self.java_errors[self.mode as usize] = None;
        self.give_java(self.mode, java);
        cx.notify();
    }

    fn give_java(&mut self, mode: Mode, java: Java) {
        match mode {
            Mode::New => self.new.java = java,
            Mode::Existing => {
                if let Some(existing) = self.existing_mut() {
                    existing.java = java;
                }
            }
        }
    }

    /// Takes a `java.exe` of this PC, once it has said its version.
    pub fn choose_java(&mut self, exe: PathBuf, ticket: Ticket, cx: &mut Context<Self>) {
        if !self.holds(ticket) {
            return;
        }
        let probed = self.backend.probe_java(exe.clone());
        self.java_pending = Some(ticket);
        self.java_errors[ticket.mode as usize] = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let major = probed.await;
            let _ = this.update(cx, |form, cx| {
                if form.java_pending != Some(ticket) {
                    return;
                }
                form.java_pending = None;
                cx.notify();
                if !form.holds(ticket) {
                    return;
                }
                match major {
                    Ok(major) => {
                        let java = Java {
                            choice: JavaChoice::Custom { path: exe },
                            major: Some(major),
                        };
                        form.give_java(ticket.mode, java);
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot use the chosen Java");
                        form.java_errors[ticket.mode as usize] = Some(explain(&error));
                    }
                }
            });
        })
        .detach();
    }

    /// Where the new server's folder is made. That of the settings, `default`,
    /// is not kept, so that a change of the settings still counts.
    pub fn set_parent(&mut self, parent: PathBuf, default: Option<&Path>, cx: &mut Context<Self>) {
        self.settled(Field::Parent);
        self.parents += 1;
        self.refused[Mode::New as usize] = None;
        self.new.parent = Some(parent).filter(|parent| Some(parent.as_path()) != default);
        // Looked at again also if it is the same: it may have changed.
        self.parent_seen = None;
        cx.notify();
    }

    /// Looks into a folder. One chosen later takes its place.
    pub fn choose_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.mode = Mode::Existing;
        self.look_into(dir, cx);
    }

    fn look_into(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.looked += 1;
        let looked = self.looked;
        let answer = self.backend.inspect_folder(dir.clone());
        self.folder = Some(Chosen {
            dir: dir.clone(),
            look: Look::Looking,
        });
        self.jar_outside = false;
        self.relist_failed = None;
        self.refused[Mode::Existing as usize] = None;
        self.folder_changed = false;
        self.picker_errors[Mode::Existing as usize] = false;
        self.java_errors[Mode::Existing as usize] = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |form, cx| {
                if looked != form.looked {
                    return;
                }
                let look = match answer {
                    Ok((seen, Folder::Saved(config))) => Look::Saved(Box::new((seen, config))),
                    Ok((seen, Folder::Server(found))) => {
                        Look::Server(Box::new(Existing::new(dir.clone(), seen, found)))
                    }
                    Err(error) => {
                        // Never its text, which holds the path.
                        tracing::warn!(kind = kind_of(&error), "cannot add a folder");
                        Look::Failed(explain(&error))
                    }
                };
                form.folder = Some(Chosen { dir, look });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_launch(&mut self, at: usize, cx: &mut Context<Self>) {
        self.settled(Field::Jar);
        if let Some(existing) = self.existing_mut() {
            existing.launch = Some(at);
            existing.chose_launch = true;
        }
        cx.notify();
    }

    /// A jar the user picked, which has to be in the folder.
    pub fn pick_jar(&mut self, file: &Path, cx: &mut Context<Self>) {
        let Some(existing) = self.existing_mut() else {
            return;
        };
        match below(&existing.dir, file) {
            Some(file) => {
                let jar = LaunchSpec::Jar { file };
                let at = existing.launches.iter().position(|l| *l == jar);
                let at = at.unwrap_or_else(|| {
                    existing.launches.push(jar);
                    existing.launches.len() - 1
                });
                existing.launch = Some(at);
                existing.chose_launch = true;
                self.jar_outside = false;
            }
            None => self.jar_outside = true,
        }
        cx.notify();
    }

    /// Which folder the form of `mode` is about: another number once another
    /// is chosen, or the form has started anew.
    pub(crate) fn choice(&self, mode: Mode) -> (u64, u64) {
        let chosen = match mode {
            Mode::New => self.parents,
            Mode::Existing => self.looked,
        };
        (self.resets[mode as usize], chosen)
    }

    /// Why the press for the folder of `mode` did nothing, if for lack of
    /// rights.
    pub(crate) fn refused(&self, mode: Mode) -> Option<&Notice> {
        self.refused[mode as usize].as_ref()
    }

    pub(crate) fn set_refused(
        &mut self,
        mode: Mode,
        refused: Option<Notice>,
        cx: &mut Context<Self>,
    ) {
        self.refused[mode as usize] = refused;
        cx.notify();
    }

    /// The folder that [다시 추가] is about, as it was shown, and the look it is
    /// of: the folder is being listed from now on. `None` if there is none to
    /// list or it is being listed already.
    pub(crate) fn begin_relist(&mut self, cx: &mut Context<Self>) -> Option<(PathBuf, Seen, u64)> {
        let chosen = self.folder.as_ref()?;
        let Look::Saved(saved) = &chosen.look else {
            return None;
        };
        if self.relisting() {
            return None;
        }
        let (dir, seen) = (chosen.dir.clone(), saved.0.clone());
        self.relisting = Some(self.looked);
        self.relist_failed = None;
        cx.notify();
        Some((dir, seen, self.looked))
    }

    /// What came of listing the folder `dir`, asked for at the look `looked`.
    pub(crate) fn relisted(
        &mut self,
        looked: u64,
        dir: PathBuf,
        listed: mcsm_core::Result<Server>,
        cx: &mut Context<Self>,
    ) {
        if self.relisting == Some(looked) {
            self.relisting = None;
        }
        // The user may have gone on to another folder.
        let still = self.looked == looked;
        match listed {
            Ok(server) => {
                let show = still && self.mode == Mode::Existing;
                if still {
                    self.folder = None;
                    self.reset(Mode::Existing);
                }
                cx.emit(Listed {
                    id: server.config.id,
                    show,
                });
            }
            // Pressed while Windows was asked about something else.
            Err(Error::Cancelled) => {}
            Err(error) => {
                tracing::warn!(kind = kind_of(&error), "cannot list a folder again");
                let changed = matches!(error, Error::Changed { .. } | Error::ChangedOnDisk(_));
                if still && changed {
                    self.look_into(dir, cx);
                    self.folder_changed = true;
                } else if still {
                    self.relist_failed = Some(explain(&error));
                }
            }
        }
        cx.notify();
    }

    /// A dialog of Windows did not open.
    pub fn picker_failed(&mut self, ticket: Ticket, cx: &mut Context<Self>) {
        if self.holds(ticket) {
            self.picker_errors[ticket.mode as usize] = true;
            cx.notify();
        }
    }

    // Jobs

    /// The job that does this already, so that one press makes one.
    fn under_way(&self, asked: &Request) -> Option<u64> {
        let mut records = self.records.iter();
        records
            .find(|(_, record)| !record.over && record.asked == *asked)
            .map(|(id, _)| *id)
    }

    fn keep(&mut self, id: u64, asked: Request, draft: Draft) {
        let record = Record {
            asked,
            draft,
            over: false,
        };
        self.records.insert(id, record);
    }

    /// Makes the server, and remembers what it was made of.
    pub fn install(
        &mut self,
        request: InstallRequest,
        draft: NewServer,
        cx: &mut Context<Self>,
    ) -> u64 {
        let asked = Request::Install(request.clone());
        if let Some(id) = self.under_way(&asked) {
            return id;
        }
        let id = self.backend.install(request);
        self.keep(id, asked, Draft::New(draft));
        self.tried = false;
        cx.notify();
        id
    }

    /// Adds the folder, and remembers what it was added with.
    pub fn add(&mut self, request: ImportRequest, draft: Existing, cx: &mut Context<Self>) -> u64 {
        let asked = Request::Import(request.clone());
        if let Some(id) = self.under_way(&asked) {
            return id;
        }
        let id = self.backend.import(request);
        self.keep(id, asked, Draft::Existing(Box::new(draft)));
        cx.notify();
        id
    }

    /// A job has ended, however it did.
    pub fn ended(&mut self, job: u64) {
        if let Some(record) = self.records.get_mut(&job) {
            record.over = true;
        }
    }

    /// A job made its server: what made it is not offered again, unless it was
    /// changed since.
    pub fn made(&mut self, job: u64, cx: &mut Context<Self>) {
        match self.records.remove(&job).map(|record| record.draft) {
            Some(Draft::New(made)) if made == self.new => {
                self.new = NewServer::default();
                self.reset(Mode::New);
            }
            Some(Draft::Existing(added)) if self.existing() == Some(&added) => {
                self.folder = None;
                self.reset(Mode::Existing);
            }
            _ => return,
        }
        self.builds_asked = None;
        cx.notify();
    }

    /// A job was started once more, with what it had.
    pub fn retried(&mut self, job: u64, again: u64) {
        if let Some(record) = self.records.remove(&job) {
            self.records.insert(
                again,
                Record {
                    over: false,
                    ..record
                },
            );
        }
    }

    /// Takes the list of jobs as it was read after all these were made: what a
    /// job that is not on it was made of is not needed any more, whether or not
    /// the page ever saw that job.
    pub fn keep_only(&mut self, listed: &[JobView]) {
        self.records
            .retain(|id, _| listed.iter().any(|job| job.id == *id));
    }

    /// The kind of server a job makes or adds.
    pub fn job_kind(&self, job: u64) -> Option<ServerKind> {
        match &self.records.get(&job)?.draft {
            Draft::New(new) => Some(new.kind),
            Draft::Existing(existing) => existing.kind,
        }
    }

    /// Whether the job adds a folder that is there.
    pub fn adds_folder(&self, job: u64) -> bool {
        let record = self.records.get(&job);
        record.is_some_and(|record| matches!(record.draft, Draft::Existing(_)))
    }

    pub fn can_restore(&self, job: u64) -> bool {
        self.records.contains_key(&job)
    }

    /// Fills the page with what a job was made of.
    pub fn restore(&mut self, job: u64, cx: &mut Context<Self>) {
        let Some(record) = self.records.get(&job).cloned() else {
            return;
        };
        match record.draft {
            Draft::New(mut new) => {
                // The build and the folder of the request, as if the user had
                // chosen them: what was left open then may be another by now.
                if let Request::Install(asked) = record.asked {
                    new.build = asked.build;
                    new.parent = asked.parent_dir;
                    new.chosen_from = Some((asked.kind, asked.loader));
                }
                self.reset(Mode::New);
                self.mode = Mode::New;
                self.new = new;
            }
            Draft::Existing(existing) => {
                self.reset(Mode::Existing);
                self.mode = Mode::Existing;
                // What is being looked at does not take its place any more.
                self.looked += 1;
                self.folder = Some(Chosen {
                    dir: existing.dir.clone(),
                    look: Look::Server(existing),
                });
            }
        }
        self.tried = false;
        cx.notify();
    }
}

/// `file` as the launch of a server in `dir` names it, if it is a jar in it.
fn below(dir: &Path, file: &Path) -> Option<String> {
    let jar = file
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"));
    let mut rest = file.components();
    for part in dir.components() {
        let same = rest.next()?.as_os_str().to_string_lossy().to_lowercase();
        if same != part.as_os_str().to_string_lossy().to_lowercase() {
            return None;
        }
    }
    let rest: Vec<_> = rest
        .map(|part| match part {
            std::path::Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (jar && !rest.is_empty()).then(|| rest.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_goes_by_the_game_version() {
        for (game, java) in [
            ("1.12.2", 8),
            ("1.16.5", 8),
            ("1.17.1", 16),
            ("1.18", 17),
            ("1.20.4", 17),
            ("1.20.5", 21),
            ("1.21.11", 21),
            ("1.21-pre1", 21),
            ("26.4.1", 25),
            ("26.4-rc-2", 25),
            ("21w19a", 16),
            ("24w14a", 21),
            ("20w45a", 8),
        ] {
            assert_eq!(java_for(game), Some(java), "{game}");
        }
        assert_eq!(java_for("b1.7.3"), None);
    }

    #[test]
    fn a_jar_has_to_be_in_the_folder() {
        let dir = Path::new(r"C:\servers\old");
        let at = |file: &str| below(dir, Path::new(file));
        assert_eq!(at(r"C:\servers\old\a.jar").as_deref(), Some("a.jar"));
        assert_eq!(
            at(r"c:\Servers\OLD\bin\a.JAR").as_deref(),
            Some("bin/a.JAR")
        );
        assert_eq!(at(r"C:\servers\older\a.jar"), None);
        assert_eq!(at(r"C:\servers\a.jar"), None);
        assert_eq!(at(r"C:\servers\old\a.txt"), None);
        assert_eq!(at(r"C:\servers\old\..\a.jar"), None);
    }
}

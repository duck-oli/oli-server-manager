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
    import::{Folder, Found, ImportRequest},
    install::InstallRequest,
    model::{ArclightLoader, JavaChoice, LaunchSpec, ServerConfig, ServerKind},
    provider::{Build, default_build},
};

use crate::{
    backend::{Backend, ParentFolder},
    messages::{Notice, explain, kind_of},
};

/// As many characters as a server's folder is named with.
pub const MAX_NAME: usize = 64;
/// The steps the memory goes in, and the least a server gets.
pub const MEMORY_STEP: u32 = 512;
pub const MIN_MEMORY: u32 = 1024;
/// What is left for Windows and everything else.
const KEPT_FOR_WINDOWS: u32 = 2048;
/// Taken where Windows does not say how much memory there is.
const ASSUMED_MEMORY: u32 = 8192;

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

/// One line in plain words about a kind.
pub fn description(kind: ServerKind) -> &'static str {
    match kind {
        ServerKind::Vanilla => "Mojang의 기본 서버입니다. 모드와 플러그인은 쓸 수 없습니다",
        ServerKind::Fabric => "가벼운 모드 서버입니다",
        ServerKind::Forge => "오래되었고 모드가 가장 많은 서버입니다",
        ServerKind::NeoForge => "Forge에서 갈라져 나온 새 모드 서버입니다",
        ServerKind::Quilt => "Fabric 모드를 대부분 쓸 수 있는 모드 서버입니다",
        ServerKind::Paper => "플러그인을 쓸 수 있고 가볍습니다",
        ServerKind::Spigot => "예전부터 쓰던 플러그인 서버입니다",
        ServerKind::Purpur => "Paper에 바꿀 수 있는 설정을 더한 서버입니다",
        ServerKind::Arclight => "모드와 플러그인을 함께 쓸 수 있습니다",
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

/// The most a server can be given of a PC with `total_mb`.
pub fn max_memory(total_mb: u32) -> u32 {
    let left = total_mb.saturating_sub(KEPT_FOR_WINDOWS);
    (left / MEMORY_STEP * MEMORY_STEP).max(MIN_MEMORY)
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
    fn new(dir: PathBuf, found: Found) -> Existing {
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
    Saved(Box<ServerConfig>),
    Server(Box<Existing>),
}

/// The folder that was chosen to be added.
pub struct Chosen {
    pub dir: PathBuf,
    pub look: Look,
}

/// What a job was made of.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Record {
    New(NewServer),
    Existing(Box<Existing>),
}

type BuildKey = (ServerKind, Option<ArclightLoader>, String);

/// A folder was added to the list without a job.
pub struct Listed(pub String);

pub struct AddForm {
    backend: Rc<dyn Backend>,
    pub mode: Mode,
    pub new: NewServer,
    pub folder: Option<Chosen>,
    /// How many folders were chosen: only the latest one counts.
    looked: u64,
    /// In MB, once Windows was asked.
    memory_total: Option<u32>,
    /// The folder that was looked at for new servers, and what it is like.
    parent_seen: Option<(PathBuf, Option<ParentFolder>)>,
    builds_asked: Option<BuildKey>,
    builds_failed: Option<(BuildKey, Notice)>,
    /// A chosen build that the list no longer has.
    pub dropped_build: Option<String>,
    pub java_error: Option<Notice>,
    /// The jar that was picked is not in the folder.
    pub jar_outside: bool,
    /// [서버 만들기] was pressed, so a missing name is said.
    pub tried: bool,
    pub relisting: bool,
    pub relist_failed: Option<Notice>,
    records: HashMap<u64, Record>,
    _catalog: Task<()>,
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
            memory_total: None,
            parent_seen: None,
            builds_asked: None,
            builds_failed: None,
            dropped_build: None,
            java_error: None,
            jar_outside: false,
            tried: false,
            relisting: false,
            relist_failed: None,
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

    /// The build that would be made: the chosen one or the default.
    pub fn build(&self) -> Option<Build> {
        let builds = self.builds()?;
        let chosen = self.new.build.as_ref();
        chosen
            .and_then(|chosen| builds.iter().find(|build| &build.id == chosen))
            .or_else(|| (!builds.is_empty()).then(|| default_build(&builds)))
            .cloned()
    }

    /// Why the builds of the chosen version could not be read.
    pub fn builds_failed(&self) -> Option<&Notice> {
        let (key, why) = self.builds_failed.as_ref()?;
        (self.build_key().as_ref() == Some(key)).then_some(why)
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

    /// The Java the chosen version asks for.
    pub fn java_needed(&self) -> Option<u32> {
        let found = self.existing().filter(|_| self.mode == Mode::Existing);
        if let Some(found) = found.map(|existing| &existing.found)
            && found.game.as_deref() == self.game()
            && found.java_major.is_some()
        {
            return found.java_major;
        }
        java_for(self.game()?)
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
        self.parent_seen.as_ref()?.1
    }

    /// Whether the chosen version has nothing that can be installed.
    pub fn nothing_to_build(&self) -> bool {
        self.builds().is_some_and(|builds| builds.is_empty())
    }

    /// Whether [서버 만들기] can be pressed. A name that will not do is said
    /// when it is.
    pub fn can_make(&self) -> bool {
        self.game().is_some() && self.memory().is_some() && !self.nothing_to_build()
    }

    /// Whether [서버 추가] can be pressed.
    pub fn can_add(&self) -> bool {
        self.existing().is_some_and(Existing::told)
            && self.name_error().is_none()
            && self.memory().is_some()
    }

    /// The new server as chosen. The EULA is not agreed to.
    pub fn install_request(&self) -> Option<InstallRequest> {
        if self.mode != Mode::New || !self.can_make() || self.name_error().is_some() {
            return None;
        }
        Some(InstallRequest {
            name: self.new.name.trim().to_string(),
            kind: self.new.kind,
            loader: self.loader(),
            game: self.new.game.clone()?,
            build: self.new.build.clone(),
            memory_mb: self.memory()?,
            java: self.new.java.choice.clone(),
            parent_dir: self.new.parent.clone(),
            eula_accepted: false,
        })
    }

    /// The folder as chosen. The EULA is not agreed to.
    pub fn import_request(&self) -> Option<ImportRequest> {
        if self.mode != Mode::Existing || !self.can_add() {
            return None;
        }
        let existing = self.existing()?;
        let found = &existing.found;
        let same = existing.kind == found.kind && existing.game == found.game;
        Some(ImportRequest {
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
        })
    }

    // Keeping up with what is shown

    /// Fills in what is shown before the user chooses anything, and asks for
    /// what that needs. `default_parent` is where the settings make servers.
    pub fn sync(&mut self, default_parent: Option<&Path>, cx: &mut Context<Self>) {
        if self.mode != Mode::New {
            return;
        }
        let list = self.backend.versions(self.new.kind, self.loader()).items;
        let kept = self.new.game.as_ref();
        if !kept.is_some_and(|game| list.iter().any(|v| &v.id == game)) {
            let latest = list.iter().find(|v| v.stable).or_else(|| list.first());
            self.new.game = latest.map(|v| v.id.clone());
            self.new.build = None;
        }
        if let Some(builds) = self.builds()
            && let Some(chosen) = &self.new.build
            && !builds.iter().any(|build| &build.id == chosen)
        {
            self.dropped_build = self.new.build.take();
        }
        self.ask_builds(cx);
        let parent = self.new.parent.as_deref().or(default_parent);
        if let Some(parent) = parent
            && self.parent_seen.as_ref().is_none_or(|(of, _)| of != parent)
        {
            self.look_at_parent(parent.to_path_buf(), cx);
        }
    }

    /// Reads the builds of the chosen version anew behind the screen.
    fn ask_builds(&mut self, cx: &mut Context<Self>) {
        let key = self.build_key();
        if key.is_none() || key == self.builds_asked {
            return;
        }
        self.builds_asked = key.clone();
        self.builds_failed = None;
        let Some(key) = key else {
            return;
        };
        let read = self.backend.refresh_builds(key.0, key.1, &key.2);
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |form, cx| {
                if let Err(error) = read {
                    tracing::warn!(kind = kind_of(&error), "cannot read the builds");
                    form.builds_failed = Some((key, explain(&error)));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn look_at_parent(&mut self, parent: PathBuf, cx: &mut Context<Self>) {
        let looked = self.backend.check_parent(parent.clone());
        self.parent_seen = Some((parent.clone(), None));
        cx.spawn(async move |this, cx| {
            let is = looked.await;
            let _ = this.update(cx, |form, cx| {
                if let Some((of, seen)) = &mut form.parent_seen
                    && *of == parent
                {
                    *seen = Some(is);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // What the user does

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.tried = false;
        self.java_error = None;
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

    pub fn set_java(&mut self, java: Java, cx: &mut Context<Self>) {
        self.java_error = None;
        match self.mode {
            Mode::New => self.new.java = java,
            Mode::Existing => {
                if let Some(existing) = self.existing_mut() {
                    existing.java = java;
                }
            }
        }
        cx.notify();
    }

    /// Takes a `java.exe` of this PC, once it has said its version.
    pub fn choose_java(&mut self, exe: PathBuf, cx: &mut Context<Self>) {
        let mode = self.mode;
        let probed = self.backend.probe_java(exe.clone());
        cx.spawn(async move |this, cx| {
            let major = probed.await;
            let _ = this.update(cx, |form, cx| {
                if form.mode != mode {
                    return;
                }
                match major {
                    Ok(major) => {
                        let java = Java {
                            choice: JavaChoice::Custom { path: exe },
                            major: Some(major),
                        };
                        form.set_java(java, cx);
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot use the chosen Java");
                        form.java_error = Some(explain(&error));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Where the new server's folder is made. That of the settings, `default`,
    /// is not kept, so that a change of the settings still counts.
    pub fn set_parent(&mut self, parent: PathBuf, default: Option<&Path>, cx: &mut Context<Self>) {
        self.new.parent = Some(parent).filter(|parent| Some(parent.as_path()) != default);
        // Looked at again also if it is the same: it may have changed.
        self.parent_seen = None;
        cx.notify();
    }

    /// Looks into a folder. One chosen later takes its place.
    pub fn choose_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.mode = Mode::Existing;
        self.looked += 1;
        let looked = self.looked;
        let answer = self.backend.inspect_folder(dir.clone());
        self.folder = Some(Chosen {
            dir: dir.clone(),
            look: Look::Looking,
        });
        self.jar_outside = false;
        self.relist_failed = None;
        self.java_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |form, cx| {
                if looked != form.looked {
                    return;
                }
                let look = match answer {
                    Ok(Folder::Saved(config)) => Look::Saved(Box::new(config)),
                    Ok(Folder::Server(found)) => {
                        Look::Server(Box::new(Existing::new(dir.clone(), found)))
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

    /// Lists a folder that keeps what it was added with before.
    pub fn relist(&mut self, cx: &mut Context<Self>) {
        let Some(chosen) = &self.folder else {
            return;
        };
        if self.relisting || !matches!(chosen.look, Look::Saved(_)) {
            return;
        }
        let dir = chosen.dir.clone();
        let listed = self.backend.relist(dir.clone());
        self.relisting = true;
        self.relist_failed = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let listed = listed.await;
            let _ = this.update(cx, |form, cx| {
                form.relisting = false;
                match listed {
                    Ok(server) => {
                        if form.folder.as_ref().is_some_and(|c| c.dir == dir) {
                            form.folder = None;
                        }
                        cx.emit(Listed(server.config.id));
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot list a folder again");
                        form.relist_failed = Some(explain(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // Jobs

    /// Makes the server, and remembers what it was made of.
    pub fn install(&mut self, request: InstallRequest, cx: &mut Context<Self>) -> u64 {
        let id = self.backend.install(request);
        self.records.insert(id, Record::New(self.new.clone()));
        self.tried = false;
        cx.notify();
        id
    }

    /// Adds the folder, and remembers what it was added with.
    pub fn add(&mut self, request: ImportRequest, cx: &mut Context<Self>) -> u64 {
        let existing = self.existing().cloned();
        let id = self.backend.import(request);
        if let Some(existing) = existing {
            self.records
                .insert(id, Record::Existing(Box::new(existing)));
        }
        cx.notify();
        id
    }

    /// A job made its server: what made it is not offered again, unless it was
    /// changed since.
    pub fn made(&mut self, job: u64, cx: &mut Context<Self>) {
        match self.records.remove(&job) {
            Some(Record::New(made)) if made == self.new => self.new = NewServer::default(),
            Some(Record::Existing(added)) if self.existing() == Some(&added) => {
                self.folder = None;
            }
            _ => return,
        }
        self.builds_asked = None;
        cx.notify();
    }

    /// A job was started once more, with what it had.
    pub fn retried(&mut self, job: u64, again: u64) {
        if let Some(record) = self.records.get(&job).cloned() {
            self.records.insert(again, record);
        }
    }

    /// The kind of server a job makes or adds.
    pub fn job_kind(&self, job: u64) -> Option<ServerKind> {
        match self.records.get(&job)? {
            Record::New(new) => Some(new.kind),
            Record::Existing(existing) => existing.kind,
        }
    }

    /// Whether the job adds a folder that is there.
    pub fn adds_folder(&self, job: u64) -> bool {
        matches!(self.records.get(&job), Some(Record::Existing(_)))
    }

    pub fn can_restore(&self, job: u64) -> bool {
        self.records.contains_key(&job)
    }

    /// Fills the page with what a job was made of.
    pub fn restore(&mut self, job: u64, cx: &mut Context<Self>) {
        match self.records.get(&job).cloned() {
            Some(Record::New(new)) => {
                self.mode = Mode::New;
                self.new = new;
            }
            Some(Record::Existing(existing)) => {
                self.mode = Mode::Existing;
                // What is being looked at does not take its place any more.
                self.looked += 1;
                self.folder = Some(Chosen {
                    dir: existing.dir.clone(),
                    look: Look::Server(existing),
                });
            }
            None => return,
        }
        self.tried = false;
        self.dropped_build = None;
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

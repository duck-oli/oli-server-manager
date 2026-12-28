//! The modpacks, between the screens and the backend: what is chosen for a
//! server that is to be made of one, and what is known and done of the pack of
//! each listed server. Both live as long as the app, so that nothing is lost
//! when a page is left.

use std::{collections::HashMap, path::PathBuf, rc::Rc};

use gpui_kit::{AppContext as _, Context, Entity, Task};
use mcsm_core::{
    Error,
    content::modrinth::{Channel, Found, Query, Sort, Version, What},
    model::{ArclightLoader, JavaChoice, ServerKind},
    packs::{Pack, PackAbout, PackChanged, PackRequest, PackUndo, Read, Source, memory_for},
};

use super::{AppModel, Page};
use crate::{
    backend::Backend,
    messages::{Notice, explain, kind_of},
    pages::{
        add_server::{MAX_NAME, suggested_memory},
        memory::{ASSUMED_MEMORY, MEMORY_STEP, MIN_MEMORY, max_memory},
        object,
    },
};

/// What `--demo` shows of the modpacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackDemo {
    /// "모드팩" of the page for adding a server.
    Find,
    /// The first pack that is found is chosen there.
    Form,
    /// What is in the pack of a server is listed.
    Open,
    /// The question of its update is up.
    Update,
    /// It was updated, and the window of what was replaced is up.
    Settings,
}

/// What a pack that was chosen turned out to be.
pub(crate) enum Look {
    Looking,
    Failed(Notice),
    /// A pack of CurseForge that names its mods by numbers.
    NoMods,
    /// What it is, and whether the user says what server it is for.
    Read(Box<Pack>, bool),
}

/// A pack that a server is to be made of.
pub(crate) struct Chosen {
    /// What Modrinth calls it, or the name of the file without its ending.
    pub(crate) title: String,
    /// Modrinth's project, for one that was found.
    project: Option<String>,
    /// The file, for one of the user's own.
    file: Option<PathBuf>,
    /// The versions of Modrinth's, newest first.
    pub(crate) versions: Vec<Version>,
    /// Which of them is chosen.
    pub(crate) version: Option<usize>,
    pub(crate) look: Look,
    /// `None` until the user typed one: then the pack's own name.
    name: Option<String>,
    memory: Option<u32>,
    /// For a pack that does not say what it is for.
    kind: Option<ServerKind>,
    game: Option<String>,
    loader: ArclightLoader,
}

impl Chosen {
    /// `None` for a file of the user's own.
    pub(crate) fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }
}

/// The loader and the game a search was narrowed to: by these the version is
/// taken that a result shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Narrow {
    pub(crate) loaders: Vec<String>,
    pub(crate) game: Option<String>,
}

pub(crate) struct PackForm {
    backend: Rc<dyn Backend>,
    /// "모드팩" is the way of adding a server that is in front.
    front: bool,
    chosen: Option<Chosen>,
    /// The number of the latest pack or version that was chosen: an answer to
    /// an earlier one is dropped.
    asked: u64,
    /// What is under way for the latest one. Dropping it gives it up.
    looking: Option<Task<()>>,
    /// The job of the server that is being made of the chosen pack.
    job: Option<u64>,
    /// In MB, once Windows was asked.
    memory_total: Option<u32>,
    _catalog: Task<()>,
}

/// The kinds that a server can be of for what the pack brings.
pub(crate) fn kinds_for(pack: &Pack) -> Vec<ServerKind> {
    use mcsm_core::content::{Tab, tabs};
    let places = || {
        pack.downloads
            .iter()
            .map(|one| &one.at)
            .chain(pack.inside.iter().map(|one| &one.at))
    };
    let brings = |folder: &str| {
        places().any(|at| {
            let below = at
                .strip_prefix(folder)
                .and_then(|rest| rest.strip_prefix('/'));
            below.is_some_and(|name| !name.contains('/') && name.ends_with(".jar"))
        })
    };
    let (mods, plugins) = (brings("mods"), brings("plugins"));
    crate::pages::add_server::KINDS
        .into_iter()
        .filter(|kind| {
            let tabs = tabs(*kind);
            (!mods || tabs.contains(&Tab::Mods)) && (!plugins || tabs.contains(&Tab::Plugins))
        })
        .collect()
}

/// What each version of a pack is called: its number, and where two have one
/// number, what each is for.
pub(crate) fn numbers(versions: &[Version]) -> Vec<String> {
    versions
        .iter()
        .map(|version| {
            let twice = versions
                .iter()
                .filter(|v| v.number == version.number)
                .count()
                > 1;
            match (twice, version.loaders.first(), version.games.last()) {
                (true, Some(loader), Some(game)) => {
                    let loader = match loader.as_str() {
                        "fabric" => "Fabric",
                        "forge" => "Forge",
                        "neoforge" => "NeoForge",
                        "quilt" => "Quilt",
                        other => other,
                    };
                    format!("{} ({loader} {game})", version.number)
                }
                _ => version.number.clone(),
            }
        })
        .collect()
}

/// The place among the versions that is taken to begin with: the newest
/// release that fits what was searched for, else the newest release, else the
/// newest.
fn first_of(versions: &[Version], narrow: &Narrow) -> Option<usize> {
    let release = |version: &Version| version.channel == Channel::Release;
    let fits = |version: &Version| {
        narrow
            .game
            .as_ref()
            .is_none_or(|game| version.games.contains(game))
            && (narrow.loaders.is_empty()
                || version.loaders.iter().any(|l| narrow.loaders.contains(l)))
    };
    let found = versions
        .iter()
        .position(|version| release(version) && fits(version))
        .or_else(|| versions.iter().position(release));
    found.or_else(|| (!versions.is_empty()).then_some(0))
}

impl PackForm {
    pub(crate) fn new(backend: Rc<dyn Backend>, cx: &mut Context<Self>) -> PackForm {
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
        PackForm {
            backend,
            front: false,
            chosen: None,
            asked: 0,
            looking: None,
            job: None,
            memory_total: None,
            _catalog: catalog,
        }
    }

    pub(crate) fn is_front(&self) -> bool {
        self.front
    }

    pub(crate) fn set_front(&mut self, front: bool, cx: &mut Context<Self>) {
        if self.front != front {
            self.front = front;
            cx.notify();
        }
    }

    pub(crate) fn chosen(&self) -> Option<&Chosen> {
        self.chosen.as_ref()
    }

    pub(crate) fn memory_total(&self) -> Option<u32> {
        self.memory_total
    }

    /// Back to finding.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        self.looking = None;
        self.chosen = None;
        cx.notify();
    }

    /// The server of the job `id` was made: the choice is done with.
    pub(crate) fn made(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.job == Some(id) {
            self.job = None;
            self.leave(cx);
        }
    }

    /// Whether the job `id` is making a server of the chosen pack.
    pub(crate) fn makes(&self, id: u64) -> bool {
        self.job == Some(id)
    }

    pub(super) fn retried(&mut self, id: u64, again: u64) {
        if self.makes(id) {
            self.job = Some(again);
        }
    }

    fn begin(&mut self, title: String, project: Option<String>, file: Option<PathBuf>) -> u64 {
        self.asked += 1;
        self.looking = None;
        self.job = None;
        self.chosen = Some(Chosen {
            title,
            project,
            file,
            versions: Vec::new(),
            version: None,
            look: Look::Looking,
            name: None,
            memory: None,
            kind: None,
            game: None,
            loader: ArclightLoader::Forge,
        });
        self.asked
    }

    /// Takes a result of a search: its versions are asked for, and what the
    /// first of them is.
    pub(crate) fn choose_found(&mut self, hit: &Found, narrow: Narrow, cx: &mut Context<Self>) {
        let project = hit.project.clone();
        let asked = self.begin(hit.title.clone(), Some(project.clone()), None);
        let listed = self.backend.modpack_versions(&project);
        self.looking = Some(cx.spawn(async move |this, cx| {
            let listed = listed.await;
            let _ = this.update(cx, |form, cx| {
                if form.asked != asked {
                    return;
                }
                let Some(chosen) = &mut form.chosen else {
                    return;
                };
                match listed {
                    Ok(versions) => {
                        let first = first_of(&versions, &narrow);
                        chosen.versions = versions;
                        match first {
                            Some(at) => form.choose_version(at, cx),
                            // Nothing of it can be made into a server.
                            None => chosen.look = Look::Failed(explain(&Error::BadPack)),
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            kind = kind_of(&error),
                            "cannot list the versions of a pack"
                        );
                        chosen.look = Look::Failed(explain(&error));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn choose_version(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(chosen) = &mut self.chosen else {
            return;
        };
        let (Some(project), Some(version)) = (chosen.project.clone(), chosen.versions.get(at))
        else {
            return;
        };
        let version = version.clone();
        chosen.version = Some(at);
        chosen.look = Look::Looking;
        self.asked += 1;
        self.look(Source::Modrinth { project, version }, cx);
    }

    /// Takes a file of the user's own.
    pub(crate) fn choose_file(&mut self, file: PathBuf, cx: &mut Context<Self>) {
        let title = file
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.begin(title, None, Some(file.clone()));
        self.look(Source::File(file), cx);
    }

    fn look(&mut self, source: Source, cx: &mut Context<Self>) {
        let asked = self.asked;
        let found = self.backend.look_at_pack(source);
        self.looking = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |form, cx| {
                if form.asked != asked {
                    return;
                }
                form.took(found, cx);
            });
        }));
        cx.notify();
    }

    fn took(&mut self, found: mcsm_core::Result<Read>, cx: &mut Context<Self>) {
        let Some(chosen) = &mut self.chosen else {
            return;
        };
        chosen.look = match found {
            Ok(Read::Pack(pack)) => Look::Read(Box::new(pack), false),
            Ok(Read::AskKind(pack)) => {
                let kinds = kinds_for(&pack);
                let mut kind = Some(pack.kind).filter(|kind| kinds.contains(kind));
                let mut game = Some(pack.game.clone()).filter(|game| !game.is_empty());
                // NeoForge has nothing for 1.20.1: Forge is what comes nearest.
                if kind == Some(ServerKind::NeoForge) && game.as_deref() == Some("1.20.1") {
                    kind = Some(ServerKind::Forge).filter(|kind| kinds.contains(kind));
                }
                // Arclight takes the loader that the pack's mods are for.
                chosen.loader = match pack.kind {
                    ServerKind::NeoForge if pack.game != "1.20.1" => ArclightLoader::NeoForge,
                    ServerKind::Fabric | ServerKind::Quilt => ArclightLoader::Fabric,
                    _ => ArclightLoader::Forge,
                };
                chosen.kind = kind;
                chosen.game = game.take();
                Look::Read(Box::new(pack), true)
            }
            Ok(Read::NoMods) => Look::NoMods,
            Err(error) => {
                tracing::warn!(kind = kind_of(&error), "cannot read a modpack");
                Look::Failed(explain(&error))
            }
        };
        cx.notify();
    }

    pub(crate) fn name(&self) -> String {
        let Some(chosen) = &self.chosen else {
            return String::new();
        };
        if let Some(name) = &chosen.name {
            return name.clone();
        }
        match (&chosen.look, &chosen.project) {
            (_, Some(_)) => chosen.title.clone(),
            (Look::Read(pack, _), None) => pack.name.clone(),
            (_, None) => chosen.title.clone(),
        }
    }

    pub(crate) fn set_name(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.name() == name {
            return;
        }
        if let Some(chosen) = &mut self.chosen {
            chosen.name = Some(name.to_string());
            cx.notify();
        }
    }

    pub(crate) fn name_error(&self) -> Option<&'static str> {
        let name = self.name();
        let name = name.trim();
        if name.is_empty() {
            Some("이름을 적어 주세요.")
        } else if name.chars().count() > MAX_NAME {
            Some("이름은 64자까지 적을 수 있습니다.")
        } else {
            None
        }
    }

    /// The kind of the server that would be made.
    pub(crate) fn kind(&self) -> Option<ServerKind> {
        let chosen = self.chosen.as_ref()?;
        match &chosen.look {
            Look::Read(pack, false) => Some(pack.kind),
            Look::Read(_, true) => chosen.kind,
            _ => None,
        }
    }

    pub(crate) fn loader(&self) -> Option<ArclightLoader> {
        let chosen = self.chosen.as_ref()?;
        (self.kind() == Some(ServerKind::Arclight)).then_some(chosen.loader)
    }

    pub(crate) fn game(&self) -> Option<String> {
        self.chosen.as_ref()?.game.clone()
    }

    /// The releases there are for the chosen kind, with the chosen one.
    pub(crate) fn games(&self) -> Vec<String> {
        let Some(kind) = self.kind() else {
            return Vec::new();
        };
        let mut games: Vec<String> = self
            .backend
            .versions(kind, self.loader())
            .items
            .into_iter()
            .filter(|version| version.stable)
            .map(|version| version.id)
            .collect();
        if let Some(game) = self.game()
            && !games.contains(&game)
        {
            games.insert(0, game);
        }
        games
    }

    pub(crate) fn set_kind(&mut self, kind: ServerKind, cx: &mut Context<Self>) {
        if let Some(chosen) = &mut self.chosen {
            chosen.kind = Some(kind);
            cx.notify();
        }
    }

    pub(crate) fn set_loader(&mut self, loader: ArclightLoader, cx: &mut Context<Self>) {
        if let Some(chosen) = &mut self.chosen {
            chosen.loader = loader;
            cx.notify();
        }
    }

    pub(crate) fn set_game(&mut self, game: String, cx: &mut Context<Self>) {
        if let Some(chosen) = &mut self.chosen {
            chosen.game = Some(game);
            cx.notify();
        }
    }

    /// The memory the server begins with: what a new one gets, more for many
    /// mods, and never more than half of what the PC has.
    pub(crate) fn memory(&self) -> Option<u32> {
        let chosen = self.chosen.as_ref()?;
        let total = self.memory_total?;
        let Look::Read(pack, _) = &chosen.look else {
            return None;
        };
        let proposed = || {
            let kind = self.kind().unwrap_or(ServerKind::Fabric);
            let half = total / 2 / MEMORY_STEP * MEMORY_STEP;
            memory_for(pack.mods, suggested_memory(total, kind)).min(half)
        };
        Some(
            chosen
                .memory
                .unwrap_or_else(proposed)
                .clamp(MIN_MEMORY, max_memory(total)),
        )
    }

    pub(crate) fn set_memory(&mut self, mb: u32, cx: &mut Context<Self>) {
        if let Some(chosen) = &mut self.chosen {
            chosen.memory = Some(mb);
            cx.notify();
        }
    }

    /// What is to be asked for, once all of it is known. The EULA is not in it:
    /// only the user says yes to that.
    pub(crate) fn request(&self) -> Option<PackRequest> {
        let chosen = self.chosen.as_ref()?;
        let Look::Read(_, asked) = &chosen.look else {
            return None;
        };
        if self.name_error().is_some() {
            return None;
        }
        let source = match (&chosen.file, &chosen.project) {
            (Some(file), _) => Source::File(file.clone()),
            (None, Some(project)) => Source::Modrinth {
                project: project.clone(),
                version: chosen.versions.get(chosen.version?)?.clone(),
            },
            (None, None) => return None,
        };
        let kind = match asked {
            true => Some((chosen.kind?, chosen.game.clone()?)),
            false => None,
        };
        Some(PackRequest {
            source,
            kind,
            loader: self.loader().filter(|_| *asked),
            name: self.name().trim().to_string(),
            memory_mb: self.memory()?,
            java: JavaChoice::Auto,
            parent_dir: None,
            eula_accepted: false,
        })
    }

    /// Asks for the server, with the user's own yes in the request.
    pub(crate) fn make(&mut self, request: PackRequest) -> u64 {
        let job = self.backend.make_pack(request);
        self.job = Some(job);
        job
    }
}

/// What is known of the pack of one server.
#[derive(Default)]
pub(crate) struct ServerPack {
    /// `None` for a server that was made of no pack, and before it is read.
    pub(crate) about: Option<PackAbout>,
    /// The newer version Modrinth has.
    pub(crate) newer: Option<Version>,
    pub(crate) undo: Option<PackUndo>,
    /// The places of the user's own files that updates set aside.
    pub(crate) kept: Vec<String>,
    /// What the last update changed that the user has not looked at.
    pub(crate) changed: Option<PackChanged>,
    /// It is being updated or taken back.
    pub(crate) busy: bool,
    /// The number of the latest reading: an answer to an earlier one is dropped.
    asked: u64,
}

/// A kept file the files page is to show.
pub(crate) struct KeptAt {
    /// It is asked anew with each number.
    pub(crate) number: u64,
    pub(crate) server: String,
    pub(crate) name: String,
}

#[derive(Default)]
pub(super) struct PackState {
    servers: HashMap<String, ServerPack>,
    kept_at: Option<KeptAt>,
    asked: u64,
    demo: Option<PackDemo>,
}

impl AppModel {
    pub(crate) fn pack_form(&self) -> &Entity<PackForm> {
        &self.pack_form
    }

    pub(super) fn new_pack_form(
        backend: Rc<dyn Backend>,
        cx: &mut Context<Self>,
    ) -> Entity<PackForm> {
        cx.new(|cx| PackForm::new(backend, cx))
    }

    /// Opens what `demo` is of; the page does the rest once it has its lists.
    pub fn show_pack_demo(&mut self, demo: PackDemo, cx: &mut Context<Self>) {
        if !matches!(demo, PackDemo::Find | PackDemo::Form) {
            self.packs.demo = Some(demo);
            self.open(Page::Content, cx);
            return;
        }
        self.open(Page::AddServer, cx);
        let form = self.pack_form.clone();
        form.update(cx, |form, cx| form.set_front(true, cx));
        if demo == PackDemo::Form {
            let query = Query {
                text: String::new(),
                fit: None,
                what: What::Pack {
                    game: None,
                    loaders: Vec::new(),
                },
                with: Vec::new(),
                without: Vec::new(),
                sort: Sort::Relevance,
                offset: 0,
            };
            let found = self.backend.search_content(query);
            cx.spawn(async move |_, cx| {
                let found = found.await.ok();
                if let Some(hit) = found.and_then(|page| page.hits.into_iter().next()) {
                    form.update(cx, |form, cx| {
                        form.choose_found(&hit, Narrow::default(), cx);
                    });
                }
            })
            .detach();
        }
    }

    pub(crate) fn take_pack_demo(&mut self) -> Option<PackDemo> {
        self.packs.demo.take()
    }

    pub(crate) fn server_pack(&self, id: &str) -> Option<&ServerPack> {
        self.packs
            .servers
            .get(id)
            .filter(|pack| pack.about.is_some())
    }

    /// Whether the pack of a server has a newer version.
    pub(crate) fn pack_updates(&self, id: &str) -> usize {
        usize::from(
            self.server_pack(id)
                .is_some_and(|pack| pack.newer.is_some()),
        )
    }

    /// Reads what there is to know of the pack of a server, and asks for a
    /// newer version of it.
    pub(crate) fn read_pack(&mut self, id: &str, cx: &mut Context<Self>) {
        let pack = self.packs.servers.entry(id.to_string()).or_default();
        pack.asked += 1;
        let asked = pack.asked;
        let id = id.to_string();
        let about = self.backend.pack_about(&id);
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let about = about.await;
            let of_modrinth = about.as_ref().is_some_and(|about| about.project.is_some());
            let was_made = about.is_some();
            let current = this.update(cx, |model, cx| {
                let pack = model.current_read(&id, asked)?;
                if pack.about != about {
                    // What was told of another version is not of this one.
                    if pack.about.is_some() {
                        pack.newer = None;
                    }
                    pack.about = about;
                    cx.notify();
                }
                Some(())
            });
            if !matches!(current, Ok(Some(()))) || !was_made {
                return;
            }
            let (undo, kept) = (backend.pack_undo(&id), backend.kept_files(&id));
            let (undo, kept) = (undo.await, kept.await);
            let _ = this.update(cx, |model, cx| {
                if let Some(pack) = model.current_read(&id, asked) {
                    pack.undo = undo;
                    pack.kept = kept;
                    cx.notify();
                }
            });
            if !of_modrinth {
                return;
            }
            let newer = backend.newer_pack(&id).await;
            let _ = this.update(cx, |model, cx| {
                let Some(pack) = model.current_read(&id, asked) else {
                    return;
                };
                match newer {
                    Ok(newer) => {
                        pack.newer = newer;
                        cx.notify();
                    }
                    Err(error) => tracing::info!(
                        server = %id,
                        kind = kind_of(&error),
                        "cannot look for a newer pack"
                    ),
                }
            });
        })
        .detach();
    }

    fn current_read(&mut self, id: &str, asked: u64) -> Option<&mut ServerPack> {
        let pack = self.packs.servers.get_mut(id)?;
        (pack.asked == asked).then_some(pack)
    }

    /// Exchanges the pack of a server for the version `to`. The answer counts
    /// wherever the user is by then.
    pub(crate) fn update_pack(
        &mut self,
        id: &str,
        to: Version,
        may_stop: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self
            .server_pack(id)
            .filter(|pack| !pack.busy)
            .and_then(|pack| pack.about.as_ref()?.project.clone())
        else {
            return;
        };
        let source = Source::Modrinth {
            project,
            version: to,
        };
        let done = self.backend.update_pack(id, source, may_stop);
        let backend = self.backend.clone();
        self.set_pack_busy(id, true, cx);
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let done = done.await;
            // With what it set aside, so that each file of the report can be
            // opened as soon as the report is there.
            let kept = backend.kept_files(&id).await;
            let _ = this.update(cx, |model, cx| {
                model.set_pack_busy(&id, false, cx);
                match done {
                    Ok(changed) => {
                        if let Some(pack) = model.packs.servers.get_mut(&id) {
                            // What is noted of it is of another version now.
                            pack.newer = None;
                            pack.kept = kept;
                            let left = !changed.settings_kept.is_empty()
                                || !changed.mods_kept.is_empty()
                                || !changed.mods_off.is_empty();
                            pack.changed = left.then_some(changed);
                        }
                        model.say(&id, "업데이트했습니다", cx);
                    }
                    // The user's own doing, in the downloads.
                    Err(Error::Cancelled) => {}
                    Err(error) => model.pack_failed(&id, "업데이트하지 못했습니다", &error, cx),
                }
                model.read_pack(&id, cx);
            });
        })
        .detach();
    }

    /// Takes the last update of the pack back.
    pub(crate) fn undo_pack(
        &mut self,
        id: &str,
        undo: PackUndo,
        may_stop: bool,
        cx: &mut Context<Self>,
    ) {
        if self.server_pack(id).is_none_or(|pack| pack.busy) {
            return;
        }
        let done = self.backend.undo_pack(id, undo, may_stop);
        self.set_pack_busy(id, true, cx);
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |model, cx| {
                model.set_pack_busy(&id, false, cx);
                match done {
                    Ok(()) => {
                        if let Some(pack) = model.packs.servers.get_mut(&id) {
                            pack.newer = None;
                            pack.changed = None;
                        }
                        model.say(&id, "되돌렸습니다", cx);
                    }
                    Err(Error::Cancelled) => {}
                    Err(error) => model.pack_failed(&id, "되돌리지 못했습니다", &error, cx),
                }
                model.read_pack(&id, cx);
            });
        })
        .detach();
    }

    fn set_pack_busy(&mut self, id: &str, busy: bool, cx: &mut Context<Self>) {
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.busy = busy;
            cx.notify();
        }
    }

    fn pack_failed(&mut self, id: &str, title: &str, error: &Error, cx: &mut Context<Self>) {
        tracing::warn!(server = %id, kind = kind_of(error), "cannot change the modpack");
        let title = match self.selected.as_deref() == Some(id) {
            true => title.to_string(),
            false => {
                let name = self.name_of(id);
                format!("'{name}'{} {title}", object(&name))
            }
        };
        self.fail(&title, vec![explain(error)], cx);
    }

    /// Says what was done, if the page of contents of that server is in front.
    fn say(&mut self, id: &str, said: &'static str, cx: &mut Context<Self>) {
        if self.page != Page::Content || self.selected.as_deref() != Some(id) {
            return;
        }
        if let Some(window) = self.window {
            let _ = window.update(cx, |_, window, cx| {
                mcsm_ui::toast(said).show(window, cx);
            });
        }
    }

    /// The window about what was set aside was answered: it is not shown of
    /// itself again.
    pub(crate) fn seen_pack_changes(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.changed = None;
            cx.notify();
        }
    }

    /// Sends the kept files of the user's own to the Recycle Bin.
    pub(crate) fn forget_kept(&mut self, id: &str, cx: &mut Context<Self>) {
        let done = self.backend.forget_kept_files(id);
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |model, cx| {
                match done {
                    Ok(()) => model.seen_pack_changes(&id, cx),
                    Err(error) => {
                        model.pack_failed(&id, "휴지통으로 보내지 못했습니다", &error, cx);
                    }
                }
                model.read_pack(&id, cx);
            });
        })
        .detach();
    }

    /// Shows a kept file of the server on the files page, to be read only.
    pub(crate) fn open_kept(&mut self, server: &str, name: String, cx: &mut Context<Self>) {
        if self.selected.as_deref() != Some(server) {
            return;
        }
        self.packs.asked += 1;
        self.packs.kept_at = Some(KeptAt {
            number: self.packs.asked,
            server: server.to_string(),
            name,
        });
        self.open(Page::Files, cx);
    }

    pub(crate) fn kept_at(&self) -> Option<&KeptAt> {
        self.packs.kept_at.as_ref()
    }

    /// Whether a server is on, so that changing its pack has to stop it.
    pub(crate) fn is_on(&self, id: &str) -> bool {
        self.servers
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| item.view())
            .is_some_and(|view| !view.state.is_off())
    }
}

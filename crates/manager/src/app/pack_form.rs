//! What is chosen for a server that is to be made of a modpack. It lives as
//! long as the app, so that nothing is lost when the page is left.

use std::{collections::HashMap, path::PathBuf, rc::Rc};

use gpui_kit::{AppContext as _, Context, Entity, Task};
use mcsm_core::{
    Error,
    content::modrinth::{Channel, Found, Version},
    jobs::{JobState, JobView},
    model::{ArclightLoader, JavaChoice, ServerKind},
    packs::{Pack, PackRequest, Read, Source, memory_for},
};

use super::AppModel;
use crate::{
    backend::Backend,
    messages::{Notice, explain, kind_of},
    pages::{
        add_server::{MAX_NAME, suggested_memory},
        memory::{ASSUMED_MEMORY, MEMORY_STEP, MIN_MEMORY, max_memory},
    },
};

/// What a pack that was chosen turned out to be.
#[derive(Clone)]
pub(crate) enum Look {
    Looking,
    Failed(Notice),
    /// A pack of CurseForge that names its mods by numbers.
    NoMods,
    /// What it is, and whether the user says what server it is for.
    Read(Box<Pack>, bool),
}

/// A pack that a server is to be made of.
#[derive(Clone)]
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
    /// What the version before was, while another one is read: the form keeps
    /// its rows until then.
    before: Option<(Box<Pack>, bool)>,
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

    /// The pack that the rows of the form are about, as in [`Look::Read`].
    pub(crate) fn pack(&self) -> Option<(&Pack, bool)> {
        match (&self.look, &self.before) {
            (Look::Read(pack, asked), _) => Some((pack, *asked)),
            (Look::Looking, Some((pack, asked))) => Some((pack, *asked)),
            _ => None,
        }
    }
}

/// The loader and the game a search was narrowed to: by these the version is
/// taken that a result shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Narrow {
    pub(crate) loaders: Vec<String>,
    pub(crate) game: Option<String>,
}

/// What was chosen for a server that is being made, by its job: with it the
/// server can be asked for again after it failed or was called off.
struct Record {
    /// Another press that asks for the same leads to this job.
    asked: PackRequest,
    draft: Chosen,
    /// The job ended: the same may be asked for anew.
    over: bool,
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
    records: HashMap<u64, Record>,
    /// What was said when [서버 만들기] was pressed and the folder of the
    /// servers could not be used for lack of rights.
    refused: Option<Notice>,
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
            records: HashMap::new(),
            refused: None,
            memory_total: None,
            _catalog: catalog,
        }
    }

    pub(crate) fn is_front(&self) -> bool {
        self.front
    }

    /// Whether the user is at making a server of a pack.
    pub(crate) fn is_begun(&self) -> bool {
        self.front && self.chosen.is_some()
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

    /// Counts what was chosen: a new number says that something else was.
    pub(crate) fn asked(&self) -> u64 {
        self.asked
    }

    /// Back to finding.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        self.looking = None;
        self.chosen = None;
        self.refused = None;
        cx.notify();
    }

    pub(crate) fn refused(&self) -> Option<&Notice> {
        self.refused.as_ref()
    }

    pub(crate) fn set_refused(&mut self, refused: Option<Notice>, cx: &mut Context<Self>) {
        self.refused = refused;
        cx.notify();
    }

    /// The job ended: what it asked for may be asked for anew. A pack file
    /// that was another than the one looked at is looked at anew: what was
    /// shown of it holds no longer.
    pub(super) fn ended(&mut self, job: &JobView, cx: &mut Context<Self>) {
        let Some(record) = self.records.get_mut(&job.id) else {
            return;
        };
        // Said with every list of the jobs: the first time counts.
        if std::mem::replace(&mut record.over, true) {
            return;
        }
        let Source::Looked { file, .. } = &record.asked.source else {
            return;
        };
        if !matches!(&job.state, JobState::Failed(error) if matches!(**error, Error::Changed { .. }))
        {
            return;
        }
        let file = file.clone();
        record.draft.look = Look::Looking;
        let chosen = self.chosen.as_mut();
        if let Some(chosen) = chosen.filter(|chosen| chosen.file.as_ref() == Some(&file)) {
            chosen.look = Look::Looking;
            self.look(Source::File(file), cx);
        }
    }

    /// The server of the job `id` was made. The choice is done with, unless it
    /// is another by now.
    pub(crate) fn made(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(record) = self.records.remove(&id) else {
            return;
        };
        let mut current = self.request();
        if let Some(current) = &mut current {
            current.eula_accepted = true;
            // Filled in as it was asked for, and nothing of the choice.
            current.parent_dir = record.asked.parent_dir.clone();
        }
        if current.as_ref() == Some(&record.asked) {
            self.leave(cx);
        }
    }

    /// The job was tried again: what was asked for belongs to the new one.
    pub(super) fn retried(&mut self, id: u64, again: u64) {
        if let Some(mut record) = self.records.remove(&id) {
            record.over = false;
            self.records.insert(again, record);
        }
    }

    /// What was kept about a job goes with it from the list.
    pub(super) fn keep_only(&mut self, jobs: &[JobView]) {
        self.records
            .retain(|id, _| jobs.iter().any(|job| job.id == *id));
    }

    pub(crate) fn can_restore(&self, id: u64) -> bool {
        self.records.contains_key(&id)
    }

    /// Puts what was chosen for the job `id` back.
    pub(crate) fn restore(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(record) = self.records.get(&id) else {
            return;
        };
        let mut chosen = record.draft.clone();
        if matches!(chosen.look, Look::Looking)
            && let Some(now) = self.chosen.as_ref().filter(|now| now.file == chosen.file)
        {
            // Looked at anew since: what the file is now, with what was typed.
            chosen = Chosen {
                name: chosen.name,
                memory: chosen.memory,
                ..now.clone()
            };
        }
        let file = chosen.file.clone();
        let unread = file.filter(|_| matches!(chosen.look, Look::Looking));
        self.chosen = Some(chosen);
        self.asked += 1;
        self.looking = None;
        self.front = true;
        if let Some(file) = unread {
            self.look(Source::File(file), cx);
        }
        cx.notify();
    }

    fn begin(&mut self, title: String, project: Option<String>, file: Option<PathBuf>) -> u64 {
        self.asked += 1;
        self.looking = None;
        self.refused = None;
        self.chosen = Some(Chosen {
            title,
            project,
            file,
            versions: Vec::new(),
            version: None,
            look: Look::Looking,
            before: None,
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
        if let Look::Read(pack, asked) = std::mem::replace(&mut chosen.look, Look::Looking) {
            chosen.before = Some((pack, asked));
        }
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
        chosen.before = None;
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
        match chosen.pack()? {
            (pack, false) => Some(pack.kind),
            (_, true) => chosen.kind,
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
        let (pack, _) = chosen.pack()?;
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
        let Look::Read(pack, asked) = &chosen.look else {
            return None;
        };
        if self.name_error().is_some() {
            return None;
        }
        let source = match (&chosen.file, &chosen.project) {
            // The very file that was looked at, and no other.
            (Some(file), _) => match pack.seen {
                Some(sha512) => Source::Looked {
                    file: file.clone(),
                    sha512,
                },
                None => Source::File(file.clone()),
            },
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

    /// Asks for the server, with the user's own yes in the request, unless one
    /// that is being made was asked for in the same words.
    pub(crate) fn make(&mut self, request: PackRequest, draft: Chosen) -> u64 {
        let under_way = self
            .records
            .iter()
            .find(|(_, record)| !record.over && record.asked == request);
        if let Some((job, _)) = under_way {
            return *job;
        }
        let job = self.backend.make_pack(request.clone());
        let record = Record {
            asked: request,
            draft,
            over: false,
        };
        self.records.insert(job, record);
        job
    }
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
}

//! What the demo has of modpacks: what a search finds, what each pack is, the
//! server that was made of one, and what becomes of it when it is updated and
//! taken back.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mcsm_core::{
    Error, Result,
    backup::{BackupJob, Stage, Work},
    catalog::Cached,
    content::{
        ChangeId, Item, Kind, Sha512,
        modrinth::{Channel, Found, Page, Query, Version, VersionFile, What},
    },
    core_change::Concern,
    files::{TextEncoding, TextFile},
    install::Step,
    jobs::JobState,
    model::{LaunchSpec, ServerKind},
    packs::{
        CanUpdate, KEPT_DIR, Leave, PackAbout, PackChanged, PackRequest, PackUndo, Read, Source,
    },
    provider::GameVersion,
    run::RunState,
    web_files::WebFile,
};
use tokio::sync::watch;

use super::{Call, DemoBackend, Inner, config, content::later, refuse_another_run, set_state_in};
use crate::backend::Fut;

/// The server of the demo that was made of a pack.
const COBBLE: &str = "cobble";
const MB: u64 = 1024 * 1024;
/// What a kept file of the demo holds.
const MINE: &str = "{\n  \"shinyRate\": 1,\n  \"note\": \"내가 고친 값\"\n}\n";

#[derive(Default)]
pub(super) struct DemoPacks {
    /// By server.
    about: HashMap<String, PackAbout>,
    newer: HashMap<String, Version>,
    undo: HashMap<String, PackUndo>,
    /// The places of the kept files, sorted.
    kept: HashMap<String, Vec<String>>,
    /// What the next look at a pack answers, in place of the demo's own.
    read: Option<Result<Read>>,
    held_looks: Option<Vec<watch::Sender<bool>>>,
    held_updates: Option<watch::Sender<bool>>,
    held_newer: Option<watch::Sender<bool>>,
    held_about: Option<watch::Sender<bool>>,
    held_kept_reads: Option<watch::Sender<bool>>,
    /// What is said before an update, in place of nothing.
    concerns: Option<Result<Vec<Concern>>>,
    held_asks: Option<watch::Sender<bool>>,
    /// How often it was asked, and how often the answer was not waited for.
    asks: usize,
    asks_given_up: usize,
    /// What each update was told the user agreed to.
    agreed: Vec<Vec<Concern>>,
    /// What the next update answers, in place of the demo's own.
    update: Option<Result<PackChanged>>,
    /// The game version an update leaves the server with.
    update_game: Option<String>,
    /// What the next way back fails with.
    undo_error: Option<Error>,
    /// The servers whose packs were asked for a newer version.
    newer_asks: Vec<String>,
    searches: Vec<Query>,
    looks: Vec<Source>,
    requests: Vec<PackRequest>,
    updates: Vec<(String, String, bool)>,
    undos: Vec<(String, bool)>,
}

/// A pack of the mockup, as a search finds it and as its file says.
struct Mock {
    project: &'static str,
    title: &'static str,
    author: &'static str,
    description: &'static str,
    categories: &'static [&'static str],
    loader: &'static str,
    kind: ServerKind,
    game: &'static str,
    /// The newest first.
    numbers: &'static [&'static str],
    mods: usize,
    size_mb: u64,
    downloads: u64,
    days: u64,
}

const PACKS: [Mock; 4] = [
    Mock {
        project: "cobblemon",
        title: "Cobblemon",
        author: "Cobblemon",
        description: "포켓몬과 함께 모험하는 모드팩",
        categories: &["adventure", "multiplayer"],
        loader: "fabric",
        kind: ServerKind::Fabric,
        game: "1.21.1",
        numbers: &["1.8.5", "1.8.4", "1.8.3"],
        mods: 36,
        size_mb: 126,
        downloads: 11_500_000,
        days: 14,
    },
    Mock {
        project: "medieval-kingdom",
        title: "Medieval Kingdom",
        author: "Oakwright",
        description: "중세 마을과 성을 짓는 모드팩",
        categories: &["adventure", "quests"],
        loader: "neoforge",
        kind: ServerKind::NeoForge,
        game: "1.21.1",
        numbers: &["2.4.0", "2.3.1", "2.3.0"],
        mods: 148,
        size_mb: 412,
        downloads: 3_100_000,
        days: 5,
    },
    Mock {
        project: "light-and-fast",
        title: "Light & Fast",
        author: "Pineworks",
        description: "바닐라 그대로, 더 가볍게",
        categories: &["optimization", "lightweight"],
        loader: "fabric",
        kind: ServerKind::Fabric,
        game: "26.4.1",
        numbers: &["9.2.0", "9.1.0"],
        mods: 21,
        size_mb: 18,
        downloads: 5_400_000,
        days: 3,
    },
    Mock {
        project: "factory-days",
        title: "Factory Days",
        author: "Cogsmith",
        description: "공장과 자동화",
        categories: &["technology", "challenging"],
        loader: "forge",
        kind: ServerKind::Forge,
        game: "1.20.1",
        numbers: &["3.1.7", "3.1.6"],
        mods: 203,
        size_mb: 520,
        downloads: 2_200_000,
        days: 30,
    },
];

/// The mods of the pack of the demo's server, the first as the mockup names
/// them.
const PACKED: [(&str, &str); 36] = [
    ("Cobblemon", "1.8.4"),
    ("Architectury", "13.0.8"),
    ("Fabric API", "0.140.2"),
    ("Fabric Language Kotlin", "1.13.4"),
    ("FerriteCore", "7.0.3"),
    ("Krypton", "0.2.9"),
    ("Waystones", "21.1.24"),
    ("Balm", "21.0.56"),
    ("Sophisticated Backpacks", "3.23.4"),
    ("Sophisticated Core", "1.2.9"),
    ("Jade", "15.10.0"),
    ("JEI", "19.21.0"),
    ("Chunky", "1.4.40"),
    ("Clumps", "19.0.0"),
    ("Collective", "7.94"),
    ("Cloth Config", "15.0.140"),
    ("Comforts", "9.0.4"),
    ("Cristel Lib", "3.0.0"),
    ("Farmer's Delight", "1.2.7"),
    ("Fusion", "1.2.4"),
    ("GeckoLib", "4.7.3"),
    ("Iceberg", "1.2.9"),
    ("Lithostitched", "1.4.4"),
    ("Terralith", "2.5.8"),
    ("Tectonic", "2.4.1"),
    ("Towns and Towers", "1.13.1"),
    ("Trinkets", "3.10.0"),
    ("YUNG's API", "5.1.4"),
    ("YUNG's Better Caves", "1.21.1"),
    ("YUNG's Better Dungeons", "5.1.4"),
    ("Xaero's Minimap", "25.2.0"),
    ("Xaero's World Map", "1.39.4"),
    ("Spark", "1.10.109"),
    ("Simple Voice Chat", "2.5.26"),
    ("Starlight", "1.1.3"),
    ("Zoomify", "2.14.2"),
];

fn number_of(source: &Source) -> String {
    match source {
        Source::Modrinth { version, .. } => version.number.clone(),
        Source::File(file) | Source::Looked { file, .. } => file.display().to_string(),
    }
}

fn hash(text: &str) -> [u8; 32] {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let mut digest = [0; 32];
    digest[..8].copy_from_slice(&hasher.finish().to_le_bytes());
    digest
}

fn version(mock: &Mock, number: &str, days: u64) -> Version {
    let id = format!("{}-{number}", mock.project);
    Version {
        id: id.clone(),
        project: mock.project.to_string(),
        number: number.to_string(),
        channel: Channel::Release,
        published: UNIX_EPOCH + Duration::from_secs(1_798_000_000 - days * 86_400),
        games: vec![mock.game.to_string()],
        loaders: vec![mock.loader.to_string()],
        environment: None,
        needs: Vec::new(),
        files: vec![VersionFile {
            name: format!("{id}.mrpack"),
            url: format!("https://cdn.modrinth.com/data/{}/{id}.mrpack", mock.project),
            sha512: Sha512::from_hex(&"0".repeat(128)).expect("128 zeros"),
            size: mock.size_mb * MB,
        }],
    }
}

fn versions(mock: &Mock) -> Vec<Version> {
    let numbers = mock.numbers.iter().enumerate();
    numbers
        .map(|(at, number)| version(mock, number, at as u64 * 20))
        .collect()
}

fn found(mock: &Mock) -> Found {
    Found {
        project: mock.project.to_string(),
        slug: mock.project.to_string(),
        title: mock.title.to_string(),
        author: mock.author.to_string(),
        description: mock.description.to_string(),
        categories: mock.categories.iter().map(|c| c.to_string()).collect(),
        loaders: vec![mock.loader.to_string()],
        games: vec![mock.game.to_string()],
        downloads: mock.downloads,
        modified: SystemTime::now() - Duration::from_secs(mock.days * 24 * 60 * 60),
        icon: None,
    }
}

fn read_of(mock: &Mock) -> Read {
    Read::Pack(mcsm_core::packs::Pack {
        name: mock.title.to_string(),
        version: Some(mock.numbers[0].to_string()),
        kind: mock.kind,
        game: mock.game.to_string(),
        build: None,
        downloads: Vec::new(),
        inside: Vec::new(),
        mods: mock.mods,
        bytes: mock.size_mb * MB,
        left_out: Vec::new(),
        players: None,
        curseforge: false,
        seen: None,
    })
}

/// The pack of a file of the demo.
fn of_file() -> Read {
    Read::Pack(mcsm_core::packs::Pack {
        name: "우리끼리".to_string(),
        version: Some("1.0".to_string()),
        kind: ServerKind::Fabric,
        game: "1.21.1".to_string(),
        build: None,
        downloads: Vec::new(),
        inside: Vec::new(),
        mods: 24,
        bytes: 61 * MB,
        left_out: Vec::new(),
        players: None,
        curseforge: false,
        seen: None,
    })
}

/// The mockup's list of contents of the server that was made of the pack.
fn cobble_items() -> Vec<(Kind, Item)> {
    let of = |name: &str, number: &str| super::content::found("mods", name, number, None);
    let packed = PACKED.iter().map(|(name, number)| {
        let mut item = of(name, number);
        item.in_pack = true;
        (Kind::Mod, item)
    });
    let mine = [
        of("Lithium", "0.21.0"),
        super::content::own("mods", "겨울도우미.jar", "겨울도우미.jar", Some("1.2")),
    ];
    packed
        .chain(mine.into_iter().map(|item| (Kind::Mod, item)))
        .collect()
}

/// What an update that came leaves behind: the pack's new version, the way
/// back to the old one, and the user's files that were set aside.
/// What waited for the contents goes with the pack, and is told as given up.
fn drop_waiting(shared: &Arc<Mutex<Inner>>, id: &str) {
    let mut inner = shared.lock().unwrap_or_else(PoisonError::into_inner);
    inner.calls.push(Call::DropContentWaiting(id.to_string()));
    inner.content.drop_next(id);
}

fn apply_update(
    shared: &Arc<Mutex<Inner>>,
    id: &str,
    to: &Source,
    changed: &PackChanged,
    may_stop: bool,
) {
    let mut inner = shared.lock().unwrap_or_else(PoisonError::into_inner);
    let packs = &mut inner.packs;
    let Source::Modrinth { version, .. } = to else {
        return;
    };
    if let Some(about) = packs.about.get_mut(id) {
        let before = about.number.replace(version.number.clone());
        about.version = Some(version.id.clone());
        packs.undo.insert(
            id.to_string(),
            PackUndo {
                name: about.name.clone(),
                number: before,
                backup: "before".to_string(),
                at: SystemTime::now(),
                reachable: true,
            },
        );
    }
    if packs
        .newer
        .get(id)
        .is_some_and(|newer| newer.id == version.id)
    {
        packs.newer.remove(id);
    }
    // What earlier updates set aside stays. Each is kept under the pack that
    // was left.
    let left = packs.undo.get(id).and_then(|undo| undo.number.clone());
    let left = left.unwrap_or_default();
    let set_aside = changed.settings_kept.iter().chain(&changed.mods_kept);
    let set_aside: Vec<String> = set_aside.map(|place| format!("{left}/{place}")).collect();
    if !set_aside.is_empty() {
        let kept = packs.kept.entry(id.to_string()).or_default();
        kept.extend(set_aside);
        kept.sort();
        kept.dedup();
    }
    if let Some(game) = inner.packs.update_game.take()
        && let Some(server) = inner.servers.iter_mut().find(|s| s.config.id == id)
    {
        server.config.game = game;
    }
    inner.content.tell();
    drop(inner);
    if may_stop {
        set_state_in(shared, id, RunState::Stopped);
    }
}

impl DemoBackend {
    /// The mockup with a server pack that has just been downloaded from
    /// CurseForge.
    pub fn pack_web_mockup() -> DemoBackend {
        let demo = DemoBackend::pack_mockup();
        demo.set_came(vec![WebFile {
            path: "SkyVillage-Server-1.12.zip".into(),
            name: "SkyVillage-Server-1.12.zip".to_string(),
            size: 380 << 20,
            page: None,
        }]);
        demo
    }

    /// What `docs/design/modpack.html` shows, for `--demo pack-*`: the
    /// contents of the demo's mockup, and a server that was made of a pack of
    /// which there is a newer version.
    pub fn pack_mockup() -> DemoBackend {
        let demo = DemoBackend::content_mockup();
        let mut cobble = config(COBBLE, "Cobblemon", ServerKind::Fabric, 3);
        cobble.game = "1.21.1".to_string();
        cobble.launch = LaunchSpec::Jar {
            file: "fabric-server-launch.jar".to_string(),
        };
        demo.add(cobble);
        demo.set_state(
            COBBLE,
            RunState::Running {
                since: SystemTime::now() - Duration::from_secs(12 * 60),
            },
        );
        demo.set_content(COBBLE, cobble_items());
        {
            let packs = &mut demo.lock().packs;
            let about = PackAbout {
                name: "Cobblemon".to_string(),
                version: Some("cobblemon-1.8.4".to_string()),
                number: Some("1.8.4".to_string()),
                project: Some("cobblemon".to_string()),
            };
            packs.about.insert(COBBLE.to_string(), about);
            let newer = version(&PACKS[0], "1.8.5", 0);
            packs.newer.insert(COBBLE.to_string(), newer);
        }
        // What the search for packs can be narrowed to.
        let games = ["26.4.1", "1.21.1", "1.20.1"].map(|id| GameVersion {
            id: id.to_string(),
            stable: true,
        });
        demo.lock().adding.versions.insert(
            (ServerKind::Vanilla, None),
            Cached {
                items: games.to_vec(),
                fetched_at: SystemTime::now(),
            },
        );
        demo
    }

    /// Every search for packs that was asked for, in that order.
    pub fn pack_searches(&self) -> Vec<Query> {
        self.lock().packs.searches.clone()
    }

    /// Every pack that was looked at, in that order.
    pub fn pack_looks(&self) -> Vec<Source> {
        self.lock().packs.looks.clone()
    }

    /// Every server that was asked for of a pack.
    pub fn pack_requests(&self) -> Vec<PackRequest> {
        self.lock().packs.requests.clone()
    }

    /// Every update: the server, the number of the version, and whether it may
    /// be stopped.
    pub fn pack_updates(&self) -> Vec<(String, String, bool)> {
        self.lock().packs.updates.clone()
    }

    /// Every way back that was taken.
    pub fn pack_undos(&self) -> Vec<(String, bool)> {
        self.lock().packs.undos.clone()
    }

    /// The files that are kept of the user's own.
    pub fn pack_kept(&self, id: &str) -> Vec<String> {
        self.kept_of(id)
    }

    /// What the next look at a pack answers.
    pub fn set_pack_read(&self, read: Result<Read>) {
        self.lock().packs.read = Some(read);
    }

    /// Holds back each look at a pack from now on, until it is released by
    /// its number, the first being 0.
    pub fn hold_pack_looks(&self) {
        self.lock().packs.held_looks = Some(Vec::new());
    }

    pub fn release_pack_look(&self, asked: usize) {
        let packs = &self.lock().packs;
        if let Some(gate) = packs.held_looks.as_ref().and_then(|held| held.get(asked)) {
            gate.send_replace(false);
        }
    }

    /// As if the server of the pack had been made of a file of the user's own.
    pub fn set_pack_from_file(&self, id: &str) {
        let packs = &mut self.lock().packs;
        if let Some(about) = packs.about.get_mut(id) {
            about.project = None;
            about.version = None;
        }
        packs.newer.remove(id);
    }

    /// What the next update answers.
    pub fn set_pack_update(&self, changed: Result<PackChanged>) {
        self.lock().packs.update = Some(changed);
    }

    /// What is to be said before an update, or why there can be none.
    pub fn set_pack_concerns(&self, concerns: Result<Vec<Concern>>) {
        self.lock().packs.concerns = Some(concerns);
    }

    /// What each update was told the user agreed to.
    pub fn pack_agreed(&self) -> Vec<Vec<Concern>> {
        self.lock().packs.agreed.clone()
    }

    /// How often it was asked what is to be said before an update, and how
    /// often nobody waited for the answer.
    pub fn pack_asks(&self) -> (usize, usize) {
        let packs = &self.lock().packs;
        (packs.asks, packs.asks_given_up)
    }

    /// The mod loaders the newer version of the pack of a server is listed
    /// for.
    pub fn set_pack_newer_loaders(&self, id: &str, loaders: &[&str]) {
        if let Some(newer) = self.lock().packs.newer.get_mut(id) {
            newer.loaders = loaders.iter().map(|loader| loader.to_string()).collect();
        }
    }

    pub fn hold_pack_asks(&self) {
        self.lock().packs.held_asks = Some(watch::Sender::new(true));
    }

    pub fn release_pack_asks(&self) {
        if let Some(held) = self.lock().packs.held_asks.take() {
            held.send_replace(false);
        }
    }

    pub fn hold_pack_updates(&self) {
        self.lock().packs.held_updates = Some(watch::Sender::new(true));
    }

    pub fn release_pack_updates(&self) {
        if let Some(held) = self.lock().packs.held_updates.take() {
            held.send_replace(false);
        }
    }

    /// Another server of a pack, like the demo's own.
    pub fn set_pack_server(&self, id: &str) {
        let packs = &mut self.lock().packs;
        if let Some(about) = packs.about.get(COBBLE).cloned() {
            packs.about.insert(id.to_string(), about);
        }
    }

    /// Every server whose pack was asked for a newer version, in that order.
    pub fn pack_newer_asks(&self) -> Vec<String> {
        self.lock().packs.newer_asks.clone()
    }

    pub fn hold_pack_newer(&self) {
        self.lock().packs.held_newer = Some(watch::Sender::new(true));
    }

    pub fn release_pack_newer(&self) {
        if let Some(held) = self.lock().packs.held_newer.take() {
            held.send_replace(false);
        }
    }

    pub fn hold_pack_about(&self) {
        self.lock().packs.held_about = Some(watch::Sender::new(true));
    }

    pub fn release_pack_about(&self) {
        if let Some(held) = self.lock().packs.held_about.take() {
            held.send_replace(false);
        }
    }

    pub fn hold_kept_reads(&self) {
        self.lock().packs.held_kept_reads = Some(watch::Sender::new(true));
    }

    pub fn release_kept_reads(&self) {
        if let Some(held) = self.lock().packs.held_kept_reads.take() {
            held.send_replace(false);
        }
    }

    /// The game version the next update leaves the server with.
    pub fn set_pack_update_game(&self, game: &str) {
        self.lock().packs.update_game = Some(game.to_string());
    }

    /// The next way back fails, as a restore that is on the list of backups.
    pub fn set_pack_undo_error(&self, error: Error) {
        self.lock().packs.undo_error = Some(error);
    }

    /// What an update set aside, for `--demo pack-settings`.
    pub fn set_pack_kept(&self, id: &str, places: &[&str]) {
        let places = places.iter().map(|place| place.to_string()).collect();
        self.lock().packs.kept.insert(id.to_string(), places);
    }

    pub(super) fn packs_searched(&self, query: Query) -> Fut<Result<Page>> {
        self.lock().packs.searches.push(query.clone());
        let What::Pack { game, loaders } = &query.what else {
            return later(None, || Err(Error::Offline));
        };
        let text = query.text.to_lowercase();
        let has = |mock: &Mock, tag: &String| {
            mock.categories.contains(&tag.as_str()) || mock.loader == tag
        };
        let hits: Vec<Found> = PACKS
            .iter()
            .filter(|mock| {
                (text.is_empty() || mock.title.to_lowercase().contains(&text))
                    && game.as_ref().is_none_or(|game| mock.game == game)
                    && (loaders.is_empty() || loaders.iter().any(|loader| mock.loader == loader))
                    && query.with.iter().all(|tag| has(mock, tag))
                    && !query.without.iter().any(|tag| has(mock, tag))
            })
            .map(found)
            .collect();
        let total = hits.len() as u32;
        later(None, move || Ok(Page { hits, total }))
    }

    pub(super) fn versions_of_pack(&self, project: &str) -> Fut<Result<Vec<Version>>> {
        let mock = PACKS.iter().find(|mock| mock.project == project);
        let all = mock.map_or_else(Vec::new, versions);
        later(None, move || Ok(all))
    }

    pub(super) fn pack_looked_at(&self, source: Source) -> Fut<Result<Read>> {
        let packs = &mut self.lock().packs;
        packs.looks.push(source.clone());
        let read = packs.read.take().unwrap_or_else(|| {
            let mock = match &source {
                Source::Modrinth { project, .. } => {
                    PACKS.iter().find(|mock| mock.project == project)
                }
                Source::File(_) | Source::Looked { .. } => None,
            };
            Ok(mock.map_or_else(of_file, read_of))
        });
        let gate = packs.held_looks.as_mut().map(|held| {
            let gate = watch::Sender::new(true);
            let waits = gate.subscribe();
            held.push(gate);
            waits
        });
        later(gate, move || read)
    }

    pub(super) fn made_of_pack(&self, request: PackRequest) -> u64 {
        self.call(Call::MakePack(request.name.clone()));
        let id = self.add_job(&request.name);
        self.update_job(id, |job| job.step = Step::Pack);
        self.lock().packs.requests.push(request);
        id
    }

    pub(super) fn about_of(&self, id: &str) -> Fut<Option<PackAbout>> {
        let packs = &self.lock().packs;
        let about = packs.about.get(id).cloned();
        let gate = packs.held_about.as_ref().map(watch::Sender::subscribe);
        later(gate, move || about)
    }

    pub(super) fn newer_of(&self, id: &str) -> Fut<Result<Option<Version>>> {
        let packs = &mut self.lock().packs;
        packs.newer_asks.push(id.to_string());
        let newer = packs.newer.get(id).cloned();
        let gate = packs.held_newer.as_ref().map(watch::Sender::subscribe);
        later(gate, move || Ok(newer))
    }

    pub(super) fn can_update(&self, id: &str, gives_up: Option<ChangeId>) -> Fut<CanUpdate> {
        // As the core: not over what waits for the next start.
        let waits = self.give_up_with_pack(id, gives_up.as_ref()).is_err();
        let packs = &mut self.lock().packs;
        packs.asks += 1;
        let can = match packs.concerns.take() {
            _ if waits => CanUpdate::No(Error::ContentWaits(id.to_string())),
            Some(Err(error)) => CanUpdate::No(error),
            said => {
                let concerns = said.and_then(Result::ok).unwrap_or_default();
                packs.concerns = Some(Ok(concerns.clone()));
                CanUpdate::Yes {
                    concerns,
                    may_exceed: false,
                }
            }
        };
        let gate = packs.held_asks.as_ref().map(watch::Sender::subscribe);
        // Told if nobody waits for the answer any more.
        struct Asked(Arc<Mutex<Inner>>, bool);
        impl Drop for Asked {
            fn drop(&mut self) {
                if !self.1 {
                    let mut inner = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                    inner.packs.asks_given_up += 1;
                }
            }
        }
        let asked = Asked(self.inner.clone(), false);
        let answer = later(gate, move || can);
        Box::pin(async move {
            // All of it, so that it lives as long as the answer is awaited.
            let mut asked = asked;
            let can = answer.await;
            asked.1 = true;
            can
        })
    }

    pub(super) fn updated(
        &self,
        id: &str,
        to: Source,
        agreed: Vec<Concern>,
        leave: Leave,
    ) -> Fut<Result<PackChanged>> {
        let may_stop = self.stops(leave.may_stop);
        self.call(Call::UpdatePack(id.to_string(), may_stop));
        let number = number_of(&to);
        let waits = self.give_up_with_pack(id, leave.gives_up.as_ref());
        let mut inner = self.lock();
        let packs = &mut inner.packs;
        packs.updates.push((id.to_string(), number, may_stop));
        packs.agreed.push(agreed);
        let goes = match waits {
            Ok(goes) => goes,
            Err(waits) => return later(None, move || Err(waits)),
        };
        let changed = packs.update.take().unwrap_or_else(|| {
            Ok(PackChanged {
                settings_kept: vec!["config/cobblemon/main.json".to_string()],
                ..PackChanged::default()
            })
        });
        let gate = packs.held_updates.as_ref().map(watch::Sender::subscribe);
        drop(inner);
        let shared = self.inner.clone();
        let id = id.to_string();
        later(gate, move || {
            refuse_another_run(&shared, &id, leave.may_stop)?;
            if let Ok(changed) = &changed {
                if goes {
                    drop_waiting(&shared, &id);
                }
                apply_update(&shared, &id, &to, changed, may_stop);
            }
            changed
        })
    }

    pub(super) fn undo_of(&self, id: &str) -> Option<PackUndo> {
        self.lock().packs.undo.get(id).cloned()
    }

    pub(super) fn undone(&self, id: &str, undo: PackUndo, leave: Leave) -> Result<()> {
        let may_stop = self.stops(leave.may_stop);
        self.call(Call::UndoPack(id.to_string(), may_stop));
        let mut inner = self.lock();
        let packs = &mut inner.packs;
        packs.undos.push((id.to_string(), may_stop));
        if let Some(error) = packs.undo_error.take() {
            drop(inner);
            return Err(self.failed_restore(id, error));
        }
        drop(inner);
        let goes = match self.give_up_with_pack(id, leave.gives_up.as_ref()) {
            Ok(goes) => goes,
            Err(error) => return Err(self.failed_restore(id, error)),
        };
        if let Err(error) = refuse_another_run(&self.inner, id, leave.may_stop) {
            return Err(self.failed_restore(id, error));
        }
        if goes {
            drop_waiting(&self.inner, id);
        }
        let mut inner = self.lock();
        let packs = &mut inner.packs;
        packs.undo.remove(id);
        let number = undo.number.clone().unwrap_or_default();
        if let Some(about) = packs.about.get_mut(id)
            && let Some(mock) = PACKS
                .iter()
                .find(|mock| Some(mock.project) == about.project.as_deref())
        {
            about.number = Some(number.clone());
            about.version = Some(format!("{}-{number}", mock.project));
            let newest = version(mock, mock.numbers[0], 0);
            if newest.number != number {
                packs.newer.insert(id.to_string(), newest);
            }
        }
        if let Some(game) = inner.packs.update_game.take()
            && let Some(server) = inner.servers.iter_mut().find(|s| s.config.id == id)
        {
            server.config.game = game;
        }
        inner.content.tell();
        drop(inner);
        if may_stop {
            self.set_state(id, RunState::Stopped);
        }
        Ok(())
    }

    pub(super) fn kept_of(&self, id: &str) -> Vec<String> {
        self.lock().packs.kept.get(id).cloned().unwrap_or_default()
    }

    pub(super) fn forgot_kept(&self, id: &str, asked: &[String]) -> Result<()> {
        // As the core: only what was asked about goes.
        if self.kept_of(id) != asked {
            let name = KEPT_DIR.to_string();
            return Err(Error::Changed { name });
        }
        self.call(Call::ForgetKept(id.to_string()));
        self.lock().packs.kept.remove(id);
        Ok(())
    }

    pub(super) fn kept_text(&self, id: &str, name: &str) -> Fut<Result<TextFile>> {
        self.call(Call::ReadKept(id.to_string(), name.to_string()));
        let listed = self.kept_of(id).iter().any(|kept| kept == name);
        let text = match listed {
            true => Ok(TextFile {
                text: MINE.to_string(),
                encoding: TextEncoding::Utf8,
                crlf: false,
                digest: hash(MINE),
            }),
            false => Err(Error::BadName(name.to_string())),
        };
        let held = self
            .lock()
            .packs
            .held_kept_reads
            .as_ref()
            .map(watch::Sender::subscribe);
        later(held, move || text)
    }

    /// A restore that failed is on the list of backups, as the core has it.
    /// What the call answers says the same.
    /// As the core with a backup that is put back: what waits goes if the user
    /// said so, and else it is a job that failed.
    pub(super) fn goes_with_files(&self, id: &str, leave: &Leave) -> Result<()> {
        match self.give_up_with_pack(id, leave.gives_up.as_ref()) {
            Ok(false) => Ok(()),
            Ok(true) => {
                drop_waiting(&self.inner, id);
                Ok(())
            }
            Err(error) => Err(self.failed_restore(id, error)),
        }
    }

    fn failed_restore(&self, id: &str, error: Error) -> Error {
        let mut jobs = self.backup_jobs_now();
        let answer = match &error {
            Error::ContentWaits(of) => Error::ContentWaits(of.clone()),
            Error::RunSince(of) => Error::RunSince(of.clone()),
            _ => Error::Busy(id.to_string()),
        };
        jobs.push(BackupJob {
            id: 9_000 + jobs.len() as u64,
            server_id: id.to_string(),
            work: Work::Restore,
            stage: Stage::Swapping,
            done: 0,
            total: None,
            state: JobState::Failed(Arc::new(error)),
        });
        self.set_backup_jobs(jobs);
        answer
    }
}

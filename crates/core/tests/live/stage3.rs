//! Mods, plugins, data packs and modpacks with real servers and real packs, asked
//! of the real Modrinth:
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --test live -- --ignored --test-threads=1 stage3::
//!
//! The time of 150 mods is measured with `--release`:
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --release --test live -- --ignored --test-threads=1 stage3::a_hundred_and_fifty
//!
//! One trial for each line of the design, so that one can be run alone. What a
//! trial finds to be other than the design says is noted and the trial goes on;
//! it fails at its end and its folder stays. A server is started only when the
//! PC has its memory and 2.5 GB more, one server at a time.

use super::*;

use mcsm_core::backup::service::Options as BackupOptions;
use mcsm_core::backup::{Backups, Tab, What};
use mcsm_core::content::choose::Choice;
use mcsm_core::content::modrinth::{Modrinth, Version, VersionFile};
use mcsm_core::content::{
    CARRIED, Edit, Fit, From, Item, Kind, Sha512, Told, Waiting, fit, worlds::worlds,
};
use mcsm_core::http::{Artifact, Hash};
use mcsm_core::jobs::{JobState, JobView};
use mcsm_core::packs::{
    CanUpdate, PackRequest, Source, kept_dir, kept_settings, pack_about, read_kept,
};
use sha2::{Digest, Sha256, Sha512 as Sha512Hasher};

/// How much memory has to be free beside what a server asks for, in MB.
const BESIDE: u64 = 2500;
/// How long that is waited for: others build on this PC.
const ROOM_LIMIT: Duration = Duration::from_secs(45 * 60);

const API: &str = "https://api.modrinth.com/v2/";

// ---- What the app asks Modrinth

/// One question, by its address below the service and how many hashes it named.
#[derive(Debug, Clone)]
struct Question {
    path: String,
    hashes: usize,
}

/// The app's own way to Modrinth, which keeps a list of what it asks.
struct Asked {
    http: Arc<Http>,
    questions: Mutex<Vec<Question>>,
}

impl Asked {
    fn new(dir: &Path) -> Arc<Asked> {
        let paths = Paths::with_roots(dir, dir);
        Arc::new(Asked {
            http: Arc::new(Http::new(&paths).unwrap()),
            questions: Mutex::default(),
        })
    }

    fn keep(&self, url: &str, hashes: usize) {
        let path = url.strip_prefix(API).unwrap_or(url);
        let path = path.split('?').next().unwrap().to_string();
        self.questions
            .lock()
            .unwrap()
            .push(Question { path, hashes });
    }

    fn count(&self) -> usize {
        self.questions.lock().unwrap().len()
    }

    /// What was asked since the first `before` questions, counted by address.
    fn since(&self, before: usize) -> String {
        let questions = self.questions.lock().unwrap();
        let mut told: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for question in &questions[before..] {
            // The ids of projects are in the address of some.
            let path = match question.path.split('/').collect::<Vec<_>>()[..] {
                ["project", _, "version"] => "project/*/version".to_string(),
                _ => question.path.clone(),
            };
            told.entry(path).or_default().push(question.hashes);
        }
        let told: Vec<String> = told
            .into_iter()
            .map(|(path, hashes)| {
                let count = hashes.len();
                match hashes.iter().max() {
                    Some(0) | None => format!("{path} x{count}"),
                    _ => format!("{path} x{count} (hashes {hashes:?})"),
                }
            })
            .collect();
        format!("{} requests: {told:?}", questions.len() - before)
    }
}

#[async_trait::async_trait]
impl Fetch for Asked {
    async fn get(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
        self.keep(url, 0);
        self.http.get(url).await
    }

    async fn post_json(&self, url: &str, body: &serde_json::Value) -> mcsm_core::Result<Vec<u8>> {
        self.keep(url, body["hashes"].as_array().map_or(0, Vec::len));
        self.http.post_json(url, body).await
    }
}

/// One trial of this file, alone: with the cache that all of them share, and with
/// what it asks Modrinth counted.
async fn live3<F>(name: &str, body: impl FnOnce(Arc<World>, Arc<Asked>) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    static ONE: Semaphore = Semaphore::const_new(1);
    let _one = ONE.acquire().await.unwrap();
    let common = Common::get();
    let cache = common.dir.join("stage3-cache");
    let asked = Asked::new(&common.dir);
    let told = asked.clone();
    live_asking(name, false, Some(cache), Some(asked), |world| {
        body(world, told)
    })
    .await;
}

/// Waits until the PC has `mb` MB for a server and `BESIDE` for the rest.
async fn room_for(mb: u32) {
    held().await;
    let start = Instant::now();
    loop {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `status` says how large it is.
        assert_ne!(unsafe { GlobalMemoryStatusEx(&mut status) }, 0);
        let free = status.ullAvailPhys.min(status.ullAvailPageFile) / (1024 * 1024);
        if free >= u64::from(mb) + BESIDE {
            return;
        }
        assert!(start.elapsed() < ROOM_LIMIT, "only {free} MB are free");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

// ---- One server of a trial

struct Trial {
    world: Arc<World>,
    asked: Arc<Asked>,
    id: String,
    dir: PathBuf,
    /// The memory the server is given, in MB.
    mb: u32,
    backups: Arc<Backups>,
    wrong: Mutex<Vec<String>>,
    starts: AtomicU16,
    /// The last line before the last start.
    since: Mutex<u64>,
}

/// Moves what is taken out to a folder of the trial, so that nothing comes into
/// the Recycle Bin.
fn set_aside(to: &Path, from: &Path) -> std::io::Result<()> {
    static TAKEN: AtomicU16 = AtomicU16::new(0);
    let to = to.join(TAKEN.fetch_add(1, Ordering::SeqCst).to_string());
    std::fs::create_dir_all(&to)?;
    std::fs::rename(from, to.join(from.file_name().unwrap()))
}

impl Trial {
    /// A trial of the server `id`, which the app has listed.
    fn of(world: Arc<World>, asked: Arc<Asked>, id: String, mb: u32) -> Trial {
        let dir = world
            .ctx
            .store
            .with_server(&id, |server| Ok(server.dir.clone()))
            .unwrap();
        let taken = world.root.join("taken");
        let to = taken.clone();
        world.ctx.contents.trash_with(Arc::new(move |server, at| {
            set_aside(&to, &server.dir.join(at)).map_err(|source| Error::Io {
                path: server.dir.join(at),
                source,
            })
        }));
        let options = BackupOptions {
            bin: Some(Arc::new(move |path: &Path| set_aside(&taken, path))),
            ..BackupOptions::default()
        };
        let backups = Backups::with_options(world.ctx.clone(), world.supervisor.clone(), options);
        Trial {
            world,
            asked,
            id,
            dir,
            mb,
            backups,
            wrong: Mutex::default(),
            starts: AtomicU16::new(0),
            since: Mutex::new(0),
        }
    }

    /// Installs a new server as the app does and gives the trial of it.
    async fn new(
        world: Arc<World>,
        asked: Arc<Asked>,
        kind: ServerKind,
        game: &str,
        mb: u32,
    ) -> Trial {
        // By the list of versions a world is told to be from before 26.1.
        world.ctx.catalog.refresh_all().await;
        let installed = world.install(order(kind, game, mb)).await;
        let id = installed.server.config.id.clone();
        Trial::of(world, asked, id, mb)
    }

    fn note(&self, text: impl AsRef<str>) {
        self.world.note(text);
    }

    fn check(&self, is_so: bool, what: impl AsRef<str>) -> bool {
        let what = what.as_ref();
        if is_so {
            self.note(format!("as designed: {what}"));
        } else {
            self.note(format!("NOT AS DESIGNED: {what}"));
            self.wrong.lock().unwrap().push(what.to_string());
        }
        is_so
    }

    /// Fails if anything was not as designed: the folder of the trial stays then.
    fn end(self) {
        let wrong = self.wrong.into_inner().unwrap();
        assert!(wrong.is_empty(), "not as designed: {wrong:#?}");
    }

    fn lines_since(&self, seq: u64) -> Vec<mcsm_core::run::ConsoleLine> {
        let (lines, _) = self.world.supervisor.console(&self.id);
        lines.into_iter().filter(|line| line.seq > seq).collect()
    }

    fn last_line(&self) -> u64 {
        let (lines, _) = self.world.supervisor.console(&self.id);
        lines.last().map_or(0, |line| line.seq)
    }

    /// The lines of the last start that hold this.
    fn spoken(&self, part: &str) -> Vec<String> {
        let since = *self.since.lock().unwrap();
        self.lines_since(since)
            .into_iter()
            .filter(|line| line.level != Level::Input && line.text.contains(part))
            .map(|line| line.text)
            .collect()
    }

    /// Whether the last start said each of these.
    fn loaded(&self, when: &str, wanted: &[&str]) {
        for part in wanted {
            let lines = self.spoken(part);
            self.check(
                !lines.is_empty(),
                format!("{when} the console says {part:?}: {:?}", lines.first()),
            );
        }
    }

    /// Starts the server as the app does: what waits is done first, and the
    /// change that this run tries is noted once it is on. `false` if it does not
    /// come to be on, which is noted and is for the caller to judge.
    async fn start(&self) -> bool {
        room_for(self.mb).await;
        self.world.keep_local(&self.id);
        let contents = &self.world.ctx.contents;
        match contents.apply(&self.backups, &self.id).await {
            Ok(applied) if applied.changed > 0 || !applied.left.is_empty() => {
                self.note(format!("applied before the start: {applied:?}"));
            }
            Ok(_) => {}
            Err(error) => {
                self.check(false, format!("what waits is done: {error:?}"));
                return false;
            }
        }
        let tried = contents.failed_after(&self.id);
        let before = self.last_line();
        *self.since.lock().unwrap() = before;
        let count = self.starts.fetch_add(1, Ordering::SeqCst) + 1;
        let start = Instant::now();
        let started =
            tokio::time::timeout(START_LIMIT, self.world.supervisor.start(&self.id, false));
        if let Err(error) = started.await.expect("it is not started in time") {
            self.note(format!("start {count} is refused: {error:?}"));
            return false;
        }
        let mut state = self.world.supervisor.state(&self.id);
        let settled =
            |now: &mcsm_core::run::RunSnapshot| !matches!(now.state, RunState::Starting { .. });
        let reached = tokio::time::timeout(START_LIMIT, state.wait_for(settled));
        let reached = reached
            .await
            .expect("not ready in time")
            .unwrap()
            .state
            .clone();
        if matches!(reached, RunState::Running { .. }) {
            self.world
                .used
                .lock()
                .unwrap()
                .0
                .insert(self.world.pid(&self.id));
        }
        // Forge counts as on a moment before it takes commands.
        let done = |line: &mcsm_core::run::ConsoleLine| {
            line.level != Level::Input && line.text.contains("Done (")
        };
        let mut on = matches!(reached, RunState::Running { .. });
        while on && !self.lines_since(before).iter().any(done) {
            assert!(
                start.elapsed() < START_LIMIT,
                "it does not say that it is done"
            );
            tokio::time::sleep(POLL).await;
            on = !self
                .world
                .supervisor
                .state(&self.id)
                .borrow()
                .state
                .is_off();
        }
        self.keep_log(before, count);
        if !on {
            self.note(format!(
                "start {count} does not come to be on ({reached:?}), the last lines:\n{}",
                self.world.tail(&self.id)
            ));
            return false;
        }
        if let Some(change) = tried {
            contents.ran(&self.id, &change);
        }
        self.note(format!("start {count} in {}", seconds(start.elapsed())));
        true
    }

    fn keep_log(&self, before: u64, count: u16) {
        let text: String = self
            .lines_since(before)
            .iter()
            .map(|line| format!("{:?} {}\n", line.level, line.text))
            .collect();
        std::fs::write(self.world.result(&format!("-start{count}")), text).unwrap();
    }

    async fn stop(&self) {
        self.world.stop(&self.id).await;
    }

    /// Types a command and waits for a line of the server that holds one of these.
    async fn answer(&self, command: &str, any: &[&str]) -> String {
        let before = self.last_line();
        self.world.supervisor.send(&self.id, command).unwrap();
        let start = Instant::now();
        loop {
            let found = self.lines_since(before).into_iter().find(|line| {
                line.level != Level::Input && any.iter().any(|part| line.text.contains(part))
            });
            if let Some(line) = found {
                return line.text;
            }
            if start.elapsed() > PATIENCE {
                let told = format!("no answer to {command:?}");
                self.check(false, &told);
                return told;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    // ---- The contents

    async fn list(&self, kind: Kind) -> Vec<Item> {
        self.world.ctx.contents.list(&self.id, kind).await.unwrap()
    }

    /// The files that are right in this folder of the server.
    fn files(&self, folder: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.join(folder))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|item| item.path().is_file())
            .map(|item| item.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The item of this project of Modrinth's, by its slug.
    async fn item(&self, kind: Kind, slug: &str) -> Option<Item> {
        self.list(kind)
            .await
            .into_iter()
            .find(|item| matches!(&item.from, From::Modrinth { slug: has, .. } if has == slug))
    }

    async fn edit(&self, edits: Vec<Edit>) -> mcsm_core::content::Done {
        let on = Arc::new(|_, _| {});
        let cancel = CancellationToken::new();
        let done = self
            .world
            .ctx
            .contents
            .change(&self.backups, &self.id, edits, on, cancel)
            .await
            .unwrap();
        self.note(format!("  changed {:?}, left {:?}", done.told, done.left));
        done
    }

    /// What was chosen is put in, as the app's button does it.
    async fn change(&self, choice: Choice) -> mcsm_core::content::Done {
        let puts: Vec<String> = choice
            .puts
            .iter()
            .map(|put| format!("{} {}", put.title, put.version.number))
            .collect();
        self.note(format!(
            "  chosen {puts:?}, along {:?}, clashes {:?}, missing {:?}",
            choice.along, choice.clashes, choice.missing
        ));
        let edits = choice
            .puts
            .into_iter()
            .map(Edit::Put)
            .chain(choice.on.into_iter().map(Edit::On))
            .collect();
        self.edit(edits).await
    }

    /// Puts a version of a project in; without one, the best that fits.
    async fn put(
        &self,
        kind: Kind,
        project: &str,
        version: Option<&str>,
    ) -> mcsm_core::content::Done {
        let chosen = self
            .world
            .ctx
            .contents
            .choose(&self.id, kind, project, version)
            .await
            .unwrap();
        self.change(chosen).await
    }

    async fn update(&self, kind: Kind, slug: &str) -> Option<mcsm_core::content::Done> {
        let contents = &self.world.ctx.contents;
        contents.look_for_updates(&self.id).await.unwrap();
        let item = self.item(kind, slug).await?;
        self.note(format!(
            "  {slug} {:?} can become {:?}",
            item.version,
            item.newer.as_ref().map(|newer| &newer.number)
        ));
        self.check(
            item.newer.is_some(),
            format!("an update of {slug} is offered"),
        );
        let chosen = contents
            .choose_updates(&self.id, std::slice::from_ref(&item.at))
            .await
            .unwrap();
        Some(self.change(chosen).await)
    }

    /// Notes what the list says of each mod or plugin.
    async fn show(&self, kind: Kind) {
        for item in self.list(kind).await {
            let from = match &item.from {
                From::Modrinth { slug, version, .. } => format!("Modrinth {slug} {version}"),
                From::Own => "own".to_string(),
            };
            self.note(format!(
                "    {} {:?} on {} fits {} made for {:?} waiting {:?} in pack {} terrain {} ({from})",
                item.file,
                item.version,
                item.on,
                item.fits,
                item.made_for,
                item.waiting,
                item.in_pack,
                item.makes_terrain
            ));
        }
    }
}

// ---- 1. A small content with what it needs

/// One content of a server with something it needs, an older and a newer
/// version of it.
struct Small {
    kind: ServerKind,
    game: &'static str,
    mb: u32,
    content: Kind,
    folder: &'static str,
    /// The slug of the content, and the id of its older version.
    project: &'static str,
    old: &'static str,
    /// What the console says of the older version and of what it needs, and of
    /// the newer one.
    says_old: &'static [&'static str],
    says_new: &'static [&'static str],
    /// The folder of the settings of the content, if it has one.
    settings: Option<&'static str>,
}

/// Puts it in, starts, updates it with the server on, restarts, takes it back and
/// starts once more.
async fn small(world: Arc<World>, asked: Arc<Asked>, what: Small) {
    let trial = Trial::new(world, asked, what.kind, what.game, what.mb).await;
    let done = trial.put(what.content, what.project, Some(what.old)).await;
    trial.check(
        done.told == Told::Now,
        "a server that is off is changed at once",
    );
    let after_put = trial.files(what.folder);
    trial.note(format!("{}: {after_put:?}", what.folder));
    trial.show(what.content).await;

    if !trial.check(trial.start().await, "it starts with what was put in") {
        return trial.end();
    }
    trial.loaded("first", what.says_old);
    let mine = what.settings.map(|folder| {
        let folder = trial.dir.join(folder);
        trial.check(folder.is_dir(), "the content made its folder of settings");
        let file = folder.join("mcsm-mine.txt");
        std::fs::write(&file, "of the user\n").unwrap();
        let settings = std::fs::read(folder.join("config.yml")).ok();
        (file, folder.join("config.yml"), settings)
    });

    // With the server on.
    let Some(done) = trial.update(what.content, what.project).await else {
        trial.check(false, "the content is listed for an update");
        trial.stop().await;
        return trial.end();
    };
    trial.check(
        done.told == Told::AtNextStart,
        "a server that is on is changed at its next start",
    );
    trial.check(
        trial.files(what.folder) == after_put,
        format!(
            "nothing moves while it is on: {:?}",
            trial.files(what.folder)
        ),
    );
    let item = trial.item(what.content, what.project).await.unwrap();
    trial.check(
        matches!(item.waiting, Some(Waiting::Becomes { .. })),
        format!("the list says that it waits: {:?}", item.waiting),
    );
    let contents = trial.world.ctx.contents.clone();
    trial.check(contents.waiting(&trial.id) > 0, "something waits");

    trial.stop().await;
    if !trial.check(trial.start().await, "it starts again with the new version") {
        return trial.end();
    }
    trial.loaded("after the restart", what.says_new);
    trial.check(
        contents.waiting(&trial.id) == 0,
        "nothing waits after the start",
    );
    trial.note(format!("{}: {:?}", what.folder, trial.files(what.folder)));
    trial.show(what.content).await;
    trial.stop().await;

    let told = contents
        .take_back(&trial.backups, &trial.id, done.change)
        .await
        .unwrap();
    trial.check(
        told == Told::Now,
        "taking it back of a server that is off is done at once",
    );
    trial.check(
        trial.files(what.folder) == after_put,
        format!(
            "the folder is as before the update: {:?}",
            trial.files(what.folder)
        ),
    );
    if !trial.check(trial.start().await, "it starts after it is taken back") {
        return trial.end();
    }
    trial.loaded("after it is taken back", what.says_old);
    trial.show(what.content).await;
    trial.stop().await;

    if let Some((mine, file, settings)) = mine {
        trial.check(
            mine.is_file(),
            "the folder of the settings stays, with what the user put in it",
        );
        trial.check(
            std::fs::read(&file).ok() == settings,
            "its settings file is the one from before the update",
        );
    }
    trial.end();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server"]
async fn small_paper_plugin() {
    live3("s3-paper", |world, asked| async move {
        small(
            world,
            asked,
            Small {
                kind: ServerKind::Paper,
                game: "26.4.1",
                mb: 1536,
                content: Kind::Plugin,
                folder: "plugins",
                project: "wildrtp-gui",
                old: "QCxf5deu",
                says_old: &["Enabling WildRTP v4.2", "Enabling WildRTP_GUI v1.8-beta.1"],
                says_new: &["Enabling WildRTP v4.2", "Enabling WildRTP_GUI v1.8"],
                settings: Some("plugins/WildRTP_GUI"),
            },
        )
        .await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server"]
async fn small_fabric_mod() {
    live3("s3-fabric", |world, asked| async move {
        small(
            world,
            asked,
            Small {
                kind: ServerKind::Fabric,
                game: "26.4.1",
                mb: 2048,
                content: Kind::Mod,
                folder: "mods",
                project: "lithostitched",
                old: "aoNPsgHK",
                says_old: &["- lithostitched 2.0.8", "- fabric-api 0."],
                says_new: &["- lithostitched 2.0.9", "- fabric-api 0."],
                settings: None,
            },
        )
        .await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server"]
async fn small_neoforge_mod() {
    live3("s3-neoforge", |world, asked| async move {
        small(
            world,
            asked,
            Small {
                kind: ServerKind::NeoForge,
                game: "26.4.1",
                mb: 2048,
                content: Kind::Mod,
                folder: "mods",
                project: "double-doors",
                old: "kmdFAiTT",
                says_old: &["collective-26.4.1-9.8.jar", "doubledoors-26.4.1-7.5.jar"],
                says_new: &["collective-26.4.1-9.8.jar", "doubledoors-26.4.1-7.6.jar"],
                settings: None,
            },
        )
        .await;
    })
    .await;
}

// ---- What the pack trials share

/// A file of Modrinth's, downloaded once and kept by all trials, at `to`. Its
/// SHA-512 is checked by the download.
async fn had(world: &World, file: &VersionFile, to: &Path) {
    let has = std::fs::read(to)
        .is_ok_and(|bytes| Sha512Hasher::digest(&bytes).as_slice() == file.sha512.0);
    if has {
        return;
    }
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    let artifact = Artifact {
        url: file.url.clone(),
        file_name: file.name.clone(),
        hash: Some(Hash::Sha512(file.sha512.hex())),
        size: Some(file.size),
    };
    let cancel = CancellationToken::new();
    world
        .ctx
        .http
        .download(&artifact, to, &|_, _| {}, &cancel)
        .await
        .unwrap();
}

async fn pack_version(world: &World, project: &str, id: &str) -> Version {
    let versions = world.ctx.contents.modpack_versions(project).await.unwrap();
    let found = versions.into_iter().find(|version| version.id == id);
    found.unwrap_or_else(|| panic!("{project} has no version {id} that a server can be made of"))
}

/// A real pack that the trials of packs make a server of.
#[derive(Clone, Copy)]
struct Case {
    project: &'static str,
    old: &'static str,
    new: &'static str,
    /// Where the pack's file is taken from the version's files: `None` for the
    /// `.mrpack` of Modrinth, else what the name of the file ends with, for a
    /// server pack that the user has.
    file: Option<&'static str>,
    mb: u32,
    /// A settings file of the pack that the new version changes too, and what a
    /// comment of the user in it begins with.
    settings: &'static str,
    comment: &'static str,
    /// The slug of a mod of the user's own.
    own: &'static str,
    /// A mod whose library the pack has in an older version than it needs, put
    /// in after the pack is taken back.
    too_old: Option<&'static str>,
}

const FABRIC_PACK: Case = Case {
    project: "better-than-wolves-survival-rebirth-btwr",
    old: "BqeUggSr",
    new: "iFYyzXiu",
    file: None,
    mb: 2048,
    settings: "config/fabric/indigo-renderer.properties",
    comment: "#",
    own: "lithostitched",
    too_old: None,
};

const NEOFORGE_PACK: Case = Case {
    project: "optimized-fps",
    old: "k4ZcC43I",
    new: "Cv0sHTub",
    file: None,
    mb: 2048,
    settings: "config/lambdynlights.toml",
    comment: "#",
    own: "double-doors",
    too_old: None,
};

const SERVER_PACK: Case = Case {
    project: "zombie-invade-100-days",
    old: "IyLHiIBF",
    new: "ywbuIlaX",
    file: Some("[server].zip"),
    mb: 3072,
    settings: "config/sophisticatedcore-common.toml",
    comment: "#",
    own: "chunky",
    // It needs a newer Collective than the pack has.
    too_old: Some("double-doors"),
};

/// Where the file of this version of the pack is taken from.
async fn source(world: &World, case: &Case, id: &str) -> Source {
    let version = pack_version(world, case.project, id).await;
    match case.file {
        None => Source::Modrinth {
            project: version.project.clone(),
            version,
        },
        Some(ending) => {
            let file = version
                .files
                .iter()
                .find(|file| file.name.ends_with(ending))
                .unwrap_or_else(|| panic!("no file that ends with {ending}"));
            let to = world.common.dir.join("stage3-files").join(&file.name);
            had(world, file, &to).await;
            Source::File(to)
        }
    }
}

async fn job_over(world: &World, job: u64) -> JobView {
    let mut views = world.ctx.jobs.watch();
    let over = views.wait_for(|all| {
        all.iter()
            .any(|one| one.id == job && !matches!(one.state, JobState::Active))
    });
    let all = tokio::time::timeout(Duration::from_secs(15 * 60), over)
        .await
        .expect("the job does not end")
        .unwrap()
        .clone();
    all.into_iter().find(|one| one.id == job).unwrap()
}

/// Makes a server of the older version of the pack, as the app does.
async fn server_of_pack(world: Arc<World>, asked: Arc<Asked>, case: Case) -> Trial {
    world.ctx.catalog.refresh_all().await;
    let source = source(&world, &case, case.old).await;
    accepted();
    room_for(case.mb).await;
    let start = Instant::now();
    let job = world.ctx.jobs.start_pack(
        world.ctx.clone(),
        PackRequest {
            source,
            kind: None,
            loader: None,
            name: "팩 서버".to_string(),
            memory_mb: case.mb,
            java: JavaChoice::Auto,
            parent_dir: None,
            eula_accepted: true,
        },
    );
    let view = job_over(&world, job).await;
    assert!(
        matches!(view.state, JobState::Done),
        "not made: {:?}\n{:?}",
        view.state,
        world.ctx.jobs.output(job)
    );
    let trial = Trial::of(world, asked, view.server_id.unwrap(), case.mb);
    let config = trial
        .world
        .ctx
        .store
        .with_server(&trial.id, |server| Ok(server.config.clone()))
        .unwrap();
    trial.note(format!(
        "made of {} {} in {}: {:?} {} build {}, warnings {:?}",
        case.project,
        case.old,
        seconds(start.elapsed()),
        config.kind,
        config.game,
        config.build,
        view.warnings
    ));
    let about = pack_about(&trial.world.ctx, &trial.id).unwrap();
    trial.note(format!("the pack is {about:?}"));
    trial.note(format!("{} mods in mods/", trial.files("mods").len()));
    trial
}

/// Every file of the folder with its hash. That of `server.json` is of what it
/// says, as the app writes the same in another order.
fn snapshot(dir: &Path) -> BTreeMap<String, [u8; 32]> {
    let mut found = BTreeMap::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(folder) = open.pop() {
        for item in std::fs::read_dir(folder).unwrap().flatten() {
            let path = item.path();
            if path.is_dir() {
                open.push(path);
                continue;
            }
            let name = path.strip_prefix(dir).unwrap().to_string_lossy();
            let name = name.replace('\\', "/");
            let mut bytes = std::fs::read(&path).unwrap();
            if name == "server.json" {
                let said: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                bytes = said.to_string().into_bytes();
            }
            found.insert(name, Sha256::digest(&bytes).into());
        }
    }
    found
}

/// What is not compared right after taking back: the logs, which every run and
/// job adds to, and the lock of a world, which no backup takes.
fn is_left_by_runs(path: &str) -> bool {
    path.starts_with("logs/")
        || path.starts_with("crash-reports/")
        || path.starts_with("debug/")
        || path.ends_with("/session.lock")
}

/// What a run of a server writes of its own, and is not compared once it ran:
/// besides that, the worlds, the caches of the players, what Fabric unpacks, and
/// `server.properties`, whose first lines are its date.
fn is_written_by_a_run(path: &str) -> bool {
    is_left_by_runs(path)
        || path.starts_with("world/")
        || path.starts_with(".fabric/")
        || ["usercache.json", "usernamecache.json", "server.properties"].contains(&path)
}

/// Notes how the folder differs from before, but for what `skip` tells, and
/// gives whether it does not.
fn same_as(
    trial: &Trial,
    when: &str,
    before: &BTreeMap<String, [u8; 32]>,
    after: &BTreeMap<String, [u8; 32]>,
    skip: fn(&str) -> bool,
) -> bool {
    let gone: Vec<&String> = before
        .keys()
        .filter(|path| !skip(path) && !after.contains_key(*path))
        .collect();
    let new: Vec<&String> = after
        .keys()
        .filter(|path| !skip(path) && !before.contains_key(*path))
        .collect();
    let changed: Vec<&String> = before
        .iter()
        .filter(|(path, hash)| !skip(path) && after.get(*path).is_some_and(|now| now != *hash))
        .map(|(path, _)| path)
        .collect();
    let compared = before.keys().filter(|path| !skip(path)).count();
    trial.note(format!(
        "{when}: {compared} files compared; gone {gone:?}, new {new:?}, changed {changed:?}"
    ));
    gone.is_empty() && new.is_empty() && changed.is_empty()
}

/// Updates the pack to `case.new` as the app does, and notes what came of it.
async fn update_to_new(trial: &Trial, case: &Case) -> mcsm_core::packs::PackChanged {
    let to = source(&trial.world, case, case.new).await;
    let concerns = match trial.backups.can_update_pack(&trial.id, &to).await {
        CanUpdate::Yes {
            concerns,
            may_exceed,
        } => {
            trial.note(format!(
                "can be updated: concerns {concerns:?}, may exceed {may_exceed}"
            ));
            concerns
        }
        CanUpdate::No(error) => panic!("refused: {error:?}"),
    };
    let start = Instant::now();
    let changed = trial
        .backups
        .update_pack(&trial.id, to, &concerns, true)
        .await
        .unwrap();
    let config = trial
        .world
        .ctx
        .store
        .with_server(&trial.id, |server| Ok(server.config.clone()))
        .unwrap();
    trial.note(format!(
        "updated in {}: {:?} {} build {}, {changed:?}",
        seconds(start.elapsed()),
        config.kind,
        config.game,
        config.build
    ));
    changed
}

fn pack_version_noted(trial: &Trial) -> Option<String> {
    let about = pack_about(&trial.world.ctx, &trial.id)?;
    // One made from a file has no version of Modrinth's, only the file's name.
    Some(about.version.unwrap_or(about.name))
}

/// What the app calls the pack of this source once it is there.
fn called(source: &Source) -> String {
    match source {
        Source::Modrinth { version, .. } => version.id.clone(),
        Source::File(file) => file.file_stem().unwrap().to_string_lossy().into_owned(),
    }
}

/// 2. A server of the older version, the user's own change to a settings file and
///    own mod, the update, and taking it back.
async fn pack_update_and_back(world: Arc<World>, asked: Arc<Asked>, case: Case) {
    let trial = server_of_pack(world, asked, case).await;
    trial.show(Kind::Mod).await;
    if !trial.check(trial.start().await, "the server of the pack starts") {
        return trial.end();
    }
    trial.stop().await;

    let file = trial.dir.join(case.settings);
    let mut mine =
        std::fs::read(&file).unwrap_or_else(|error| panic!("no {}: {error}", case.settings));
    mine.extend(format!("\n{} a line of the user\n", case.comment).bytes());
    std::fs::write(&file, &mine).unwrap();
    let done = trial.put(Kind::Mod, case.own, None).await;
    trial.check(done.told == Told::Now, "the own mod is put in at once");
    let own = trial
        .item(Kind::Mod, case.own)
        .await
        .expect("the own mod is listed");
    trial.check(!own.in_pack, "it is not one of the pack");
    let own_bytes = std::fs::read(trial.dir.join("mods").join(&own.file)).unwrap();
    let before_version = pack_version_noted(&trial);
    let before = snapshot(&trial.dir);

    let changed = update_to_new(&trial, &case).await;
    let after_version = pack_version_noted(&trial);
    trial.check(
        after_version == Some(called(&source(&trial.world, &case, case.new).await)),
        format!("the pack is the new one: {after_version:?}"),
    );
    trial.check(
        changed
            .settings_kept
            .iter()
            .any(|kept| kept == case.settings),
        format!(
            "the settings file of the user is named: {:?}",
            changed.settings_kept
        ),
    );
    let now = std::fs::read(&file).unwrap();
    trial.check(now != mine, "the settings file in place is the new pack's");
    let kept = kept_settings(&trial.world.ctx, &trial.id);
    trial.note(format!("kept files: {kept:?}"));
    // It is filed under the number of the version that was there.
    let filed = kept.iter().find(|name| name.ends_with(case.settings));
    let kept_mine = filed.map(|name| read_kept(&trial.world.ctx, &trial.id, name));
    trial.check(
        matches!(&kept_mine, Some(Ok(text)) if text.text.contains("a line of the user")),
        "the user's file is kept and can be read",
    );
    let folder = kept_dir(&trial.world.ctx, &trial.id).unwrap();
    let kept_bytes = filed.and_then(|name| std::fs::read(folder.join(name)).ok());
    trial.check(
        kept_bytes.as_deref() == Some(&mine[..]),
        "it is kept byte for byte",
    );
    trial.check(
        std::fs::read(trial.dir.join("mods").join(&own.file))
            .ok()
            .as_deref()
            == Some(&own_bytes[..]),
        "the own mod stays as it was",
    );
    trial.show(Kind::Mod).await;
    let own_now = trial.item(Kind::Mod, case.own).await;
    trial.note(format!(
        "the own mod after the update: {:?}",
        own_now.map(|item| (item.on, item.fits, item.made_for))
    ));

    let mut started = trial.start().await;
    if !started {
        // The own mods that the list says will not run are turned off, which the
        // app leaves to the user.
        let unfit: Vec<Item> = trial
            .list(Kind::Mod)
            .await
            .into_iter()
            .filter(|item| !item.in_pack && !item.fits && item.on)
            .collect();
        let names: Vec<&str> = unfit.iter().map(|item| item.file.as_str()).collect();
        trial.note(format!(
            "it does not start with the own mods on; flagged as not fitting: {names:?}"
        ));
        trial.check(!unfit.is_empty(), "the list flags what keeps it off");
        let done = trial
            .edit(unfit.into_iter().map(|item| Edit::Off(item.at)).collect())
            .await;
        trial.check(done.told == Told::Now, "they are turned off at once");
        started = trial.start().await;
    }
    trial.check(started, "the server of the new pack starts");
    if started {
        trial.stop().await;
    }
    trial.note(format!(
        "kept files after the run: {:?}",
        kept_settings(&trial.world.ctx, &trial.id)
    ));

    let undo = trial.backups.undo_of_pack(&trial.id);
    let Some(undo) = undo else {
        trial.check(false, "the update can be taken back");
        return trial.end();
    };
    trial.note(format!("undo offers {} {:?}", undo.name, undo.number));
    let start = Instant::now();
    trial
        .backups
        .undo_pack(&trial.id, &undo, true)
        .await
        .unwrap();
    trial.note(format!("taken back in {}", seconds(start.elapsed())));
    let after_undo = snapshot(&trial.dir);
    trial.check(
        same_as(
            &trial,
            "right after taking back, without logs and the locks of worlds",
            &before,
            &after_undo,
            is_left_by_runs,
        ),
        "taking back leaves the folder as it was before the update",
    );
    let version = pack_version_noted(&trial);
    trial.check(
        version == before_version,
        format!("the pack is the old one again: {version:?}"),
    );
    trial.check(
        !trial.dir.join(CARRIED).exists(),
        "nothing of the record is left in the folder",
    );
    trial.show(Kind::Mod).await;
    trial.note(format!(
        "kept files after taking back: {:?}",
        kept_settings(&trial.world.ctx, &trial.id)
    ));
    if trial.check(trial.start().await, "it starts after taking back") {
        trial.stop().await;
    }
    let ran = snapshot(&trial.dir);
    same_as(
        &trial,
        "after a start and stop, without what a run writes",
        &before,
        &ran,
        is_written_by_a_run,
    );
    if let Some(project) = case.too_old {
        needs_newer_library(&trial, project).await;
    }
    trial.end();
}

/// A mod is put in that needs a newer library than the pack has, which the app
/// leaves as it is. What the server says of it is noted, and the app has to
/// offer to take the change back.
async fn needs_newer_library(trial: &Trial, project: &str) {
    let done = trial.put(Kind::Mod, project, None).await;
    let started = trial.start().await;
    trial.note(format!(
        "with {project} and the pack's older library it starts: {started}"
    ));
    trial.show(Kind::Mod).await;
    if started {
        trial.stop().await;
        return;
    }
    let offered = trial.world.ctx.contents.failed_after(&trial.id);
    trial.check(
        offered.as_ref() == Some(&done.change),
        format!("the change is offered to be taken back: {offered:?}"),
    );
    trial
        .world
        .ctx
        .contents
        .take_back(&trial.backups, &trial.id, done.change)
        .await
        .unwrap();
    if trial.check(
        trial.start().await,
        "it starts once the change is taken back",
    ) {
        trial.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server of a modpack"]
async fn pack_fabric() {
    live3("s3-pack-fabric", |world, asked| async move {
        pack_update_and_back(world, asked, FABRIC_PACK).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server of a modpack"]
async fn pack_neoforge() {
    live3("s3-pack-neoforge", |world, asked| async move {
        pack_update_and_back(world, asked, NEOFORGE_PACK).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server of a server pack"]
async fn pack_server_zip() {
    live3("s3-pack-zip", |world, asked| async move {
        pack_update_and_back(world, asked, SERVER_PACK).await;
    })
    .await;
}

// ---- 3. A whole backup before and after an update

/// The mods of the folder, and those the list says are of the pack.
async fn mods_of(trial: &Trial) -> (Vec<String>, BTreeSet<String>) {
    let of_pack = trial
        .list(Kind::Mod)
        .await
        .into_iter()
        .filter(|item| item.in_pack)
        .map(|item| item.file)
        .collect();
    (trial.files("mods"), of_pack)
}

/// Puts a whole backup back and looks at what the app says of the pack.
async fn put_back(
    trial: &Trial,
    what: &str,
    backup: &str,
    version: &str,
    mods: &(Vec<String>, BTreeSet<String>),
) {
    trial
        .backups
        .restore(&trial.id, Tab::Manual, backup, What::Whole, true)
        .await
        .unwrap();
    trial.check(
        !trial.dir.join(CARRIED).exists(),
        format!("{what}: nothing of the record is left in the folder"),
    );
    let told = pack_version_noted(trial);
    trial.check(
        told.as_deref() == Some(version),
        format!("{what}: the app says the pack is {version}: {told:?}"),
    );
    let has = mods_of(trial).await;
    trial.check(
        &has == mods,
        format!("{what}: the mods and those of the pack are as they were then: {has:?}"),
    );
    if trial.check(trial.start().await, format!("{what}: it starts")) {
        trial.stop().await;
    }
    trial.check(
        !trial.dir.join(CARRIED).exists(),
        format!("{what}: nothing of the record is left after a run"),
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server of a modpack"]
async fn backup_around_a_pack_update() {
    live3("s3-backup", |world, asked| async move {
        let case = FABRIC_PACK;
        let trial = server_of_pack(world, asked, case).await;
        if !trial.check(trial.start().await, "the server of the pack starts") {
            return trial.end();
        }
        trial.stop().await;
        let old = (case.old.to_string(), mods_of(&trial).await);
        let before = trial.backups.manual(&trial.id, "before").await.unwrap();
        trial.check(
            !trial.dir.join(CARRIED).exists(),
            "a backup leaves nothing of the record in the folder",
        );
        update_to_new(&trial, &case).await;
        if trial.check(trial.start().await, "the server of the new pack starts") {
            trial.stop().await;
        }
        let new = (case.new.to_string(), mods_of(&trial).await);
        trial.note(format!("mods before: {:?}", old.1.0));
        trial.note(format!("mods after: {:?}", new.1.0));
        let after = trial.backups.manual(&trial.id, "after").await.unwrap();
        put_back(
            &trial,
            "the backup from before",
            &before.info.id,
            &old.0,
            &old.1,
        )
        .await;
        put_back(
            &trial,
            "the backup from after",
            &after.info.id,
            &new.0,
            &new.1,
        )
        .await;
        trial.end();
    })
    .await;
}

// ---- 4. 150 mods of real packs

/// Does the work and notes how long it took and what it asked.
async fn timed(trial: &Trial, what: &str, work: impl Future<Output = mcsm_core::Result<()>>) {
    let before = trial.asked.count();
    let start = Instant::now();
    work.await.unwrap();
    trial.note(format!(
        "{what}: {}, {}",
        seconds(start.elapsed()),
        trial.asked.since(before)
    ));
}

/// The mods of a server pack, taken from its zip by their names alone.
fn mods_in_zip(zip: &Path, to: &Path, mods: &mut Vec<PathBuf>) {
    let file = std::fs::File::open(zip).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).unwrap();
        let name = entry.name().unwrap().into_owned();
        let Some(name) = name.strip_prefix("mods/") else {
            continue;
        };
        if name.contains(['/', '\\']) || !name.ends_with(".jar") {
            continue;
        }
        let at = to.join(name);
        std::io::copy(&mut entry, &mut std::fs::File::create(&at).unwrap()).unwrap();
        mods.push(at);
    }
}

/// The server's mods that an `.mrpack` names, downloaded from Modrinth's host.
async fn mods_in_mrpack(world: &World, pack: &Path, to: &Path, most: usize) -> Vec<PathBuf> {
    let index: serde_json::Value = {
        let file = std::fs::File::open(pack).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        serde_json::from_reader(zip.by_name("modrinth.index.json").unwrap()).unwrap()
    };
    let mut mods = Vec::new();
    for entry in index["files"].as_array().unwrap() {
        if mods.len() == most {
            break;
        }
        let path = entry["path"].as_str().unwrap();
        let Some(name) = path.strip_prefix("mods/") else {
            continue;
        };
        let url = entry["downloads"][0].as_str().unwrap();
        if name.contains(['/', '\\'])
            || entry["env"]["server"] == "unsupported"
            || !url.starts_with("https://cdn.modrinth.com/")
        {
            continue;
        }
        let file = VersionFile {
            name: name.to_string(),
            url: url.to_string(),
            sha512: Sha512::from_hex(entry["hashes"]["sha512"].as_str().unwrap()).unwrap(),
            size: entry["fileSize"].as_u64().unwrap(),
        };
        // In the cache under its hash, as the app keeps what it downloads.
        let kept = world
            .ctx
            .paths
            .cache
            .join("content")
            .join(file.sha512.hex());
        had(world, &file, &kept).await;
        let at = to.join(name);
        if !at.exists() {
            std::fs::copy(&kept, &at).unwrap();
            mods.push(at);
        }
    }
    mods
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth about 150 downloaded mods; run it with --release"]
async fn a_hundred_and_fifty_mods() {
    const MODS: usize = 150;
    live3("s3-many", |world, asked| async move {
        let trial = Trial::new(
            world.clone(),
            asked.clone(),
            ServerKind::Fabric,
            "26.4.1",
            1024,
        )
        .await;
        let pool = world.root.join("pool");
        std::fs::create_dir_all(&pool).unwrap();
        let case = SERVER_PACK;
        let Source::File(zip) = source(&world, &case, case.old).await else {
            panic!("a server pack is a file");
        };
        let mut mods = Vec::new();
        mods_in_zip(&zip, &pool, &mut mods);
        trial.note(format!("{} mods of the server pack", mods.len()));
        let big = pack_version(&world, "create_plus", "k7PtqZif").await;
        let file = big.main_file().unwrap();
        let kept = world.common.dir.join("stage3-files").join(&file.name);
        had(&world, file, &kept).await;
        let more = mods_in_mrpack(&world, &kept, &pool, MODS - mods.len()).await;
        trial.note(format!("{} mods of an .mrpack", more.len()));
        mods.extend(more);
        assert_eq!(mods.len(), MODS, "not {MODS} mods");
        let into = trial.dir.join("mods");
        std::fs::create_dir_all(&into).unwrap();
        for file in &mods {
            std::fs::copy(file, into.join(file.file_name().unwrap())).unwrap();
        }
        let megabytes: u64 = mods.iter().map(|file| file.metadata().unwrap().len()).sum();
        trial.note(format!(
            "{MODS} mods, {} MB, in mods/",
            megabytes / (1024 * 1024)
        ));

        let contents = world.ctx.contents.clone();
        let listed = Instant::now();
        let first = trial.list(Kind::Mod).await;
        trial.note(format!(
            "the list before anything is asked: {} rows in {}",
            first.len(),
            seconds(listed.elapsed())
        ));
        for round in ["first", "second"] {
            let what = format!("recognising the {round} time");
            timed(&trial, &what, contents.recognise(&trial.id)).await;
            let what = format!("looking for updates the {round} time");
            timed(&trial, &what, contents.look_for_updates(&trial.id)).await;
        }
        let now = trial.list(Kind::Mod).await;
        let known = now
            .iter()
            .filter(|item| matches!(item.from, From::Modrinth { .. }))
            .count();
        let newer = now.iter().filter(|item| item.newer.is_some()).count();
        trial.note(format!(
            "{} rows, {known} known to Modrinth, {newer} with a newer version",
            now.len()
        ));
        trial.check(now.len() == MODS, "every mod is listed");

        // The app is started anew: what was noted is read from the disk.
        let again = World::open_asking(
            &trial.world.name,
            trial.world.root.clone(),
            false,
            Some(trial.world.ctx.paths.cache.clone()),
            Some(asked.clone()),
        );
        let before = asked.count();
        let start = Instant::now();
        again.ctx.contents.recognise(&trial.id).await.unwrap();
        trial.note(format!(
            "recognising after the app is started anew: {}, {}",
            seconds(start.elapsed()),
            asked.since(before)
        ));

        // The limit of hashes in one request: the app's own client, asked about
        // more than it puts into one, of which only the real ones are known.
        let real: Vec<Sha512> = mods
            .iter()
            .map(|file| {
                let bytes = std::fs::read(file).unwrap();
                Sha512(Sha512Hasher::digest(&bytes).into())
            })
            .collect();
        let made_up = (0..500u32).map(|number| {
            Sha512(Sha512Hasher::digest(format!("no file {number}").as_bytes()).into())
        });
        let all: Vec<Sha512> = real.iter().copied().chain(made_up).collect();
        let modrinth = Modrinth::new(asked.clone());
        let before = asked.count();
        let start = Instant::now();
        let found = modrinth.by_hashes(&all).await.unwrap();
        trial.note(format!(
            "asked about {} hashes: {} found in {}, {}",
            all.len(),
            found.len(),
            seconds(start.elapsed()),
            asked.since(before)
        ));
        trial.check(found.len() == known, "the known ones are all found");
        let wanted: Fit = fit(ServerKind::Fabric, None, "26.4.1", Kind::Mod).unwrap();
        let before = asked.count();
        let newest = modrinth.newest(&all, &wanted, false).await.unwrap();
        trial.note(format!(
            "asked for the newest of {} hashes: {} answered, {}",
            all.len(),
            newest.len(),
            asked.since(before)
        ));
        let most = asked
            .questions
            .lock()
            .unwrap()
            .iter()
            .map(|question| question.hashes)
            .max();
        trial.check(
            most.is_some_and(|most| most <= 500),
            format!("no request named more than 500 hashes: {most:?}"),
        );
        trial.end();
    })
    .await;
}

// ---- 5. Data packs and terrain

/// The data packs of the world as the server lists them.
async fn packs_on(trial: &Trial) -> String {
    trial
        .answer(
            "datapack list enabled",
            &["data pack(s) enabled", "no data packs"],
        )
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server"]
async fn data_packs_in_a_new_and_in_a_made_world() {
    live3("s3-datapacks", |world, asked| async move {
        // A new world.
        let trial = Trial::new(
            world.clone(),
            asked.clone(),
            ServerKind::Vanilla,
            "26.4.1",
            1024,
        )
        .await;
        trial.check(worlds_of(&trial).is_empty(), "there is no world yet");
        let done = trial.put(Kind::DataPack, "continents", None).await;
        trial.check(
            done.told == Told::Now,
            "a data pack is put in before there is a world",
        );
        trial.note(format!(
            "world/datapacks: {:?}",
            trial.files("world/datapacks")
        ));
        trial.show(Kind::DataPack).await;
        if trial.check(trial.start().await, "the server with a new world starts") {
            let told = packs_on(&trial).await;
            trial.check(
                told.contains("Continents"),
                format!("the new world uses it: {told:?}"),
            );
            trial.stop().await;
        }
        let terrain = trial.item(Kind::DataPack, "continents").await;
        trial.check(
            terrain.is_some_and(|item| item.makes_terrain),
            "it is told to make terrain",
        );

        // Into the world that is there now, with the server on.
        if !trial.check(trial.start().await, "it starts again") {
            return trial.end();
        }
        let done = trial.put(Kind::DataPack, "players-drop-heads", None).await;
        trial.check(
            done.told == Told::AtNextStart,
            "it waits while the server is on",
        );
        let told = packs_on(&trial).await;
        trial.check(
            !told.contains("drop-heads"),
            format!("it is not used yet: {told:?}"),
        );
        trial.stop().await;
        if trial.check(trial.start().await, "it starts with the second data pack") {
            let told = packs_on(&trial).await;
            trial.check(
                told.contains("drop-heads"),
                format!("the world uses it: {told:?}"),
            );
            trial.check(
                told.contains("Continents"),
                format!("and the first: {told:?}"),
            );
            trial.stop().await;
        }
        trial.note(format!(
            "world/datapacks: {:?}",
            trial.files("world/datapacks")
        ));
        trial.show(Kind::DataPack).await;
        trial.end();
    })
    .await;
}

/// The worlds of the server, by their names.
fn worlds_of(trial: &Trial) -> Vec<String> {
    let server = trial
        .world
        .ctx
        .store
        .with_server(&trial.id, |server| Ok(server.clone()))
        .unwrap();
    worlds(&server)
        .unwrap()
        .into_iter()
        .map(|world| world.name)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "asks Modrinth and runs a real server"]
async fn terrain_mod_on_a_made_world() {
    live3("s3-terrain", |world, asked| async move {
        let trial = Trial::new(world, asked, ServerKind::Fabric, "26.4.1", 2048).await;
        if !trial.check(trial.start().await, "the server starts and makes its world") {
            return trial.end();
        }
        trial.stop().await;
        trial.note(format!("worlds: {:?}", worlds_of(&trial)));
        trial.check(!worlds_of(&trial).is_empty(), "a world is there");
        let contents = trial.world.ctx.contents.clone();
        let choice = contents
            .choose(&trial.id, Kind::Mod, "terralith", None)
            .await
            .unwrap();
        trial.note(format!(
            "what putting it in is told: puts {}, along {:?}, clashes {:?}, missing {:?}",
            choice.puts.len(),
            choice.along,
            choice.clashes,
            choice.missing
        ));
        trial.change(choice).await;
        contents.recognise(&trial.id).await.unwrap();
        trial.show(Kind::Mod).await;
        let item = trial.item(Kind::Mod, "terralith").await;
        trial.check(
            item.is_some_and(|item| item.makes_terrain),
            "Terralith is told to make terrain, by which turning it off is asked about",
        );
        if trial.check(
            trial.start().await,
            "it starts with terrain added to its world",
        ) {
            trial.loaded("with terrain", &["- terralith "]);
            let lines = trial.spoken("terralith");
            trial.note(format!("lines of it: {:?}", &lines[..lines.len().min(5)]));
            trial.stop().await;
        }
        // For the report: the same file once the app has to ask what it is, as
        // for one that was put into the folder by hand.
        contents.forget(&trial.id);
        contents.recognise(&trial.id).await.unwrap();
        let item = trial.item(Kind::Mod, "terralith").await;
        trial.note(format!(
            "recognised anew from the folder it makes terrain: {:?}",
            item.map(|item| item.makes_terrain)
        ));
        trial.end();
    })
    .await;
}

//! Kept cores, the change of a core and the copy of a server, with real servers:
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --release --test live -- --ignored --test-threads=1 stage25::
//!
//! One trial for each line of the design, so that one can be run alone. What a
//! trial finds to be other than the design says is noted and the trial goes on;
//! it fails at its end and its folder stays.

use super::*;

use std::sync::atomic::AtomicU32;

use mcsm_core::backup::{Auto, Backups, Cause, Tab, What};
use mcsm_core::copy::{CopyPick, CopyRequest};
use mcsm_core::core_change::{CanChange, CoreWish};
use mcsm_core::install::{InstallWarning, Step as InstallStep, install_with};
use mcsm_core::java::JavaNeed;
use mcsm_core::jobs::{JobState, JobView};
use mcsm_core::level::level_version;
use mcsm_core::model::JavaVendor;
use mcsm_core::plans::{Schedule, TimeOfDay, When};
use mcsm_core::provider::{Build, GameVersion, InstallPlan, Provider};
use sha2::{Digest, Sha256};

/// How much memory each server of these trials gets.
const MB: u32 = 1024;

/// The three dimensions: a short name, the name of the game, the height of the
/// marks and the block that marks it.
const DIMS: [(&str, &str, u32, &str); 3] = [
    (
        "overworld",
        "minecraft:overworld",
        200,
        "minecraft:gold_block",
    ),
    (
        "nether",
        "minecraft:the_nether",
        100,
        "minecraft:emerald_block",
    ),
    ("end", "minecraft:the_end", 200, "minecraft:crying_obsidian"),
];
/// Where the marks are that are made before a change, and after it.
const THEN: u32 = 0;
const LATER: u32 = 2;
const TIME_THEN: u32 = 13_000;
const TIME_LATER: u32 = 6_000;
/// In a line of a server, without regard to case, these can speak of a damaged
/// or new world.
const DAMAGE: [&str; 10] = [
    "corrupt",
    "damaged",
    "region file",
    "regionfile",
    "exception reading",
    "failed to read",
    "failed to load",
    "couldn't load",
    "could not load",
    "wrong location",
];

struct Rig {
    world: Arc<World>,
    id: String,
    dir: PathBuf,
    backups: Arc<Backups>,
    wrong: Mutex<Vec<String>>,
    /// What `seed` answered at the first start.
    seed: Mutex<Option<String>>,
    /// How many starts there were, for the names of the logs.
    starts: AtomicU16,
    /// Whether a thunder was set, which only some versions can be asked about.
    thunder: AtomicBool,
    /// What the clock of the overworld is to show.
    time: AtomicU32,
    /// What the clock of the End is to show, 0 where none was set.
    end_time: AtomicU32,
}

/// The cache that all these trials share: what is kept of a core in one of them
/// is used by the others.
fn shared_cache() -> PathBuf {
    Common::get().dir.join("stage25-cache")
}

/// `live` with the shared cache.
async fn live25<F>(name: &str, plain: bool, body: impl FnOnce(Arc<World>) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let cache = shared_cache();
    live_sharing(name, plain, Some(cache), body).await;
}

/// The words for the kind in a version of the game: the older one first.
fn rule_names() -> [&'static str; 2] {
    ["keepInventory", "keep_inventory"]
}

impl Rig {
    async fn new(world: Arc<World>, kind: ServerKind, game: &str) -> Rig {
        Rig::new_of(world, kind, None, game).await
    }

    async fn new_of(
        world: Arc<World>,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Rig {
        // The dialog of a change fetches the list of versions, without which a
        // world cannot be told to be from before 26.1.
        world.ctx.catalog.refresh_all().await;
        let order = Order {
            loader,
            ..order(kind, game, MB)
        };
        let installed = world.install(order).await;
        let Server { dir, config } = installed.server;
        let id = config.id.clone();
        let backups = Backups::new(world.ctx.clone(), world.supervisor.clone());
        Rig {
            world,
            id,
            dir,
            backups,
            wrong: Mutex::default(),
            seed: Mutex::default(),
            starts: AtomicU16::new(0),
            thunder: AtomicBool::new(false),
            time: AtomicU32::new(TIME_THEN),
            end_time: AtomicU32::new(0),
        }
    }

    /// A rig for a server that is installed already.
    fn on(world: Arc<World>, id: String, dir: PathBuf) -> Rig {
        let backups = Backups::new(world.ctx.clone(), world.supervisor.clone());
        Rig {
            world,
            id,
            dir,
            backups,
            wrong: Mutex::default(),
            seed: Mutex::default(),
            starts: AtomicU16::new(0),
            thunder: AtomicBool::new(false),
            time: AtomicU32::new(TIME_THEN),
            end_time: AtomicU32::new(0),
        }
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

    fn config(&self) -> ServerConfig {
        let text = std::fs::read(self.dir.join("server.json")).unwrap();
        serde_json::from_slice(&text).unwrap()
    }

    fn lines_since(&self, seq: u64) -> Vec<mcsm_core::run::ConsoleLine> {
        let (lines, _) = self.world.supervisor.console(&self.id);
        lines.into_iter().filter(|line| line.seq > seq).collect()
    }

    fn last_line(&self) -> u64 {
        let (lines, _) = self.world.supervisor.console(&self.id);
        lines.last().map_or(0, |line| line.seq)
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
            assert!(
                start.elapsed() < PATIENCE,
                "no answer to {command:?}:\n{}",
                self.world.tail(&self.id)
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// The same for a command that needs the chunk, which may not be there yet.
    async fn loaded(&self, command: &str, any: &[&str]) -> String {
        let mut any = any.to_vec();
        any.push("not loaded");
        let start = Instant::now();
        loop {
            let told = self.answer(command, &any).await;
            if !told.contains("not loaded") || start.elapsed() > PATIENCE {
                return told;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn start(&self) {
        let before = self.last_line();
        let took = self.world.start(&self.id).await;
        self.done_since(before).await;
        let count = self.starts.fetch_add(1, Ordering::SeqCst) + 1;
        let config = self.config();
        self.note(format!(
            "start {count}: {:?} {} build {} in {}",
            config.kind,
            config.game,
            config.build,
            seconds(took)
        ));
        self.keep_log(
            before,
            &format!("start{count}-{:?}-{}", config.kind, config.game),
        );
    }

    /// Forge counts as on a moment before its server takes commands.
    async fn done_since(&self, before: u64) {
        let start = Instant::now();
        let done = |line: &mcsm_core::run::ConsoleLine| {
            line.level != Level::Input && line.text.contains("Done (")
        };
        while !self.lines_since(before).iter().any(done) {
            assert!(
                start.elapsed() < START_LIMIT,
                "it does not say that it is done"
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// Keeps what a start printed, and looks for words of harm and of changes of
    /// the world.
    fn keep_log(&self, before: u64, name: &str) {
        let lines = self.lines_since(before);
        let text: String = lines
            .iter()
            .map(|line| format!("{:?} {}\n", line.level, line.text))
            .collect();
        std::fs::write(self.world.result(&format!("-{name}")), text).unwrap();
        let spoken = |words: &[&str]| -> Vec<String> {
            lines
                .iter()
                .filter(|line| line.level != Level::Input)
                .filter(|line| {
                    let lower = line.text.to_lowercase();
                    words.iter().any(|word| lower.contains(word))
                })
                .map(|line| line.text.clone())
                .collect()
        };
        let damage = spoken(&DAMAGE);
        if !damage.is_empty() {
            self.note(format!("  words of harm: {damage:#?}"));
        }
        let moved = spoken(&["migrat", "convert", "moving", "upgrad", "dimension"]);
        if !moved.is_empty() {
            self.note(format!("  words of moving: {moved:#?}"));
        }
    }

    async fn stop(&self) {
        // What the server holds in memory is written out by the stop.
        self.world.stop(&self.id).await;
        self.layout();
        self.reads_level();
    }

    /// Whether the reader of the app tells the version from the real level file,
    /// which is kept beside the results.
    fn reads_level(&self) {
        let config = self.config();
        let file = self.dir.join("world/level.dat");
        let read = level_version(&file);
        let name = read
            .as_ref()
            .map(|version| version.as_ref().map(|v| v.name.clone()));
        // Spigot writes this behind the name since 1.21.11, as its own.
        let plain = |name: &str| name.trim_end_matches(" Unobfuscated") == config.game;
        self.check(
            matches!(&name, Ok(Some(name)) if plain(name)),
            format!(
                "the level file says {name:?}, the server is {}",
                config.game
            ),
        );
        let kept = format!("-level-{:?}-{}.dat", config.kind, config.game);
        std::fs::copy(&file, self.world.result(&kept)).unwrap();
    }

    /// Notes where the files of the worlds are, without the region files.
    fn layout(&self) {
        let mut found = Vec::new();
        for item in std::fs::read_dir(&self.dir).unwrap().flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            if item.path().is_dir() && name.starts_with("world") {
                list_below(&self.dir, &item.path(), &mut found);
            }
        }
        found.sort();
        let mut folders: BTreeMap<String, usize> = BTreeMap::new();
        let mut files = Vec::new();
        for (path, _) in found {
            let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
            if name.ends_with(".mca") || folder.ends_with("playerdata") {
                *folders.entry(folder.to_string()).or_default() += 1;
            } else {
                files.push(path);
            }
        }
        self.note(format!("  regions: {folders:?}"));
        self.note(format!("  files: {files:?}"));
    }

    // ---- The marks

    async fn force(&self, dim: &str) {
        self.answer(
            &format!("execute in {dim} run forceload add 0 0"),
            &["force loaded", "forced", "No chunks"],
        )
        .await;
    }

    async fn set_marks(&self, at: u32) {
        for (name, dim, height, block) in DIMS {
            self.force(dim).await;
            let set = format!("execute in {dim} run setblock {at} {height} 0 {block}");
            let told = self
                .loaded(
                    &set,
                    &["Changed the block", "Could not set", "outside of the world"],
                )
                .await;
            self.check(
                told.contains("Changed the block"),
                format!("the mark of the {name} at x={at} is set: {told:?}"),
            );
        }
    }

    async fn has_mark(&self, dim: &str, height: u32, at: u32, block: &str) -> bool {
        let test = format!("execute in {dim} if block {at} {height} 0 {block}");
        let told = self.loaded(&test, &["Test passed", "Test failed"]).await;
        told.contains("Test passed")
    }

    /// Which of the two names the game of this version has for the rule.
    async fn rule_name(&self) -> &'static str {
        for name in rule_names() {
            let told = self
                .answer(
                    &format!("gamerule {name}"),
                    &["currently set to", "Incorrect argument", "Unknown"],
                )
                .await;
            if told.contains("currently set to") {
                return name;
            }
        }
        panic!(
            "no rule for keeping the inventory: {}",
            self.world.tail(&self.id)
        );
    }

    async fn daylight_stops(&self) {
        for name in ["doDaylightCycle", "advance_time"] {
            let told = self
                .answer(
                    &format!("gamerule {name} false"),
                    &["set to", "Incorrect argument", "Unknown"],
                )
                .await;
            if told.contains("set to") {
                return;
            }
        }
        panic!("no rule for the daylight: {}", self.world.tail(&self.id));
    }

    async fn set_time(&self, time: u32) {
        // "Set the time to 13000" before 26.1, "Set minecraft:overworld to 13000" since.
        self.answer(
            &format!("time set {time}"),
            &["Set the time", "Set minecraft:"],
        )
        .await;
    }

    async fn time(&self) -> String {
        let told = self
            .answer(
                "time query daytime",
                &["The time is", "Incorrect argument", "Can't find"],
            )
            .await;
        if told.contains("The time is") {
            return told;
        }
        // Since 26.1 the clock is asked for.
        self.answer("time query time", &["is at", "Incorrect argument"])
            .await
    }

    /// Whether it thunders, as far as the version takes a predicate written in the
    /// command.
    async fn thunders(&self) -> Option<String> {
        if !self.knows_predicates() {
            return None;
        }
        let mut last = String::new();
        for key in ["type", "condition"] {
            let test = format!(
                "execute if predicate {{{key}:\"minecraft:weather_check\",thundering:true}}"
            );
            last = self
                .answer(
                    &test,
                    &[
                        "Test passed",
                        "Test failed",
                        "Failed to parse",
                        "Incorrect argument",
                    ],
                )
                .await;
            if last.contains("Test ") {
                break;
            }
        }
        Some(last)
    }

    async fn seed(&self) -> String {
        let told = self.answer("seed", &["Seed: ["]).await;
        told[told.find("Seed: [").unwrap()..].to_string()
    }

    /// Whether the version of the server takes a predicate written in the command,
    /// which versions since 1.20.5 do.
    fn knows_predicates(&self) -> bool {
        let game = self.config().game;
        !game.starts_with("1.20.1") && !game.starts_with("1.19") && !game.starts_with("1.18")
    }

    /// The state of the world that goes with the marks: a game rule, a time that
    /// stays, the seed and, where it can be read, the weather.
    async fn set_state(&self) {
        let rule = self.rule_name().await;
        self.answer(&format!("gamerule {rule} true"), &["set to"])
            .await;
        self.daylight_stops().await;
        self.set_time(TIME_THEN).await;
        let seed = self.seed().await;
        *self.seed.lock().unwrap() = Some(seed.clone());
        if self.knows_predicates() {
            self.answer(
                "weather thunder 1000000",
                &["Set the weather", "Changing to"],
            )
            .await;
            self.thunder.store(true, Ordering::SeqCst);
        }
        self.note(format!("state: rule {rule} true, time {TIME_THEN}, {seed}"));
    }

    async fn read_state(&self, after_what: &str) {
        let rule = self.rule_name().await;
        let told = self
            .answer(&format!("gamerule {rule}"), &["currently set to"])
            .await;
        self.check(
            told.ends_with("true"),
            format!("after {after_what} the game rule is kept: {told:?}"),
        );
        let expected = self.time.load(Ordering::SeqCst);
        let time = self.time().await;
        self.check(
            time.contains(&format!(" {expected}")),
            format!("after {after_what} the time is {expected}: {time:?}"),
        );
        let end = self.end_time.load(Ordering::SeqCst);
        if end != 0 {
            let told = self
                .answer("time of minecraft:the_end query time", &["is at"])
                .await;
            self.check(
                told.contains(&format!(" {end}")),
                format!("after {after_what} the clock of the End is at {end}: {told:?}"),
            );
        }
        let seed = self.seed().await;
        let was = self.seed.lock().unwrap().clone().unwrap();
        self.check(
            seed == was,
            format!("after {after_what} the seed is {was}: {seed}"),
        );
        let thunder = self.thunder.load(Ordering::SeqCst);
        if thunder && let Some(told) = self.thunders().await {
            self.check(
                told.contains("Test passed"),
                format!("after {after_what} the thunder goes on: {told:?}"),
            );
        }
    }

    /// Reads all marks. `later` tells whether the marks made after a change are
    /// there: `None` if there are none.
    async fn read_marks(&self, after_what: &str, later: Option<bool>) {
        for (name, dim, height, block) in DIMS {
            self.force(dim).await;
            let found = self.has_mark(dim, height, THEN, block).await;
            self.check(
                found,
                format!("after {after_what} the first mark of the {name} is there: {found}"),
            );
            if let Some(expected) = later {
                let found = self.has_mark(dim, height, LATER, block).await;
                self.check(
                    found == expected,
                    format!(
                        "after {after_what} the later mark of the {name} is there: {found}, to be {expected}"
                    ),
                );
            }
        }
    }

    // ---- The change

    async fn change(&self, kind: ServerKind, loader: Option<ArclightLoader>, game: &str) -> bool {
        self.change_to(kind, loader, game, None).await
    }

    async fn change_to(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
        build: Option<String>,
    ) -> bool {
        room().await;
        let wish = CoreWish {
            kind,
            loader,
            game: game.to_string(),
            build,
        };
        let (concerns, may_exceed, seen) = match self.backups.can_change_core(&self.id, &wish).await
        {
            CanChange::Yes {
                concerns,
                may_exceed,
                seen,
            } => (concerns, may_exceed, seen),
            CanChange::No(error) => {
                self.note(format!("refused: {kind:?} {game}: {error:?}"));
                return false;
            }
        };
        self.note(format!(
            "can change to {kind:?} {game}: concerns {concerns:?}, may exceed {may_exceed}"
        ));
        let start = Instant::now();
        let done = self.backups.change_core(&self.id, wish, seen, true).await;
        let took = seconds(start.elapsed());
        match done {
            Ok(()) => {
                let config = self.config();
                self.note(format!(
                    "changed to {:?} {} build {} in {took}",
                    config.kind, config.game, config.build
                ));
                self.check(
                    config.kind == kind && config.game == game,
                    "server.json names the new core",
                );
                self.check(
                    self.world.supervisor.state(&self.id).borrow().state == RunState::Stopped,
                    "it is off after the change",
                );
                true
            }
            Err(error) => {
                self.check(
                    false,
                    format!("the change to {kind:?} {game} after {took}: {error:?}"),
                );
                false
            }
        }
    }

    async fn undo(&self) -> bool {
        room().await;
        let Some(undo) = self.backups.undo_of_core(&self.id) else {
            self.check(false, "the change can be taken back");
            return false;
        };
        self.note(format!(
            "undo offers {:?} {} (backup {}, reachable {})",
            undo.kind, undo.game, undo.backup, undo.reachable
        ));
        let start = Instant::now();
        match self.backups.undo_core(&self.id, &undo, true).await {
            Ok(()) => {
                let config = self.config();
                self.note(format!(
                    "undone to {:?} {} in {}",
                    config.kind,
                    config.game,
                    seconds(start.elapsed())
                ));
                self.check(
                    config.kind == undo.kind && config.game == undo.game,
                    "server.json names the core from before",
                );
                self.check(
                    self.backups.undo_of_core(&self.id).is_none(),
                    "nothing is left to take back",
                );
                true
            }
            Err(error) => {
                self.check(false, format!("the undo: {error:?}"));
                false
            }
        }
    }

    /// The first run: the settings that keep it small, the marks and the state.
    async fn mark_first(&self) {
        let file = properties_file(&self.dir, ServerKind::Vanilla);
        let changes = [
            entry("view-distance", Value::Int(4)),
            entry("simulation-distance", Value::Int(4)),
        ];
        config::save(&self.dir, &file, &changes).unwrap();
        self.start().await;
        self.set_marks(THEN).await;
        self.set_state().await;
        self.read_marks("setting them", None).await;
        self.stop().await;
    }
}

/// Whether a copy of `from` in `to` is made, file for file, keeping the times.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for item in std::fs::read_dir(from).unwrap().flatten() {
        let (at, goes) = (item.path(), to.join(item.file_name()));
        if at.is_dir() {
            copy_tree(&at, &goes);
        } else {
            std::fs::copy(&at, &goes).unwrap();
        }
    }
}

fn list_below(root: &Path, dir: &Path, found: &mut Vec<(String, u64)>) {
    for item in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = item.path();
        if path.is_dir() {
            list_below(root, &path, found);
        } else {
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            found.push((name, item.metadata().map_or(0, |m| m.len())));
        }
    }
}

// ---- Looking at a real server

/// Looks at what a real server answers and keeps on the disk. `MCSM_PROBE` is
/// `kind|version|command;command;..`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn probe() {
    let Ok(told) = std::env::var("MCSM_PROBE") else {
        return;
    };
    let mut parts = told.splitn(3, '|');
    let kind: ServerKind = serde_json::from_str(&format!("\"{}\"", parts.next().unwrap())).unwrap();
    let game = parts.next().unwrap().to_string();
    let commands: Vec<String> = parts
        .next()
        .unwrap()
        .split(';')
        .map(str::to_string)
        .collect();
    let name: &'static str = Box::leak(format!("probe-{kind:?}-{game}").into_boxed_str());
    live25(name, false, async move |world| {
        let rig = Rig::new(world, kind, &game).await;
        rig.start().await;
        for command in commands {
            let before = rig.last_line();
            rig.world.supervisor.send(&rig.id, &command).unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            rig.note(format!("> {command}"));
            for line in rig.lines_since(before) {
                if line.level != Level::Input {
                    rig.note(format!("    {}", line.text));
                }
            }
        }
        rig.stop().await;
        rig.end();
    })
    .await;
}

// ---- There and back by two changes

/// Paper → Vanilla → Paper: what a core finds that left its own folders behind,
/// and the undo of the last change. The clocks of the overworld and the End are
/// followed where a version has them apart.
async fn there_and_back(name: &'static str, game: &'static str) {
    live25(name, false, async move |world| {
        let rig = Rig::new(world, ServerKind::Paper, game).await;
        rig.mark_first().await;
        let clocks = !game.starts_with("1.");
        if clocks {
            rig.start().await;
            rig.set_clocks(37_000, 5_000).await;
            rig.read_state("setting the clocks").await;
            rig.stop().await;
        }

        assert!(rig.change(ServerKind::Vanilla, None, game).await);
        rig.layout();
        rig.start().await;
        rig.read_marks("Paper to Vanilla", None).await;
        rig.read_state("Paper to Vanilla").await;
        // What is built while it is Vanilla.
        rig.set_marks(LATER).await;
        if clocks {
            rig.set_clocks(61_000, 9_000).await;
        }
        rig.stop().await;

        assert!(rig.change(ServerKind::Paper, None, game).await);
        rig.note("as the change back to Paper left it, before Paper runs:");
        rig.layout();
        // For the trials by hand, if Paper does not take the worlds.
        let kept = rig.world.root.join("before-paper");
        copy_tree(&rig.dir, &kept);
        rig.start().await;
        rig.read_marks("Vanilla back to Paper", Some(true)).await;
        rig.read_state("Vanilla back to Paper").await;
        rig.stop().await;

        assert!(rig.undo().await);
        rig.check(
            rig.config().kind == ServerKind::Vanilla,
            "it is Vanilla again",
        );
        rig.start().await;
        rig.read_marks("the undo of the change back", Some(true))
            .await;
        rig.read_state("the undo of the change back").await;
        rig.stop().await;
        rig.end();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn back_paper_vanilla_paper_1_20_1() {
    there_and_back("s25-back-1.20.1", "1.20.1").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn back_paper_vanilla_paper_26_4_1() {
    there_and_back("s25-back-26.4.1", "26.4.1").await;
}

/// The same, with a rule and the time set while it is Vanilla: which of the two
/// Paper takes, its own old one or the one of Vanilla.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn back_changed_while_vanilla_26_4_1() {
    live25("s25-back-changed", false, async |world| {
        let rig = Rig::new(world, ServerKind::Paper, "26.4.1").await;
        rig.mark_first().await;
        assert!(rig.change(ServerKind::Vanilla, None, "26.4.1").await);
        rig.start().await;
        rig.answer("gamerule max_entity_cramming 7", &["set to"])
            .await;
        rig.answer("gamerule keep_inventory false", &["set to"])
            .await;
        rig.set_time(TIME_LATER).await;
        rig.answer("weather clear 1000000", &["Set the weather"])
            .await;
        rig.stop().await;
        assert!(rig.change(ServerKind::Paper, None, "26.4.1").await);
        rig.start().await;
        let cramming = rig
            .answer("gamerule max_entity_cramming", &["currently set to"])
            .await;
        rig.check(
            cramming.ends_with('7'),
            format!("a rule set in Vanilla: {cramming:?}"),
        );
        let kept = rig
            .answer("gamerule keep_inventory", &["currently set to"])
            .await;
        rig.check(
            kept.ends_with("false"),
            format!("a rule changed in Vanilla: {kept:?}"),
        );
        let time = rig.time().await;
        rig.check(
            time.contains(&format!(" {TIME_LATER}")),
            format!("the time set in Vanilla: {time:?}"),
        );
        let thunder = rig.thunders().await.unwrap();
        rig.check(
            thunder.contains("Test failed"),
            format!("the weather cleared in Vanilla: {thunder:?}"),
        );
        rig.stop().await;
        rig.end();
    })
    .await;
}

// ---- The pairs of the table

/// A server is made, marked and changed; all marks are read, more is built, the
/// change is taken back and all marks are read again.
async fn pair(
    name: &'static str,
    from: ServerKind,
    from_game: &'static str,
    to: ServerKind,
    to_game: &'static str,
) {
    // BuildTools fails in a folder with spaces or letters beyond ASCII.
    live25(name, from == ServerKind::Spigot, async move |world| {
        let rig = Rig::new(world, from, from_game).await;
        rig.mark_first().await;
        let what = format!("{from:?} {from_game} to {to:?} {to_game}");

        assert!(rig.change(to, None, to_game).await);
        rig.start().await;
        rig.read_marks(&what, None).await;
        rig.read_state(&what).await;
        rig.set_marks(LATER).await;
        rig.set_time(TIME_LATER).await;
        rig.stop().await;

        assert!(rig.undo().await);
        rig.start().await;
        let after = format!("the undo of {what}");
        rig.read_marks(&after, Some(false)).await;
        rig.read_state(&after).await;
        rig.stop().await;
        rig.end();
    })
    .await;
}

macro_rules! pair {
    ($test:ident, $name:literal, $from:ident $from_game:literal, $to:ident $to_game:literal) => {
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "downloads and runs a real server"]
        async fn $test() {
            pair(
                $name,
                ServerKind::$from,
                $from_game,
                ServerKind::$to,
                $to_game,
            )
            .await;
        }
    };
}

pair!(pair_vanilla_fabric_1_20_1, "s25-va-fa-1.20.1", Vanilla "1.20.1", Fabric "1.20.1");
pair!(pair_vanilla_fabric_26_4_1, "s25-va-fa-26.4.1", Vanilla "26.4.1", Fabric "26.4.1");
pair!(pair_vanilla_paper_1_20_1, "s25-va-pa-1.20.1", Vanilla "1.20.1", Paper "1.20.1");
pair!(pair_vanilla_paper_26_4_1, "s25-va-pa-26.4.1", Vanilla "26.4.1", Paper "26.4.1");
pair!(pair_paper_purpur_1_20_1, "s25-pa-pu-1.20.1", Paper "1.20.1", Purpur "1.20.1");
pair!(pair_paper_purpur_26_4_1, "s25-pa-pu-26.4.1", Paper "26.4.1", Purpur "26.4.1");
pair!(pair_paper_vanilla_1_20_1, "s25-pa-va-1.20.1", Paper "1.20.1", Vanilla "1.20.1");
pair!(pair_paper_vanilla_26_4_1, "s25-pa-va-26.4.1", Paper "26.4.1", Vanilla "26.4.1");
pair!(pair_fabric_forge_1_20_1, "s25-fa-fo-1.20.1", Fabric "1.20.1", Forge "1.20.1");
pair!(pair_fabric_neoforge_26_4_1, "s25-fa-ne-26.4.1", Fabric "26.4.1", NeoForge "26.4.1");
pair!(pair_paper_1_20_1_to_26_4_1, "s25-pa-up", Paper "1.20.1", Paper "26.4.1");
pair!(pair_vanilla_quilt_26_4_1, "s25-va-qu-26.4.1", Vanilla "26.4.1", Quilt "26.4.1");
pair!(pair_forge_vanilla_1_20_1, "s25-fo-va-1.20.1", Forge "1.20.1", Vanilla "1.20.1");
pair!(pair_neoforge_paper_26_4_1, "s25-ne-pa-26.4.1", NeoForge "26.4.1", Paper "26.4.1");
pair!(pair_purpur_fabric_26_4_1, "s25-pu-fa-26.4.1", Purpur "26.4.1", Fabric "26.4.1");
pair!(pair_paper_vanilla_1_21_11, "s25-pa-va-1.21.11", Paper "1.21.11", Vanilla "1.21.11");
pair!(pair_spigot_vanilla_1_21_11, "s25-sp-va-1.21.11", Spigot "1.21.11", Vanilla "1.21.11");
pair!(pair_spigot_vanilla_1_20_1, "s25-sp-va-1.20.1", Spigot "1.20.1", Vanilla "1.20.1");
pair!(pair_spigot_paper_1_20_1, "s25-sp-pa-1.20.1", Spigot "1.20.1", Paper "1.20.1");

// ---- The copy of a server

/// The id and folder of a copy, and what was said of it.
struct Copied {
    id: String,
    dir: PathBuf,
    warnings: Vec<InstallWarning>,
}

fn request(from: &str, name: &str, pick: CopyPick) -> CopyRequest {
    CopyRequest {
        from: from.to_string(),
        name: name.to_string(),
        pick,
        eula_accepted: true,
        parent_dir: None,
    }
}

/// Waits until the job is over.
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

impl Rig {
    async fn copy(&self, name: &str, pick: CopyPick) -> Option<Copied> {
        let start = Instant::now();
        let job = self.world.ctx.jobs.start_copy(
            self.world.ctx.clone(),
            self.backups.clone(),
            request(&self.id, name, pick),
        );
        let view = job_over(&self.world, job).await;
        let took = seconds(start.elapsed());
        match view.state {
            JobState::Done => {
                let id = view.server_id.clone().unwrap();
                let dir = self
                    .world
                    .ctx
                    .store
                    .with_server(&id, |server| Ok(server.dir.clone()))
                    .unwrap();
                self.note(format!(
                    "copied {name:?} in {took}, warnings {:?}",
                    view.warnings
                ));
                Some(Copied {
                    id,
                    dir,
                    warnings: view.warnings,
                })
            }
            other => {
                self.check(
                    false,
                    format!("the copy {name:?} ends {other:?} after {took}"),
                );
                None
            }
        }
    }

    /// The rig of a copy, which knows what was marked in the first server.
    fn of_copy(&self, copied: &Copied) -> Rig {
        let rig = Rig::on(self.world.clone(), copied.id.clone(), copied.dir.clone());
        *rig.seed.lock().unwrap() = self.seed.lock().unwrap().clone();
        rig.thunder
            .store(self.thunder.load(Ordering::SeqCst), Ordering::SeqCst);
        rig
    }

    /// Starts it at the port it has, which the app chose, if that is free and
    /// only this PC can reach it.
    async fn start_as_it_is(&self) {
        room().await;
        let (port, at) = self.world.supervisor.listening(&self.id).unwrap();
        assert_eq!(at, Some(Ipv4Addr::LOCALHOST.into()), "not on this PC only");
        assert!(
            TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok(),
            "port {port} is taken"
        );
        self.world.used.lock().unwrap().1.insert(port);
        let before = self.last_line();
        let started =
            tokio::time::timeout(START_LIMIT, self.world.supervisor.start(&self.id, false));
        started.await.expect("it is not started in time").unwrap();
        self.world.until_running(&self.id).await;
        self.done_since(before).await;
        self.note(format!("started at port {port}, which the app gave it"));
        self.keep_log(before, "as-it-is");
    }

    /// A port no listed server but this one has.
    fn has_a_port_of_its_own(&self) -> bool {
        let (port, _) = self.world.supervisor.listening(&self.id).unwrap();
        let others = self.world.ctx.store.ids();
        others
            .iter()
            .filter(|other| **other != self.id)
            .all(|other| self.world.supervisor.listening(other).unwrap().0 != port)
    }
}

/// Every file of a folder with its hash and time.
fn fingerprint(dir: &Path) -> BTreeMap<String, (u64, [u8; 32], std::time::SystemTime)> {
    let mut found = Vec::new();
    list_below(dir, dir, &mut found);
    found
        .into_iter()
        .map(|(path, size)| {
            let at = path_below(dir, &path);
            let bytes = std::fs::read(&at).unwrap();
            let hash: [u8; 32] = Sha256::digest(&bytes).into();
            let time = std::fs::metadata(&at).unwrap().modified().unwrap();
            (path, (size, hash, time))
        })
        .collect()
}

fn path_below(dir: &Path, path: &str) -> PathBuf {
    let mut full = dir.to_path_buf();
    full.extend(path.split('/'));
    full
}

/// The loader of Arclight that has the newest version, and that version.
async fn arclight_newest(world: &World) -> (ArclightLoader, String) {
    let mut best: Option<(Vec<u32>, ArclightLoader, String)> = None;
    for loader in [
        ArclightLoader::Forge,
        ArclightLoader::NeoForge,
        ArclightLoader::Fabric,
    ] {
        let game = newest(&world.ctx.http, ServerKind::Arclight, Some(loader)).await;
        world.note(format!("Arclight {loader:?} has {game}"));
        let numbers: Vec<u32> = game.split('.').map(|part| part.parse().unwrap()).collect();
        if best.as_ref().is_none_or(|(most, _, _)| *most < numbers) {
            best = Some((numbers, loader, game));
        }
    }
    let (_, loader, game) = best.unwrap();
    (loader, game)
}

/// Each kind once, copied while it runs.
async fn copy_of_running(name: &'static str, kind: ServerKind, game: Option<&'static str>) {
    live25(name, kind == ServerKind::Spigot, async move |world| {
        let (loader, game) = match game {
            Some(game) => (None, game.to_string()),
            None => {
                let (loader, game) = arclight_newest(&world).await;
                (Some(loader), game)
            }
        };
        let rig = Rig::new_of(world, kind, loader, &game).await;
        rig.mark_first().await;
        rig.start().await;
        // Not saved yet when the copy begins.
        rig.set_marks(LATER).await;
        let before = rig.last_line();
        let copied = rig.copy("사본", CopyPick::default()).await;
        let typed: Vec<String> = rig
            .lines_since(before)
            .into_iter()
            .filter(|line| line.level == Level::Input)
            .map(|line| line.text)
            .collect();
        rig.check(
            typed.len() == 3 && typed[0] == "save-off" && typed[2] == "save-on",
            format!("a running server is told {typed:?}"),
        );
        // The answer to the app's own `save-on` may still be on its way.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let told = rig
            .answer("save-on", &["already turned on", "enabled", "Turned on"])
            .await;
        rig.check(
            told.contains("already turned on"),
            format!("saving is on after the copy: {told:?}"),
        );
        rig.check(
            matches!(
                rig.world.supervisor.state(&rig.id).borrow().state,
                RunState::Running { .. }
            ),
            "the server copied is still on",
        );
        rig.stop().await;

        let Some(copied) = copied else {
            rig.end();
            return;
        };
        rig.check(
            copied.warnings.is_empty(),
            format!("nothing is left out: {:?}", copied.warnings),
        );
        let copy = rig.of_copy(&copied);
        rig.check(
            copy.has_a_port_of_its_own(),
            "the copy has a port no other server has",
        );
        copy.start().await;
        copy.read_marks("the copy of a running server", Some(true))
            .await;
        copy.read_state("the copy of a running server").await;
        copy.stop().await;
        let wrong = copy.wrong.into_inner().unwrap();
        rig.wrong.lock().unwrap().extend(wrong);
        rig.end();
    })
    .await;
}

macro_rules! copy_running {
    ($test:ident, $name:literal, $kind:ident, $game:expr) => {
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "downloads and runs a real server"]
        async fn $test() {
            copy_of_running($name, ServerKind::$kind, $game).await;
        }
    };
}

copy_running!(
    copy_running_vanilla,
    "s25-cp-vanilla",
    Vanilla,
    Some("26.4.1")
);
copy_running!(copy_running_fabric, "s25-cp-fabric", Fabric, Some("26.4.1"));
copy_running!(copy_running_quilt, "s25-cp-quilt", Quilt, Some("26.4.1"));
copy_running!(copy_running_forge, "s25-cp-forge", Forge, Some("26.4.1"));
copy_running!(
    copy_running_neoforge,
    "s25-cp-neoforge",
    NeoForge,
    Some("26.4.1")
);
copy_running!(copy_running_paper, "s25-cp-paper", Paper, Some("26.4.1"));
copy_running!(copy_running_purpur, "s25-cp-purpur", Purpur, Some("26.4.1"));
copy_running!(copy_running_spigot, "s25-cp-spigot", Spigot, Some("26.4.1"));
copy_running!(copy_running_arclight, "s25-cp-arclight", Arclight, None);

/// Two servers of one kept core at once: the one made from it, and a copy of it
/// made while it runs, which starts beside it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs two real servers at once"]
async fn kept_two_at_once() {
    live25("s25-two", false, async |world| {
        let first = Rig::new(world.clone(), ServerKind::Paper, "26.4.1").await;
        // The second one of the kind comes from the kept core.
        let second = world.install(order(ServerKind::Paper, "26.4.1", MB)).await;
        let Server { dir, config } = second.server;
        let rig = Rig::on(world, config.id.clone(), dir);
        rig.mark_first().await;
        rig.start().await;
        let Some(copied) = rig.copy("옆의 것", CopyPick::default()).await else {
            rig.stop().await;
            rig.end();
            return;
        };
        let copy = rig.of_copy(&copied);
        rig.check(
            copy.has_a_port_of_its_own(),
            "the copy has a port no other server has",
        );
        // Both at once from here.
        copy.start_as_it_is().await;
        rig.check(
            matches!(
                rig.world.supervisor.state(&rig.id).borrow().state,
                RunState::Running { .. }
            ),
            "the first is still on beside the second",
        );
        for one in [&rig, &copy] {
            let (port, _) = one.world.supervisor.listening(&one.id).unwrap();
            let answer = status((Ipv4Addr::LOCALHOST, port).into()).await;
            one.note(format!("answers at {port}: {}", answer.motd));
        }
        copy.read_marks("starting beside the first", None).await;
        rig.read_marks("the second started", None).await;
        copy.stop().await;
        rig.stop().await;
        let _ = first;
        let wrong = copy.wrong.into_inner().unwrap();
        rig.wrong.lock().unwrap().extend(wrong);
        rig.end();
    })
    .await;
}

const NO_PARTS: CopyPick = CopyPick {
    world: false,
    content: false,
    settings: false,
    ops: false,
    whitelist: false,
    bans: false,
    plans: false,
};

/// One server with each item chosen alone, and the first as it was.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs real servers"]
async fn copy_each_item_alone() {
    live25("s25-parts", false, async |world| {
        let rig = Rig::new(world, ServerKind::Paper, "26.4.1").await;
        rig.mark_first().await;
        let put = |path: &str, text: &str| {
            let at = path_below(&rig.dir, path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        };
        put("plugins/mcsm-trial/data.yml", "claims: 3\n");
        put("config/mcsm-trial.toml", "on = true\n");
        put(
            "world/datapacks/mcsm-trial/pack.mcmeta",
            r#"{"pack":{"pack_format":88,"min_format":88,"max_format":107,"description":"mcsm"}}"#,
        );
        put("world/datapacks/mcsm-trial/data/mcsm/function/hello.mcfunction", "say hello\n");
        put(
            "ops.json",
            r#"[{"uuid":"00000000-0000-0000-0000-000000000001","name":"mcsm_op","level":4,"bypassesPlayerLimit":false}]"#,
        );
        put(
            "whitelist.json",
            r#"[{"uuid":"00000000-0000-0000-0000-000000000002","name":"mcsm_white"}]"#,
        );
        put(
            "banned-players.json",
            r#"[{"uuid":"00000000-0000-0000-0000-000000000003","name":"mcsm_banned","created":"2026-12-01 00:00:00 +0900","source":"Server","expires":"forever","reason":"trial"}]"#,
        );
        put("banned-ips.json", "[]");
        put("unknown-note.txt", "what nobody knows\n");
        // A backup folder and a schedule, which only the last item takes along.
        rig.world
            .ctx
            .plans
            .change(&rig.id, |plans| {
                plans.backup.on_stop = false;
                plans.schedules.push(Schedule {
                    id: Schedule::new_id(),
                    name: "시험 예약".to_string(),
                    on: false,
                    when: When::Daily {
                        at: TimeOfDay { hour: 6, minute: 0 },
                    },
                    steps: Vec::new(),
                    only_running: true,
                    last: None,
                });
                Ok(())
            })
            .unwrap();
        let before = fingerprint(&rig.dir);

        let picks: [(&str, CopyPick); 7] = [
            ("world", CopyPick { world: true, ..NO_PARTS }),
            ("content", CopyPick { content: true, ..NO_PARTS }),
            ("settings", CopyPick { settings: true, ..NO_PARTS }),
            ("ops", CopyPick { ops: true, ..NO_PARTS }),
            ("whitelist", CopyPick { whitelist: true, ..NO_PARTS }),
            ("bans", CopyPick { bans: true, ..NO_PARTS }),
            ("plans", CopyPick { plans: true, ..NO_PARTS }),
        ];
        let mut copies = Vec::new();
        for (part, pick) in picks {
            if let Some(copied) = rig.copy(part, pick).await {
                copies.push((part, copied));
            }
        }
        rig.check(
            fingerprint(&rig.dir) == before,
            "the server copied is byte for byte and time for time as it was",
        );

        for (part, copied) in &copies {
            let mut found = Vec::new();
            list_below(&copied.dir, &copied.dir, &mut found);
            let names: BTreeSet<String> = found.into_iter().map(|(path, _)| path).collect();
            let core = ["libraries/", "versions/", "cache/", "paper-"];
            let extra: Vec<&String> = names
                .iter()
                .filter(|path| !core.iter().any(|start| path.starts_with(start)))
                .filter(|path| !["server.json", "eula.txt", "server.properties"].contains(&path.as_str()))
                .collect();
            rig.note(format!("copy of {part} alone holds, beside core and records: {extra:?}"));
            let has = |path: &str| names.contains(path);
            let has_below = |start: &str| names.iter().any(|path| path.starts_with(start));
            let world_there = has("world/level.dat");
            rig.check(
                world_there == (*part == "world"),
                format!("{part}: the world is there: {world_there}"),
            );
            rig.check(
                has("plugins/mcsm-trial/data.yml") == (*part == "content")
                    && has("unknown-note.txt") == (*part == "content")
                    && has("config/mcsm-trial.toml") == (*part == "content"),
                format!("{part}: plugins, config and what is nothing else"),
            );
            let datapack = has_below("world/datapacks/mcsm-trial/");
            rig.check(
                datapack == (*part == "content"),
                format!("{part}: the data pack is there: {datapack}"),
            );
            // A Paper of 26.4.1 has no `bukkit.yml`.
            rig.check(
                has("commands.yml") == (*part == "settings")
                    && has("config/paper-global.yml") == (*part == "settings"),
                format!("{part}: the settings"),
            );
            // The game makes these anew where it is empty.
            let listed = |file: &str| {
                std::fs::read_to_string(path_below(&copied.dir, file))
                    .is_ok_and(|text| text.contains("mcsm_"))
            };
            rig.check(listed("ops.json") == (*part == "ops"), format!("{part}: the operators"));
            rig.check(
                listed("whitelist.json") == (*part == "whitelist"),
                format!("{part}: the white list"),
            );
            rig.check(
                listed("banned-players.json") == (*part == "bans"),
                format!("{part}: the bans"),
            );
            let plans = rig.world.ctx.plans.get(&copied.id).unwrap();
            let own = rig.world.ctx.plans.get(&rig.id).unwrap();
            let has_schedule = plans.schedules.iter().any(|one| one.name == "시험 예약");
            rig.check(
                has_schedule == (*part == "plans"),
                format!("{part}: the schedule is taken: {has_schedule}"),
            );
            if *part == "plans" {
                let old: Vec<_> = own.schedules.iter().map(|one| one.id.clone()).collect();
                let new_ids = plans
                    .schedules
                    .iter()
                    .filter(|one| one.name == "시험 예약")
                    .all(|one| !old.contains(&one.id));
                rig.check(
                    new_ids && plans.backup.dir.is_none() && !plans.backup.on_stop,
                    format!("the schedule has a new id and the backup folder is its own: {:?}", plans.backup.dir),
                );
            }
        }

        // Each starts, with the world it has or a new one.
        for (part, copied) in &copies {
            let copy = rig.of_copy(copied);
            rig.check(
                copy.has_a_port_of_its_own(),
                format!("{part}: a port no other server has"),
            );
            copy.start().await;
            if *part == "world" {
                copy.read_marks("the copy of the world alone", None).await;
            } else {
                for (name, dim, height, block) in DIMS {
                    copy.force(dim).await;
                    let found = copy.has_mark(dim, height, THEN, block).await;
                    copy.check(!found, format!("{part}: the {name} is new: the mark is there: {found}"));
                }
            }
            if *part == "content" {
                let told = copy
                    .answer("datapack list", &["mcsm-trial", "no data packs", "There are"])
                    .await;
                copy.check(
                    told.contains("mcsm-trial"),
                    format!("the data pack waits in the new world and is used: {told:?}"),
                );
            }
            copy.stop().await;
            let wrong = copy.wrong.into_inner().unwrap();
            rig.wrong.lock().unwrap().extend(wrong);
        }
        rig.check(
            fingerprint(&rig.dir) == before,
            "the server copied is still as it was after its copies ran",
        );
        rig.end();
    })
    .await;
}

/// Writes `megabytes` that do not compress below `dir`, in files of 64 MB.
fn fill(dir: &Path, megabytes: usize) {
    std::fs::create_dir_all(dir).unwrap();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut chunk = vec![0u8; 1024 * 1024];
    let mut left = megabytes;
    let mut number = 0;
    while left > 0 {
        let take = left.min(64);
        number += 1;
        let file = std::fs::File::create(dir.join(format!("mcsm-fill-{number}.bin"))).unwrap();
        let mut file = std::io::BufWriter::new(file);
        for _ in 0..take {
            for piece in chunk.as_chunks_mut::<8>().0 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *piece = seed.to_le_bytes();
            }
            file.write_all(&chunk).unwrap();
        }
        file.flush().unwrap();
        left -= take;
    }
}

/// Every folder and file right below `dir`, if it is there.
fn names_in(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|item| item.file_name().to_string_lossy().into_owned())
        .collect()
}

/// A copy that is cancelled in the middle leaves nothing behind.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn copy_cancelled_leaves_nothing() {
    live25("s25-cancel", false, async |world| {
        let rig = Rig::new(world, ServerKind::Paper, "26.4.1").await;
        rig.mark_first().await;
        fill(&rig.dir.join("world/mcsm-fill"), 1024);
        let before = fingerprint(&rig.dir);
        let parent = rig.dir.parent().unwrap().to_path_buf();
        let names = names_in(&parent);
        let listed = rig.world.ctx.store.ids();

        let job = rig.world.ctx.jobs.start_copy(
            rig.world.ctx.clone(),
            rig.backups.clone(),
            request(&rig.id, "취소할 것", CopyPick::default()),
        );
        let start = Instant::now();
        let mut views = rig.world.ctx.jobs.watch();
        let halfway = views.wait_for(|all| {
            all.iter()
                .any(|one| one.id == job && one.total.is_some_and(|total| one.done > total / 4))
        });
        tokio::time::timeout(PATIENCE, halfway)
            .await
            .unwrap()
            .unwrap();
        let made: Vec<String> = names_in(&parent.join(".installing"));
        rig.note(format!("in the middle: {made:?} in .installing"));
        rig.world.ctx.jobs.cancel(job);
        let view = job_over(&rig.world, job).await;
        rig.note(format!(
            "cancelled after {}: {:?}",
            seconds(start.elapsed()),
            view.state
        ));
        rig.check(
            matches!(view.state, JobState::Cancelled),
            format!("the job ends cancelled: {:?}", view.state),
        );
        rig.check(
            names_in(&parent.join(".installing")).is_empty(),
            format!(
                "nothing stays in .installing: {:?}",
                names_in(&parent.join(".installing"))
            ),
        );
        let after = names_in(&parent);
        rig.check(
            after.iter().filter(|name| *name != ".installing").count()
                == names.iter().filter(|name| *name != ".installing").count(),
            format!("no folder is added: {names:?} then {after:?}"),
        );
        rig.check(rig.world.ctx.store.ids() == listed, "no server is listed");
        rig.check(
            fingerprint(&rig.dir) == before,
            "the server copied is as it was",
        );
        rig.end();
    })
    .await;
}

// ---- By hand, on a copy of a folder that a trial kept

/// Puts the server folder `from` into that of a server of the same core here, all
/// but its `server.json`, changes it by `change` and gives the rig of it.
async fn by_hand(
    world: Arc<World>,
    kind: ServerKind,
    game: &str,
    from: &Path,
    change: impl FnOnce(&Path),
) -> Rig {
    let installed = world.install(order(kind, game, MB)).await;
    let Server { dir, config } = installed.server;
    for item in std::fs::read_dir(&dir).unwrap().flatten() {
        if item.file_name() != "server.json" {
            remove_any(&item.path());
        }
    }
    for item in std::fs::read_dir(from).unwrap().flatten() {
        if item.file_name() == "server.json" {
            continue;
        }
        let goes = dir.join(item.file_name());
        if item.path().is_dir() {
            copy_tree(&item.path(), &goes);
        } else {
            std::fs::copy(item.path(), goes).unwrap();
        }
    }
    change(&dir);
    Rig::on(world, config.id.clone(), dir)
}

fn remove_any(path: &Path) {
    if path.is_dir() {
        std::fs::remove_dir_all(path).unwrap();
    } else {
        std::fs::remove_file(path).unwrap();
    }
}

/// Which state Paper needs to take back the Nether and the End that the change to
/// Vanilla moved into the world. `MCSM_BACK` is the folder that the failed trial
/// of the way there and back kept as `before-paper`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs real servers on a folder kept by another trial"]
async fn back_by_hand_1_20_1() {
    let Ok(from) = std::env::var("MCSM_BACK") else {
        return;
    };
    let from = PathBuf::from(from);
    live25("s25-hand-gone", false, {
        let from = from.clone();
        async move |world| {
            let rig = by_hand(world, ServerKind::Paper, "1.20.1", &from, |dir| {
                remove_any(&dir.join("world_nether"));
                remove_any(&dir.join("world_the_end"));
            })
            .await;
            rig.note("by hand: world_nether and world_the_end are removed");
            read_hand(rig).await;
        }
    })
    .await;
    live25("s25-hand-back", false, async move |world| {
        let rig = by_hand(world, ServerKind::Paper, "1.20.1", &from, |dir| {
            for (folder, inside) in [("world_nether", "DIM-1"), ("world_the_end", "DIM1")] {
                std::fs::rename(
                    dir.join("world").join(inside),
                    dir.join(folder).join(inside),
                )
                .unwrap();
            }
        })
        .await;
        rig.note("by hand: DIM-1 and DIM1 are moved back into world_nether and world_the_end");
        read_hand(rig).await;
    })
    .await;
}

/// Starts such a folder and reads the marks of the trial that made it: the first
/// ones and the ones built while it was Vanilla.
async fn read_hand(rig: Rig) {
    rig.layout();
    rig.start().await;
    rig.read_marks("the hand's work", Some(true)).await;
    rig.stop().await;
    rig.end();
}

// ---- Where each kind keeps what is not in the regions

/// What a server is told so that it writes the data files a longer run makes.
const MAKES_DATA: [&str; 13] = [
    "gamerule advance_time false",
    "time of minecraft:overworld set 37000",
    "time of minecraft:the_end set 5000",
    "weather thunder 1000000",
    "scoreboard objectives add mcsm dummy",
    "scoreboard players set #a mcsm 5",
    "team add mcsm",
    "bossbar add mcsm:bar \"mcsm\"",
    "worldborder set 5000",
    "execute in minecraft:the_nether run worldborder set 4000",
    "data merge storage mcsm:t {v:1}",
    "random value 1..6 mcsm:seq",
    "stopwatch create mcsm:watch",
];

/// Puts a data pack with one function into the world, which a schedule can name.
fn put_function(dir: &Path) {
    let pack = dir.join("world/datapacks/mcsm-fn");
    std::fs::create_dir_all(pack.join("data/mcsm/function")).unwrap();
    std::fs::write(
        pack.join("pack.mcmeta"),
        r#"{"pack":{"description":"mcsm","min_format":90,"max_format":200}}"#,
    )
    .unwrap();
    std::fs::write(
        pack.join("data/mcsm/function/hello.mcfunction"),
        "say hello\n",
    )
    .unwrap();
}

/// Every `.dat` below a `data` folder of the worlds, with its size.
fn data_files(dir: &Path) -> Vec<(String, u64)> {
    let mut found = Vec::new();
    for item in std::fs::read_dir(dir).unwrap().flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if item.path().is_dir() && name.starts_with("world") {
            list_below(dir, &item.path(), &mut found);
        }
    }
    found.retain(|(path, _)| path.contains("/data/") && path.ends_with(".dat"));
    found.sort();
    found
}

impl Rig {
    async fn told(&self, command: &str, any: &[&str]) {
        let told = self.answer(command, any).await;
        self.note(format!("  {command} -> {told}"));
    }

    /// What the clocks and the game time say now.
    async fn clocks(&self, when: &str) {
        for command in [
            "time query gametime",
            "time of minecraft:overworld query time",
            "time of minecraft:the_end query time",
            "execute in minecraft:the_nether run time query time",
            "execute in minecraft:the_end run time query time",
        ] {
            let told = self
                .answer(
                    command,
                    &["is at", "game time", "Incorrect", "Unknown", "Can't", "no"],
                )
                .await;
            self.note(format!("{when}: {command} -> {told}"));
        }
    }
}

/// A longer run of each of these kinds: which data files it leaves, and where.
/// The folder of Paper stays for the trials by hand.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs real servers for minutes"]
async fn clock_survey_26_4_1() {
    for (name, kind) in [
        ("s25-data-paper", ServerKind::Paper),
        ("s25-data-purpur", ServerKind::Purpur),
        ("s25-data-vanilla", ServerKind::Vanilla),
    ] {
        live25(name, false, async move |world| {
            let rig = Rig::new(world, kind, "26.4.1").await;
            put_function(&rig.dir);
            let file = properties_file(&rig.dir, ServerKind::Vanilla);
            let changes = [
                entry("view-distance", Value::Int(4)),
                entry("simulation-distance", Value::Int(4)),
            ];
            config::save(&rig.dir, &file, &changes).unwrap();
            rig.start().await;
            rig.set_marks(THEN).await;
            for command in MAKES_DATA {
                rig.told(command, &[""]).await;
            }
            rig.told(
                "schedule function mcsm:hello 2000000t",
                &["Scheduled", "Unknown", "Can't"],
            )
            .await;
            rig.clocks("on the first kind").await;
            // Long enough for what is only made after some time.
            tokio::time::sleep(Duration::from_secs(4 * 60)).await;
            rig.stop().await;
            rig.note("data files after a longer run:");
            for (path, size) in data_files(&rig.dir) {
                rig.note(format!("  {path} {size}"));
            }
            // For the trials by hand.
            let kept = rig.world.common.dir.join(format!("kept-{kind:?}"));
            copy_tree(&rig.dir, &kept);
            rig.end();
        })
        .await;
    }
}

/// The five files the app moves and the clocks, moved from Paper's place into the
/// world as the app would, over what is there.
fn move_data(dir: &Path, names: &[&str], note: &mut Vec<String>) {
    let from = dir.join("world/dimensions/minecraft/overworld/data/minecraft");
    let to = dir.join("world/data/minecraft");
    for name in names {
        let at = from.join(name);
        if !at.is_file() {
            note.push(format!("{name}: not in Paper's place"));
            continue;
        }
        let goes = to.join(name);
        if goes.is_file() {
            std::fs::rename(&goes, to.join(format!("{name}.aside"))).unwrap();
            note.push(format!("{name}: the one in the world is put aside"));
        }
        std::fs::create_dir_all(&to).unwrap();
        std::fs::rename(&at, &goes).unwrap();
        note.push(format!("{name}: moved"));
    }
}

/// The world and the settings of the folder `from` in a new server of the kind.
async fn with_world_of(world: Arc<World>, kind: ServerKind, from: &Path) -> Rig {
    let installed = world.install(order(kind, "26.4.1", MB)).await;
    let Server { dir, config } = installed.server;
    copy_tree(&from.join("world"), &dir.join("world"));
    std::fs::copy(
        from.join("server.properties"),
        dir.join("server.properties"),
    )
    .unwrap();
    Rig::on(world, config.id.clone(), dir)
}

/// Vanilla with the clocks of Paper moved over its own, then Paper again with no
/// clock in its own place.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs real servers on the folder of clock_survey_26_4_1"]
async fn clock_by_hand_26_4_1() {
    live25("s25-clock-hand", false, async |world| {
        let kept = world.common.dir.join("kept-Paper");
        let vanilla = with_world_of(world.clone(), ServerKind::Vanilla, &kept).await;
        let mut names = Vec::new();
        move_data(
            &vanilla.dir,
            &[
                "game_rules.dat",
                "scheduled_events.dat",
                "wandering_trader.dat",
                "weather.dat",
                "world_gen_settings.dat",
                "world_clocks.dat",
            ],
            &mut names,
        );
        vanilla.note(format!("moved by hand: {names:?}"));
        vanilla.start().await;
        vanilla
            .clocks("Vanilla with Paper's clock moved over its own")
            .await;
        vanilla.read_marks("the hand's move", None).await;
        for command in [
            "gamerule advance_time",
            "scoreboard players get #a mcsm",
            "team list",
            "bossbar list",
            "worldborder get",
            "execute in minecraft:the_nether run worldborder get",
            "data get storage mcsm:t",
            "schedule clear mcsm:hello",
            "stopwatch query mcsm:watch",
            "seed",
        ] {
            vanilla.told(command, &[""]).await;
        }
        for command in [
            "time of minecraft:overworld set 61000",
            "time of minecraft:the_end set 9000",
        ] {
            vanilla.told(command, &["Set "]).await;
        }
        vanilla.clocks("Vanilla after another time is set").await;
        vanilla.stop().await;
        vanilla.note("data files after Vanilla:");
        for (path, size) in data_files(&vanilla.dir) {
            vanilla.note(format!("  {path} {size}"));
        }

        // Paper again, as the app would leave it: no clock in Paper's own place.
        let left = vanilla.world.common.dir.join("kept-after-vanilla");
        copy_tree(&vanilla.dir, &left);
        let paper = with_world_of(world, ServerKind::Paper, &left).await;
        paper.start().await;
        paper
            .clocks("Paper with the clock of Vanilla in the world alone")
            .await;
        paper.read_marks("Paper after Vanilla", None).await;
        for command in ["scoreboard players get #a mcsm", "data get storage mcsm:t"] {
            paper.told(command, &[""]).await;
        }
        paper.stop().await;
        paper.note("data files after Paper:");
        for (path, size) in data_files(&paper.dir) {
            paper.note(format!("  {path} {size}"));
        }
        let wrong: Vec<String> = vanilla.wrong.into_inner().unwrap();
        paper.wrong.lock().unwrap().extend(wrong);
        paper.end();
    })
    .await;
}

// ---- What the app refuses, tried by hand

/// A marked server whose folder and core files are kept for the trials by hand.
struct Source {
    folder: PathBuf,
    core: Vec<String>,
    seed: String,
    thunder: bool,
}

/// The files the app noted as the core of a server.
fn core_files(rig: &Rig) -> Vec<String> {
    let at = rig
        .world
        .ctx
        .paths
        .state
        .join("cores")
        .join(format!("{}.json", rig.id));
    let list: serde_json::Value = serde_json::from_slice(&std::fs::read(at).unwrap()).unwrap();
    let files = list["files"].as_array().unwrap();
    files
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_string())
        .collect()
}

async fn marked_source(
    world: Arc<World>,
    kind: ServerKind,
    loader: Option<ArclightLoader>,
    game: &str,
) -> Source {
    let rig = Rig::new_of(world, kind, loader, game).await;
    rig.mark_first().await;
    let folder = rig
        .world
        .common
        .dir
        .join(format!("kept-source-{}", rig.world.name));
    copy_tree(&rig.dir, &folder);
    Source {
        folder,
        core: core_files(&rig),
        seed: rig.seed.lock().unwrap().clone().unwrap(),
        thunder: rig.thunder.load(Ordering::SeqCst),
    }
}

/// What is moved by hand, as the app's table would.
#[derive(Debug, Clone, Copy)]
enum Moving {
    Nothing,
    /// The Nether and the End of Paper and Spigot from before 26.1, into the world.
    Dimensions,
    /// The five files of Paper since 26.1 into the world, and the clock.
    DataFiles,
}

/// Gives the folder of `source` the core of a new server of the kind, keeps all
/// else of it, and moves what `moving` says. Then reads the marks.
async fn changed_by_hand(
    world: Arc<World>,
    source: &Source,
    kind: ServerKind,
    loader: Option<ArclightLoader>,
    game: &str,
    moving: Moving,
) {
    let order = Order {
        loader,
        ..order(kind, game, MB)
    };
    let installed = world.install(order).await;
    let Server { dir, config } = installed.server;
    let target = Rig::on(world, config.id.clone(), dir);
    let new_core = core_files(&target);
    // All that is not of the new core goes: none of it is of the source's folder.
    let mut here = Vec::new();
    list_below(&target.dir, &target.dir, &mut here);
    for (path, _) in here {
        if path != "server.json" && !new_core.contains(&path) {
            std::fs::remove_file(path_below(&target.dir, &path)).unwrap();
        }
    }
    let mut there = Vec::new();
    list_below(&source.folder, &source.folder, &mut there);
    for (path, _) in there {
        if path == "server.json" || source.core.contains(&path) || new_core.contains(&path) {
            continue;
        }
        let goes = path_below(&target.dir, &path);
        std::fs::create_dir_all(goes.parent().unwrap()).unwrap();
        std::fs::copy(path_below(&source.folder, &path), goes).unwrap();
    }
    let mut moved = Vec::new();
    match moving {
        Moving::Nothing => {}
        Moving::Dimensions => {
            for (from, to) in [
                ("world_nether/DIM-1", "world/DIM-1"),
                ("world_the_end/DIM1", "world/DIM1"),
            ] {
                let (from, to) = (path_below(&target.dir, from), path_below(&target.dir, to));
                if from.is_dir() {
                    std::fs::rename(&from, &to).unwrap();
                    moved.push(format!("{}", to.display()));
                }
            }
        }
        Moving::DataFiles => move_data(
            &target.dir,
            &[
                "game_rules.dat",
                "scheduled_events.dat",
                "wandering_trader.dat",
                "weather.dat",
                "world_gen_settings.dat",
                "world_clocks.dat",
            ],
            &mut moved,
        ),
    }
    *target.seed.lock().unwrap() = Some(source.seed.clone());
    target.thunder.store(source.thunder, Ordering::SeqCst);
    target.note(format!("by hand: {kind:?} {game}, {moving:?}: {moved:?}"));
    let start = Instant::now();
    target.start().await;
    target.note(format!("it starts in {}", seconds(start.elapsed())));
    target.read_marks("the change by hand", None).await;
    target.read_state("the change by hand").await;
    target.stop().await;
    let wrong = target.wrong.into_inner().unwrap();
    target_wrong().lock().unwrap().extend(
        wrong
            .into_iter()
            .map(|what| format!("{kind:?} {game} {moving:?}: {what}")),
    );
}

/// What the trials by hand found, each on a line: they are trials of what is
/// refused, so this does not fail them.
fn target_wrong() -> &'static Mutex<Vec<String>> {
    static WRONG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    &WRONG
}

async fn refused_of(
    name: &'static str,
    kind: ServerKind,
    loader: Option<ArclightLoader>,
    game: &'static str,
    targets: &'static [(ServerKind, &'static str, Moving)],
) {
    live25(name, true, async move |world| {
        let source = marked_source(world.clone(), kind, loader, game).await;
        world.note("the source keeps: see its layout above");
        for (to, version, moving) in targets {
            // Each in a world of its own, so that none is in the list of another.
            changed_by_hand(world.clone(), &source, *to, None, version, *moving).await;
        }
        let found = std::mem::take(&mut *target_wrong().lock().unwrap());
        world.note(format!("by hand, what did not come through: {found:#?}"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads, builds and runs real servers"]
async fn refused_spigot_1_21_11() {
    refused_of(
        "s25-ref-sp-1.21.11",
        ServerKind::Spigot,
        None,
        "1.21.11",
        &[
            (ServerKind::Paper, "1.21.11", Moving::Nothing),
            (ServerKind::Paper, "26.4.1", Moving::Nothing),
            (ServerKind::Purpur, "1.21.11", Moving::Nothing),
            (ServerKind::Vanilla, "1.21.11", Moving::Dimensions),
        ],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads, builds and runs real servers"]
async fn refused_spigot_1_20_1() {
    refused_of(
        "s25-ref-sp-1.20.1",
        ServerKind::Spigot,
        None,
        "1.20.1",
        &[
            (ServerKind::Paper, "1.20.1", Moving::Nothing),
            (ServerKind::Paper, "26.4.1", Moving::Nothing),
            (ServerKind::Purpur, "1.20.1", Moving::Nothing),
            (ServerKind::Vanilla, "1.20.1", Moving::Dimensions),
        ],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads, builds and runs real servers"]
async fn refused_spigot_26_4_1() {
    refused_of(
        "s25-ref-sp-26.4.1",
        ServerKind::Spigot,
        None,
        "26.4.1",
        &[
            (ServerKind::Paper, "26.4.1", Moving::Nothing),
            (ServerKind::Vanilla, "26.4.1", Moving::Nothing),
            (ServerKind::Vanilla, "26.4.1", Moving::DataFiles),
            (ServerKind::Paper, "26.4.1", Moving::DataFiles),
        ],
    )
    .await;
}

/// Arclight and what is beside it, both ways. The version is its newest.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs real servers"]
async fn refused_arclight() {
    live25("s25-ref-arclight", false, async |world| {
        let (loader, game) = arclight_newest(&world).await;
        let beside = match loader {
            ArclightLoader::Forge => ServerKind::Forge,
            ArclightLoader::NeoForge => ServerKind::NeoForge,
            ArclightLoader::Fabric => ServerKind::Fabric,
        };
        let new_way = !game.starts_with("1.");
        let dimensions = if new_way {
            Moving::DataFiles
        } else {
            Moving::Dimensions
        };
        let source = marked_source(world.clone(), ServerKind::Arclight, Some(loader), &game).await;
        for (to, moving) in [
            (ServerKind::Paper, Moving::Nothing),
            (ServerKind::Vanilla, Moving::Nothing),
            (ServerKind::Vanilla, dimensions),
            (beside, Moving::Nothing),
            (beside, dimensions),
        ] {
            changed_by_hand(world.clone(), &source, to, None, &game, moving).await;
        }
        let found = std::mem::take(&mut *target_wrong().lock().unwrap());
        world.note(format!(
            "Arclight to the others, what did not come through: {found:#?}"
        ));
        for from in [ServerKind::Vanilla, ServerKind::Paper, beside] {
            let other = world.clone();
            let source = marked_source(other, from, None, &game).await;
            changed_by_hand(
                world.clone(),
                &source,
                ServerKind::Arclight,
                Some(loader),
                &game,
                Moving::Nothing,
            )
            .await;
            let found = std::mem::take(&mut *target_wrong().lock().unwrap());
            world.note(format!(
                "{from:?} to Arclight, what did not come through: {found:#?}"
            ));
        }
    })
    .await;
}

// ---- The Java arguments of the user, through a change between two builds

async fn jvm_args_of(name: &'static str, kind: ServerKind, game: &'static str) {
    live25(name, false, async move |world| {
        let rig = Rig::new(world, kind, game).await;
        let first = rig.config().build;
        let builds = provider(kind, None)
            .builds(rig.world.ctx.http.as_ref(), game)
            .await
            .unwrap();
        let other = builds
            .iter()
            .find(|build| build.id != first)
            .expect("there is no other build")
            .id
            .clone();
        let args = rig.dir.join("user_jvm_args.txt");
        let mut text = std::fs::read_to_string(&args).unwrap();
        text.push_str("\n-Xss2M\n-Dmcsm.trial=yes\n");
        std::fs::write(&args, &text).unwrap();
        rig.note(format!(
            "build {first}, to {other}; the user's arguments are added"
        ));
        let file = properties_file(&rig.dir, ServerKind::Vanilla);
        let changes = [
            entry("view-distance", Value::Int(4)),
            entry("simulation-distance", Value::Int(4)),
        ];
        config::save(&rig.dir, &file, &changes).unwrap();
        rig.start().await;
        rig.stop().await;

        assert!(rig.change_to(kind, None, game, Some(other.clone())).await);
        rig.check(rig.config().build == other, format!("it has build {other}"));
        rig.check(
            std::fs::read_to_string(&args).unwrap() == text,
            "the user's arguments stay through the change",
        );
        rig.start().await;
        rig.stop().await;

        assert!(rig.undo().await);
        rig.check(
            rig.config().build == first,
            format!("it has build {first} again"),
        );
        rig.check(
            std::fs::read_to_string(&args).unwrap() == text,
            "the user's arguments are there after the undo",
        );
        rig.start().await;
        rig.stop().await;
        rig.end();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn jvm_args_forge_1_20_1() {
    jvm_args_of("s25-args-forge", ServerKind::Forge, "1.20.1").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn jvm_args_neoforge_1_21_1() {
    jvm_args_of("s25-args-neoforge", ServerKind::NeoForge, "1.21.1").await;
}

// ---- Kept cores

/// A source of cores that cannot be reached.
struct Offline;

#[async_trait::async_trait]
impl Provider for Offline {
    async fn versions(&self, _: &dyn Fetch) -> mcsm_core::Result<Vec<GameVersion>> {
        Err(Error::Offline)
    }

    async fn builds(&self, _: &dyn Fetch, _: &str) -> mcsm_core::Result<Vec<Build>> {
        Err(Error::Offline)
    }

    async fn plan(&self, _: &dyn Fetch, _: &str, _: &str) -> mcsm_core::Result<InstallPlan> {
        Err(Error::Offline)
    }
}

/// Installs a server of the build with the publisher of cores out of reach, or
/// with it, and gives the steps that were told.
async fn install_again(
    world: &World,
    server: &ServerConfig,
    offline: bool,
    name: &str,
) -> (mcsm_core::Result<Server>, Vec<InstallStep>, Duration) {
    let mut ctx = world.ctx.clone();
    if offline {
        let jobs = Jobs::new().with_providers(|_, _| Box::new(Offline));
        ctx.jobs = Arc::new(jobs);
    }
    let source: Box<dyn Provider> = match offline {
        true => Box::new(Offline),
        false => provider(server.kind, server.loader),
    };
    let request = InstallRequest {
        name: name.to_string(),
        kind: server.kind,
        loader: server.loader,
        game: server.game.clone(),
        build: Some(server.build.clone()),
        memory_mb: MB,
        java: JavaChoice::Auto,
        parent_dir: None,
        eula_accepted: true,
    };
    let (tx, mut rx) = unbounded_channel();
    let watching = tokio::spawn(async move {
        let mut steps = Vec::new();
        while let Some(progress) = rx.recv().await {
            if let Progress::Step(step) = progress {
                steps.push(step);
            }
        }
        steps
    });
    room().await;
    let start = Instant::now();
    let done = install_with(&ctx, source.as_ref(), request, tx, CancellationToken::new()).await;
    let took = start.elapsed();
    (done, watching.await.unwrap(), took)
}

/// A kind made from a kept core without its publisher, and started once. Its own
/// store of cores, so that the first one is downloaded.
async fn kept_kind(name: &'static str, kind: ServerKind, game: Option<&'static str>) {
    live(name, kind == ServerKind::Spigot, async move |world| {
        world.ctx.catalog.refresh_all().await;
        let (loader, game) = match game {
            Some(game) => (None, game.to_string()),
            None => {
                let (loader, game) = arclight_newest(&world).await;
                (Some(loader), game)
            }
        };
        let order = Order {
            loader,
            ..order(kind, &game, MB)
        };
        let start = Instant::now();
        let first = world.install(order).await;
        let downloaded = start.elapsed();
        let first_config = first.server.config.clone();
        let (totals_count, totals_bytes) = world.ctx.cores.totals();
        world.note(format!(
            "made by downloading in {}; kept cores {totals_count}, {} MB",
            seconds(downloaded),
            totals_bytes / (1024 * 1024)
        ));
        let (second, steps, took) = install_again(&world, &first_config, true, "보관한 것").await;
        let second = second.unwrap_or_else(|error| panic!("not from the kept core: {error:?}"));
        world.note(format!(
            "made from the kept core in {} with steps {steps:?}, settings ready {}",
            seconds(took),
            second.config.settings_ready
        ));
        assert!(steps.contains(&InstallStep::Kept), "{steps:?}");
        assert!(
            !steps.contains(&InstallStep::Download) && !steps.contains(&InstallStep::Setup),
            "{steps:?}"
        );
        let id = second.config.id.clone();
        let started = world.start(&id).await;
        world.note(format!(
            "the one from the kept core starts in {}",
            seconds(started)
        ));
        world.stop(&id).await;
        world.keep_console(&id);
    })
    .await;
}

macro_rules! kept {
    ($test:ident, $name:literal, $kind:ident, $game:expr) => {
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "downloads and runs a real server"]
        async fn $test() {
            kept_kind($name, ServerKind::$kind, $game).await;
        }
    };
}

kept!(kept_vanilla, "s25-k-vanilla", Vanilla, Some("26.4.1"));
kept!(kept_fabric, "s25-k-fabric", Fabric, Some("26.4.1"));
kept!(kept_quilt, "s25-k-quilt", Quilt, Some("26.4.1"));
kept!(kept_forge, "s25-k-forge", Forge, Some("26.4.1"));
kept!(kept_neoforge, "s25-k-neoforge", NeoForge, Some("26.4.1"));
kept!(kept_paper, "s25-k-paper", Paper, Some("26.4.1"));
kept!(kept_purpur, "s25-k-purpur", Purpur, Some("26.4.1"));
kept!(kept_spigot, "s25-k-spigot", Spigot, Some("26.4.1"));
kept!(kept_arclight, "s25-k-arclight", Arclight, None);

/// The largest jar below the store of cores.
fn a_kept_jar(cores: &Path) -> PathBuf {
    let mut found = Vec::new();
    list_below(cores, cores, &mut found);
    let (path, _) = found
        .into_iter()
        .filter(|(path, _)| path.ends_with(".jar"))
        .max_by_key(|(_, size)| *size)
        .unwrap();
    path_below(cores, &path)
}

fn spoil(file: &Path) {
    let mut bytes = std::fs::read(file).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(file, bytes).unwrap();
}

/// A file of a kept core that was changed by hand is not used, and the core is
/// fetched anew.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn kept_changed_file() {
    live("s25-k-changed", false, async |world| {
        world.ctx.catalog.refresh_all().await;
        let first = world.install(order(ServerKind::Paper, "26.4.1", MB)).await;
        let config = first.server.config.clone();
        let jar = a_kept_jar(&world.ctx.paths.cores());
        let whole = std::fs::read(&jar).unwrap();
        spoil(&jar);
        let (second, steps, _) = install_again(&world, &config, false, "손댄 뒤").await;
        let second = second.unwrap();
        world.note(format!("with a changed file the steps are {steps:?}"));
        assert!(steps.contains(&InstallStep::Download), "{steps:?}");
        let name = jar.file_name().unwrap().to_str().unwrap().to_string();
        let mut found = Vec::new();
        list_below(&second.dir, &second.dir, &mut found);
        let got = found
            .iter()
            .find(|(path, _)| path.ends_with(&name))
            .expect("the jar is not there");
        assert_eq!(
            std::fs::read(path_below(&second.dir, &got.0)).unwrap(),
            whole,
            "not the file of the publisher"
        );
        // And what was kept anew is whole.
        let jar = a_kept_jar(&world.ctx.paths.cores());
        assert_eq!(std::fs::read(&jar).unwrap(), whole);
        // With the publisher out of reach a changed one is not used either.
        spoil(&jar);
        let (third, steps, _) = install_again(&world, &config, true, "손댄 뒤 인터넷 없이").await;
        world.note(format!(
            "and out of reach: {:?}, steps {steps:?}",
            third
                .as_ref()
                .map(|_| "made")
                .map_err(|error| error.to_string())
        ));
        assert!(third.is_err(), "a changed core was used");
        let id = second.config.id.clone();
        world.start(&id).await;
        world.stop(&id).await;
        world.note("the server made after the change starts");
    })
    .await;
}

// ---- What two kinds do by themselves

/// Runs `java -jar <server> nogui --initSettings` in `dir` and gives its exit
/// code, with what it printed last.
fn init_settings(java: &Path, dir: &Path, jar: &str) -> (Option<i32>, String, Duration) {
    let start = Instant::now();
    let log = std::fs::File::create(dir.join("init.log")).unwrap();
    let mut child = Command::new(java)
        .args(["-Xmx1024M", "-jar", jar, "nogui", "--initSettings"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let code = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status.code();
        }
        if start.elapsed() > Duration::from_secs(5 * 60) {
            // Only this process, which this started.
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let text = String::from_utf8_lossy(&std::fs::read(dir.join("init.log")).unwrap()).into_owned();
    let lines: Vec<&str> = text.lines().rev().take(12).collect();
    let last: Vec<&str> = lines.into_iter().rev().collect();
    (code, last.join("\n"), start.elapsed())
}

async fn java_exe(world: &World, major: u32) -> PathBuf {
    let http = world.ctx.http.as_ref();
    let cancel = CancellationToken::new();
    let on = |_, _| {};
    world
        .common
        .java
        .ensure(http, JavaVendor::Mojang, major, JavaNeed::Run, &on, &cancel)
        .await
        .unwrap()
        .exe
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn arclight_init_settings() {
    live25("s25-arclight-init", false, async |world| {
        let (loader, game) = arclight_newest(&world).await;
        let order = Order {
            loader: Some(loader),
            ..order(ServerKind::Arclight, &game, MB)
        };
        let installed = world.install(order).await;
        let Server { dir, config } = installed.server;
        world.note(format!(
            "Arclight {loader:?} {game}: settings ready {}",
            config.settings_ready
        ));
        let scratch = world.root.join("init");
        copy_tree(&dir, &scratch);
        let _ = std::fs::remove_file(scratch.join("server.properties"));
        let LaunchSpec::Jar { file } = &config.launch else {
            panic!("{:?}", config.launch);
        };
        room().await;
        let java = java_exe(&world, config.java_major).await;
        let (code, last, took) = init_settings(&java, &scratch, file);
        world.note(format!(
            "--initSettings ends with {code:?} after {}, server.properties is there: {}",
            seconds(took),
            scratch.join("server.properties").is_file()
        ));
        world.note(format!("last lines:\n{last}"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads, builds and runs a real server"]
async fn spigot_half_unpacked() {
    live25("s25-spigot-half", true, async |world| {
        let installed = world.install(order(ServerKind::Spigot, "26.4.1", MB)).await;
        let Server { dir, config } = installed.server;
        let mut found = Vec::new();
        list_below(&dir.join("bundler"), &dir.join("bundler"), &mut found);
        let (path, size) = found
            .into_iter()
            .filter(|(path, _)| path.ends_with(".jar"))
            .max_by_key(|(_, size)| *size)
            .expect("nothing is unpacked yet");
        let jar = path_below(&dir.join("bundler"), &path);
        let whole = std::fs::read(&jar).unwrap();
        std::fs::write(&jar, &whole[..whole.len() / 2]).unwrap();
        world.note(format!("bundler/{path} cut from {size} to {}", size / 2));
        let id = config.id.clone();
        let started = world.start(&id).await;
        world.note(format!("it starts in {}", seconds(started)));
        world.stop(&id).await;
        world.keep_console(&id);
        let now = std::fs::read(&jar).unwrap();
        world.note(format!(
            "the file is {} bytes, {}",
            now.len(),
            if now == whole {
                "as it was"
            } else {
                "not as it was"
            }
        ));
        assert!(now == whole, "Spigot did not mend the file itself");
    })
    .await;
}

// ---- How long it takes with a server of 2 GB

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn times_of_2gb() {
    live25("s25-2gb", false, async |world| {
        let rig = Rig::new(world, ServerKind::Paper, "26.4.1").await;
        rig.mark_first().await;
        fill(&rig.dir.join("world/mcsm-fill"), 2048);
        let mut found = Vec::new();
        list_below(&rig.dir, &rig.dir, &mut found);
        let size: u64 = found.iter().map(|(_, size)| size).sum();
        rig.note(format!("the server holds {} MB", size / (1024 * 1024)));
        let copied = rig.copy("2GB", CopyPick::default()).await;
        rig.check(copied.is_some(), "a copy of 2 GB is made");
        // The change too, whose backup takes the most of it.
        assert!(rig.change(ServerKind::Purpur, None, "26.4.1").await);
        rig.start().await;
        rig.read_marks("the change of a server of 2 GB", None).await;
        rig.stop().await;
        rig.end();
    })
    .await;
}

// ---- A backup of the worlds from before a change of kind

impl Rig {
    async fn set_clocks(&self, overworld: u32, end: u32) {
        for (clock, time) in [("overworld", overworld), ("the_end", end)] {
            self.answer(
                &format!("time of minecraft:{clock} set {time}"),
                &["Set minecraft:"],
            )
            .await;
        }
        self.time.store(overworld, Ordering::SeqCst);
        self.end_time.store(end, Ordering::SeqCst);
    }

    async fn auto_backup(&self) -> String {
        match self.backups.auto(&self.id, Cause::Manual).await {
            Ok(Auto::Made(info)) => {
                self.note(format!(
                    "automatic backup {} of {:?}",
                    info.id,
                    self.config().kind
                ));
                info.id
            }
            other => panic!("no automatic backup: {other:?}"),
        }
    }

    /// Puts the worlds of an automatic backup back, which leaves the core.
    async fn worlds_back(&self, backup: &str) -> bool {
        let kind = self.config().kind;
        let start = Instant::now();
        let done = self
            .backups
            .restore(&self.id, Tab::Auto, backup, What::World, true)
            .await;
        let took = seconds(start.elapsed());
        self.note(format!(
            "worlds of {backup} put back into {kind:?} in {took}: {done:?}"
        ));
        self.layout();
        self.check(done.is_ok(), format!("the worlds are put back: {done:?}"))
            && self.check(self.config().kind == kind, "the kind stays")
    }
}

/// An automatic backup of one kind put back into another, both ways: its marks
/// are there, and what was built after it is gone, also in the Nether and the
/// End.
async fn restores_across(name: &'static str, game: &'static str) {
    live25(name, false, async move |world| {
        let rig = Rig::new(world, ServerKind::Paper, game).await;
        rig.mark_first().await;
        let clocks = !game.starts_with("1.");
        if clocks {
            rig.start().await;
            rig.set_clocks(37_000, 5_000).await;
            rig.stop().await;
        }
        let of_paper = rig.auto_backup().await;

        assert!(rig.change(ServerKind::Vanilla, None, game).await);
        rig.start().await;
        rig.read_marks("Paper to Vanilla", None).await;
        rig.set_marks(LATER).await;
        if clocks {
            rig.set_clocks(61_000, 9_000).await;
        }
        rig.stop().await;
        rig.time
            .store(if clocks { 37_000 } else { TIME_THEN }, Ordering::SeqCst);
        rig.end_time
            .store(if clocks { 5_000 } else { 0 }, Ordering::SeqCst);
        if rig.worlds_back(&of_paper).await {
            rig.start().await;
            let what = "a backup of Paper put back into Vanilla";
            rig.read_marks(what, Some(false)).await;
            rig.read_state(what).await;
            rig.stop().await;
        }

        let of_vanilla = rig.auto_backup().await;
        assert!(rig.change(ServerKind::Paper, None, game).await);
        rig.start().await;
        rig.read_marks("Vanilla to Paper after the restore", Some(false))
            .await;
        rig.set_marks(LATER).await;
        if clocks {
            rig.set_clocks(61_000, 9_000).await;
        }
        rig.stop().await;
        rig.time
            .store(if clocks { 37_000 } else { TIME_THEN }, Ordering::SeqCst);
        rig.end_time
            .store(if clocks { 5_000 } else { 0 }, Ordering::SeqCst);
        if rig.worlds_back(&of_vanilla).await {
            rig.start().await;
            let what = "a backup of Vanilla put back into Paper";
            rig.read_marks(what, Some(false)).await;
            rig.read_state(what).await;
            rig.stop().await;
        }
        rig.end();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn restore_across_kinds_1_20_1() {
    restores_across("s25-across-1.20.1", "1.20.1").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn restore_across_kinds_26_4_1() {
    restores_across("s25-across-26.4.1", "26.4.1").await;
}

/// Paper → Vanilla → Paper before 26.1, with rules that were set otherwise in
/// Vanilla than on Paper: what each dimension of Paper goes by afterwards.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn back_rules_1_20_1() {
    live25("s25-back-rules", false, async |world| {
        let rig = Rig::new(world, ServerKind::Paper, "1.20.1").await;
        rig.mark_first().await;
        rig.start().await;
        // Paper keeps rules for each dimension, so all three are told.
        for (name, dim, _, _) in DIMS {
            for rule in ["keepInventory true", "doDaylightCycle false"] {
                rig.answer(
                    &format!("execute in {dim} run gamerule {rule}"),
                    &["now set to"],
                )
                .await;
            }
            rig.note(format!("on Paper the {name} is told the rules"));
        }
        rig.stop().await;
        assert!(rig.change(ServerKind::Vanilla, None, "1.20.1").await);
        rig.start().await;
        for rule in [
            "keepInventory false",
            "doDaylightCycle true",
            "maxEntityCramming 7",
        ] {
            rig.answer(&format!("gamerule {rule}"), &["now set to"])
                .await;
        }
        rig.stop().await;
        assert!(rig.change(ServerKind::Paper, None, "1.20.1").await);
        rig.start().await;
        for (name, dim, _, _) in DIMS {
            for (rule, set) in [
                ("keepInventory", "false"),
                ("doDaylightCycle", "true"),
                ("maxEntityCramming", "7"),
            ] {
                let told = rig
                    .answer(
                        &format!("execute in {dim} run gamerule {rule}"),
                        &["currently set to"],
                    )
                    .await;
                rig.check(
                    told.ends_with(set),
                    format!("the {name} goes by {rule} {set} as set in Vanilla: {told:?}"),
                );
            }
        }
        rig.read_marks("Vanilla back to Paper", None).await;
        rig.stop().await;
        rig.end();
    })
    .await;
}

/// Paper → Vanilla → Paper → Vanilla since 26.1.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn third_change_26_4_1() {
    live25("s25-third", false, async |world| {
        let rig = Rig::new(world, ServerKind::Paper, "26.4.1").await;
        rig.mark_first().await;
        rig.start().await;
        rig.set_clocks(37_000, 5_000).await;
        rig.stop().await;
        for (count, kind) in [
            (1, ServerKind::Vanilla),
            (2, ServerKind::Paper),
            (3, ServerKind::Vanilla),
        ] {
            if !rig.change(kind, None, "26.4.1").await {
                rig.check(false, format!("change {count}, to {kind:?}, is made"));
                break;
            }
            rig.layout();
            rig.start().await;
            let what = format!("change {count}, to {kind:?}");
            rig.read_marks(&what, None).await;
            rig.read_state(&what).await;
            rig.stop().await;
        }
        rig.end();
    })
    .await;
}

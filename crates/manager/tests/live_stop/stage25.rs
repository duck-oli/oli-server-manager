//! The program ends at a step of a change of the core of a real server: at its
//! next start the folder is all as it was or all as it was to be, and the server
//! starts with its marks.
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-manager --release --test live_stop -- --ignored --test-threads=1 --nocapture stage25::

use super::*;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use mcsm_core::core_change::{CanChange, CoreWish};
use mcsm_core::model::ServerConfig;
use std::hash::{DefaultHasher, Hasher};

/// What the child is to do: `dir|name|id|kind|game|moment|nth`.
const CHANGE: &str = "MCSM_CHANGE_CHILD";
const GAME: &str = "26.4.1";

/// The moments of a change at which the program ends, each with which time it
/// is reached: while the backup before it is made, at those of the record and
/// the moves, of the notes, and of the tidying.
const STEPS: [(&str, usize); 15] = [
    (BACKUP, 1),
    ("Begun", 1),
    ("Owned", 1),
    ("Unrecorded", 1),
    ("Recorded", 1),
    ("Moving", 1),
    ("Moved", 1),
    ("Moving", 4),
    ("Moved", 7),
    ("Unmarked", 1),
    ("Concluded", 1),
    ("Marked", 1),
    ("Settling", 1),
    ("PartCleared", 1),
    ("Cleared", 1),
];

/// Not a moment the app tells of: the first file of the backup is there.
const BACKUP: &str = "Backup";

static TARGET: Mutex<(String, usize)> = Mutex::new((String::new(), 0));
static SEEN: AtomicUsize = AtomicUsize::new(0);

fn at_moment(moment: Moment) {
    let (name, nth) = TARGET.lock().unwrap().clone();
    if format!("{moment:?}") == name && SEEN.fetch_add(1, Ordering::SeqCst) + 1 == nth {
        println!("the app ends itself: {name} for the {nth}. time");
        end();
    }
}

/// The size and a hash of each file.
type Files = BTreeMap<String, (usize, u64)>;

fn hashed(bytes: &[u8]) -> (usize, u64) {
    let mut hash = DefaultHasher::new();
    hash.write(bytes);
    (bytes.len(), hash.finish())
}

/// Every file of a server folder but its logs, with its hash.
fn snapshot(dir: &Path) -> Files {
    let mut files = Vec::new();
    files_below(dir, &mut files);
    files
        .iter()
        .map(|file| {
            let name = file
                .strip_prefix(dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (name, file)
        })
        .filter(|(name, _)| !name.starts_with("logs/") && !name.ends_with("session.lock"))
        .map(|(name, file)| (name, hashed(&std::fs::read(file).unwrap())))
        .collect()
}

fn differences(a: &Files, b: &Files) -> Vec<String> {
    let mut found = Vec::new();
    for (path, hash) in a {
        match b.get(path) {
            None => found.push(format!("only before: {path}")),
            Some(other) if other != hash => found.push(format!("changed: {path}")),
            Some(_) => {}
        }
    }
    for path in b.keys() {
        if !a.contains_key(path) {
            found.push(format!("only after: {path}"));
        }
    }
    found
}

const DIMS: [(&str, u32, &str); 3] = [
    ("minecraft:overworld", 200, "minecraft:gold_block"),
    ("minecraft:the_nether", 100, "minecraft:emerald_block"),
    ("minecraft:the_end", 200, "minecraft:crying_obsidian"),
];

struct Change {
    dir: PathBuf,
    name: &'static str,
    paths: Paths,
    id: String,
    server: PathBuf,
    to: ServerKind,
    app: Mutex<Option<Arc<CoreBackend>>>,
    wrong: Mutex<Vec<String>>,
}

impl Change {
    fn check(&self, is_so: bool, what: impl AsRef<str>) -> bool {
        let what = what.as_ref();
        if is_so {
            println!("as designed: {what}");
        } else {
            println!("NOT AS DESIGNED: {what}");
            self.wrong.lock().unwrap().push(what.to_string());
        }
        is_so
    }

    fn app(&self) -> Arc<CoreBackend> {
        self.app.lock().unwrap().clone().expect("the app is closed")
    }

    async fn open(&self) {
        let app = Arc::new(CoreBackend::open(&self.paths, Handle::current()).unwrap());
        assert_eq!(app.servers().await.len(), 1);
        *self.app.lock().unwrap() = Some(app);
    }

    async fn close(&self) {
        let app = self.app.lock().unwrap().take().expect("the app is closed");
        drop(app);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    fn config(&self) -> ServerConfig {
        let text = std::fs::read(self.server.join("server.json")).unwrap();
        serde_json::from_slice(&text).unwrap()
    }

    async fn start(&self) {
        room().await;
        let app = self.app();
        app.start(&self.id, false).await.unwrap();
        let mut state = app.state(&self.id);
        let settled = state.wait_for(|now| !matches!(now.state, RunState::Starting { .. }));
        let settled = tokio::time::timeout(LONG, settled).await;
        let now = settled.expect("not ready in time").unwrap().state.clone();
        assert!(matches!(now, RunState::Running { .. }), "{now:?}");
    }

    async fn stop(&self) {
        self.app().stop(&self.id).await.unwrap();
        let start = Instant::now();
        while !self.app().state(&self.id).borrow().state.is_off() {
            assert!(start.elapsed() < LONG, "it does not stop");
            tokio::time::sleep(POLL).await;
        }
    }

    async fn answer(&self, command: &str, any: &[&str]) -> String {
        let app = self.app();
        let (before, _) = app.console(&self.id);
        let last = before.last().map_or(0, |line| line.seq);
        let run = app.state(&self.id).borrow().run;
        app.send(&self.id, run, command).await.unwrap();
        let start = Instant::now();
        loop {
            let (lines, _) = app.console(&self.id);
            let found = lines.into_iter().find(|line| {
                line.seq > last
                    && line.level != Level::Input
                    && any.iter().any(|part| line.text.contains(part))
            });
            if let Some(line) = found {
                return line.text;
            }
            assert!(start.elapsed() < PATIENCE, "no answer to {command:?}");
            tokio::time::sleep(POLL).await;
        }
    }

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

    async fn marks(&self, set: bool, when: &str) {
        for (dim, height, block) in DIMS {
            self.answer(
                &format!("execute in {dim} run forceload add 0 0"),
                &["force loaded", "forced", "No chunks"],
            )
            .await;
            if set {
                let told = self
                    .loaded(
                        &format!("execute in {dim} run setblock 0 {height} 0 {block}"),
                        &["Changed the block", "Could not set"],
                    )
                    .await;
                self.check(
                    told.contains("Changed the block"),
                    format!("the mark is set in {dim}: {told:?}"),
                );
            } else {
                let told = self
                    .loaded(
                        &format!("execute in {dim} if block 0 {height} 0 {block}"),
                        &["Test passed", "Test failed"],
                    )
                    .await;
                self.check(
                    told.contains("Test passed"),
                    format!("{when}, the mark of {dim} is there: {told:?}"),
                );
            }
        }
    }

    fn wish(&self) -> CoreWish {
        CoreWish {
            kind: self.to,
            loader: None,
            game: GAME.to_string(),
            build: None,
        }
    }

    async fn change(&self) -> mcsm_core::Result<()> {
        let app = self.app();
        let seen = match app.can_change_core(&self.id, self.wish()).await {
            CanChange::Yes { seen, .. } => seen,
            CanChange::No(error) => panic!("refused: {error:?}"),
        };
        app.change_core(&self.id, self.wish(), seen, true.into())
            .await
    }

    async fn undo(&self) {
        let app = self.app();
        let undo = app
            .undo_of_core(&self.id)
            .await
            .expect("nothing to take back");
        app.undo_core(&self.id, undo, true.into()).await.unwrap();
    }

    /// Runs this test program again as an app that ends itself at the moment.
    fn child(&self, moment: &str, nth: usize) -> Option<i32> {
        let task = format!(
            "{}|{}|{}|{}|{GAME}|{moment}|{nth}",
            self.dir.display(),
            self.name,
            self.id,
            serde_json::to_string(&self.to).unwrap().trim_matches('"'),
        );
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "stage25::the_app_that_ends_in_a_change",
                "--ignored",
                "--nocapture",
            ])
            .env(CHANGE, task)
            .status()
            .unwrap()
            .code()
    }
}

/// The app of a child process: it changes the core and ends itself in the middle.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "is started by other tests, to be ended"]
async fn the_app_that_ends_in_a_change() {
    let Ok(task) = std::env::var(CHANGE) else {
        return;
    };
    eula();
    let parts: Vec<&str> = task.split('|').collect();
    let [dir, name, id, kind, game, moment, nth] = parts[..] else {
        panic!("{task}");
    };
    let (_, paths) = places(Path::new(dir), name);
    let app = CoreBackend::open(&paths, Handle::current()).unwrap();
    assert_eq!(app.servers().await.len(), 1);
    assert!(app.recovered().await.is_empty());
    *TARGET.lock().unwrap() = (moment.to_string(), nth.parse().unwrap());
    let wish = CoreWish {
        kind: serde_json::from_str(&format!("\"{kind}\"")).unwrap(),
        loader: None,
        game: game.to_string(),
        build: None,
    };
    let seen = match app.can_change_core(id, wish.clone()).await {
        CanChange::Yes { seen, .. } => seen,
        CanChange::No(error) => panic!("refused: {error:?}"),
    };
    if moment == BACKUP {
        let backups = paths.servers.join("_backups");
        let files = move || {
            let mut found = Vec::new();
            files_below(&backups, &mut found);
            found
        };
        let there = files();
        std::thread::spawn(move || {
            loop {
                if files().iter().any(|file| !there.contains(file)) {
                    println!("the app ends itself: while it makes the backup");
                    end();
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    }
    moment::watch(at_moment);
    let changed = app.change_core(id, wish, seen, true.into()).await;
    println!("the change came to its end: {changed:?}");
}

/// Installs a server of the kind below `paths` and gives its id, folder and port.
async fn made_of(paths: &Paths, kind: ServerKind) -> (String, PathBuf, u16) {
    let http = Arc::new(Http::new(paths).unwrap());
    let store = Arc::new(Store::open(paths).unwrap());
    let ctx = CoreCtx {
        contents: mcsm_core::content::Contents::new(
            paths,
            store.clone(),
            http.clone(),
            mcsm_core::content::modrinth::Modrinth::at(http.clone(), "http://127.0.0.1:1".into()),
        ),
        store,
        java: Arc::new(JavaStore::new(paths)),
        catalog: Catalog::open(paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        layout: Arc::new(LayoutStore::open(paths)),
        plans: Arc::new(PlanStore::open(paths)),
        paths: paths.clone(),
        cores: mcsm_core::cores::Cores::open(paths),
        reach: mcsm_core::reach::Reach::open(paths),
        http: http.clone(),
    };
    let request = InstallRequest {
        name: format!("{kind:?}"),
        kind,
        loader: None,
        game: GAME.to_string(),
        build: None,
        memory_mb: 1024,
        java: JavaChoice::Auto,
        parent_dir: None,
        eula_accepted: true,
    };
    let (tx, mut rx) = unbounded_channel();
    let watching = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let server = install(&ctx, request, tx, CancellationToken::new()).await;
    let Server { dir, config } = server.unwrap();
    watching.await.unwrap();
    println!("installed {kind:?} {} build {}", config.game, config.build);
    let port = (26_000..30_000)
        .find(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok())
        .unwrap();
    let files = config::discover(&dir, config.kind);
    let file = files.iter().find(|file| file.path == "server.properties");
    let changes = [
        (
            vec!["server-ip".to_string()],
            Value::Text("127.0.0.1".to_string()),
        ),
        (vec!["server-port".to_string()], Value::Int(port.into())),
        (vec!["view-distance".to_string()], Value::Int(4)),
        (vec!["simulation-distance".to_string()], Value::Int(4)),
    ];
    config::save(&dir, file.unwrap(), &changes).unwrap();
    let plans = ctx.plans.change(&config.id, |plans| {
        plans.set_auto_backup(None);
        plans.backup.on_stop = false;
        Ok(())
    });
    plans.unwrap();
    (config.id, dir, port)
}

async fn ends_at_every_step(name: &'static str, from: ServerKind, to: ServerKind) {
    eula();
    let chosen = std::env::var_os("MCSM_LIVE_DIR").map(PathBuf::from);
    let own = tempfile::tempdir().unwrap();
    let dir = chosen.unwrap_or_else(|| own.path().to_path_buf());
    let (root, paths) = places(&dir, name);
    assert!(!root.exists(), "{} is left", root.display());
    room().await;
    let (id, server, port) = made_of(&paths, from).await;
    let change = Arc::new(Change {
        dir,
        name,
        paths: paths.clone(),
        id,
        server: server.clone(),
        to,
        app: Mutex::default(),
        wrong: Mutex::default(),
    });
    change.open().await;
    let body = {
        let change = change.clone();
        async move {
            change.start().await;
            change.marks(true, "before").await;
            change.marks(false, "before").await;
            change.stop().await;

            // What the folder looks like after a change that came about.
            let old = snapshot(&change.server);
            change.change().await.unwrap();
            let new = snapshot(&change.server);
            println!(
                "a change makes these differences: {:#?}",
                differences(&old, &new)
            );
            change.undo().await;
            let back = snapshot(&change.server);
            change.check(
                differences(&old, &back).is_empty(),
                format!(
                    "an undo gives the folder back: {:?}",
                    differences(&old, &back)
                ),
            );
            change.close().await;

            for (moment, nth) in STEPS {
                println!("---- the end at {moment} ({nth}.)");
                let before = snapshot(&change.server);
                let code = change.child(moment, nth);
                change.check(
                    code == Some(ENDED as i32),
                    format!("{moment} {nth}: the app is ended there: {code:?}"),
                );
                change.open().await;
                let recovered = change.app().recovered().await;
                println!("recovered: {recovered:?}");
                let kind = change.config().kind;
                let now = snapshot(&change.server);
                let is_new = kind == change.to;
                if is_new {
                    // As it was, with what a change that came about changes.
                    // The server ran since that one, so its world is another.
                    let mut expected = before.clone();
                    for path in old.keys().chain(new.keys()) {
                        match new.get(path) {
                            _ if old.get(path) == new.get(path) => {}
                            Some(hash) => {
                                expected.insert(path.clone(), *hash);
                            }
                            None => {
                                expected.remove(path);
                            }
                        }
                    }
                    let not_core: Vec<String> = differences(&expected, &now);
                    change.check(
                        not_core.is_empty(),
                        format!("{moment} {nth}: all of the new core: {not_core:?}"),
                    );
                } else {
                    change.check(
                        kind == from,
                        format!("{moment} {nth}: the kind is {kind:?}"),
                    );
                    let other = differences(&before, &now);
                    change.check(
                        other.is_empty(),
                        format!("{moment} {nth}: all as it was: {other:?}"),
                    );
                }
                println!(
                    "{moment} {nth}: the folder is the {} one",
                    if is_new { "new" } else { "old" }
                );
                change.check(
                    !change.server.join(".mcsm-restore").exists(),
                    format!("{moment} {nth}: nothing is left of .mcsm-restore"),
                );
                let undo = change.app().undo_of_core(&change.id).await;
                change.check(
                    undo.is_some() == is_new,
                    format!("{moment} {nth}: a way back is offered: {}", undo.is_some()),
                );
                change.start().await;
                change.marks(false, &format!("{moment} {nth}")).await;
                change.stop().await;
                if change.config().kind == change.to {
                    change.undo().await;
                }
                change.check(
                    change.config().kind == from,
                    format!("{moment} {nth}: back to {from:?}"),
                );
                change.close().await;
            }
        }
    };
    let ended = tokio::spawn(body).await;
    let app = change.app.lock().unwrap().take();
    if let Some(app) = app {
        app.stop_all(Duration::from_secs(90)).await;
    }
    let left = javas_of(&paths.java);
    for pid in &left {
        println!("a server is left, and is ended by force: {pid}");
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    if let Err(error) = ended {
        std::panic::resume_unwind(error.into_panic());
    }
    assert_eq!(left, [0; 0], "a server is left");
    assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
    let wrong = change.wrong.lock().unwrap().clone();
    assert!(wrong.is_empty(), "not as designed: {wrong:#?}");
    let start = Instant::now();
    while let Err(error) = std::fs::remove_dir_all(&root) {
        assert!(start.elapsed() < PATIENCE, "{error}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs real servers"]
async fn paper_to_purpur_ends_at_every_step() {
    ends_at_every_step("pp", ServerKind::Paper, ServerKind::Purpur).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs real servers"]
async fn vanilla_to_paper_ends_at_every_step() {
    ends_at_every_step("vp", ServerKind::Vanilla, ServerKind::Paper).await;
}

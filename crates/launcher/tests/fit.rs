//! The files of a server are fitted into a game folder of a test's own, from a
//! manager and a Modrinth that are only told of.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Cursor, Write};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use mcsm_core::Error as CoreError;
use mcsm_core::backup::moment::{self, Moment};
use mcsm_core::http::Artifact;
use mcsm_launcher::Error;
use mcsm_launcher::fit::{
    Ask, Fitted, Game, Job, Lacks, OnBytes, Outside, Plan, fit, plan, take, take_away, turn,
    was_fitted,
};
use mcsm_launcher::paths::Paths;
use mcsm_link::{File, Modpack, Pack, Place, Source};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use tempfile::TempDir;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::runtime::Handle;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

#[path = "fit/settings.rs"]
mod settings;
#[path = "fit/tidy.rs"]
mod tidy;

const NAME: &str = "abcd1234-one";
/// What a child that was ended on purpose ends with.
const ENDED: u32 = 77;
const WHERE: &str = "OLI_TEST_FIT_DIR";
const WHEN: &str = "OLI_TEST_FIT_WHEN";

/// The manager and Modrinth, and what the PC says of itself.
#[derive(Default)]
struct Fake {
    /// What the manager sends, by its hash.
    host: Mutex<HashMap<[u8; 64], Vec<u8>>>,
    /// What Modrinth has, by its address.
    web: Mutex<HashMap<String, Vec<u8>>>,
    /// What was asked for: `host <from>` and the addresses.
    asked: Mutex<Vec<String>>,
    runs: AtomicBool,
    /// How often was asked whether a game runs.
    looked: AtomicUsize,
    free: Mutex<Option<u64>>,
    /// The manager is gone after so many bytes of a file, once.
    breaks_after: Mutex<Option<usize>>,
    /// Modrinth does not answer.
    offline: AtomicBool,
    /// The manager sends nothing, and does not go either.
    stalls: AtomicBool,
    /// What Modrinth is asked for waits here, while this is set.
    hold: Mutex<Option<Arc<Semaphore>>>,
    /// What was stopped is held by the disk until there is a permit here.
    disk: Mutex<Option<Arc<Semaphore>>>,
    /// Every file takes a while.
    slow: AtomicBool,
    /// How many files come at this time, and the most that did.
    coming: Arc<AtomicUsize>,
    most: AtomicUsize,
}

/// The file that comes, which nobody else can write to. It goes with this.
struct Part(Option<fs::File>, PathBuf);

impl Part {
    fn open(path: PathBuf) -> mcsm_core::Result<Part> {
        let mut open = fs::OpenOptions::new();
        let file = open.write(true).create(true).share_mode(1).open(&path);
        Ok(Part(Some(file.map_err(|_| CoreError::Offline)?), path))
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        drop(self.0.take());
        let _ = fs::remove_file(&self.1);
    }
}

/// One file that is coming, as long as this is kept.
struct One(Arc<AtomicUsize>);

impl Drop for One {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Fake {
    async fn one(&self) -> One {
        let now = self.coming.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        let one = One(self.coming.clone());
        if self.slow.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        one
    }
}

/// Bytes that end with an error where the manager went away.
struct Sent {
    bytes: Cursor<Vec<u8>>,
    broken: bool,
    stalls: bool,
    _one: One,
}

impl AsyncRead for Sent {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.stalls {
            return Poll::Pending;
        }
        let before = buffer.filled().len();
        let left = buffer.initialize_unfilled();
        let read = io::Read::read(&mut self.bytes, left)?;
        buffer.set_filled(before + read);
        if read == 0 && self.broken {
            return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        }
        Poll::Ready(Ok(()))
    }
}

#[async_trait]
impl Outside for Fake {
    async fn sent_by_manager(
        &self,
        sha512: [u8; 64],
        from: u64,
    ) -> mcsm_core::Result<Box<dyn AsyncRead + Send + Unpin>> {
        self.asked.lock().unwrap().push(format!("host {from}"));
        let one = self.one().await;
        let all = self.host.lock().unwrap().get(&sha512).cloned();
        let all = all.ok_or(CoreError::Offline)?;
        let mut rest = all[(from as usize).min(all.len())..].to_vec();
        let breaks = self.breaks_after.lock().unwrap().take();
        if let Some(after) = breaks {
            rest.truncate(after);
        }
        Ok(Box::new(Sent {
            bytes: Cursor::new(rest),
            broken: breaks.is_some(),
            stalls: self.stalls.load(Ordering::SeqCst),
            _one: one,
        }))
    }

    async fn download(
        &self,
        file: &Artifact,
        dest: &Path,
        on: OnBytes<'_>,
        cancel: &CancellationToken,
    ) -> mcsm_core::Result<()> {
        self.asked.lock().unwrap().push(file.url.clone());
        let _one = self.one().await;
        // As the real one, which nobody else can write to meanwhile.
        let part = Part::open(dest.with_extension("part"))?;
        let hold = self.hold.lock().unwrap().clone();
        if let Some(hold) = hold {
            let went_on = cancel.run_until_cancelled(hold.acquire()).await.is_some();
            let disk = self.disk.lock().unwrap().clone();
            if let (false, Some(disk)) = (went_on, disk) {
                // Also where nobody waits for it any more.
                let held = tokio::spawn(async move {
                    drop(disk.acquire().await.unwrap());
                    drop(part);
                });
                held.await.unwrap();
            }
            if !went_on {
                return Err(CoreError::Cancelled);
            }
        }
        if self.offline.load(Ordering::SeqCst) {
            return Err(CoreError::Offline);
        }
        let bytes = self.web.lock().unwrap().get(&file.url).cloned();
        let bytes = bytes.ok_or(CoreError::HttpStatus(404))?;
        // Whatever it is: who uses it looks at it.
        fs::write(dest, &bytes).unwrap();
        on(bytes.len() as u64, file.size);
        Ok(())
    }

    fn runs(&self, _: &Path) -> bool {
        self.looked.fetch_add(1, Ordering::SeqCst);
        self.runs.load(Ordering::SeqCst)
    }

    fn free(&self, _: &Path) -> Option<u64> {
        *self.free.lock().unwrap()
    }
}

struct World {
    dir: TempDir,
    fake: Arc<Fake>,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        World::open(dir)
    }

    fn open(dir: TempDir) -> World {
        for folder in ["games", "state", "cache"] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        World {
            dir,
            fake: Arc::default(),
        }
    }

    fn game(&self) -> Game {
        self.game_of(NAME)
    }

    fn game_of(&self, name: &str) -> Game {
        game_in(self.dir.path(), name, self.fake.clone())
    }

    fn folder(&self) -> PathBuf {
        self.dir.path().join("games").join(NAME)
    }

    /// A file the manager sends.
    fn host(&self, place: Place, name: &str, bytes: &[u8]) -> File {
        self.fake
            .host
            .lock()
            .unwrap()
            .insert(sha(bytes), bytes.to_vec());
        file(place, name, bytes, Source::Host)
    }

    /// A file Modrinth has.
    fn modrinth(&self, place: Place, name: &str, bytes: &[u8]) -> File {
        let from = at_modrinth(name);
        let Source::Modrinth { url, .. } = &from else {
            unreachable!()
        };
        self.fake
            .web
            .lock()
            .unwrap()
            .insert(url.clone(), bytes.to_vec());
        file(place, name, bytes, from)
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.fake.asked.lock().unwrap())
    }

    /// Plans and fits, as after [받고 플레이].
    async fn fit(&self, pack: &Pack) -> mcsm_launcher::Result<Fitted> {
        let game = self.game();
        let planned = plan(&game, pack, &CancellationToken::new()).await?;
        fit(&game, pack, planned, &job()).await
    }

    fn write(&self, at: &str, bytes: &[u8]) {
        let path = self.folder().join(at);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        files_below(&self.folder())
    }

    fn record(&self) -> Value {
        let file = self
            .dir
            .path()
            .join("state/fit")
            .join(format!("{NAME}.json"));
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    }
}

fn game_in(root: &Path, name: &str, outside: Arc<dyn Outside>) -> Game {
    let mut manager = [7; 32];
    manager[..4].copy_from_slice(&[0xab, 0xcd, 0x12, 0x34]);
    Game {
        others: Vec::new(),
        folder: root.join("games").join(name),
        name: name.to_string(),
        manager,
        server: name.split_once('-').unwrap().1.to_string(),
        state: root.join("state"),
        store: root.join("cache").join("files"),
        outside,
        off: Vec::new(),
        minecraft: Some(root.join(".minecraft")),
        language: None,
        base: Some(("1.21.1".to_string(), None)),
    }
}

fn job() -> Job {
    Job {
        on: Arc::new(|_, _| {}),
        cancel: CancellationToken::new(),
    }
}

fn sha(bytes: &[u8]) -> [u8; 64] {
    Sha512::digest(bytes).into()
}

fn at_modrinth(name: &str) -> Source {
    Source::Modrinth {
        url: format!("https://cdn.modrinth.com/data/proj/versions/ver/{name}"),
        project: "proj".to_string(),
        version: "ver".to_string(),
    }
}

fn file(place: Place, name: &str, bytes: &[u8], from: Source) -> File {
    File {
        place,
        name: name.to_string(),
        title: name.to_string(),
        number: None,
        size: bytes.len() as u64,
        sha512: sha(bytes),
        must: true,
        from,
    }
}

fn optional(file: File) -> File {
    File {
        must: false,
        ..file
    }
}

fn pack(files: Vec<File>) -> Pack {
    Pack {
        list: 1,
        memory_mb: 2048,
        jvm: Vec::new(),
        modpack: None,
        files,
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    }
}

/// A jar of the mod `id` for Fabric, which `text` makes another file of.
fn jar(id: &str, text: &str) -> Vec<u8> {
    let about = json!({ "schemaVersion": 1, "id": id, "version": text }).to_string();
    zipped(&[("fabric.mod.json", about.as_bytes())])
}

fn zipped(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, bytes) in entries {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// An `.mrpack` with these in it, whose list names these files.
fn mrpack(files: Value, entries: &[(&str, &[u8])]) -> Vec<u8> {
    let index = json!({
        "formatVersion": 1,
        "game": "minecraft",
        "name": "a",
        "files": files,
        "dependencies": { "minecraft": "1.21.1", "fabric-loader": "0.16.0" },
    })
    .to_string();
    let mut all = vec![("modrinth.index.json", index.as_bytes())];
    all.extend_from_slice(entries);
    zipped(&all)
}

/// Every file below `dir`, by its place.
fn files_below(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut left = vec![(String::new(), dir.to_path_buf())];
    while let Some((at, path)) = left.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let at = match at.is_empty() {
                true => name,
                false => format!("{at}/{name}"),
            };
            match entry.file_type().unwrap().is_dir() {
                true => left.push((at, entry.path())),
                false => {
                    found.insert(at, fs::read(entry.path()).unwrap());
                }
            }
        }
    }
    found
}

fn names(files: &BTreeMap<String, Vec<u8>>) -> Vec<&str> {
    files.keys().map(String::as_str).collect()
}

fn core_error<T: std::fmt::Debug>(result: mcsm_launcher::Result<T>) -> CoreError {
    match result {
        Err(Error::Core(error)) => error,
        other => panic!("{other:?}"),
    }
}

fn junction(link: &Path, to: &Path) {
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[test]
fn the_folder_of_a_game_is_named_by_its_manager_and_its_server() {
    let paths = Paths::under(Path::new(r"X:\local"));
    let manager = [0xab; 32];
    let game = Game::of(&paths, &manager, "survival", Arc::new(Fake::default())).unwrap();
    assert_eq!(game.folder, paths.games.join("abababab-survival"));
    assert!(game.store.starts_with(&paths.cache));
    assert_eq!(game.state, paths.state);
    // No id leads out of the folder of the games.
    for id in ["..", "a/b", r"a\b", "", "a:b"] {
        let refused = Game::of(&paths, &manager, id, Arc::new(Fake::default()));
        assert!(refused.is_err(), "{id:?}");
    }
}

#[tokio::test]
async fn a_new_game_speaks_the_language_of_windows() {
    let world = World::new();
    let pack = pack(vec![world.host(Place::Mod, "a.jar", b"mod a")]);
    let mut game = world.game();
    game.language = Some("ko-KR".into());
    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    fit(&game, &pack, planned, &job()).await.unwrap();
    let options = fs::read_to_string(world.folder().join("options.txt")).unwrap();
    assert!(
        options.lines().any(|line| line == "lang:ko_kr"),
        "{options}"
    );
}

#[tokio::test]
async fn the_first_time_all_is_fetched_and_laid_at_once() {
    let world = World::new();
    let official = world.dir.path().join(".minecraft");
    fs::create_dir_all(&official).unwrap();
    let options = "version:3955\nkey_key.jump:key.keyboard.space\nlang:ko_kr\n\
        soundCategory_master:0.5\nfov:0.3\nlastServer:mine.example\n\
        resourcePacks:[\"file/mine.zip\"]\nskipMultiplayerWarning:false\n";
    fs::write(official.join("options.txt"), options).unwrap();
    let files = vec![
        world.modrinth(Place::Mod, "a.jar", b"mod a"),
        world.host(Place::Mod, "b.jar", b"mod b"),
        world.host(Place::ResourcePack, "look.zip", b"a look"),
        optional(world.modrinth(Place::Shader, "shade.zip", b"a shade")),
    ];
    let pack = pack(files.clone());
    let game = world.game();

    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();

    assert_eq!(planned.fetch, files);
    assert_eq!(planned.bytes, 5 + 5 + 6 + 7);
    assert_eq!(planned.ask, Ask::First);
    assert!(
        planned.gone.is_empty() && planned.by_hand.is_empty() && planned.lacking == Lacks::Nothing
    );
    // Nothing is made or asked before the friend agrees.
    assert!(!world.folder().exists());
    assert!(world.asked().is_empty());

    let said = Arc::new(Mutex::new(Vec::new()));
    let told = said.clone();
    let job = Job {
        on: Arc::new(move |done, total| told.lock().unwrap().push((done, total))),
        cancel: CancellationToken::new(),
    };
    fit(&game, &pack, planned, &job).await.unwrap();

    let now = world.files();
    assert_eq!(
        names(&now),
        [
            "mods/a.jar",
            "mods/b.jar",
            "options.txt",
            "resourcepacks/look.zip",
            "shaderpacks/shade.zip"
        ]
    );
    assert_eq!(now["mods/a.jar"], b"mod a");
    assert_eq!(now["resourcepacks/look.zip"], b"a look");
    let made = String::from_utf8(now["options.txt"].clone()).unwrap();
    let lines: Vec<&str> = made.lines().collect();
    assert_eq!(
        lines,
        [
            "version:3955",
            "key_key.jump:key.keyboard.space",
            "lang:ko_kr",
            "soundCategory_master:0.5",
            "fov:0.3",
            "skipMultiplayerWarning:true",
            "onboardAccessibility:false"
        ]
    );
    // The friend's own game is as it was.
    let theirs = fs::read_to_string(official.join("options.txt")).unwrap();
    assert_eq!(theirs, options);
    assert_eq!(said.lock().unwrap().last(), Some(&(23, 23)));
}

#[tokio::test]
async fn where_nothing_changed_nothing_is_fetched_or_asked() {
    let world = World::new();
    let pack = pack(vec![
        world.modrinth(Place::Mod, "a.jar", b"mod a"),
        world.host(Place::Mod, "b.jar", b"mod b"),
    ]);
    world.fit(&pack).await.unwrap();
    let before = world.files();
    world.asked();
    // The friend sets the game up as they like it.
    world.write("options.txt", b"lang:en_us");

    let planned = plan(&world.game(), &pack, &CancellationToken::new())
        .await
        .unwrap();

    let nothing = Plan {
        fetch: Vec::new(),
        bytes: 0,
        gone: Vec::new(),
        by_hand: Vec::new(),
        ask: Ask::Nothing,
        from_host: Vec::new(),
        lacking: Lacks::Nothing,
        more: false,
        settled: true,
    };
    assert_eq!(planned, nothing);
    fit(&world.game(), &pack, planned, &job()).await.unwrap();
    assert!(world.asked().is_empty());
    let now = world.files();
    assert_eq!(now["options.txt"], b"lang:en_us");
    assert_eq!(names(&now), names(&before));
}

#[tokio::test]
async fn one_file_that_changed_is_exchanged_and_no_other_is_fetched() {
    let world = World::new();
    let b = world.host(Place::Mod, "b.jar", b"mod b");
    let first = pack(vec![
        world.modrinth(Place::Mod, "a-1.jar", b"a one"),
        b.clone(),
    ]);
    world.fit(&first).await.unwrap();
    world.asked();
    let newer = world.modrinth(Place::Mod, "a-2.jar", b"a two!");
    let second = pack(vec![newer.clone(), b]);

    let planned = plan(&world.game(), &second, &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(planned.fetch, [newer]);
    assert_eq!(planned.bytes, 6);
    assert_eq!(planned.gone, ["a-1.jar"]);
    // What Modrinth has is not asked about.
    assert_eq!(planned.ask, Ask::Nothing);
    fit(&world.game(), &second, planned, &job()).await.unwrap();
    assert_eq!(world.asked().len(), 1);
    let now = world.files();
    assert_eq!(names(&now), ["mods/a-2.jar", "mods/b.jar", "options.txt"]);
    assert_eq!(now["mods/a-2.jar"], b"a two!");
}

#[tokio::test]
async fn what_the_friend_deleted_or_changed_of_the_servers_comes_back_unfetched() {
    let world = World::new();
    let pack = pack(vec![
        world.modrinth(Place::Mod, "a.jar", b"mod a"),
        world.host(Place::Mod, "b.jar", b"mod b"),
    ]);
    world.fit(&pack).await.unwrap();
    world.asked();
    fs::remove_file(world.folder().join("mods/a.jar")).unwrap();
    // Another file in its place, as an editor leaves one.
    fs::remove_file(world.folder().join("mods/b.jar")).unwrap();
    world.write("mods/b.jar", b"changed by hand");

    let planned = plan(&world.game(), &pack, &CancellationToken::new())
        .await
        .unwrap();
    assert!(planned.fetch.is_empty());
    assert_eq!((planned.bytes, &planned.ask), (0, &Ask::Nothing));
    fit(&world.game(), &pack, planned, &job()).await.unwrap();

    assert!(world.asked().is_empty());
    let now = world.files();
    assert_eq!(now["mods/a.jar"], b"mod a");
    assert_eq!(now["mods/b.jar"], b"mod b");
    // What they made of it is not lost: it is off, beside the server's.
    assert_eq!(now["mods/b.jar.disabled"], b"changed by hand");
    assert_eq!(now.len(), 4);
}

#[tokio::test]
async fn a_file_of_the_friends_under_a_name_of_the_servers_stays_as_it_is() {
    let world = World::new();
    world.write("resourcepacks/look.zip", b"my own look");
    world.write("mods/mine.jar", &jar("mine", "1"));
    let mine = world.files();
    let look = world.host(Place::ResourcePack, "look.zip", b"the server's look");
    let both = pack(vec![look, world.host(Place::Mod, "b.jar", &jar("b", "1"))]);

    world.fit(&both).await.unwrap();

    let now = world.files();
    assert_eq!(now["resourcepacks/look.zip"], b"my own look");
    assert_eq!(now["resourcepacks/look.server.zip"], b"the server's look");
    assert_eq!(now["mods/mine.jar"], mine["mods/mine.jar"]);
    // Fitted again, nothing more comes of it.
    let planned = plan(&world.game(), &both, &CancellationToken::new())
        .await
        .unwrap();
    assert!(planned.fetch.is_empty() && planned.gone.is_empty());

    // The server has none of it any more: only what came from it goes.
    world.fit(&pack(Vec::new())).await.unwrap();
    let mut left = world.files();
    left.remove("options.txt");
    assert_eq!(left, mine);
}

/// The friend put a mod in, and then the modpack of the server changed.
#[tokio::test]
async fn of_a_mod_that_both_have_only_the_servers_is_on() {
    let world = World::new();
    let first = pack(vec![world.host(Place::Mod, "b.jar", &jar("b", "1"))]);
    world.fit(&first).await.unwrap();
    let (old, other) = (jar("sodium", "old"), jar("other", "1"));
    world.write("mods/sodium-old.jar", &old);
    world.write("mods/other.jar", &other);
    let new = jar("sodium", "new");
    let second = pack(vec![
        world.host(Place::Mod, "b.jar", &jar("b", "1")),
        world.modrinth(Place::Mod, "sodium-new.jar", &new),
    ]);

    world.fit(&second).await.unwrap();

    let now = world.files();
    assert_eq!(
        names(&now),
        [
            "mods/b.jar",
            "mods/other.jar",
            "mods/sodium-new.jar",
            "mods/sodium-old.jar.disabled",
            "options.txt"
        ]
    );
    assert_eq!(now["mods/sodium-old.jar.disabled"], old);
    assert_eq!(now["mods/other.jar"], other);
    // It is written down that the app did it.
    let turned = world.record()["now"]["turned_off"].clone();
    assert_eq!(
        turned,
        json!([{ "was": "mods/sodium-old.jar", "now": "mods/sodium-old.jar.disabled" }])
    );
    // Nothing more comes of fitting it again.
    world.fit(&second).await.unwrap();
    assert_eq!(world.files(), now);

    // Once the server has it no longer, the friend's is on again.
    world.fit(&first).await.unwrap();
    let now = world.files();
    assert_eq!(
        names(&now),
        [
            "mods/b.jar",
            "mods/other.jar",
            "mods/sodium-old.jar",
            "options.txt"
        ]
    );
    assert_eq!(now["mods/sodium-old.jar"], old);
    assert_eq!(world.record()["now"]["turned_off"], json!([]));
}

#[tokio::test]
async fn a_mod_of_the_friends_under_the_name_of_one_of_the_servers_is_turned_off() {
    let world = World::new();
    world.write("mods/Thing.jar", b"no jar at all");
    let pack = pack(vec![world.host(Place::Mod, "thing.jar", b"the server's")]);

    world.fit(&pack).await.unwrap();

    let now = world.files();
    assert_eq!(now["mods/thing.jar"], b"the server's");
    assert_eq!(now["mods/Thing.jar.disabled"], b"no jar at all");
    assert_eq!(now.len(), 3);

    // In the very fit in which the server's goes, the friend's is back.
    world.fit(&self::pack(Vec::new())).await.unwrap();
    let now = world.files();
    assert_eq!(names(&now), ["mods/Thing.jar", "options.txt"]);
    assert_eq!(now["mods/Thing.jar"], b"no jar at all");
    assert_eq!(world.record()["now"]["turned_off"], json!([]));
}

#[tokio::test]
async fn a_mod_that_cannot_come_on_yet_does_once_its_place_is_free() {
    let world = World::new();
    let old = jar("sodium", "old");
    world.write("mods/sodium-old.jar", &old);
    let with = pack(vec![world.modrinth(
        Place::Mod,
        "sodium-new.jar",
        &jar("sodium", "new"),
    )]);
    world.fit(&with).await.unwrap();
    // Something else has its name by the time the server's goes.
    world.write("mods/sodium-old.jar", b"in the way");
    let without = pack(Vec::new());

    world.fit(&without).await.unwrap();

    let now = world.files();
    assert_eq!(now["mods/sodium-old.jar"], b"in the way");
    assert_eq!(now["mods/sodium-old.jar.disabled"], old);
    assert_eq!(
        world.record()["now"]["turned_off"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    fs::remove_file(world.folder().join("mods/sodium-old.jar")).unwrap();
    world.fit(&without).await.unwrap();
    let now = world.files();
    assert_eq!(names(&now), ["mods/sodium-old.jar", "options.txt"]);
    assert_eq!(now["mods/sodium-old.jar"], old);
}

#[tokio::test]
async fn a_file_that_is_not_what_its_hash_says_is_not_used() {
    let world = World::new();
    let good = world.modrinth(Place::Mod, "a.jar", b"mod a");
    world.fit(&pack(vec![good.clone()])).await.unwrap();
    let before = world.files();
    // The manager sends something else, of the same length.
    let lied = world.host(Place::Mod, "b.jar", b"mod b");
    world
        .fake
        .host
        .lock()
        .unwrap()
        .insert(lied.sha512, b"mod X".to_vec());
    // And so does what answers for Modrinth, and longer than was said.
    let other = world.modrinth(Place::Mod, "c.jar", b"mod c");
    let Source::Modrinth { url, .. } = &other.from else {
        unreachable!()
    };
    world
        .fake
        .web
        .lock()
        .unwrap()
        .insert(url.clone(), b"something else".to_vec());

    for bad in [lied, other] {
        let refused = world.fit(&pack(vec![good.clone(), bad])).await;
        let error = core_error(refused);
        assert!(matches!(error, CoreError::HashMismatch { .. }), "{error:?}");
        assert_eq!(world.files(), before);
    }
    // Nor is it kept for the next time.
    let kept = files_below(&world.dir.path().join("cache").join("files"));
    assert_eq!(kept.len(), 1, "{:?}", names(&kept));
}

#[tokio::test]
async fn after_a_break_it_goes_on_where_it_broke_off() {
    let world = World::new();
    let first = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&first).await.unwrap();
    let before = world.files();
    world.asked();
    let big: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
    let second = pack(vec![
        world.modrinth(Place::Mod, "a.jar", b"mod a"),
        world.modrinth(Place::Mod, "c.jar", b"mod c"),
        world.host(Place::Mod, "big.jar", &big),
    ]);
    *world.fake.breaks_after.lock().unwrap() = Some(70_000);

    let game = world.game();
    let planned = plan(&game, &second, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(planned.bytes, 200_005);
    let broken = fit(&game, &second, planned, &job()).await;

    assert!(broken.is_err(), "{broken:?}");
    // What worked before still does.
    assert_eq!(world.files(), before);
    let asked = world.asked();
    assert_eq!(asked.len(), 2, "{asked:?}");

    // What came is not fetched again.
    let planned = plan(&game, &second, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(planned.bytes, 130_000);
    assert_eq!(planned.fetch.len(), 1);
    fit(&game, &second, planned, &job()).await.unwrap();
    assert_eq!(world.asked(), ["host 70000"]);
    let now = world.files();
    assert_eq!(now["mods/big.jar"], big);
    assert_eq!(now["mods/c.jar"], b"mod c");
}

#[tokio::test]
async fn where_there_is_no_room_nothing_is_fetched() {
    let world = World::new();
    let pack = pack(vec![
        world.modrinth(Place::Mod, "a.jar", &[1; 600]),
        world.host(Place::Mod, "b.jar", &[2; 500]),
    ]);
    *world.fake.free.lock().unwrap() = Some(100);

    let refused = world.fit(&pack).await;

    // How much is lacking.
    assert!(
        matches!(refused, Err(Error::NoRoom(1000))),
        "{:?}",
        refused.err()
    );
    assert!(world.asked().is_empty());
    assert!(world.files().is_empty());
    *world.fake.free.lock().unwrap() = Some(1100);
    world.fit(&pack).await.unwrap();
}

#[tokio::test]
async fn what_no_hard_link_goes_to_takes_room_on_the_drive_of_the_game() {
    let bytes = [3; 600];
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", &bytes)]);
    // In the store already, and with as many names as a drive gives one file: no
    // link goes to it, as to another drive.
    let kept = world.dir.path().join("cache/files");
    fs::create_dir_all(&kept).unwrap();
    fs::write(kept.join(hex(&sha(&bytes))), bytes).unwrap();
    for number in 0..1024 {
        let name = world.dir.path().join("cache").join(number.to_string());
        if fs::hard_link(kept.join(hex(&sha(&bytes))), name).is_err() {
            break;
        }
    }
    *world.fake.free.lock().unwrap() = Some(100);

    let fitted = world.fit(&pack).await;

    assert!(matches!(fitted, Err(Error::NoRoom(500))), "{fitted:?}");
    assert!(world.files().is_empty());
    // Where the link goes, the file takes no room.
    fs::remove_file(world.dir.path().join("cache/0")).unwrap();
    *world.fake.free.lock().unwrap() = Some(0);
    world.fit(&pack).await.unwrap();
    assert_eq!(world.files()["mods/a.jar"], bytes);
}

#[tokio::test]
async fn a_mod_of_the_friends_that_is_turned_off_takes_room_where_it_is_copied() {
    let world = World::new();
    // Larger than what is fetched, so that only its copy lacks room.
    let text: String = (0..200u8).map(|byte| hex(&sha(&[byte]))).collect();
    let mine = jar("a", &text);
    let theirs = world.modrinth(Place::Mod, "a.jar", &jar("a", "new"));
    let size = mine.len() as u64;
    assert!(size > theirs.size + 100);
    world.write("mods/mine.jar", &mine);
    let pack = pack(vec![theirs]);
    *world.fake.free.lock().unwrap() = Some(size - 100);

    let fitted = world.fit(&pack).await;

    assert!(matches!(fitted, Err(Error::NoRoom(100))), "{fitted:?}");
    assert_eq!(names(&world.files()), ["mods/mine.jar"]);
    *world.fake.free.lock().unwrap() = Some(size);
    world.fit(&pack).await.unwrap();
    assert_eq!(world.files()["mods/mine.jar.disabled"], mine);
}

#[tokio::test]
async fn while_a_game_runs_from_the_folder_nothing_is_changed() {
    let world = World::new();
    let first = pack(vec![world.modrinth(Place::Mod, "a-1.jar", b"a one")]);
    world.fit(&first).await.unwrap();
    let before = world.files();
    world.asked();
    let second = pack(vec![world.modrinth(Place::Mod, "a-2.jar", b"a two")]);
    let game = world.game();
    let planned = plan(&game, &second, &CancellationToken::new())
        .await
        .unwrap();
    world.fake.runs.store(true, Ordering::SeqCst);

    // What is to do can still be told.
    assert_eq!(
        plan(&game, &second, &CancellationToken::new())
            .await
            .unwrap(),
        planned
    );
    let refused = fit(&game, &second, planned, &job()).await;

    let error = core_error(refused);
    assert!(matches!(error, CoreError::AlreadyRunning(_)), "{error:?}");
    assert!(world.asked().is_empty());
    assert_eq!(world.files(), before);
}

#[tokio::test]
async fn what_may_be_left_out_and_is_turned_off_is_neither_fetched_nor_kept() {
    let world = World::new();
    let must = world.modrinth(Place::Mod, "must.jar", b"needed");
    let may = optional(world.modrinth(Place::Mod, "may.jar", b"as you like"));
    let shade = optional(world.host(Place::Shader, "shade.zip", b"a shade"));
    let pack = pack(vec![must.clone(), may.clone(), shade.clone()]);
    let mut game = world.game();
    // Also what the game may not be without, which has no switch.
    game.off = vec![
        (Place::Shader, "SHADE.zip".to_string()),
        (Place::Mod, "must.jar".to_string()),
    ];

    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    assert_eq!(planned.fetch, [must, may]);
    assert_eq!(planned.bytes, 6 + 11);
    fit(&game, &pack, planned, &job()).await.unwrap();
    assert_eq!(
        names(&world.files()),
        ["mods/may.jar", "mods/must.jar", "options.txt"]
    );

    // Turned off later, it goes; turned on again, it comes back.
    game.off = vec![(Place::Mod, "may.jar".to_string())];
    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    assert_eq!(planned.gone, ["may.jar"]);
    assert_eq!(planned.fetch, [shade]);
    fit(&game, &pack, planned, &job()).await.unwrap();
    assert_eq!(
        names(&world.files()),
        ["mods/must.jar", "options.txt", "shaderpacks/shade.zip"]
    );
}

#[tokio::test]
async fn a_list_is_a_strangers_word() {
    let world = World::new();
    let good = |name: &str| file(Place::Mod, name, b"x", Source::Host);
    let sized = |size: u64| File {
        size,
        ..good("a.jar")
    };
    let from = |url: &str| Source::Modrinth {
        url: url.to_string(),
        project: "proj".to_string(),
        version: "ver".to_string(),
    };
    let lists: Vec<(&str, Vec<File>)> = vec![
        ("leads up", vec![good("../a.jar")]),
        ("a folder", vec![good("sub/a.jar")]),
        ("another folder", vec![good(r"sub\a.jar")]),
        ("a drive", vec![good("C:a.jar")]),
        ("a short name", vec![good("ABCDEF~1.JAR")]),
        ("a device", vec![good("NUL.jar")]),
        ("a program", vec![good("a.exe")]),
        ("no jar", vec![good("a.jar.disabled")]),
        (
            "no zip",
            vec![file(Place::ResourcePack, "a.jar", b"x", Source::Host)],
        ),
        ("two of one name", vec![good("a.jar"), good("A.JAR")]),
        ("too large", vec![sized((2 << 30) + 1)]),
        (
            "too much",
            (0..20)
                .map(|n| File {
                    name: format!("{n}.jar"),
                    ..sized(2 << 30)
                })
                .collect(),
        ),
        (
            "not https",
            vec![file(
                Place::Mod,
                "a.jar",
                b"x",
                from("http://cdn.modrinth.com/data/proj/versions/ver/a.jar"),
            )],
        ),
        (
            "another host",
            vec![file(
                Place::Mod,
                "a.jar",
                b"x",
                from("https://cdn.modrinth.com.evil.example/data/proj/versions/ver/a.jar"),
            )],
        ),
        (
            "a port",
            vec![file(
                Place::Mod,
                "a.jar",
                b"x",
                from("https://cdn.modrinth.com:8443/data/proj/versions/ver/a.jar"),
            )],
        ),
    ];
    for (what, files) in lists {
        let pack = pack(files);
        let refused = plan(&world.game(), &pack, &CancellationToken::new()).await;
        assert!(refused.is_err(), "{what}");
        let nothing = Plan {
            fetch: Vec::new(),
            bytes: 0,
            gone: Vec::new(),
            by_hand: Vec::new(),
            ask: Ask::First,
            from_host: Vec::new(),
            lacking: Lacks::Nothing,
            more: false,
            settled: false,
        };
        let refused = fit(&world.game(), &pack, nothing, &job()).await;
        assert!(refused.is_err(), "{what}");
    }
    assert!(world.asked().is_empty());
    assert!(!world.folder().exists());
    assert!(files_below(&world.dir.path().join("cache")).is_empty());
}

#[tokio::test]
async fn nothing_is_laid_through_a_link_or_over_a_folder() {
    let world = World::new();
    let pack = pack(vec![world.host(Place::Mod, "a.jar", b"mod a")]);
    let elsewhere = world.dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();

    // The folder of the mods leads elsewhere.
    fs::create_dir_all(world.folder()).unwrap();
    junction(&world.folder().join("mods"), &elsewhere);
    let error = core_error(world.fit(&pack).await);
    assert!(matches!(error, CoreError::Link { .. }), "{error:?}");
    assert!(files_below(&elsewhere).is_empty());
    fs::remove_dir(world.folder().join("mods")).unwrap();

    // A folder is where the file should be.
    world.write("mods/a.jar/within.txt", b"the friend's");
    let error = core_error(world.fit(&pack).await);
    assert!(matches!(error, CoreError::Exists { .. }), "{error:?}");
    assert_eq!(names(&world.files()), ["mods/a.jar/within.txt"]);
    fs::remove_dir_all(world.folder().join("mods")).unwrap();

    // The folder of the game itself leads elsewhere.
    fs::remove_dir_all(world.folder()).unwrap();
    junction(&world.folder(), &elsewhere);
    let error = core_error(world.fit(&pack).await);
    assert!(matches!(error, CoreError::Link { .. }), "{error:?}");
    assert!(files_below(&elsewhere).is_empty());
}

#[tokio::test]
async fn new_files_of_the_managers_own_are_asked_about_before_they_are_taken() {
    let world = World::new();
    let a = world.host(Place::Mod, "a.jar", b"mod a");
    let first = pack(vec![a.clone()]);
    world.fit(&first).await.unwrap();
    world.asked();
    let own = world.host(Place::Mod, "own.jar", b"the host's own");
    let second = pack(vec![
        a,
        own.clone(),
        world.modrinth(Place::Mod, "c.jar", b"mod c"),
    ]);
    let game = world.game();

    // A plan from before does not say that the friend agreed.
    let old = plan(&game, &first, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(old.ask, Ask::Nothing);
    let refused = fit(&game, &second, old, &job()).await;
    let error = core_error(refused);
    assert!(matches!(error, CoreError::Changed { .. }), "{error:?}");
    assert!(world.asked().is_empty());
    assert_eq!(names(&world.files()), ["mods/a.jar", "options.txt"]);

    let planned = plan(&game, &second, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(planned.ask, Ask::NewFromHost(vec!["own.jar".to_string()]));
    fit(&game, &second, planned, &job()).await.unwrap();
    assert_eq!(world.files()["mods/own.jar"], b"the host's own");

    // Asked once: also when it is deleted and comes again.
    fs::remove_file(world.folder().join("mods/own.jar")).unwrap();
    let planned = plan(&game, &second, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(planned.ask, Ask::Nothing);
    assert_eq!(own.from, Source::Host);
}

#[tokio::test]
async fn the_settings_of_a_modpack_are_laid_once_and_never_over_the_friends() {
    let world = World::new();
    let look = b"a look for both";
    let listed = |name: &str, bytes: &[u8]| {
        json!({
            "path": format!("resourcepacks/{name}"),
            "hashes": { "sha512": hex(&sha(bytes)) },
            "env": { "client": "required", "server": "required" },
            "downloads": [format!("https://cdn.modrinth.com/data/proj/versions/ver/{name}")],
            "fileSize": bytes.len(),
        })
    };
    world.modrinth(Place::ResourcePack, "both.zip", look);
    let first = mrpack(
        json!([listed("both.zip", look)]),
        &[
            ("overrides/config/a.toml", b"a = 1"),
            ("overrides/server.properties", b"motd=x"),
            ("overrides/mods/b.jar", b"the pack's b"),
            ("client-overrides/options.txt", b"lang:de_de\nfov:1.0"),
        ],
    );
    let modpack = |bytes: &[u8]| {
        world
            .fake
            .host
            .lock()
            .unwrap()
            .insert(sha(bytes), bytes.to_vec());
        Some(Modpack {
            title: "the pack".to_string(),
            number: None,
            size: bytes.len() as u64,
            sha512: sha(bytes),
            must: false,
            from: Source::Host,
        })
    };
    let b = world.host(Place::Mod, "b.jar", b"the server's b");
    let mut pack = pack(vec![b]);
    pack.modpack = modpack(&first);
    let game = world.game();

    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    assert_eq!(planned.bytes, 14 + first.len() as u64);
    fit(&game, &pack, planned, &job()).await.unwrap();

    let now = world.files();
    assert_eq!(
        names(&now),
        [
            "config/a.toml",
            "mods/b.jar",
            "options.txt",
            "resourcepacks/both.zip"
        ]
    );
    assert_eq!(now["config/a.toml"], b"a = 1");
    // The list says which mods the server has.
    assert_eq!(now["mods/b.jar"], b"the server's b");
    assert_eq!(now["resourcepacks/both.zip"], look);
    let options = String::from_utf8(now["options.txt"].clone()).unwrap();
    let lines: Vec<&str> = options.lines().collect();
    assert_eq!(
        lines,
        [
            "lang:de_de",
            "fov:1.0",
            "skipMultiplayerWarning:true",
            "onboardAccessibility:false"
        ]
    );

    // The friend changes one and deletes another, and the pack is fitted again.
    world.write("config/a.toml", b"a = 2");
    fs::remove_file(world.folder().join("resourcepacks/both.zip")).unwrap();
    world.asked();
    world.fit(&pack).await.unwrap();
    assert!(world.asked().is_empty());
    assert_eq!(world.files()["config/a.toml"], b"a = 2");
    assert!(!world.folder().join("resourcepacks/both.zip").exists());

    // Another version of the pack brings what is new in it, and no more.
    let second = mrpack(
        json!([]),
        &[
            ("overrides/config/a.toml", b"a = 3"),
            ("overrides/config/sub/b.toml", b"b = 1"),
        ],
    );
    pack.modpack = modpack(&second);
    world.fit(&pack).await.unwrap();
    let now = world.files();
    assert_eq!(now["config/a.toml"], b"a = 2");
    assert_eq!(now["config/sub/b.toml"], b"b = 1");
}

/// The modpack in these bytes, which the manager sends.
fn sent_pack(world: &World, bytes: &[u8]) -> Option<Modpack> {
    let mut host = world.fake.host.lock().unwrap();
    host.insert(sha(bytes), bytes.to_vec());
    Some(Modpack {
        title: "the pack".to_string(),
        number: None,
        size: bytes.len() as u64,
        sha512: sha(bytes),
        must: false,
        from: Source::Host,
    })
}

#[tokio::test]
async fn a_modpack_is_unpacked_only_where_there_is_room_for_all_of_it() {
    // A few bytes that become many.
    let many = vec![0; 100_000];
    for at in ["overrides/mods/big.jar", "overrides/config/big.toml"] {
        let world = World::new();
        let bytes = mrpack(json!([]), &[(at, &many)]);
        assert!(bytes.len() < 10_000);
        let mut pack = pack(Vec::new());
        pack.modpack = sent_pack(&world, &bytes);
        *world.fake.free.lock().unwrap() = Some(40_000);

        let refused = world.fit(&pack).await;

        assert!(
            matches!(refused, Err(Error::NoRoom(60_000))),
            "{at}: {:?}",
            refused.err()
        );
        assert!(world.files().is_empty(), "{at}");
        let kept = files_below(&world.dir.path().join("cache").join("files"));
        assert_eq!(kept.len(), 1, "{at}: {:?}", names(&kept));
        *world.fake.free.lock().unwrap() = Some(100_000);
        world.fit(&pack).await.unwrap();
        assert_eq!(world.files()[at.split_once('/').unwrap().1], many);
    }
}

#[tokio::test]
async fn the_plan_names_what_a_modpack_that_is_there_has_downloaded() {
    let world = World::new();
    let listed = |at: &str, bytes: &[u8]| {
        json!({
            "path": at,
            "hashes": { "sha512": hex(&sha(bytes)) },
            "env": { "client": "required", "server": "unsupported" },
            "downloads": ["https://cdn.modrinth.com/data/proj/versions/ver/a"],
            "fileSize": bytes.len(),
        })
    };
    let files = json!([
        listed("mods/map.jar", b"mod map"),
        listed("resourcepacks/look.zip", b"look"),
        // The friend has their own there, which stays.
        listed("shaderpacks/sun.zip", b"the sun"),
    ]);
    world.write("shaderpacks/sun.zip", b"another");
    let bytes = mrpack(files, &[]);
    let mut pack = pack(Vec::new());
    pack.modpack = sent_pack(&world, &bytes);
    let game = world.game();
    let cancel = CancellationToken::new();
    let first = plan(&game, &pack, &cancel).await.unwrap();
    assert_eq!((first.bytes, first.more), (bytes.len() as u64, true));
    // Modrinth has them only later.
    assert!(world.fit(&pack).await.is_err());

    let planned = plan(&game, &pack, &cancel).await.unwrap();

    assert_eq!((planned.bytes, planned.more), (11, false));
    assert!(planned.lacking == Lacks::Nothing);
}

#[tokio::test]
async fn of_a_modpack_that_is_not_read_nothing_is_laid_and_that_is_told() {
    let world = World::new();
    let bytes = zipped(&[("manifest.json", b"{}"), ("overrides/config/a.toml", b"a")]);
    world
        .fake
        .host
        .lock()
        .unwrap()
        .insert(sha(&bytes), bytes.clone());
    let mut pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    pack.modpack = Some(Modpack {
        title: "a pack".to_string(),
        number: None,
        size: bytes.len() as u64,
        sha512: sha(&bytes),
        must: false,
        from: Source::Host,
    });

    let fitted = world.fit(&pack).await.unwrap();

    assert!(fitted.pack_unread);
    assert_eq!(names(&world.files()), ["mods/a.jar", "options.txt"]);
    // It is not noted as laid, and the friend is told that something is
    // lacking. It is neither fetched nor asked about again.
    assert_eq!(world.record()["now"]["pack"], Value::Null);
    let planned = plan(&world.game(), &pack, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(planned.lacking, Lacks::Owner(None));
    assert_eq!((planned.bytes, planned.ask), (0, Ask::Nothing));
}

#[tokio::test]
async fn a_file_of_curseforge_is_taken_by_hand_if_it_is_the_one() {
    let world = World::new();
    let page = "https://www.curseforge.com/minecraft/mc-mods/boss-arena";
    let web = Source::Web {
        page: page.to_string(),
    };
    let boss = file(Place::Mod, "boss.jar", b"the boss", web);
    let pack = pack(vec![
        world.modrinth(Place::Mod, "a.jar", b"mod a"),
        boss.clone(),
    ]);
    let game = world.game();

    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    assert_eq!(planned.fetch.len(), 1);
    assert_eq!(planned.bytes, 5);
    let [by_hand] = &planned.by_hand[..] else {
        panic!("{:?}", planned.by_hand)
    };
    assert_eq!((&*by_hand.title, &*by_hand.page), ("boss.jar", page));
    assert_eq!(
        (by_hand.sha512, by_hand.size, by_hand.must),
        (boss.sha512, 8, true)
    );
    // The rest is fetched meanwhile, and the folder waits for all of it.
    let refused = fit(&game, &pack, planned, &job()).await;
    assert!(matches!(refused, Err(Error::ByHand)), "{refused:?}");
    assert!(world.files().is_empty());
    assert_eq!(world.asked().len(), 1);

    let downloads = world.dir.path().join("downloads");
    fs::create_dir_all(&downloads).unwrap();
    fs::write(downloads.join("other.jar"), b"not that").unwrap();
    fs::write(downloads.join("boss-1.0.jar"), b"the boss").unwrap();
    assert!(
        !take(&game, &pack, &downloads.join("other.jar"))
            .await
            .unwrap()
    );
    assert!(
        take(&game, &pack, &downloads.join("boss-1.0.jar"))
            .await
            .unwrap()
    );

    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    assert!(planned.by_hand.is_empty() && planned.fetch.is_empty());
    fit(&game, &pack, planned, &job()).await.unwrap();
    assert_eq!(world.files()["mods/boss.jar"], b"the boss");
    assert_eq!(world.files()["mods/a.jar"], b"mod a");
    // The download is the friend's, and stays, and nothing was fetched twice.
    assert!(downloads.join("boss-1.0.jar").exists());
    assert!(world.asked().is_empty());
}

#[tokio::test]
async fn a_file_by_hand_that_the_game_may_be_without_holds_nothing_up() {
    let world = World::new();
    let page = "https://www.curseforge.com/minecraft/mc-mods/nice".to_string();
    let nice = optional(file(Place::Mod, "nice.jar", b"nice", Source::Web { page }));
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a"), nice]);

    world.fit(&pack).await.unwrap();

    assert_eq!(names(&world.files()), ["mods/a.jar", "options.txt"]);
    let planned = plan(&world.game(), &pack, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(planned.by_hand.len(), 1);
}

#[tokio::test]
async fn the_plan_says_that_something_needed_is_not_on_the_list() {
    let world = World::new();
    let mut pack = pack(Vec::new());
    let cancel = CancellationToken::new();
    for (left_out, needed, unread, lacks) in [
        (3, Some(2), 0, Lacks::Owner(Some(2))),
        // A manager of before tells no number.
        (3, Some(0), 0, Lacks::Owner(None)),
        // What a newer launcher reads is the friend's to mend, and comes first.
        (3, Some(2), 1, Lacks::Newer),
        (3, None, 0, Lacks::Nothing),
    ] {
        pack.left_out = left_out;
        pack.left_out_needed = needed.is_some();
        pack.needed_out = needed.unwrap_or(0);
        pack.unread_out = unread;
        let planned = plan(&world.game(), &pack, &cancel).await.unwrap();
        assert_eq!(planned.lacking, lacks);
    }
}

#[tokio::test]
async fn a_modpack_by_hand_holds_the_game_up_only_if_it_alone_has_what_is_needed() {
    let page = "https://www.curseforge.com/minecraft/modpacks/a".to_string();
    let bytes = mrpack(json!([]), &[("overrides/config/a.toml", b"a")]);
    for must in [false, true] {
        let world = World::new();
        let mut pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
        pack.modpack = Some(Modpack {
            title: "a pack".to_string(),
            number: None,
            size: bytes.len() as u64,
            sha512: sha(&bytes),
            must,
            from: Source::Web { page: page.clone() },
        });
        let game = world.game();
        let cancel = CancellationToken::new();
        let planned = plan(&game, &pack, &cancel).await.unwrap();
        assert_eq!(planned.by_hand.len(), 1);
        assert_eq!(planned.by_hand[0].must, must);

        let fitted = fit(&game, &pack, planned, &job()).await;

        assert_eq!(matches!(fitted, Err(Error::ByHand)), must, "{fitted:?}");
        assert_eq!(world.files().is_empty(), must);
        // Once it was downloaded, all of it is laid.
        let came = world.dir.path().join("pack.mrpack");
        fs::write(&came, &bytes).unwrap();
        assert!(take(&game, &pack, &came).await.unwrap());
        world.fit(&pack).await.unwrap();
        assert!(world.files().contains_key("config/a.toml"));
    }
}

#[tokio::test]
async fn servers_share_what_was_fetched() {
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&pack).await.unwrap();
    world.asked();
    let other = world.game_of("abcd1234-two");

    let planned = plan(&other, &pack, &CancellationToken::new())
        .await
        .unwrap();
    assert!(planned.fetch.is_empty());
    assert_eq!(planned.ask, Ask::First);
    fit(&other, &pack, planned, &job()).await.unwrap();

    assert!(world.asked().is_empty());
    let there = files_below(&other.folder);
    assert_eq!(there["mods/a.jar"], b"mod a");
}

/// The store's copy of a file, as it is now.
fn stored(world: &World, bytes: &[u8]) -> Vec<u8> {
    let file = world.dir.path().join("cache/files").join(hex(&sha(bytes)));
    fs::read(file).unwrap()
}

fn listed_for(path: &str, bytes: &[u8], server: &str) -> Value {
    let name = path.rsplit('/').next().unwrap();
    json!({
        "path": path,
        "hashes": { "sha512": hex(&sha(bytes)) },
        "env": { "client": "required", "server": server },
        "downloads": [format!("https://cdn.modrinth.com/data/proj/versions/ver/{name}")],
        "fileSize": bytes.len(),
    })
}

fn modpack_of(world: &World, bytes: &[u8]) -> Option<Modpack> {
    world
        .fake
        .host
        .lock()
        .unwrap()
        .insert(sha(bytes), bytes.to_vec());
    Some(Modpack {
        title: "the pack".to_string(),
        number: None,
        size: bytes.len() as u64,
        sha512: sha(bytes),
        must: false,
        from: Source::Host,
    })
}

#[tokio::test]
async fn what_a_game_writes_to_is_no_file_of_the_store() {
    let world = World::new();
    let (options, settings) = (&b"lang:de_de\nfov:1.0"[..], &b"a = 1"[..]);
    world.modrinth(Place::Mod, "options.txt", options);
    world.modrinth(Place::Mod, "a.toml", settings);
    let own = mrpack(
        json!([
            listed_for("options.txt", options, "required"),
            listed_for("config/a.toml", settings, "required"),
        ]),
        &[],
    );
    let mut pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    pack.modpack = modpack_of(&world, &own);

    world.fit(&pack).await.unwrap();

    // The settings are made for this game, of a copy.
    let now = world.files();
    assert!(now["options.txt"].ends_with(b"onboardAccessibility:false\n"));
    assert_eq!(stored(&world, options), options);
    // And what the game writes later is its own.
    fs::OpenOptions::new()
        .append(true)
        .open(world.folder().join("config/a.toml"))
        .unwrap()
        .write_all(b"\nb = 2")
        .unwrap();
    assert_eq!(stored(&world, settings), settings);
    // Another game gets what was fetched, not what this one made of it.
    let other = world.game_of("abcd1234-two");
    let planned = plan(&other, &pack, &CancellationToken::new())
        .await
        .unwrap();
    fit(&other, &pack, planned, &job()).await.unwrap();
    assert_eq!(files_below(&other.folder)["config/a.toml"], settings);
}

#[tokio::test]
async fn a_name_beside_the_friends_is_none_that_the_list_has() {
    let world = World::new();
    world.write("resourcepacks/look.zip", b"my own look");
    let pack = pack(vec![
        world.host(Place::ResourcePack, "look.zip", b"the server's look"),
        world.host(
            Place::ResourcePack,
            "look.server.zip",
            b"another of the server's",
        ),
    ]);

    world.fit(&pack).await.unwrap();

    let now = world.files();
    assert_eq!(now["resourcepacks/look.zip"], b"my own look");
    assert_eq!(
        now["resourcepacks/look.server.zip"],
        b"another of the server's"
    );
    assert_eq!(now["resourcepacks/look.server2.zip"], b"the server's look");
    for bytes in [&b"the server's look"[..], b"another of the server's"] {
        assert_eq!(stored(&world, bytes), bytes);
    }
}

#[tokio::test]
async fn the_friend_agrees_to_bytes_and_not_to_names() {
    let world = World::new();
    let game = world.game();
    // The first time too: another file under the name is not what was shown.
    let shown = pack(vec![world.host(Place::Mod, "own.jar", b"as it was shown")]);
    let other = pack(vec![world.host(Place::Mod, "own.jar", b"something else")]);
    let planned = plan(&game, &shown, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(planned.from_host, [sha(b"as it was shown")]);
    let refused = fit(&game, &other, planned.clone(), &job()).await;
    let error = core_error(refused);
    assert!(matches!(error, CoreError::Changed { .. }), "{error:?}");
    assert!(world.asked().is_empty() && !world.folder().exists());
    fit(&game, &shown, planned, &job()).await.unwrap();

    // And later: the plan names what the store has already as well.
    let second = world.game_of("abcd1234-two");
    world.fit(&pack(Vec::new())).await.unwrap();
    let planned = plan(&second, &pack(Vec::new()), &CancellationToken::new())
        .await
        .unwrap();
    fit(&second, &pack(Vec::new()), planned, &job())
        .await
        .unwrap();
    let planned = plan(&second, &shown, &CancellationToken::new())
        .await
        .unwrap();
    assert!(planned.fetch.is_empty());
    assert_eq!(planned.ask, Ask::NewFromHost(vec!["own.jar".to_string()]));
    assert_eq!(planned.from_host, [sha(b"as it was shown")]);
    world.asked();
    let refused = fit(&second, &other, planned, &job()).await;
    let error = core_error(refused);
    assert!(matches!(error, CoreError::Changed { .. }), "{error:?}");
    assert!(world.asked().is_empty());
    assert_eq!(names(&files_below(&second.folder)), ["options.txt"]);
}

#[tokio::test]
async fn a_folder_is_the_game_of_one_manager_only() {
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&pack).await.unwrap();
    let before = world.files();
    let record = fs::read(
        world
            .dir
            .path()
            .join("state/fit")
            .join(format!("{NAME}.json")),
    );
    // Another manager whose number begins alike.
    let mut other = world.game();
    other.manager[31] ^= 1;
    let newer = self::pack(vec![world.modrinth(Place::Mod, "b.jar", b"mod b")]);

    let refused = plan(&other, &newer, &CancellationToken::new()).await;
    let error = core_error(refused);
    assert!(matches!(error, CoreError::Exists { .. }), "{error:?}");
    let nothing = plan(&world.game(), &pack, &CancellationToken::new())
        .await
        .unwrap();
    let refused = fit(&other, &newer, nothing, &job()).await;
    assert!(refused.is_err());

    assert_eq!(world.files(), before);
    let now = fs::read(
        world
            .dir
            .path()
            .join("state/fit")
            .join(format!("{NAME}.json")),
    );
    assert_eq!(now.unwrap(), record.unwrap());
}

#[tokio::test]
async fn a_folder_is_taken_away_with_its_record_and_only_by_its_own_server() {
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&pack).await.unwrap();
    let game = world.game();
    let away = world.dir.path().join("away");
    let moved = |away: PathBuf| {
        move |folder: &Path| {
            fs::rename(folder, away).unwrap();
            Ok(())
        }
    };

    // That of another manager whose number begins alike.
    let mut other = world.game();
    other.manager[31] ^= 1;
    assert!(take_away(&other, moved(away.clone())).await.is_err());
    world.fake.runs.store(true, Ordering::SeqCst);
    let refused = core_error(take_away(&game, moved(away.clone())).await);
    assert!(matches!(refused, CoreError::AlreadyRunning(_)));
    world.fake.runs.store(false, Ordering::SeqCst);
    assert!(game.folder.exists() && !away.exists());

    // Whoever has the turn of the folder is waited for, and nobody has it meanwhile.
    let first = turn(&game.folder).await;
    let (folder, to) = (game.folder.clone(), away.clone());
    let taking = tokio::spawn({
        let game = world.game();
        async move {
            let to_bin = move |_: &Path| {
                let other = async { timeout(Duration::from_millis(50), turn(&folder)).await };
                assert!(Handle::current().block_on(other).is_err());
                fs::rename(&folder, to).unwrap();
                Ok(())
            };
            take_away(&game, to_bin).await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(game.folder.exists());
    drop(first);
    taking.await.unwrap().unwrap();
    assert!(away.exists() && !was_fitted(&game));
    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    assert_eq!(planned.ask, Ask::First);
}

#[tokio::test]
async fn the_mods_only_the_pack_brings_are_the_servers_as_those_of_the_list() {
    let world = World::new();
    let (map_1, map_2) = (jar("minimap", "1"), jar("minimap", "2"));
    let (zoom, extra) = (jar("zoom", "1"), jar("extra", "1"));
    world.modrinth(Place::Mod, "zoom.jar", &zoom);
    let first = mrpack(
        json!([listed_for("mods/zoom.jar", &zoom, "unsupported")]),
        &[
            ("client-overrides/mods/minimap-1.jar", &map_1),
            ("overrides/mods/extra.jar", &extra),
        ],
    );
    let mine = jar("minimap", "mine");
    world.write("mods/my-minimap.jar", &mine);
    // The friend turned this one of the list off.
    let listed = optional(world.modrinth(Place::Mod, "extra.jar", &extra));
    let mut pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a"), listed]);
    pack.modpack = modpack_of(&world, &first);
    let mut game = world.game();
    game.off = vec![(Place::Mod, "extra.jar".to_string())];
    let fitted = async |pack: &Pack| {
        let planned = plan(&game, pack, &CancellationToken::new()).await.unwrap();
        fit(&game, pack, planned, &job()).await.unwrap();
        let mut now = world.files();
        now.remove("options.txt");
        now
    };

    let now = fitted(&pack).await;
    assert_eq!(
        names(&now),
        [
            "mods/a.jar",
            "mods/minimap-1.jar",
            "mods/my-minimap.jar.disabled",
            "mods/zoom.jar"
        ]
    );
    assert_eq!(now["mods/minimap-1.jar"], map_1);
    assert_eq!(now["mods/my-minimap.jar.disabled"], mine);

    // One the friend deleted comes back, as one of the list does.
    fs::remove_file(world.folder().join("mods/zoom.jar")).unwrap();
    world.asked();
    assert_eq!(fitted(&pack).await["mods/zoom.jar"], zoom);
    assert!(world.asked().is_empty());

    // Another version of the pack: never two versions of a mod, and what it
    // has no more goes.
    let second = mrpack(
        json!([]),
        &[("client-overrides/mods/minimap-2.jar", &map_2)],
    );
    pack.modpack = modpack_of(&world, &second);
    let now = fitted(&pack).await;
    assert_eq!(
        names(&now),
        [
            "mods/a.jar",
            "mods/minimap-2.jar",
            "mods/my-minimap.jar.disabled"
        ]
    );

    // One the friend turned off stays off.
    let folder = world.folder().join("mods");
    fs::rename(
        folder.join("minimap-2.jar"),
        folder.join("minimap-2.jar.disabled"),
    )
    .unwrap();
    let now = fitted(&pack).await;
    assert_eq!(
        names(&now),
        [
            "mods/a.jar",
            "mods/minimap-2.jar.disabled",
            "mods/my-minimap.jar.disabled"
        ]
    );
}

/// Windows makes no difference between `Mods` and `mods`, and neither does the game.
#[tokio::test]
async fn the_folder_of_the_mods_of_a_pack_is_known_however_it_is_written() {
    let world = World::new();
    let (map, zoom) = (jar("minimap", "1"), jar("zoom", "1"));
    world.modrinth(Place::Mod, "zoom.jar", &zoom);
    let first = mrpack(
        json!([listed_for("Mods/zoom.jar", &zoom, "unsupported")]),
        &[("client-overrides/Mods/x.jar", &map)],
    );
    let mut pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    pack.modpack = modpack_of(&world, &first);
    let game = world.game();

    let now = mods_after(&world, &game, &pack).await;
    assert_eq!(names(&now), ["mods/a.jar", "mods/x.jar", "mods/zoom.jar"]);

    // The next version of the pack is without them, and writes the folder otherwise.
    let second = mrpack(json!([]), &[("overrides/MODS/y.jar", &jar("other", "1"))]);
    pack.modpack = modpack_of(&world, &second);
    let now = mods_after(&world, &game, &pack).await;
    assert_eq!(names(&now), ["mods/a.jar", "mods/y.jar"]);
}

#[tokio::test]
async fn a_file_that_came_whole_is_looked_at_and_used() {
    let world = World::new();
    let big = world.host(Place::Mod, "big.jar", b"all of it came");
    let pack = pack(vec![big.clone()]);
    // The launcher ended before it was looked at.
    let store = world.dir.path().join("cache/files");
    fs::create_dir_all(&store).unwrap();
    let coming = format!("{}.coming", hex(&big.sha512));
    fs::write(store.join(coming), b"all of it came").unwrap();

    let planned = plan(&world.game(), &pack, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((planned.bytes, planned.fetch.len()), (0, 1));
    fit(&world.game(), &pack, planned, &job()).await.unwrap();

    assert!(world.asked().is_empty());
    assert_eq!(world.files()["mods/big.jar"], b"all of it came");
}

#[tokio::test]
async fn one_file_under_two_names_is_fetched_once() {
    let world = World::new();
    let pack = pack(vec![
        world.host(Place::Mod, "one.jar", b"the same"),
        world.host(Place::ResourcePack, "two.zip", b"the same"),
    ]);

    let planned = plan(&world.game(), &pack, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(planned.bytes, 8);
    fit(&world.game(), &pack, planned, &job()).await.unwrap();

    assert_eq!(world.asked(), ["host 0"]);
    let now = world.files();
    assert_eq!(now["mods/one.jar"], now["resourcepacks/two.zip"]);
}

#[tokio::test]
async fn a_fit_keeps_its_turn_to_its_end_also_when_nobody_waits_for_it() {
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    let hold = Arc::new(Semaphore::new(0));
    *world.fake.hold.lock().unwrap() = Some(hold.clone());
    let game = world.game();
    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    let job = job();
    let short = Duration::from_millis(300);
    {
        // Whoever asked goes away in the middle of a download.
        let fitting = fit(&game, &pack, planned, &job);
        tokio::pin!(fitting);
        // The places of the launcher may be those of other tests for a while.
        let mut asked = 0;
        for _ in 0..100 {
            assert!(timeout(short, &mut fitting).await.is_err());
            asked += world.asked().len();
            if asked > 0 {
                break;
            }
        }
        assert_eq!(asked, 1);
    }
    // No game is started from the folder meanwhile.
    let folder = world.folder();
    assert!(timeout(short, turn(&folder)).await.is_err());
    // What is to do for another server is told all the same.
    let other = world.game_of("abcd1234-two");
    let told = timeout(
        common_long(),
        plan(&other, &pack, &CancellationToken::new()),
    )
    .await;
    assert_eq!(told.unwrap().unwrap().ask, Ask::First);

    hold.add_permits(10);
    let _turn = timeout(common_long(), turn(&folder)).await.unwrap();
    assert_eq!(world.files()["mods/a.jar"], b"mod a");
}

fn common_long() -> Duration {
    Duration::from_secs(20)
}

#[tokio::test]
async fn a_fit_is_stopped_while_it_waits() {
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    *world.fake.hold.lock().unwrap() = Some(Arc::new(Semaphore::new(0)));
    let game = world.game();
    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    let job = job();
    let fitting = fit(&game, &pack, planned, &job);
    tokio::pin!(fitting);
    assert!(
        timeout(Duration::from_millis(300), &mut fitting)
            .await
            .is_err()
    );

    job.cancel.cancel();

    let stopped = timeout(common_long(), fitting).await.unwrap();
    let error = core_error(stopped);
    assert!(matches!(error, CoreError::Cancelled), "{error:?}");
    assert!(world.files().is_empty());
    // And the folder is free again.
    timeout(common_long(), turn(&world.folder())).await.unwrap();
}

/// The stop shows at once, though the disk still has what came of the file. The next start
/// waits for that, and does not fail by it.
#[tokio::test]
async fn a_start_after_a_stop_waits_until_the_disk_has_let_go() {
    let world = World::new();
    let mod_a = world.modrinth(Place::Mod, "late.jar", b"what the disk holds");
    let pack = pack(vec![mod_a]);
    let disk = Arc::new(Semaphore::new(0));
    *world.fake.hold.lock().unwrap() = Some(Arc::new(Semaphore::new(0)));
    *world.fake.disk.lock().unwrap() = Some(disk.clone());
    let game = world.game();
    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    let job = job();
    {
        let fitting = fit(&game, &pack, planned, &job);
        tokio::pin!(fitting);
        let short = Duration::from_millis(300);
        assert!(timeout(short, &mut fitting).await.is_err());
        job.cancel.cancel();
        let stopped = timeout(common_long(), fitting).await.unwrap();
        let error = core_error(stopped);
        assert!(matches!(error, CoreError::Cancelled), "{error:?}");
    }
    assert_eq!(world.asked().len(), 1);
    *world.fake.hold.lock().unwrap() = None;

    let next = world.fit(&pack);
    tokio::pin!(next);
    let early = timeout(Duration::from_millis(500), &mut next).await;
    assert!(early.is_err(), "{:?}", early.map(|done| done.is_ok()));
    assert!(world.asked().is_empty());
    disk.add_permits(1);
    timeout(common_long(), next).await.unwrap().unwrap();
    assert_eq!(world.files()["mods/late.jar"], b"what the disk holds");
}

#[tokio::test(start_paused = true)]
async fn a_manager_that_sends_nothing_is_not_waited_for_without_end() {
    let world = World::new();
    let pack = pack(vec![world.host(Place::Mod, "a.jar", b"mod a")]);
    world.fake.stalls.store(true, Ordering::SeqCst);

    let refused = world.fit(&pack).await;

    let error = core_error(refused);
    assert!(matches!(error, CoreError::Offline), "{error:?}");
    assert!(world.files().is_empty());
}

#[tokio::test]
async fn at_most_four_files_come_at_a_time() {
    let world = World::new();
    world.fake.slow.store(true, Ordering::SeqCst);
    let mut files = Vec::new();
    for number in 0..6 {
        let bytes = format!("mod {number}");
        let name = format!("m{number}.jar");
        files.push(world.modrinth(Place::Mod, &name, bytes.as_bytes()));
        let name = format!("h{number}.jar");
        let bytes = format!("host {number}");
        files.push(world.host(Place::Mod, &name, bytes.as_bytes()));
    }

    world.fit(&pack(files)).await.unwrap();

    assert_eq!(world.files().len(), 13);
    // Other tests fetch at this time too, and count among the four.
    let most = world.fake.most.load(Ordering::SeqCst);
    assert!((1..=4).contains(&most), "{most}");
}

/// Two servers are fitted at once.
#[tokio::test]
async fn four_at_a_time_are_those_of_the_whole_launcher() {
    let world = World::new();
    world.fake.slow.store(true, Ordering::SeqCst);
    let files = |start: &str| -> Vec<File> {
        let file = |number: u32| {
            let bytes = format!("{start} {number}");
            world.modrinth(
                Place::Mod,
                &format!("{start}{number}.jar"),
                bytes.as_bytes(),
            )
        };
        (0..8).map(file).collect()
    };
    let (one, two) = (pack(files("one")), pack(files("two")));
    let other = world.game_of("abcd1234-two");
    let second = async {
        let planned = plan(&other, &two, &CancellationToken::new()).await.unwrap();
        fit(&other, &two, planned, &job()).await
    };

    let (first, second) = tokio::join!(world.fit(&one), second);

    first.unwrap();
    second.unwrap();
    let most = world.fake.most.load(Ordering::SeqCst);
    assert!((1..=4).contains(&most), "{most}");
}

#[tokio::test]
async fn a_name_of_a_pack_that_can_stand_for_another_file_is_not_laid() {
    let world = World::new();
    let own = mrpack(
        json!([]),
        &[
            ("overrides/mods/ABCDEF~1.JAR", b"an alias"),
            ("overrides/config/SETTIN~1.TOM", b"another"),
            ("overrides/config/a.toml", b"a = 1"),
        ],
    );
    let long = world.modrinth(Place::Mod, "abcdefgh-long.jar", b"the long one");
    let mut pack = pack(vec![long]);
    pack.modpack = modpack_of(&world, &own);

    world.fit(&pack).await.unwrap();

    let now = world.files();
    assert_eq!(
        names(&now),
        ["config/a.toml", "mods/abcdefgh-long.jar", "options.txt"]
    );
    assert_eq!(now["mods/abcdefgh-long.jar"], b"the long one");
    assert_eq!(stored(&world, b"the long one"), b"the long one");
}

/// What is laid is looked at again right before, and may be more by then.
#[tokio::test]
async fn nothing_of_the_managers_own_is_laid_that_the_friend_did_not_agree_to() {
    let world = World::new();
    let own = world.host(Place::Mod, "own.jar", b"the host's own");
    // The store has it, of another server.
    let other = world.game_of("abcd1234-two");
    let theirs = pack(vec![own.clone()]);
    let planned = plan(&other, &theirs, &CancellationToken::new())
        .await
        .unwrap();
    fit(&other, &theirs, planned, &job()).await.unwrap();
    world.asked();
    // Here the friend has the very file as their own, so nothing is asked.
    world.write("mods/own.jar", b"the host's own");
    let pack = pack(vec![own, world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    let game = world.game();
    let planned = plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    assert!(planned.from_host.is_empty());
    let hold = Arc::new(Semaphore::new(0));
    *world.fake.hold.lock().unwrap() = Some(hold.clone());
    let job = job();
    let fitting = fit(&game, &pack, planned, &job);
    tokio::pin!(fitting);
    assert!(
        timeout(Duration::from_millis(300), &mut fitting)
            .await
            .is_err()
    );
    // While the rest is fetched, theirs goes.
    fs::remove_file(world.folder().join("mods/own.jar")).unwrap();
    hold.add_permits(10);

    let refused = timeout(common_long(), fitting).await.unwrap();

    let error = core_error(refused);
    assert!(matches!(error, CoreError::Changed { .. }), "{error:?}");
    assert!(world.files().is_empty());
}

#[tokio::test]
async fn nothing_of_another_managers_game_is_taken_back_or_tidied() {
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&pack).await.unwrap();
    // What an exchange that never began left there.
    world.write(".mcsm-restore/id", b"00000000-0000-4000-8000-000000000000");
    world.write(".mcsm-restore/new/mods/b.jar", b"mod b");
    let before = world.files();
    let mut other = world.game();
    other.manager[31] ^= 1;

    let refused = plan(&other, &pack, &CancellationToken::new()).await;

    let error = core_error(refused);
    assert!(matches!(error, CoreError::Exists { .. }), "{error:?}");
    assert_eq!(world.files(), before);
    // Whose game it is tidies it.
    plan(&world.game(), &pack, &CancellationToken::new())
        .await
        .unwrap();
    assert!(!world.folder().join(".mcsm-restore").exists());
}

#[tokio::test]
async fn of_two_of_the_friends_that_wait_for_one_name_the_newest_comes_on() {
    let world = World::new();
    world.write("mods/thing.jar", b"the first of the friend's");
    let with = pack(vec![world.host(Place::Mod, "thing.jar", b"the server's")]);
    world.fit(&with).await.unwrap();
    // The friend puts another in its place, which is turned off as well.
    fs::remove_file(world.folder().join("mods/thing.jar")).unwrap();
    world.write("mods/thing.jar", b"the second of the friend's");
    world.fit(&with).await.unwrap();
    let now = world.files();
    assert_eq!(now["mods/thing.jar"], b"the server's");
    assert_eq!(now["mods/thing.jar.disabled"], b"the first of the friend's");
    assert_eq!(
        now["mods/thing.jar.2.disabled"],
        b"the second of the friend's"
    );

    world.fit(&self::pack(Vec::new())).await.unwrap();

    let now = world.files();
    assert_eq!(now["mods/thing.jar"], b"the second of the friend's");
    assert_eq!(now["mods/thing.jar.disabled"], b"the first of the friend's");
    assert_eq!(now.len(), 3);
    let turned = world.record()["now"]["turned_off"].clone();
    assert_eq!(
        turned,
        json!([{ "was": "mods/thing.jar", "now": "mods/thing.jar.disabled" }])
    );
}

/// The mods of the game with their bytes, after a fit.
async fn mods_after(world: &World, game: &Game, pack: &Pack) -> BTreeMap<String, Vec<u8>> {
    let planned = plan(game, pack, &CancellationToken::new()).await.unwrap();
    fit(game, pack, planned, &job()).await.unwrap();
    let mut now = world.files();
    now.retain(|at, _| at.starts_with("mods/"));
    now
}

#[tokio::test]
async fn a_mod_is_on_once_whether_the_list_or_the_pack_has_it() {
    let world = World::new();
    let of_pack = jar("minimap", "of the pack");
    let own = mrpack(
        json!([]),
        &[("client-overrides/mods/minimap-1.jar", &of_pack)],
    );
    let mut pack = pack(Vec::new());
    pack.modpack = modpack_of(&world, &own);
    let game = world.game();
    assert_eq!(
        names(&mods_after(&world, &game, &pack).await),
        ["mods/minimap-1.jar"]
    );

    // The list gets the same mod under another name, and the pack stays.
    let of_list = jar("minimap", "of the list");
    pack.files = vec![world.modrinth(Place::Mod, "map-of-the-list.jar", &of_list)];
    assert_eq!(
        names(&mods_after(&world, &game, &pack).await),
        ["mods/map-of-the-list.jar"]
    );

    // And once the list has it no more, the pack's is back.
    pack.files = Vec::new();
    world.asked();
    let now = mods_after(&world, &game, &pack).await;
    assert_eq!(names(&now), ["mods/minimap-1.jar"]);
    assert_eq!(now["mods/minimap-1.jar"], of_pack);
    assert!(world.asked().is_empty());
}

#[tokio::test]
async fn a_mod_of_the_list_that_the_friend_had_already_does_not_come_with_the_pack_too() {
    let world = World::new();
    let of_list = jar("minimap", "of the list");
    // The very jar the server lists, put in by the friend before.
    world.write("mods/map-of-the-list.jar", &of_list);
    let own = mrpack(
        json!([]),
        &[(
            "client-overrides/mods/minimap-1.jar",
            &jar("minimap", "of the pack"),
        )],
    );
    let listed = world.modrinth(Place::Mod, "map-of-the-list.jar", &of_list);
    let mut pack = pack(vec![listed]);
    pack.modpack = modpack_of(&world, &own);
    let game = world.game();

    for time in ["first", "second"] {
        let now = mods_after(&world, &game, &pack).await;
        assert_eq!(names(&now), ["mods/map-of-the-list.jar"], "{time}");
        assert_eq!(now["mods/map-of-the-list.jar"], of_list);
    }
}

#[tokio::test]
async fn of_two_of_one_mod_in_a_pack_the_first_is_laid() {
    let world = World::new();
    let (one, two) = (jar("amap", "1"), jar("amap", "2"));
    let own = mrpack(
        json!([]),
        &[
            ("client-overrides/mods/amap-1.jar", &one),
            ("client-overrides/mods/amap-2.jar", &two),
        ],
    );
    let mut pack = pack(Vec::new());
    pack.modpack = modpack_of(&world, &own);

    let now = mods_after(&world, &world.game(), &pack).await;

    assert_eq!(names(&now), ["mods/amap-1.jar"]);
}

#[tokio::test]
async fn a_mod_the_friend_turned_off_stays_off_under_another_name() {
    let world = World::new();
    let own = mrpack(
        json!([]),
        &[("client-overrides/mods/minimap-1.jar", &jar("minimap", "1"))],
    );
    let mut pack = pack(Vec::new());
    pack.modpack = modpack_of(&world, &own);
    let game = world.game();
    mods_after(&world, &game, &pack).await;
    let folder = world.folder().join("mods");
    fs::rename(
        folder.join("minimap-1.jar"),
        folder.join("minimap-1.jar.disabled"),
    )
    .unwrap();

    // The next version of the pack calls its file otherwise.
    let newer = mrpack(
        json!([]),
        &[("client-overrides/mods/minimap-2.jar", &jar("minimap", "2"))],
    );
    pack.modpack = modpack_of(&world, &newer);
    let now = mods_after(&world, &game, &pack).await;

    assert_eq!(names(&now), ["mods/minimap-1.jar.disabled"]);
}

#[tokio::test]
async fn the_mods_of_a_pack_come_back_when_the_pack_does() {
    let world = World::new();
    let map = jar("minimap", "1");
    let own = mrpack(json!([]), &[("client-overrides/mods/minimap-1.jar", &map)]);
    let mut pack = pack(Vec::new());
    pack.modpack = modpack_of(&world, &own);
    let game = world.game();
    mods_after(&world, &game, &pack).await;
    let modpack = pack.modpack.take();
    assert!(mods_after(&world, &game, &pack).await.is_empty());

    pack.modpack = modpack;
    let now = mods_after(&world, &game, &pack).await;

    assert_eq!(now["mods/minimap-1.jar"], map);
}

#[tokio::test]
async fn settings_of_a_pack_that_are_too_long_are_left_out() {
    let world = World::new();
    let long = vec![b'a'; (1 << 20) + 1];
    let own = mrpack(
        json!([]),
        &[
            ("overrides/options.txt", &long),
            ("overrides/config/a.toml", b"a = 1"),
        ],
    );
    let mut pack = pack(Vec::new());
    pack.modpack = modpack_of(&world, &own);

    world.fit(&pack).await.unwrap();

    let now = world.files();
    assert_eq!(names(&now), ["config/a.toml", "options.txt"]);
    assert_eq!(
        now["options.txt"],
        b"skipMultiplayerWarning:true\nonboardAccessibility:false\n"
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// What follows ends the launcher in the middle of a fit, as the tests of the
// exchange in the core do it.

/// The files that the server has first, and then.
fn before_and_after(world: &World) -> (Pack, Pack) {
    let keeps = world.host(Place::Mod, "keeps.jar", &jar("keeps", "1"));
    let first = pack(vec![
        keeps.clone(),
        world.modrinth(Place::Mod, "alpha-1.jar", &jar("alpha", "1")),
        world.modrinth(Place::Mod, "goes.jar", &jar("goes", "1")),
        world.host(Place::ResourcePack, "look.zip", b"a look"),
    ]);
    let second = pack(vec![
        keeps,
        world.modrinth(Place::Mod, "alpha-2.jar", &jar("alpha", "2")),
        world.modrinth(Place::Mod, "sodium-new.jar", &jar("sodium", "new")),
        world.host(Place::ResourcePack, "look.zip", b"another look"),
        world.host(Place::Shader, "shade.zip", b"a shade"),
    ]);
    (first, second)
}

/// Ends this process where it stands. Unlike `abort` it leaves no report of a
/// crash with Windows, which would be in the profile of whoever runs the tests.
fn end() -> ! {
    // SAFETY: the handle is that of this process and needs no closing.
    unsafe { TerminateProcess(GetCurrentProcess(), ENDED) };
    unreachable!("the process has ended")
}

#[test]
#[ignore = "is started by the other test, to be ended"]
fn child() {
    let Some(root) = std::env::var_os(WHERE) else {
        return;
    };
    let when = std::env::var(WHEN).unwrap();
    let (awaited, count) = when.split_once(' ').unwrap();
    static AWAITED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    static LEFT: AtomicU32 = AtomicU32::new(0);
    LEFT.store(count.parse().unwrap(), Ordering::SeqCst);
    AWAITED.set(awaited.to_string()).unwrap();
    moment::watch(|reached| {
        let is_awaited = AWAITED.get() == Some(&format!("{reached:?}"));
        if is_awaited && LEFT.fetch_sub(1, Ordering::SeqCst) == 1 {
            end();
        }
    });
    let world = World::open(tempfile::Builder::new().tempdir_in(&root).unwrap());
    let (_, second) = before_and_after(&world);
    let game = game_in(Path::new(&root), NAME, world.fake.clone());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let planned = plan(&game, &second, &CancellationToken::new())
            .await
            .unwrap();
        fit(&game, &second, planned, &job()).await.unwrap();
    });
}

#[test]
fn whenever_the_launcher_ends_the_folder_is_as_before_or_as_it_is_to_be() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let moments = [
        Moment::Begun,
        Moment::Owned,
        Moment::Recorded,
        Moment::Moving,
        Moment::Moved,
        Moment::Unmarked,
        Moment::Marked,
        Moment::PartCleared,
        Moment::Cleared,
    ];
    let mut ended = 0;
    let (mut as_before, mut as_after) = (0, 0);
    for moment in moments {
        let ended_before = ended;
        for count in 1.. {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            let world = World::open(dir);
            let (first, second) = before_and_after(&world);
            runtime.block_on(world.fit(&first)).unwrap();
            world.write("mods/sodium-old.jar", &jar("sodium", "old"));
            world.write("mods/mine.jar", &jar("mine", "1"));
            let before = world.files();

            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "child", "--ignored"])
                .env(WHERE, &root)
                .env(WHEN, format!("{moment:?} {count}"))
                .output()
                .unwrap();
            let code = child.status.code();
            assert!(code == Some(ENDED as i32) || code == Some(0), "{child:?}");

            // The next start: nothing is fetched again, and the game has what
            // it had or what it was to get.
            world.asked();
            let game = world.game();
            let planned = runtime
                .block_on(plan(&game, &second, &CancellationToken::new()))
                .unwrap();
            let found = world.files();
            assert!(planned.bytes == 0, "{moment:?} {count}");
            let is_before = found == before;
            runtime
                .block_on(fit(&game, &second, planned, &job()))
                .unwrap();
            assert!(world.asked().is_empty(), "{moment:?} {count}");
            let after = world.files();
            assert_eq!(
                names(&after),
                [
                    "mods/alpha-2.jar",
                    "mods/keeps.jar",
                    "mods/mine.jar",
                    "mods/sodium-new.jar",
                    "mods/sodium-old.jar.disabled",
                    "options.txt",
                    "resourcepacks/look.zip",
                    "shaderpacks/shade.zip"
                ],
                "{moment:?} {count}"
            );
            assert_eq!(after["resourcepacks/look.zip"], b"another look");
            assert_eq!(after["mods/sodium-old.jar.disabled"], jar("sodium", "old"));
            assert!(
                is_before || found == after,
                "{moment:?} {count}: {:?}",
                names(&found)
            );
            // Nothing is left of the exchange, and it knows what is its own.
            runtime.block_on(world.fit(&first)).unwrap();
            assert_eq!(world.files(), before, "{moment:?} {count}");

            if code == Some(0) {
                break;
            }
            ended += 1;
            as_before += u32::from(is_before);
            as_after += u32::from(!is_before);
        }
        // Every kind of moment was met, and the launcher ended there.
        assert!(ended > ended_before, "{moment:?} was never met");
    }
    // It was ended at every kind of moment, before and after the exchange counted.
    assert!(ended >= 20, "{ended}");
    assert!(as_before > 0 && as_after > 0, "{as_before} {as_after}");
}

/// Whoever asked is gone by the time the folder is free.
#[tokio::test]
async fn a_look_that_was_given_up_does_nothing_in_the_folder() {
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"a")]);
    let game = world.game();
    let held = turn(&game.folder).await;
    let looks = tokio::spawn({
        let (game, pack) = (game.clone(), pack.clone());
        async move { plan(&game, &pack, &CancellationToken::new()).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    looks.abort();
    let _ = looks.await;
    drop(held);
    // In its turn, had it waited on.
    drop(turn(&game.folder).await);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(world.fake.looked.load(Ordering::SeqCst), 0);
    plan(&game, &pack, &CancellationToken::new()).await.unwrap();
    assert_eq!(world.fake.looked.load(Ordering::SeqCst), 1);
}

/// Whoever asked still waits to hear the end of it.
#[tokio::test]
async fn a_look_that_is_stopped_before_its_turn_does_not_begin() {
    let world = World::new();
    let pack = pack(vec![world.modrinth(Place::Mod, "a.jar", b"a")]);
    let game = world.game();
    let held = turn(&game.folder).await;
    let cancel = CancellationToken::new();
    let looks = tokio::spawn({
        let (game, pack, cancel) = (game.clone(), pack.clone(), cancel.clone());
        async move { plan(&game, &pack, &cancel).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel.cancel();
    // It does not have to get the turn to end.
    let ended = timeout(common_long(), looks).await.expect("it waits on");
    let error = core_error(ended.unwrap());
    assert!(matches!(error, CoreError::Cancelled), "{error:?}");
    drop(held);
    assert_eq!(world.fake.looked.load(Ordering::SeqCst), 0);
}

/// Neither a broken line nor a wrong file: nothing is there under its address.
#[tokio::test]
async fn a_file_that_modrinth_has_no_more_is_told_by_its_name() {
    let world = World::new();
    let gone = file(Place::Mod, "gone.jar", b"gone", at_modrinth("gone.jar"));
    let refused = world.fit(&pack(vec![gone])).await;
    assert!(
        matches!(&refused, Err(Error::Gone(name)) if name == "gone.jar"),
        "{refused:?}"
    );
    assert!(world.files().is_empty());
}

/// A needed one holds the game up, and so does any that only fails for the moment.
#[tokio::test]
async fn a_file_that_the_game_may_be_without_is_left_out_once_modrinth_has_it_no_more() {
    let world = World::new();
    let gone = |name: &str| {
        let from = Source::Modrinth {
            url: format!("https://cdn.modrinth.com/data/proj/versions/new/{name}"),
            project: "proj".to_string(),
            version: "new".to_string(),
        };
        file(Place::Mod, name, name.as_bytes(), from)
    };
    let first = optional(world.modrinth(Place::Mod, "map.jar", b"the old map"));
    let needed = world.modrinth(Place::Mod, "a.jar", b"mod a");
    world.fit(&pack(vec![first, needed.clone()])).await.unwrap();

    // The new version is gone by the time the friend comes, and the old one is not left
    // in its place, as if it were the friend's.
    let list = pack(vec![optional(gone("map.jar")), needed.clone()]);
    let fitted = world.fit(&list).await.unwrap();
    assert_eq!(fitted.gone.len(), 1);
    assert_eq!(fitted.gone[0].name, "map.jar");
    assert_eq!(names(&world.files()), ["mods/a.jar", "options.txt"]);
    // It is asked for again by the next press, and nothing else is.
    world.asked();
    world.fit(&list).await.unwrap();
    assert_eq!(world.asked().len(), 1);
    // Nobody can say for the moment: that holds it up as it did.
    world.fake.offline.store(true, Ordering::SeqCst);
    let refused = world.fit(&list).await;
    assert!(
        matches!(refused, Err(Error::Core(CoreError::Offline))),
        "{refused:?}"
    );
    world.fake.offline.store(false, Ordering::SeqCst);

    let list = pack(vec![optional(gone("map.jar")), gone("b.jar"), needed]);
    let refused = world.fit(&list).await;
    assert!(
        matches!(&refused, Err(Error::Gone(name)) if name == "b.jar"),
        "{refused:?}"
    );
}

/// The same for what the modpack's own file names.
#[tokio::test]
async fn what_a_player_may_be_without_of_a_pack_is_left_out_once_it_is_gone() {
    for (client, laid) in [("optional", true), ("required", false)] {
        let world = World::new();
        let named = json!([{
            "path": "mods/gone.jar",
            "hashes": { "sha512": Sha512::digest(b"gone").iter().map(|b| format!("{b:02x}")).collect::<String>() },
            "env": { "client": client, "server": "unsupported" },
            "downloads": ["https://cdn.modrinth.com/data/proj/versions/ver/gone.jar"],
            "fileSize": 4,
        }]);
        let bytes = mrpack(named, &[("overrides/config/a.toml", b"a")]);
        let mut pack = pack(Vec::new());
        pack.modpack = sent_pack(&world, &bytes);

        let fitted = world.fit(&pack).await;

        assert_eq!(fitted.is_ok(), laid, "{client}: {fitted:?}");
        assert_eq!(world.files().contains_key("config/a.toml"), laid);
    }
}

/// What an index of a pack says of a file at this address.
fn in_index(at: &str, name: &str, bytes: &[u8], client: &str) -> Value {
    let hash: String = sha(bytes).iter().map(|b| format!("{b:02x}")).collect();
    json!({
        "path": at,
        "hashes": { "sha512": hash },
        "env": { "client": client, "server": "unsupported" },
        "downloads": [format!("https://cdn.modrinth.com/data/proj/versions/ver/{name}")],
        "fileSize": bytes.len(),
    })
}

/// The very bytes of the modpack as a resource pack that may be missing: the game needs
/// them, and either address will do.
#[tokio::test]
async fn what_the_pack_needs_is_had_from_whichever_address_has_it() {
    let bytes = mrpack(json!([]), &[("overrides/config/a.toml", b"a")]);
    for has in ["look.zip", "pack.mrpack"] {
        let world = World::new();
        world.modrinth(Place::ResourcePack, has, &bytes);
        let look = file(
            Place::ResourcePack,
            "look.zip",
            &bytes,
            at_modrinth("look.zip"),
        );
        let mut pack = pack(vec![optional(look)]);
        pack.modpack = Some(Modpack {
            from: at_modrinth("pack.mrpack"),
            ..sent_pack(&world, &bytes).unwrap()
        });
        let fitted = world.fit(&pack).await.unwrap();
        assert_eq!(fitted.gone, [], "{has}");
        let files = world.files();
        assert!(files.contains_key("config/a.toml"), "{has}");
        assert!(files.contains_key("resourcepacks/look.zip"), "{has}");

        // Without either the game is not ready.
        let world = World::new();
        let refused = world.fit(&pack).await;
        assert!(matches!(refused, Err(Error::Gone(_))), "{refused:?}");
    }
}

/// The same of two files of a pack.
#[tokio::test]
async fn two_files_of_a_pack_with_the_same_bytes_have_two_addresses() {
    let world = World::new();
    world.modrinth(Place::Mod, "needed.jar", b"both");
    let index = json!([
        in_index("resourcepacks/look.zip", "look.zip", b"both", "optional"),
        in_index("mods/needed.jar", "needed.jar", b"both", "required"),
    ]);
    let mut pack = pack(Vec::new());
    pack.modpack = sent_pack(&world, &mrpack(index, &[]));
    let fitted = world.fit(&pack).await.unwrap();
    assert_eq!(fitted.gone, []);
    assert!(world.files().contains_key("mods/needed.jar"));
}

#[tokio::test]
async fn what_was_left_out_of_a_pack_is_asked_for_by_each_press_while_its_place_is_free() {
    let world = World::new();
    let index = json!([
        in_index("resourcepacks/look.zip", "look.zip", b"look", "optional"),
        in_index("config/b.toml", "b.toml", b"b", "optional"),
    ]);
    let bytes = mrpack(index, &[("overrides/config/a.toml", b"a")]);
    let mut pack = pack(Vec::new());
    pack.modpack = sent_pack(&world, &bytes);
    let look = "resourcepacks/look.zip";
    let laid = world.fit(&pack).await.unwrap();
    assert_eq!(laid.gone.len(), 2);
    assert!(world.files().contains_key("config/a.toml"));

    // Each press asks for them, and for nothing else.
    world.asked();
    let again = world.fit(&pack).await.unwrap();
    assert_eq!(again.gone, laid.gone);
    assert_eq!(world.asked().len(), 2);

    // The friend has put a file of their own in the place of the one.
    world.write("config/b.toml", b"mine");
    world.modrinth(Place::ResourcePack, "look.zip", b"look");
    world.modrinth(Place::ResourcePack, "b.toml", b"b");
    let fitted = world.fit(&pack).await.unwrap();
    assert!(fitted.changed);
    assert_eq!(fitted.gone, []);
    assert_eq!(world.asked().len(), 1);
    assert_eq!(world.files()[look], b"look");
    assert_eq!(world.files()["config/b.toml"], b"mine");

    // It is the friend's from then on, as all the pack had beside its mods.
    fs::remove_file(world.folder().join(look)).unwrap();
    let (game, never) = (world.game(), CancellationToken::new());
    assert!(plan(&game, &pack, &never).await.unwrap().settled);
    world.fit(&pack).await.unwrap();
    assert!(world.asked().is_empty());
    assert!(!world.files().contains_key(look));
}

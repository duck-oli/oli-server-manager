//! Files that are downloaded in the browser: which of the downloads folder are
//! shown, where one is read to have come from, and what becomes of it once it
//! is put in. The folders are temporary ones, and Modrinth is a service that
//! runs on this computer.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mcsm_core::CoreCtx;
use mcsm_core::backup::Backups;
use mcsm_core::catalog::Catalog;
use mcsm_core::content::modrinth::Modrinth;
use mcsm_core::content::{Contents, Edit, From, Item, Kind, Looked, Own};
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::PlanStore;
use mcsm_core::run::Supervisor;
use mcsm_core::store::Store;
use mcsm_core::web_files::{Watching, WebFile, came_from, downloads_folder};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const ID: &str = "a";
const NOWHERE: &str = "http://127.0.0.1:1";

/// Writes `bytes` into a file of the folder, as a download that is done.
fn write(folder: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let file = folder.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, bytes).unwrap();
    file
}

/// What a browser notes beside a file it saved, as Chrome and Edge write it,
/// with a zero at the end.
fn came(file: &Path, lines: &str) {
    let mut stream = file.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let text = format!("[ZoneTransfer]\r\nZoneId=3\r\n{lines}\0");
    fs::write(stream, text).unwrap();
}

fn names(files: &[WebFile]) -> Vec<&str> {
    let mut names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
    names.sort_unstable();
    names
}

#[test]
fn only_files_that_came_since_and_are_whole_are_shown() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    write(folder, "old.jar", b"old");
    write(folder, "old.zip", b"old");
    let mut watching = Watching::begin(folder).unwrap();
    assert!(watching.new_ones().is_empty());

    write(folder, "new.jar", b"four");
    write(folder, "pack.mrpack", b"pack");
    write(folder, "WORLD.ZIP", b"zip");
    for name in [
        "half.crdownload",
        "half.jar.crdownload",
        "half.jar.part",
        "half.zip.tmp",
        "notes.txt",
        "jar",
    ] {
        write(folder, name, b"no");
    }
    write(folder, "sub/inner.jar", b"inner");
    fs::create_dir(folder.join("folder.jar")).unwrap();
    // What Firefox keeps the place with while it writes another file.
    write(folder, "empty.jar", b"");
    // Still being written: whoever writes it holds it open.
    let mut growing = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(1)
        .open(folder.join("growing.jar"))
        .unwrap();
    growing.write_all(b"part").unwrap();

    // Seen once, a size tells nothing.
    assert!(watching.new_ones().is_empty());
    let found = watching.new_ones();
    assert_eq!(names(&found), ["WORLD.ZIP", "new.jar", "pack.mrpack"]);
    let new = found.iter().find(|file| file.name == "new.jar").unwrap();
    assert_eq!(
        (new.size, new.path.as_path()),
        (4, folder.join("new.jar").as_path())
    );
    assert_eq!(new.page, None);
    // And stays shown.
    assert_eq!(names(&watching.new_ones()), names(&found));

    drop(growing);
    let found = watching.new_ones();
    assert!(names(&found).contains(&"growing.jar"), "{found:?}");
    // What came last is named first.
    assert_eq!(found[0].name, "growing.jar");

    // One whose size changes is not whole until it stays the same.
    write(folder, "new.jar", b"longer than before");
    assert!(!names(&watching.new_ones()).contains(&"new.jar"));
    assert!(names(&watching.new_ones()).contains(&"new.jar"));

    // One that is gone is shown no more.
    fs::remove_file(folder.join("pack.mrpack")).unwrap();
    assert!(!names(&watching.new_ones()).contains(&"pack.mrpack"));

    // One that was there, once it is gone, can come anew.
    fs::remove_file(folder.join("old.jar")).unwrap();
    watching.new_ones();
    write(folder, "old.jar", b"again");
    watching.new_ones();
    assert!(names(&watching.new_ones()).contains(&"old.jar"));
}

/// Writes a file as one written at another time than any before it.
fn write_at(folder: &Path, name: &str, bytes: &[u8], minutes: u64) {
    let file = write(folder, name, bytes);
    let written =
        SystemTime::now() - Duration::from_secs(60 * 60) + Duration::from_secs(60 * minutes);
    let file = OpenOptions::new().write(true).open(file).unwrap();
    file.set_modified(written).unwrap();
}

#[test]
fn a_file_that_takes_the_place_of_one_of_its_name_is_looked_at_again() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    write_at(folder, "size.jar", b"old", 1);
    write_at(folder, "time.jar", b"old", 1);
    let mut watching = Watching::begin(folder).unwrap();
    assert!(watching.new_ones().is_empty());

    // Another size, or the same size written at another time.
    write_at(folder, "size.jar", b"another", 1);
    write_at(folder, "time.jar", b"new", 2);
    watching.new_ones();
    assert_eq!(names(&watching.new_ones()), ["size.jar", "time.jar"]);

    // One that has come is looked at anew as well.
    write_at(folder, "time.jar", b"two", 3);
    assert_eq!(names(&watching.new_ones()), ["size.jar"]);
    assert_eq!(names(&watching.new_ones()), ["size.jar", "time.jar"]);
}

#[test]
fn a_folder_that_cannot_be_read_is_told_and_then_keeps_the_last_answer() {
    let dir = tempfile::tempdir().unwrap();
    assert!(Watching::begin(&dir.path().join("no-such-folder")).is_err());

    let folder = dir.path().join("downloads");
    fs::create_dir(&folder).unwrap();
    let mut watching = Watching::begin(&folder).unwrap();
    write(&folder, "new.jar", b"four");
    watching.new_ones();
    assert_eq!(names(&watching.new_ones()), ["new.jar"]);
    // A look that fails, as of a drive that is busy, takes nothing back.
    let away = dir.path().join("away");
    fs::rename(&folder, &away).unwrap();
    assert_eq!(names(&watching.new_ones()), ["new.jar"]);
    fs::rename(&away, &folder).unwrap();
    assert_eq!(names(&watching.new_ones()), ["new.jar"]);
}

#[test]
fn the_downloads_folder_of_windows_is_a_folder_of_the_user() {
    // Only that there is one: nothing of it is looked at.
    assert!(downloads_folder().is_some_and(|folder| folder.is_absolute()));
}

#[test]
fn where_a_file_came_from_is_read_only_for_curseforge() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "a.jar", b"a");
    let read = |lines: &str| {
        came(&file, lines);
        came_from(&file)
    };
    let page = "https://www.curseforge.com/minecraft/mc-mods/jei/download/1";

    assert_eq!(
        read(&format!(
            "ReferrerUrl={page}?client=y&x=1\r\nHostUrl=https://edge.forgecdn.net/a.jar\r\n"
        )),
        Some(page.to_string())
    );
    assert_eq!(
        read("ReferrerUrl=https://curseforge.com/minecraft/mc-mods/jei#files\r\n"),
        Some("https://curseforge.com/minecraft/mc-mods/jei".to_string())
    );
    // The address of the file, where the page is not told.
    assert_eq!(
        read("HostUrl=https://www.curseforge.com/api/v1/mods/1/files/2/download"),
        Some("https://www.curseforge.com/api/v1/mods/1/files/2/download".to_string())
    );
    // What could end a quoted argument is written as an address writes it.
    assert_eq!(
        read("ReferrerUrl=https://www.curseforge.com/minecraft/a \"b\r\n"),
        Some("https://www.curseforge.com/minecraft/a%20%22b".to_string())
    );

    for not in [
        "",
        "HostUrl=https://edge.forgecdn.net/files/1/a.jar",
        "ReferrerUrl=https://example.com/\r\nHostUrl=https://mediafilez.forgecdn.net/a.jar",
        "ReferrerUrl=http://www.curseforge.com/minecraft/mc-mods/jei",
        "ReferrerUrl=https://www.curseforge.com.example.com/minecraft/mc-mods/jei",
        "ReferrerUrl=https://example.com/?https://www.curseforge.com/minecraft",
        "ReferrerUrl=https://www.curseforge.com@example.com/minecraft",
        // Only the front page, which is no page of this file: a browser says no
        // more of a file that another site sends.
        "ReferrerUrl=https://www.curseforge.com/\r\nHostUrl=https://edge.forgecdn.net/a.jar",
        "ReferrerUrl=https://www.curseforge.com/?a=b",
        "ReferrerUrl=about:internet",
    ] {
        assert_eq!(read(not), None, "{not}");
    }
    // A stream that no browser writes is read only so far.
    let long = "a".repeat(100_000);
    assert_eq!(
        read(&format!("ReferrerUrl=https://www.curseforge.com/{long}")),
        None
    );

    assert_eq!(came_from(&write(dir.path(), "by-hand.jar", b"a")), None);
    assert_eq!(came_from(&dir.path().join("gone.jar")), None);

    // What is watched tells it with the file.
    let mut watching = Watching::begin(dir.path()).unwrap();
    let new = write(dir.path(), "new.jar", b"new");
    came(&new, &format!("ReferrerUrl={page}\r\n"));
    watching.new_ones();
    assert_eq!(watching.new_ones()[0].page.as_deref(), Some(page));
}

fn paper() -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: ID.to_string(),
        name: "서버".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".to_string(),
        build: "7".to_string(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 2048,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: false,
    }
}

/// The app in a folder of its own, with one Paper server that is off.
struct World {
    contents: Arc<Contents>,
    backups: Arc<Backups>,
    server: PathBuf,
    downloads: PathBuf,
    _dir: TempDir,
}

impl World {
    fn new(modrinth: &str) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let http = Arc::new(Http::new(&paths).unwrap());
        let store = Arc::new(Store::open(&paths).unwrap());
        let server = dir.path().join("server");
        store.add(&server, &paper()).unwrap();
        let downloads = dir.path().join("downloads");
        fs::create_dir(&downloads).unwrap();
        let api = Modrinth::at(http.clone(), format!("{modrinth}/v2"));
        let contents = Contents::new(&paths, store.clone(), http.clone(), api);
        let ctx = CoreCtx {
            paths: paths.clone(),
            contents: contents.clone(),
            store,
            java: Arc::new(JavaStore::new(&paths).with_sources(NOWHERE, NOWHERE)),
            catalog: Catalog::open(&paths, http.clone()),
            jobs: Arc::new(Jobs::new()),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: mcsm_core::cores::Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            http,
        };
        let supervisor = Supervisor::new(ctx.clone());
        World {
            backups: Backups::new(ctx, supervisor),
            contents,
            server,
            downloads,
            _dir: dir,
        }
    }

    /// Downloads a file as a browser would, and waits for it to be seen.
    fn download(&self, name: &str, bytes: &[u8], page: &str) -> WebFile {
        let mut watching = Watching::begin(&self.downloads).unwrap();
        let file = write(&self.downloads, name, bytes);
        came(&file, &format!("ReferrerUrl={page}\r\n"));
        watching.new_ones();
        watching.new_ones().remove(0)
    }

    /// What becomes of a file that the user puts in, however it was named.
    async fn look(&self, file: &Path) -> Looked {
        self.contents
            .look_at(
                ID,
                Own::File(file.to_path_buf()),
                Arc::new(|_, _| {}),
                CancellationToken::new(),
            )
            .await
            .unwrap()
    }

    /// What the page does with [넣기].
    async fn put(&self, file: &WebFile) -> Looked {
        let looked = self.look(&file.path).await;
        let edit = Edit::PutFile {
            from: looked.from.clone(),
            name: looked.name.clone(),
            kind: Kind::Plugin,
            page: looked.page.clone(),
            curseforge: looked.curseforge,
            over: None,
            seen: None,
        };
        self.contents
            .change(
                &self.backups,
                ID,
                vec![edit],
                Arc::new(|_, _| {}),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        looked
    }

    async fn list(&self) -> Vec<Item> {
        self.contents.list(ID, Kind::Plugin).await.unwrap()
    }
}

fn plugin(name: &str) -> Vec<u8> {
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("plugin.yml", SimpleFileOptions::default())
        .unwrap();
    let said = format!("name: {name}\nversion: \"1.0\"\nmain: a.B\n");
    zip.write_all(said.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

const PAGE: &str = "https://www.curseforge.com/minecraft/bukkit-plugins/shopkeepers";

#[tokio::test(flavor = "multi_thread")]
async fn the_downloaded_file_stays_where_it_is() {
    let world = World::new(NOWHERE);
    let bytes = plugin("Shop");
    let file = world.download("Shop-4.0.jar", &bytes, PAGE);

    world.put(&file).await;

    assert_eq!(fs::read(&file.path).unwrap(), bytes);
    assert_eq!(came_from(&file.path).as_deref(), Some(PAGE));
    assert_eq!(
        fs::read(world.server.join("plugins/Shop-4.0.jar")).unwrap(),
        bytes
    );
    let items = world.list().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].from, From::Own);
    assert_eq!(items[0].page.as_deref(), Some(PAGE));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_page_is_read_when_the_file_is_looked_at_however_it_is_put_in() {
    let world = World::new(NOWHERE);
    // Picked or dropped by hand: no watching has seen it.
    let by_hand = write(&world.downloads, "Shop-4.0.jar", &plugin("Shop"));
    came(&by_hand, &format!("ReferrerUrl={PAGE}\r\n"));
    assert_eq!(world.look(&by_hand).await.page.as_deref(), Some(PAGE));

    // Noted only after the watching found it whole, as by a slow virus scan.
    let mut watching = Watching::begin(&world.downloads).unwrap();
    let late = write(&world.downloads, "Late-1.0.jar", &plugin("Late"));
    watching.new_ones();
    assert_eq!(watching.new_ones()[0].page, None);
    came(&late, &format!("ReferrerUrl={PAGE}\r\n"));
    assert_eq!(world.look(&late).await.page.as_deref(), Some(PAGE));

    let plain = write(&world.downloads, "Own-1.0.jar", &plugin("Own"));
    assert_eq!(world.look(&plain).await.page, None);
}

/// What Chrome noted of a real download from CurseForge, word for word: the
/// file lies at another site, so only the front page is told.
const SENT_BY_ANOTHER_SITE: &str = "ReferrerUrl=https://www.curseforge.com/\r\n\
    HostUrl=https://mediafilez.forgecdn.net/files/10271/460/cloth-config-26.1.170.jar\r\n";

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_known_to_be_from_curseforge_where_no_page_of_it_is_told() {
    let world = World::new(NOWHERE);
    let file = write(&world.downloads, "Shop-4.0.jar", &plugin("Shop"));
    for (lines, of_curseforge) in [
        (SENT_BY_ANOTHER_SITE, true),
        ("ReferrerUrl=https://www.curseforge.com/", true),
        ("ReferrerUrl=https://curseforge.com/", true),
        ("HostUrl=https://forgecdn.net/files/1/a.jar", true),
        (
            "ReferrerUrl=https://example.com/\r\nHostUrl=https://edge.forgecdn.net/a.jar",
            true,
        ),
        ("HostUrl=HTTPS://Mediafilez.ForgeCDN.net/a.jar", true),
        ("", false),
        ("HostUrl=https://forgecdn.net.example.com/a.jar", false),
        ("HostUrl=https://evilforgecdn.net/a.jar", false),
        ("HostUrl=http://mediafilez.forgecdn.net/a.jar", false),
        (
            "HostUrl=https://mediafilez.forgecdn.net@example.com/a.jar",
            false,
        ),
        (
            "HostUrl=https://example.com/?u=https://mediafilez.forgecdn.net/",
            false,
        ),
        ("ReferrerUrl=https://www.curseforge.com.example.com/", false),
        ("ReferrerUrl=http://www.curseforge.com/", false),
        ("ReferrerUrl=https://mediafilez.forgecdn.net/", false),
    ] {
        came(&file, lines);
        let looked = world.look(&file).await;
        assert_eq!(
            (looked.curseforge, looked.page),
            (of_curseforge, None),
            "{lines}"
        );
    }
    came(&file, &format!("ReferrerUrl={PAGE}\r\n"));
    let looked = world.look(&file).await;
    assert_eq!(
        (looked.curseforge, looked.page.as_deref()),
        (true, Some(PAGE))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn that_a_file_is_from_curseforge_is_noted_with_it() {
    let world = World::new(NOWHERE);
    let file = world.download("Shop-4.0.jar", &plugin("Shop"), PAGE);
    came(&file.path, SENT_BY_ANOTHER_SITE);

    world.put(&file).await;

    let items = world.list().await;
    assert!(items[0].curseforge);
    assert_eq!(items[0].page, None);
}

fn version(number: &str, bytes: &[u8]) -> Value {
    let hash: String = Sha512::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    json!({
        "id": format!("shopv{number}"),
        "project_id": "shop",
        "version_number": number,
        "version_type": "release",
        "date_published": format!("2026-12-0{number}T12:00:00Z"),
        "game_versions": ["26.4.1"],
        "loaders": ["paper"],
        "environment": "server_only",
        "dependencies": [],
        "files": [{
            "filename": "Shop.jar",
            "url": "https://cdn.modrinth.com/data/p/versions/v/Shop.jar",
            "hashes": { "sha512": hash },
            "size": 1,
            "primary": true
        }]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_modrinth_has_too_is_kept_up_to_date_from_there() {
    let server = MockServer::start().await;
    let bytes = plugin("Shop");
    let hash: String = Sha512::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let answer = |version: Value| {
        let mut found = serde_json::Map::new();
        found.insert(hash.clone(), version);
        ResponseTemplate::new(200).set_body_json(found)
    };
    Mock::given(method("POST"))
        .and(path("/v2/version_files"))
        .respond_with(answer(version("1", &bytes)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/version_files/update"))
        .respond_with(answer(version("2", b"newer")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v2/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "id": "shop",
            "slug": "shopkeepers",
            "title": "Shopkeepers",
            "icon_url": null,
            "categories": [],
            "additional_categories": []
        }])))
        .mount(&server)
        .await;
    let world = World::new(&server.uri());
    let file = world.download("Shop-4.0.jar", &bytes, PAGE);

    let looked = world.put(&file).await;
    assert!(looked.known.is_some());
    world.contents.look_for_updates(ID).await.unwrap();

    let items = world.list().await;
    assert!(matches!(&items[0].from, From::Modrinth { slug, .. } if slug == "shopkeepers"));
    assert_eq!(
        items[0].newer.as_ref().map(|newer| newer.number.as_str()),
        Some("2")
    );
    // Where it was downloaded from is noted all the same.
    assert_eq!(items[0].page.as_deref(), Some(PAGE));
}

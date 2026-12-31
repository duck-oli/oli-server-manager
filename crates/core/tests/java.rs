//! Managed Java, against servers on this computer that answer like Mojang and
//! Adoptium did on 2026-12-26. No test runs or looks for a Java of this PC:
//! where one has to run, `examples/fake_server.rs` stands for it.

// Only the program is wanted of it.
#[allow(dead_code)]
mod fake;

use std::io::{Cursor, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mcsm_core::http::Http;
use mcsm_core::java::{JavaHome, JavaNeed, JavaStore, mojang_component, parse_major, resolve};
use mcsm_core::model::{JavaChoice, JavaVendor};
use mcsm_core::paths::Paths;
use mcsm_core::{Error, Result};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use JavaNeed::{Build, Run};
use JavaVendor::{Adoptium, Mojang};
use fake::{fake_server, stand_in};

const ALL: &[u8] = include_bytes!("fixtures/java_mojang_all.json");
const MANIFEST: &str = include_str!("fixtures/java_mojang_manifest.json");

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&path).expect(&path)).expect(&path)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The publishers, a `JavaStore` that asks them and the folders it fills.
struct World {
    server: MockServer,
    store: JavaStore,
    http: Http,
    paths: Paths,
    dir: TempDir,
}

impl World {
    async fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let server = MockServer::start().await;
        let store = JavaStore::new(&paths).with_sources(
            &format!("{}/all.json", server.uri()),
            &format!("{}/adoptium", server.uri()),
        );
        let http = Http::new(&paths)
            .unwrap()
            .with_retry_delays([Duration::ZERO; 3]);
        World {
            server,
            store,
            http,
            paths,
            dir,
        }
    }

    async fn get(&self, at: &str, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(response)
            .mount(&self.server)
            .await;
    }

    async fn bytes(&self, at: &str, body: &[u8]) {
        self.get(at, ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
            .await;
    }

    /// Serves Mojang's list, with `manifest` as the files of `component`.
    async fn mojang(&self, component: &str, manifest: &[u8]) {
        let mut all: Value = serde_json::from_slice(ALL).unwrap();
        all["windows-x64"][component][0]["manifest"] = json!({
            "url": format!("{}/manifest.json", self.server.uri()),
            "sha1": hex(&Sha1::digest(manifest)),
            "size": manifest.len(),
        });
        self.bytes("/all.json", all.to_string().as_bytes()).await;
        self.bytes("/manifest.json", manifest).await;
    }

    /// The saved manifest, pointing here, with small files in place of the real
    /// ones. The files are served, except that `broken` gets other bytes.
    async fn mojang_files(&self, component: &str, broken: Option<&str>) {
        let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
        for (name, entry) in manifest["files"].as_object_mut().unwrap() {
            if entry["type"] != "file" {
                continue;
            }
            let body = format!("the file {name}").into_bytes();
            let at = format!("/files/{name}");
            entry["downloads"]["raw"] = self.raw(&at, &body);
            match broken {
                Some(broken) if broken == name => self.bytes(&at, b"something else").await,
                _ => self.bytes(&at, &body).await,
            }
        }
        self.mojang(component, manifest.to_string().as_bytes())
            .await;
    }

    fn raw(&self, at: &str, body: &[u8]) -> Value {
        json!({
            "url": format!("{}{at}", self.server.uri()),
            "sha1": hex(&Sha1::digest(body)),
            "size": body.len(),
        })
    }

    /// The saved answer `name`, with its package being `zip` here. The checksum
    /// of the installer stays the real one, which matches nothing served.
    fn asset(&self, name: &str, zip: &[u8]) -> Value {
        let mut answer = fixture(&format!("java_adoptium_{name}.json"));
        let binary = &mut answer[0]["binary"];
        binary["package"]["link"] = json!(format!("{}/zip/{name}.zip", self.server.uri()));
        binary["package"]["checksum"] = json!(hex(&Sha256::digest(zip)));
        binary["package"]["size"] = json!(zip.len());
        binary["installer"]["link"] = json!(format!("{}/msi/{name}.msi", self.server.uri()));
        answer
    }

    /// What Adoptium answers when asked for `major` as a `jre` or `jdk`.
    async fn assets(&self, major: u32, image: &str, answer: &Value) {
        Mock::given(method("GET"))
            .and(path(format!("/adoptium/v3/assets/latest/{major}/hotspot")))
            .and(query_param("os", "windows"))
            .and(query_param("architecture", "x64"))
            .and(query_param("image_type", image))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .mount(&self.server)
            .await;
    }

    /// Serves `zip` as the Adoptium package of `major` and `image`.
    async fn adoptium(&self, major: u32, image: &str, zip: &[u8]) {
        let name = format!("{major}_{image}");
        self.assets(major, image, &self.asset(&name, zip)).await;
        self.bytes(&format!("/zip/{name}.zip"), zip).await;
    }

    async fn ensure(&self, vendor: JavaVendor, major: u32, need: JavaNeed) -> Result<JavaHome> {
        self.store
            .ensure(
                &self.http,
                vendor,
                major,
                need,
                &|_, _| {},
                &CancellationToken::new(),
            )
            .await
    }

    /// The paths asked for so far.
    async fn requests(&self) -> Vec<String> {
        let requests = self.server.received_requests().await.unwrap();
        requests.iter().map(|r| r.url.path().to_string()).collect()
    }

    async fn requests_for(&self, part: &str) -> usize {
        let requests = self.requests().await;
        requests.iter().filter(|path| path.contains(part)).count()
    }

    /// Returns once `count` requests had `part` in their path.
    async fn wait_for(&self, part: &str, count: usize) {
        for _ in 0..1000 {
            if self.requests_for(part).await >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never asked for {part} {count} times");
    }

    /// What lies in the Java folder.
    fn java_folder(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.paths.java) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn java_exe(&self, folder: &str) -> PathBuf {
        self.paths.java.join(folder).join("bin").join("java.exe")
    }

    /// Puts a Java there that runs and does not tell its version.
    fn broken(&self, folder: &str) {
        write(&self.java_exe(folder), fake_server());
        write(&self.java_exe(folder).with_file_name("no-version"), b"");
    }

    /// Puts a `java.exe` where an installed one would be.
    fn installed(&self, folder: &str) {
        write(&self.java_exe(folder), b"installed");
    }
}

fn write(path: &Path, body: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// Every file under `dir`.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// A zip with these entries. A name that ends in `/` is a folder.
fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    for (name, body) in entries {
        if let Some(folder) = name.strip_suffix('/') {
            zip.add_directory(folder, options).unwrap();
        } else {
            zip.start_file(*name, options).unwrap();
            zip.write_all(body).unwrap();
        }
    }
    zip.finish().unwrap().into_inner()
}

/// A Java as Adoptium packs it, in the folder `top`.
fn java_zip(top: &str) -> Vec<u8> {
    zip_of(&[
        (&format!("{top}/"), b""),
        (&format!("{top}/bin/"), b""),
        (&format!("{top}/bin/java.exe"), b"a java"),
        (&format!("{top}/release"), b"JAVA_VERSION"),
    ])
}

/// What an `on` was told.
type Report = (u64, Option<u64>);

#[derive(Clone, Default)]
struct Reports(Arc<Mutex<Vec<Report>>>);

impl Reports {
    fn on(&self) -> impl Fn(u64, Option<u64>) + Send + Sync + use<> {
        let reports = self.0.clone();
        move |done, total| reports.lock().unwrap().push((done, total))
    }

    fn all(&self) -> Vec<Report> {
        self.0.lock().unwrap().clone()
    }

    async fn wait(&self) {
        until(|| !self.all().is_empty()).await;
    }

    /// The full size from the first report to the last, never going back, and
    /// all of it in the end.
    fn assert_counts_up_to(&self, total: u64) {
        let reports = self.all();
        assert!(!reports.is_empty());
        assert!(
            reports.iter().all(|report| report.1 == Some(total)),
            "{reports:?}"
        );
        assert!(reports.is_sorted_by_key(|report| report.0), "{reports:?}");
        assert_eq!(reports.last().unwrap().0, total, "{reports:?}");
    }
}

#[test]
fn mojang_components_by_major() -> Result<()> {
    // versions seen: 8u51-cacert462b08, 16.0.1.9.1, 17.0.21.1-1, 21.0.13.1-1, 25.0.5.1-1
    for (major, name) in [
        (8, "jre-legacy"),
        (16, "java-runtime-alpha"),
        (21, "java-runtime-delta"),
        (25, "java-runtime-epsilon"),
    ] {
        assert_eq!(mojang_component(ALL, major)?.as_deref(), Some(name));
    }
    assert!(mojang_component(ALL, 17)?.is_some()); // beta and gamma are the same build
    assert_eq!(mojang_component(ALL, 11)?, None); // "minecraft-java-exe" is not a runtime
    assert_eq!(mojang_component(ALL, 14)?, None); // nor is it Java 14
    Ok(())
}

/// A list that changed its shape is not one without the version.
#[test]
fn a_mojang_list_of_which_nothing_can_be_read_is_refused() {
    let changed = br#"{"windows-x64": {"jre-legacy": [{"new": "shape"}]}}"#;
    let result = mojang_component(changed, 8);
    assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
}

#[test]
fn java_8_defaults_to_adoptium() {
    let auto = |default, major| resolve(&JavaChoice::Auto, default, major);
    assert_eq!(auto(Mojang, 8), Some(Adoptium));
    for major in [16, 17, 21, 25] {
        assert_eq!(auto(Mojang, major), Some(Mojang));
    }
    assert_eq!(auto(Adoptium, 25), Some(Adoptium));
    assert_eq!(
        resolve(&JavaChoice::Vendor(Mojang), Mojang, 8),
        Some(Mojang)
    );
    let custom = JavaChoice::Custom {
        path: "C:/java/bin/java.exe".into(),
    };
    assert_eq!(resolve(&custom, Mojang, 8), None);
}

#[test]
fn parse_major_reads_both_version_styles() {
    assert_eq!(parse_major(r#"java version "1.8.0_513""#), Some(8));
    assert_eq!(
        parse_major(r#"openjdk version "25.0.5" 2026-10-20"#),
        Some(25)
    );
    assert_eq!(
        parse_major(r#"openjdk version "21-ea" 2023-09-19"#),
        Some(21)
    );
    assert_eq!(parse_major("hello"), None);
    assert_eq!(parse_major(r#"openjdk version """#), None);
    let noisy = concat!(
        "Picked up JAVA_TOOL_OPTIONS: -Dfile.encoding=\"UTF-8\"\r\n",
        "openjdk version \"17.0.2\" 2022-01-18\r\n",
        "OpenJDK Runtime Environment (build 17.0.2+8-86)\r\n",
    );
    assert_eq!(parse_major(noisy), Some(17));
}

#[test]
fn parse_major_takes_only_a_line_java_begins() {
    assert_eq!(parse_major(r#"Python version "3.12.0""#), None);
    assert_eq!(parse_major(r#"the java version "8" is needed"#), None);
    let other = concat!(
        "Picked up JAVA_TOOL_OPTIONS: -Dfile.encoding=UTF-8\r\n",
        "Python version \"3.12.0\"\r\n",
    );
    assert_eq!(parse_major(other), None);
    // The options themselves can hold such text.
    let java = concat!(
        "Picked up JAVA_TOOL_OPTIONS: -Dnote=\"old version \"9\"\"\r\n",
        "java version \"1.8.0_513\"\r\n",
    );
    assert_eq!(parse_major(java), Some(8));
}

#[tokio::test]
async fn mojang_files_are_installed() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;

    let java = world.ensure(Mojang, 25, Run).await.unwrap();

    assert_eq!(java.exe, world.java_exe("mojang-25-jre"));
    assert_eq!((java.vendor, java.major), (Mojang, 25));
    let home = world.paths.java.join("mojang-25-jre");
    for name in ["bin/java.exe", "lib/jvm.cfg", "release"] {
        let body = std::fs::read(home.join(name)).unwrap();
        assert_eq!(body, format!("the file {name}").as_bytes());
    }
    assert_eq!(world.java_folder(), ["mojang-25-jre"]);
    let found = world.store.find(Mojang, 25, Run).unwrap();
    assert_eq!(found.exe, java.exe);
}

#[tokio::test]
async fn mojang_files_are_verified() {
    let world = World::new().await;
    world
        .mojang_files("java-runtime-epsilon", Some("lib/jvm.cfg"))
        .await;

    let result = world.ensure(Mojang, 25, Run).await;

    assert!(
        matches!(result, Err(Error::HashMismatch { .. })),
        "{result:?}"
    );
    assert_eq!(world.java_folder(), [""; 0]);
}

#[tokio::test]
async fn a_changed_mojang_manifest_is_refused() {
    let world = World::new().await;
    let mut all: Value = serde_json::from_slice(ALL).unwrap();
    all["windows-x64"]["java-runtime-epsilon"][0]["manifest"]["url"] =
        json!(format!("{}/manifest.json", world.server.uri()));
    world.bytes("/all.json", all.to_string().as_bytes()).await;
    // Not what the list's checksum is of.
    world.bytes("/manifest.json", MANIFEST.as_bytes()).await;

    let result = world.ensure(Mojang, 25, Run).await;

    assert!(
        matches!(result, Err(Error::HashMismatch { .. })),
        "{result:?}"
    );
    assert_eq!(world.java_folder(), [""; 0]);
}

/// No file of the list is written when a path in it is refused. The list itself
/// is saved in the `.tmp` folder first, to be checked against its checksum, and
/// is removed with that folder.
#[tokio::test]
async fn mojang_paths_cannot_escape() {
    for bad in [
        "../evil.exe",
        "bin/../../evil.exe",
        "/evil.exe",
        "C:/evil.exe",
        "C:evil.exe",
        r"bin\..\..\evil.exe",
        "bin/java.exe:stream",
        "bin/NUL",
        "bin/con.txt",
        "bin//evil.exe",
        "bin/evil.exe.",
        "bin/LONGNA~1.TXT",
        "lib/ABCDEF~12",
    ] {
        let world = World::new().await;
        let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
        let files = manifest["files"].as_object_mut().unwrap();
        // A good file first: it must not be written either.
        files["release"]["downloads"]["raw"] = world.raw("/files/good", b"good");
        let mut entry = files["release"].clone();
        entry["downloads"]["raw"] = world.raw("/files/evil", b"evil");
        files.insert(bad.to_string(), entry);
        world.bytes("/files/good", b"good").await;
        world.bytes("/files/evil", b"evil").await;
        world
            .mojang("java-runtime-epsilon", manifest.to_string().as_bytes())
            .await;

        let result = world.ensure(Mojang, 25, Run).await;

        assert!(
            matches!(result, Err(Error::BadAnswer { .. })),
            "{bad}: {result:?}"
        );
        assert_eq!(world.requests_for("/files/").await, 0, "{bad}");
        assert_eq!(world.java_folder(), [""; 0], "{bad}");
        assert_eq!(
            files_under(world.dir.path()),
            Vec::<PathBuf>::new(),
            "{bad}"
        );
    }
}

/// The saved manifest's shape, with a small served file at each of `files`.
async fn listed(world: &World, files: &[&str], folders: &[&str]) {
    let mut entries = serde_json::Map::new();
    for folder in folders {
        entries.insert(folder.to_string(), json!({ "type": "directory" }));
    }
    for (index, name) in files.iter().enumerate() {
        let at = format!("/files/{index}");
        let body = format!("file {index}").into_bytes();
        let raw = world.raw(&at, &body);
        world.bytes(&at, &body).await;
        let entry = json!({ "type": "file", "downloads": { "raw": raw } });
        entries.insert(name.to_string(), entry);
    }
    let manifest = json!({ "files": entries }).to_string();
    world
        .mojang("java-runtime-epsilon", manifest.as_bytes())
        .await;
}

#[tokio::test]
async fn mojang_paths_cannot_land_on_one_another() {
    let cases: [(&[&str], &[&str]); 11] = [
        // One path to Windows.
        (&["release", "RELEASE"], &[]),
        (&["lib/a", "LIB/A"], &[]),
        (&["lib/\u{e4}", "lib/\u{c4}"], &[]),
        (&["release"], &["Release"]),
        (&[], &["lib", "Lib"]),
        // Inside a file.
        (&["release", "release/notes"], &[]),
        (&["Release", "release/a/notes"], &[]),
        (&["release"], &["RELEASE/folder"]),
        // Where another file is downloaded to before it gets its name.
        (&["release", "release.part"], &[]),
        (&["lib/a.jar", "LIB/A.JAR.PART"], &[]),
        (&["release", "release.part/notes"], &[]),
    ];
    for (files, folders) in cases {
        let world = World::new().await;
        let mut all = vec!["bin/java.exe"];
        all.extend(files);
        listed(&world, &all, folders).await;

        let result = world.ensure(Mojang, 25, Run).await;

        assert!(
            matches!(result, Err(Error::BadAnswer { .. })),
            "{files:?} {folders:?}: {result:?}"
        );
        assert_eq!(world.requests_for("/files/").await, 0, "{files:?}");
        assert_eq!(world.java_folder(), [""; 0], "{files:?}");
    }
}

/// Names that only look alike are different files.
#[tokio::test]
async fn mojang_names_that_merely_resemble_are_taken() {
    let world = World::new().await;
    let files = [
        "bin/java.exe",
        "only.part",
        "release",
        "release.partial",
        "lib/release.part",
        "release-notes/a",
        "a~b",
        "file~",
    ];
    listed(&world, &files, &["bin", "lib"]).await;

    world.ensure(Mojang, 25, Run).await.unwrap();
}

#[tokio::test]
async fn zip_names_cannot_land_on_one_another() {
    for (first, second) in [
        ("jdk-25/bin/a.dll", "jdk-25/BIN/A.DLL"),
        ("jdk-25/release", "jdk-25/release/notes"),
        ("jdk-25/Release/notes", "jdk-25/release"),
        ("jdk-25/lib/", "jdk-25/LIB"),
    ] {
        let world = World::new().await;
        let zip = zip_of(&[
            ("jdk-25/bin/java.exe", b"a java"),
            (first, b"first"),
            (second, b"second"),
        ]);
        world.adoptium(25, "jre", &zip).await;

        let result = world.ensure(Adoptium, 25, Run).await;

        assert!(
            matches!(result, Err(Error::BadAnswer { .. })),
            "{first} {second}: {result:?}"
        );
        assert_eq!(world.java_folder(), [""; 0], "{first} {second}");
    }
}

#[tokio::test]
async fn mojang_links_are_not_followed() {
    let world = World::new().await;
    let manifest = json!({ "files": {
        "bin": { "type": "directory" },
        "bin/java.exe": {
            "type": "file",
            "downloads": { "raw": world.raw("/files/java", b"a java") },
        },
        "bin/link": { "type": "link", "target": "../../../outside" },
    }});
    world.bytes("/files/java", b"a java").await;
    world
        .mojang("java-runtime-epsilon", manifest.to_string().as_bytes())
        .await;

    world.ensure(Mojang, 25, Run).await.unwrap();

    let link = world.paths.java.join("mojang-25-jre/bin/link");
    assert!(std::fs::symlink_metadata(link).is_err());
}

#[tokio::test]
async fn mojang_without_java_exe_is_refused() {
    let world = World::new().await;
    let manifest = json!({ "files": {
        "release": {
            "type": "file",
            "downloads": { "raw": world.raw("/files/release", b"release") },
        },
    }});
    world.bytes("/files/release", b"release").await;
    world
        .mojang("java-runtime-epsilon", manifest.to_string().as_bytes())
        .await;

    let result = world.ensure(Mojang, 25, Run).await;

    assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
    assert_eq!(world.java_folder(), [""; 0]);
}

#[tokio::test]
async fn mojang_progress_uses_total_bytes() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    let total = ["bin/java.exe", "lib/jvm.cfg", "release"]
        .map(|name| format!("the file {name}").len() as u64)
        .iter()
        .sum();
    let reports = Reports::default();

    world
        .store
        .ensure(
            &world.http,
            Mojang,
            25,
            Run,
            &reports.on(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    reports.assert_counts_up_to(total);
}

#[tokio::test]
async fn missing_major_uses_other_vendor() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    world.adoptium(11, "jre", &java_zip("jdk-11-jre")).await;

    let java = world.ensure(Mojang, 11, Run).await.unwrap();

    assert_eq!(java.vendor, Adoptium);
    assert_eq!(java.exe, world.java_exe("adoptium-11-jre"));
    // Once it is there it is not downloaded again.
    world.ensure(Mojang, 11, Run).await.unwrap();
    assert_eq!(world.requests_for("/zip/").await, 1);
}

#[tokio::test]
async fn a_major_adoptium_lacks_comes_from_mojang() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    world.assets(25, "jre", &json!([])).await;
    // An address Adoptium does not know says the same as an empty list.
    world
        .get(
            "/adoptium/v3/assets/latest/25/hotspot",
            ResponseTemplate::new(404),
        )
        .await;

    let java = world.ensure(Adoptium, 25, Run).await.unwrap();

    assert_eq!(java.vendor, Mojang);
    assert_eq!(java.exe, world.java_exe("mojang-25-jre"));
}

#[tokio::test]
async fn a_major_neither_has_is_an_error() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    for image in ["jre", "jdk"] {
        world.assets(14, image, &json!([])).await;
    }

    let result = world.ensure(Mojang, 14, Run).await;

    assert!(
        matches!(result, Err(Error::NoJava { major: 14 })),
        "{result:?}"
    );
    assert_eq!(world.java_folder(), [""; 0]);
}

#[tokio::test]
async fn an_installed_java_stands_in_for_a_vendor_that_cannot_be_asked() {
    for answer in [
        ResponseTemplate::new(500),
        ResponseTemplate::new(404),
        ResponseTemplate::new(200).set_body_string("not a list"),
    ] {
        let world = World::new().await;
        world.installed("adoptium-21-jdk");
        world.get("/all.json", answer).await;

        let java = world.ensure(Mojang, 21, Run).await.unwrap();

        assert_eq!(java.vendor, Adoptium);
        assert_eq!(java.exe, world.java_exe("adoptium-21-jdk"));
        assert_eq!(world.requests().await, ["/all.json"]);
    }

    // The same the other way round.
    let world = World::new().await;
    world.installed("mojang-21-jre");
    let at = "/adoptium/v3/assets/latest/21/hotspot";
    world.get(at, ResponseTemplate::new(500)).await;
    let java = world.ensure(Adoptium, 21, Run).await.unwrap();
    assert_eq!(java.vendor, Mojang);
    assert_eq!(world.requests().await, [at]);
}

#[tokio::test]
async fn an_installed_java_stands_in_when_there_is_no_network() {
    let world = World::new().await;
    world.installed("adoptium-11-jre");
    // A port nothing listens on any more.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let store = JavaStore::new(&world.paths).with_sources(
        &format!("http://{closed}/all.json"),
        &format!("http://{closed}/adoptium"),
    );
    let cancel = CancellationToken::new();

    let java = store
        .ensure(&world.http, Mojang, 11, Run, &|_, _| {}, &cancel)
        .await
        .unwrap();

    assert_eq!(java.exe, world.java_exe("adoptium-11-jre"));
}

#[tokio::test]
async fn a_network_failure_downloads_nothing_from_the_other_vendor() {
    let world = World::new().await;
    world.get("/all.json", ResponseTemplate::new(500)).await;
    world.adoptium(25, "jre", &java_zip("jdk-25")).await;
    // Another major, and a Java that does not do for building.
    world.installed("adoptium-21-jre");

    let result = world.ensure(Mojang, 25, Run).await;

    assert!(matches!(result, Err(Error::HttpStatus(500))), "{result:?}");
    assert_eq!(world.requests().await, ["/all.json"]);

    world.installed("mojang-17-jre");
    let at = "/adoptium/v3/assets/latest/17/hotspot";
    world.get(at, ResponseTemplate::new(500)).await;
    let result = world.ensure(Adoptium, 17, Build).await;
    assert!(matches!(result, Err(Error::HttpStatus(500))), "{result:?}");
}

#[tokio::test]
async fn cancel_while_asking_is_not_answered_with_another_java() {
    let world = World::new().await;
    world.installed("adoptium-25-jre");
    world
        .get(
            "/all.json",
            ResponseTemplate::new(200).set_delay(Duration::from_secs(30)),
        )
        .await;
    let cancel = CancellationToken::new();
    let ensure = world
        .store
        .ensure(&world.http, Mojang, 25, Run, &|_, _| {}, &cancel);
    let stop = async {
        world.wait_for("all.json", 1).await;
        cancel.cancel();
    };

    let (result, ()) = tokio::join!(ensure, stop);

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
}

#[tokio::test]
async fn build_need_is_always_adoptium_jdk() {
    let world = World::new().await;
    world.adoptium(25, "jdk", &java_zip("jdk-25")).await;
    // A Java that only runs does not do.
    world.installed("mojang-25-jre");
    world.installed("adoptium-25-jre");

    let java = world.ensure(Mojang, 25, Build).await.unwrap();

    assert_eq!(java.vendor, Adoptium);
    assert_eq!(java.exe, world.java_exe("adoptium-25-jdk"));
    assert_eq!(world.requests_for("all.json").await, 0);
    let found = world.store.find(Mojang, 25, Build).unwrap();
    assert_eq!((found.vendor, found.exe), (Adoptium, java.exe));
}

#[tokio::test]
async fn adoptium_falls_back_to_jdk() {
    let world = World::new().await;
    world
        .assets(16, "jre", &fixture("java_adoptium_16_jre.json"))
        .await;
    world.adoptium(16, "jdk", &java_zip("jdk-16.0.2+7")).await;

    let java = world.ensure(Adoptium, 16, Run).await.unwrap();

    assert_eq!(java.vendor, Adoptium);
    assert_eq!(java.exe, world.java_exe("adoptium-16-jdk"));
}

#[tokio::test]
async fn adoptium_asset_is_zip() {
    let world = World::new().await;
    let zip = java_zip("jdk-25.0.5.1+2-jre");
    world.adoptium(25, "jre", &zip).await;
    let reports = Reports::default();

    world
        .store
        .ensure(
            &world.http,
            Adoptium,
            25,
            Run,
            &reports.on(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(world.requests_for("/zip/25_jre.zip").await, 1);
    assert_eq!(world.requests_for(".msi").await, 0);
    reports.assert_counts_up_to(zip.len() as u64);
    assert_eq!(world.java_folder(), ["adoptium-25-jre"]);
}

#[tokio::test]
async fn an_adoptium_answer_without_a_zip_is_refused() {
    let world = World::new().await;
    let mut answer = world.asset("25_jre", b"an installer");
    answer[0]["binary"]["package"]["name"] = json!("java.msi");
    world.assets(25, "jre", &answer).await;

    let result = world.ensure(Adoptium, 25, Run).await;

    assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
    assert_eq!(world.requests().await.len(), 1);
}

#[tokio::test]
async fn ensure_and_probe_can_run_on_another_thread() {
    fn send<T: Send>(_: &T) {}
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    let cancel = CancellationToken::new();
    let ensure = world
        .store
        .ensure(&world.http, Mojang, 25, Run, &|_, _| {}, &cancel);
    send(&ensure);
    let java = ensure.await.unwrap();
    send(&mcsm_core::java::probe(&java.exe));
}

#[tokio::test]
async fn adoptium_package_must_match_its_checksum() {
    let world = World::new().await;
    let zip = java_zip("jdk-25");
    world.assets(25, "jre", &world.asset("25_jre", &zip)).await;
    world.bytes("/zip/25_jre.zip", &java_zip("jdk-99")).await;

    let result = world.ensure(Adoptium, 25, Run).await;

    assert!(
        matches!(result, Err(Error::HashMismatch { .. })),
        "{result:?}"
    );
    assert_eq!(world.java_folder(), [""; 0]);
}

#[tokio::test]
async fn jdk_satisfies_run() {
    let world = World::new().await;
    world.installed("adoptium-21-jdk");
    let jdk = world.store.find(Adoptium, 21, Run).unwrap();
    assert_eq!(jdk.exe, world.java_exe("adoptium-21-jdk"));
    assert!(world.store.find(Adoptium, 21, Build).is_some());
    assert!(world.store.find(Mojang, 21, Run).is_none());
    assert!(world.store.find(Adoptium, 25, Run).is_none());

    let other = World::new().await;
    other.installed("adoptium-21-jre");
    assert!(other.store.find(Adoptium, 21, Run).is_some());
    assert!(other.store.find(Adoptium, 21, Build).is_none());
}

#[tokio::test]
async fn an_installed_java_is_not_asked_for_again() {
    let world = World::new().await;
    world.installed("mojang-25-jre");

    let java = world.ensure(Mojang, 25, Run).await.unwrap();

    assert_eq!(java.exe, world.java_exe("mojang-25-jre"));
    assert_eq!(world.requests().await, [""; 0]);
}

#[tokio::test]
async fn a_java_without_its_exe_is_made_again_and_a_folder_of_a_version_before_is_left_alone() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    let home = world.paths.java.join("mojang-25-jre");
    write(&home.join("release"), b"half a java");
    write(&home.join("stale"), b"half a java");
    // Of a version before, which made a Java there, or of someone's own.
    let tmp = world.paths.java.join("mojang-25-jre.tmp");
    write(&tmp.join("home/bin/java.exe"), b"from a crash");
    assert!(world.store.find(Mojang, 25, Run).is_none());

    world.ensure(Mojang, 25, Run).await.unwrap();

    let exe = std::fs::read(world.java_exe("mojang-25-jre")).unwrap();
    assert_eq!(exe, b"the file bin/java.exe");
    assert!(!home.join("stale").exists());
    assert_eq!(world.java_folder(), ["mojang-25-jre", "mojang-25-jre.tmp"]);
    let left = std::fs::read(tmp.join("home/bin/java.exe")).unwrap();
    assert_eq!(left, b"from a crash");
}

/// Made there before that was refused: its world is the only one there is.
#[tokio::test]
async fn a_server_in_the_folder_of_a_java_is_never_removed() {
    for (folder, saved, listed) in [
        ("mojang-25-jre", true, true),
        ("mojang-25-jre", false, true),
        ("mojang-25-jre", true, false),
    ] {
        let world = World::new().await;
        world.mojang_files("java-runtime-epsilon", None).await;
        let dir = world.paths.java.join(folder);
        let level = dir.join("world").join("level.dat");
        write(&level, b"the only one");
        if saved {
            write(&dir.join("server.json"), b"{}");
        }
        if listed {
            let list = json!([{ "id": "a", "dir": dir }]);
            write(
                &world.paths.state.join("servers.json"),
                list.to_string().as_bytes(),
            );
        }

        let result = world.ensure(Mojang, 25, Run).await;

        assert!(
            matches!(result, Err(Error::HoldsServer(_))),
            "{folder}: {result:?}"
        );
        assert_eq!(std::fs::read(&level).unwrap(), b"the only one", "{folder}");
        assert_eq!(world.java_folder().len(), 1, "nothing half made is left");
        // Known before the files are downloaded.
        let asked = world.requests().await;
        assert!(!asked.iter().any(|at| at.contains("/files/")), "{asked:?}");
    }
}

/// However they came to lie there: the worlds in them are in no other place.
#[tokio::test]
async fn the_backups_of_a_server_in_the_folder_of_a_java_are_never_removed() {
    for folder in ["mojang-25-jre"] {
        for mark in ["backup.json", "auto/lists/1-1.json", "auto/pieces/0a/0a"] {
            let world = World::new().await;
            world.mojang_files("java-runtime-epsilon", None).await;
            let mark = world.paths.java.join(folder).join("oak").join(mark);
            write(&mark, b"a backup");

            let result = world.ensure(Mojang, 25, Run).await;

            assert!(
                matches!(result, Err(Error::HoldsBackups(_))),
                "{folder}: {result:?}"
            );
            assert_eq!(std::fs::read(&mark).unwrap(), b"a backup", "{folder}");
            assert_eq!(world.java_folder().len(), 1, "nothing half made is left");
            // Known before the files are downloaded.
            let asked = world.requests().await;
            assert!(!asked.iter().any(|at| at.contains("/files/")), "{asked:?}");
        }
    }
}

#[tokio::test]
async fn publishing_waits_for_a_scanner_to_let_go() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    // One comes late, so that others have their names while it is downloaded:
    // a file gets its name only once it is on the disk.
    let late = ResponseTemplate::new(200)
        .set_body_bytes(b"the file lib/jvm.cfg")
        .set_delay(Duration::from_secs(2));
    Mock::given(method("GET"))
        .and(path("/files/lib/jvm.cfg"))
        .respond_with(late)
        .with_priority(1)
        .mount(&world.server)
        .await;
    let java = world.paths.java.clone();
    // Where it is made: a folder with a number of its own.
    let stage = move || {
        let entries = std::fs::read_dir(&java).ok()?;
        let mut folders = entries.flatten().map(|entry| entry.path());
        let made_in = |folder: &PathBuf| {
            let name = folder.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("mojang-25-jre.mcsm-stage-")
        };
        Some(folders.find(made_in)?.join("home"))
    };
    let held = Mutex::new(false);
    // Holds one of the new files open, as a virus scanner does, for a moment.
    let on = |_: u64, _: Option<u64>| {
        let mut held = held.lock().unwrap();
        if *held {
            return;
        }
        let Some(file) = ["release", "lib/jvm.cfg", "bin/java.exe"]
            .iter()
            .find_map(|name| {
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1) // others may read, not rename or delete
                    .open(stage()?.join(name))
                    .ok()
            })
        else {
            return;
        };
        *held = true;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(file);
        });
    };

    world
        .store
        .ensure(&world.http, Mojang, 25, Run, &on, &CancellationToken::new())
        .await
        .unwrap();

    assert!(*held.lock().unwrap());
    assert_eq!(world.java_folder(), ["mojang-25-jre"]);
}

#[tokio::test]
async fn cancel_as_the_download_ends_keeps_the_old_folder() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    // Broken: it has no `java.exe`.
    let old = world.paths.java.join("mojang-25-jre/release");
    write(&old, b"the old one");
    let cancel = CancellationToken::new();
    let on = |done: u64, total: Option<u64>| {
        if Some(done) == total {
            cancel.cancel();
        }
    };

    let result = world
        .store
        .ensure(&world.http, Mojang, 25, Run, &on, &cancel)
        .await;

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(std::fs::read(&old).unwrap(), b"the old one");
    assert_eq!(world.java_folder(), ["mojang-25-jre"]);
}

#[tokio::test]
async fn unzip_strips_top_folder_and_rejects_escape() {
    let world = World::new().await;
    world.adoptium(25, "jre", &java_zip("jdk-25")).await;
    world.ensure(Adoptium, 25, Run).await.unwrap();
    let home = world.paths.java.join("adoptium-25-jre");
    assert_eq!(std::fs::read(home.join("bin/java.exe")).unwrap(), b"a java");
    assert!(!home.join("jdk-25").exists());

    for bad in [
        "../evil.exe",
        "jdk-25/../../evil.exe",
        "jdk-25/bin/../../../evil.exe",
        "/evil.exe",
        "C:/evil.exe",
        r"jdk-25\..\..\evil.exe",
        "jdk-25/bin/java.exe:stream",
        "jdk-25/NUL",
        "jdk-25/aux.txt",
        "jdk-25/LONGNA~1.TXT",
        "jdk-25/lib/ABCDEF~12",
        // Outside the one top folder.
        "evil.exe",
        "other/evil.exe",
    ] {
        let world = World::new().await;
        let zip = zip_of(&[("jdk-25/bin/java.exe", b"a java"), (bad, b"evil")]);
        world.adoptium(25, "jre", &zip).await;

        let result = world.ensure(Adoptium, 25, Run).await;

        assert!(
            matches!(result, Err(Error::BadAnswer { .. })),
            "{bad}: {result:?}"
        );
        assert_eq!(world.java_folder(), [""; 0], "{bad}");
        assert_eq!(
            files_under(world.dir.path()),
            Vec::<PathBuf>::new(),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn zip_links_are_not_made() {
    let world = World::new().await;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    zip.start_file("jdk-25/bin/java.exe", options).unwrap();
    zip.write_all(b"a java").unwrap();
    zip.add_symlink("jdk-25/link", "../../outside", options)
        .unwrap();
    let zip = zip.finish().unwrap().into_inner();
    world.adoptium(25, "jre", &zip).await;

    world.ensure(Adoptium, 25, Run).await.unwrap();

    let link = world.paths.java.join("adoptium-25-jre/link");
    assert!(std::fs::symlink_metadata(link).is_err());
}

#[tokio::test]
async fn a_zip_without_java_exe_is_refused() {
    let world = World::new().await;
    let zip = zip_of(&[("jdk-25/release", b"JAVA_VERSION")]);
    world.adoptium(25, "jre", &zip).await;

    let result = world.ensure(Adoptium, 25, Run).await;

    assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
    assert_eq!(world.java_folder(), [""; 0]);
}

#[tokio::test]
async fn cancel_leaves_nothing() {
    let world = World::new().await;
    let zip = java_zip("jdk-25");
    world.assets(25, "jre", &world.asset("25_jre", &zip)).await;
    world
        .get(
            "/zip/25_jre.zip",
            ResponseTemplate::new(200)
                .set_body_bytes(zip)
                .set_delay(Duration::from_secs(30)),
        )
        .await;
    let cancel = CancellationToken::new();
    let ensure = world
        .store
        .ensure(&world.http, Adoptium, 25, Run, &|_, _| {}, &cancel);
    let stop = async {
        world.wait_for("/zip/", 1).await;
        cancel.cancel();
    };

    let (result, ()) = tokio::join!(ensure, stop);

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(world.java_folder(), [""; 0]);

    // Cancelled from the start: nothing is even asked.
    let before = world.requests().await.len();
    let result = world
        .store
        .ensure(&world.http, Adoptium, 25, Run, &|_, _| {}, &cancel)
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(world.requests().await.len(), before);
}

#[tokio::test]
async fn cancel_while_asking_ends_the_wait() {
    let world = World::new().await;
    world
        .get(
            "/all.json",
            ResponseTemplate::new(200).set_delay(Duration::from_secs(30)),
        )
        .await;
    let cancel = CancellationToken::new();
    let ensure = world
        .store
        .ensure(&world.http, Mojang, 25, Run, &|_, _| {}, &cancel);
    let stop = async {
        world.wait_for("all.json", 1).await;
        cancel.cancel();
    };

    let (result, ()) = tokio::join!(ensure, stop);

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
}

/// A server that sends half of `body` and then waits for the gate to open.
struct Gate {
    url: String,
    open: watch::Sender<bool>,
    requests: Arc<AtomicUsize>,
}

impl Gate {
    async fn serve(body: Vec<u8>) -> Gate {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/java.zip", listener.local_addr().unwrap());
        let (open, opened) = watch::channel(false);
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                let (body, mut opened) = (body.clone(), opened.clone());
                tokio::spawn(async move {
                    read_request(&mut socket).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let (first, rest) = body.split_at(body.len() / 2);
                    // A caller that gave up has hung up: nothing to report.
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(first).await;
                    let _ = socket.flush().await;
                    if opened.wait_for(|open| *open).await.is_ok() {
                        let _ = socket.write_all(rest).await;
                        let _ = socket.shutdown().await;
                    }
                });
            }
        });
        Gate {
            url,
            open,
            requests,
        }
    }

    fn open(&self) {
        self.open.send_replace(true);
    }

    async fn wait_for_requests(&self, count: usize) {
        until(|| self.requests.load(Ordering::SeqCst) >= count).await;
    }
}

/// Returns once `done` holds. It fails the test rather than wait for good.
async fn until(done: impl Fn() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("it never happened");
}

/// Java 25 of Adoptium, its package served through a gate. `body` is what the
/// server sends; `zip` is what was promised.
async fn gated_package(world: &World, zip: &[u8], body: &[u8]) -> Gate {
    let gate = Gate::serve(body.to_vec()).await;
    let mut answer = world.asset("25_jre", zip);
    answer[0]["binary"]["package"]["link"] = json!(gate.url);
    world.assets(25, "jre", &answer).await;
    gate
}

// In these, a caller's `on` hearing anything while the gate is shut says that
// its download is under way. For a second caller that can only be the first
// one's download, so it is waiting for that.

#[tokio::test]
async fn same_java_is_downloaded_once() {
    let world = World::new().await;
    let zip = java_zip("jdk-25");
    let gate = gated_package(&world, &zip, &zip).await;
    let (first, second) = (Reports::default(), Reports::default());
    let (on_first, on_second) = (first.on(), second.on());
    let cancel = CancellationToken::new();

    let a = world
        .store
        .ensure(&world.http, Adoptium, 25, Run, &on_first, &cancel);
    let b = async {
        first.wait().await;
        world
            .store
            .ensure(&world.http, Adoptium, 25, Run, &on_second, &cancel)
            .await
    };
    let release = async {
        second.wait().await;
        gate.open();
    };
    let (a, b, ()) = tokio::join!(a, b, release);

    assert_eq!(a.unwrap().exe, b.unwrap().exe);
    assert_eq!(gate.requests.load(Ordering::SeqCst), 1);
    first.assert_counts_up_to(zip.len() as u64);
    second.assert_counts_up_to(zip.len() as u64);
}

#[tokio::test]
async fn both_callers_get_the_same_failure() {
    let world = World::new().await;
    let zip = java_zip("jdk-25");
    // As long as promised, and not it.
    let gate = gated_package(&world, &zip, &vec![0; zip.len()]).await;
    let (first, second) = (Reports::default(), Reports::default());
    let (on_first, on_second) = (first.on(), second.on());
    let cancel = CancellationToken::new();

    let a = world
        .store
        .ensure(&world.http, Adoptium, 25, Run, &on_first, &cancel);
    let b = async {
        first.wait().await;
        world
            .store
            .ensure(&world.http, Adoptium, 25, Run, &on_second, &cancel)
            .await
    };
    let release = async {
        second.wait().await;
        gate.open();
    };
    let (a, b, ()) = tokio::join!(a, b, release);

    for result in [a, b] {
        assert!(
            matches!(result, Err(Error::HashMismatch { .. })),
            "{result:?}"
        );
    }
    assert_eq!(gate.requests.load(Ordering::SeqCst), 1);
    assert_eq!(world.java_folder(), [""; 0]);
}

#[tokio::test]
async fn a_cancelled_first_caller_does_not_fail_the_second() {
    let world = World::new().await;
    let zip = java_zip("jdk-25");
    let gate = gated_package(&world, &zip, &zip).await;
    let (first, second) = (Reports::default(), Reports::default());
    let (on_first, on_second) = (first.on(), second.on());
    let (cancel, kept) = (CancellationToken::new(), CancellationToken::new());

    let a = world
        .store
        .ensure(&world.http, Adoptium, 25, Run, &on_first, &cancel);
    let b = async {
        first.wait().await;
        world
            .store
            .ensure(&world.http, Adoptium, 25, Run, &on_second, &kept)
            .await
    };
    let stop = async {
        second.wait().await;
        cancel.cancel();
        // The second caller's own download.
        gate.wait_for_requests(2).await;
        gate.open();
    };
    let (a, b, ()) = tokio::join!(a, b, stop);

    assert!(matches!(a, Err(Error::Cancelled)), "{a:?}");
    assert_eq!(b.unwrap().exe, world.java_exe("adoptium-25-jre"));
    assert_eq!(world.java_folder(), ["adoptium-25-jre"]);
    second.assert_counts_up_to(zip.len() as u64);
}

#[tokio::test]
async fn a_dropped_first_caller_does_not_fail_the_second() {
    let world = World::new().await;
    let zip = java_zip("jdk-25");
    let gate = gated_package(&world, &zip, &zip).await;
    let (first, second) = (Reports::default(), Reports::default());
    let (on_first, on_second) = (first.on(), second.on());
    let cancel = CancellationToken::new();

    let a = async {
        tokio::select! {
            result = world
                .store
                .ensure(&world.http, Adoptium, 25, Run, &on_first, &cancel) =>
            {
                panic!("finished: {result:?}")
            }
            () = second.wait() => {}
        }
    };
    let b = async {
        first.wait().await;
        world
            .store
            .ensure(&world.http, Adoptium, 25, Run, &on_second, &cancel)
            .await
    };
    let release = async {
        gate.wait_for_requests(2).await;
        gate.open();
    };
    let ((), b, ()) = tokio::join!(a, b, release);

    assert_eq!(b.unwrap().exe, world.java_exe("adoptium-25-jre"));
    assert_eq!(world.java_folder(), ["adoptium-25-jre"]);
}

#[tokio::test]
async fn a_cancelled_waiter_leaves_the_download_alone() {
    let world = World::new().await;
    let zip = java_zip("jdk-25");
    let gate = gated_package(&world, &zip, &zip).await;
    let (first, second) = (Reports::default(), Reports::default());
    let (on_first, on_second) = (first.on(), second.on());
    let (kept, cancel) = (CancellationToken::new(), CancellationToken::new());

    let a = world
        .store
        .ensure(&world.http, Adoptium, 25, Run, &on_first, &kept);
    let b = async {
        first.wait().await;
        let result = world
            .store
            .ensure(&world.http, Adoptium, 25, Run, &on_second, &cancel)
            .await;
        // The first caller's download is still waiting at the gate.
        gate.open();
        result
    };
    let stop = async {
        second.wait().await;
        cancel.cancel();
    };
    let (a, b, ()) = tokio::join!(a, b, stop);

    assert!(matches!(b, Err(Error::Cancelled)), "{b:?}");
    a.unwrap();
    assert_eq!(gate.requests.load(Ordering::SeqCst), 1);
}

/// Reads to the end of a request's headers.
async fn read_request(socket: &mut TcpStream) {
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = socket.read(&mut buffer).await.unwrap_or(0);
        if read == 0 {
            return;
        }
        request.extend_from_slice(&buffer[..read]);
    }
}

/// Serves `body`: at first three quarters of it before hanging up, then all of
/// it in pieces that start smaller than that.
async fn breaking_server(body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/java.zip", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut first = true;
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            if std::mem::take(&mut first) {
                socket.write_all(&body[..body.len() / 4 * 3]).await.unwrap();
            } else {
                socket.write_all(&body[..body.len() / 4]).await.unwrap();
                socket.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                socket.write_all(&body[body.len() / 4..]).await.unwrap();
            }
            socket.shutdown().await.unwrap();
        }
    });
    url
}

#[tokio::test]
async fn progress_does_not_go_back_when_a_download_is_retried() {
    let world = World::new().await;
    let zip = java_zip("jdk-25");
    let mut answer = world.asset("25_jre", &zip);
    answer[0]["binary"]["package"]["link"] = json!(breaking_server(zip.clone()).await);
    world.assets(25, "jre", &answer).await;
    let reports = Reports::default();

    world
        .store
        .ensure(
            &world.http,
            Adoptium,
            25,
            Run,
            &reports.on(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    reports.assert_counts_up_to(zip.len() as u64);
}

#[tokio::test]
async fn the_size_is_known_before_the_download() {
    let world = World::new().await;
    world.mojang_files("java-runtime-epsilon", None).await;
    let zip = java_zip("jdk-11-jre");
    world.adoptium(11, "jre", &zip).await;
    let cancel = CancellationToken::new();
    let total = ["bin/java.exe", "lib/jvm.cfg", "release"]
        .map(|name| format!("the file {name}").len() as u64)
        .iter()
        .sum::<u64>();

    for (major, size, vendor) in [(25, total, Mojang), (11, zip.len() as u64, Adoptium)] {
        let prepare = |vendor| {
            world
                .store
                .prepare(&world.http, vendor, major, Run, &cancel)
        };
        let files = world.requests_for("/files/").await;
        let java = prepare(Mojang).await.unwrap();
        assert_eq!(java.size(), size);
        // Learning it leaves nothing behind.
        let left = |name: &String| name.contains("tmp") || name.contains("stage");
        assert!(!world.java_folder().iter().any(left));
        assert_eq!(world.requests_for("/files/").await, files);
        let asked = world.requests_for(".json").await + world.requests_for("/adoptium/").await;
        let reports = Reports::default();

        let home = world
            .store
            .fetch(&world.http, &java, &reports.on(), &cancel)
            .await
            .unwrap();

        assert_eq!(home.vendor, vendor);
        reports.assert_counts_up_to(size);
        let asked_since =
            world.requests_for(".json").await + world.requests_for("/adoptium/").await;
        assert_eq!(asked, asked_since, "the publisher is asked once");
        // An installed one is not asked for at all.
        let java = prepare(vendor).await.unwrap();
        assert_eq!(java.size(), 0);
        let again = world.requests_for(".json").await + world.requests_for("/adoptium/").await;
        assert_eq!(asked, again);
    }
}

// A Java that does not run

/// A Java as Adoptium packs it whose `java.exe` runs, with a file of its own.
fn whole_zip() -> Vec<u8> {
    zip_of(&[
        ("jdk-25/bin/java.exe", fake_server()),
        ("jdk-25/lib/modules", b"modules"),
    ])
}

impl World {
    /// What a start of a server, or the making of one, does to have its Java.
    async fn to_run(&self) -> Result<JavaHome> {
        self.to_run_telling(&|_, _| {}).await
    }

    async fn to_run_telling(
        &self,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    ) -> Result<JavaHome> {
        let cancel = CancellationToken::new();
        let prepared = self
            .store
            .prepare_to_run(&self.http, Adoptium, 25, Run, &cancel)
            .await?;
        self.store.fetch(&self.http, &prepared, on, &cancel).await
    }

    fn read(&self, file: &str) -> Vec<u8> {
        let home = self.paths.java.join("adoptium-25-jre");
        std::fs::read(home.join(file)).unwrap_or_default()
    }

    /// A Java that was got whole and has lost a file since.
    async fn lacking_a_file(&self) {
        self.adoptium(25, "jre", &whole_zip()).await;
        self.to_run().await.unwrap();
        std::fs::remove_file(self.paths.java.join("adoptium-25-jre/lib/modules")).unwrap();
    }

    /// Starts the Java as a server would. It runs until it is ended.
    fn starts(&self) -> std::process::Child {
        std::process::Command::new(self.java_exe("adoptium-25-jre"))
            .current_dir(self.dir.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }
}

#[tokio::test]
async fn a_java_that_does_not_run_is_got_anew_once() {
    let world = World::new().await;
    world.broken("adoptium-25-jre");
    write(
        &world.paths.java.join("adoptium-25-jre/stale"),
        b"of the broken one",
    );
    world.adoptium(25, "jre", &whole_zip()).await;

    let java = world.to_run().await.unwrap();

    assert_eq!(java.exe, world.java_exe("adoptium-25-jre"));
    assert!(world.read("bin/java.exe") == fake_server());
    assert_eq!(world.read("stale"), b"");
    assert_eq!(world.java_folder(), ["adoptium-25-jre"]);
    let asked = world.requests().await;
    world.to_run().await.unwrap();
    assert_eq!(world.requests().await, asked, "one that runs is left");
}

#[tokio::test]
async fn a_java_with_a_file_of_its_list_missing_is_got_anew() {
    let world = World::new().await;
    world.lacking_a_file().await;

    world.to_run().await.unwrap();

    assert_eq!(world.read("lib/modules"), b"modules");
    assert_eq!(world.requests_for("/zip/").await, 2);
}

#[tokio::test]
async fn a_java_with_a_file_cut_short_is_got_anew() {
    let world = World::new().await;
    world.adoptium(25, "jre", &whole_zip()).await;
    world.to_run().await.unwrap();
    write(
        &world.paths.java.join("adoptium-25-jre/lib/modules"),
        b"mod",
    );

    world.to_run().await.unwrap();

    assert_eq!(world.read("lib/modules"), b"modules");
    assert_eq!(world.requests_for("/zip/").await, 2);
}

/// The owner may have added to it, as a certificate of their own to `cacerts`.
#[tokio::test]
async fn a_java_with_a_file_made_longer_is_left_as_it_is() {
    let world = World::new().await;
    world.adoptium(25, "jre", &whole_zip()).await;
    world.to_run().await.unwrap();
    let file = world.paths.java.join("adoptium-25-jre/lib/modules");
    write(&file, b"modules and more");
    let asked = world.requests().await;

    world.to_run().await.unwrap();

    assert_eq!(world.requests().await, asked);
    assert_eq!(world.read("lib/modules"), b"modules and more");
}

#[tokio::test]
async fn a_java_that_is_whole_is_not_got_again() {
    let world = World::new().await;
    world.adoptium(25, "jre", &whole_zip()).await;
    world.to_run().await.unwrap();
    let asked = world.requests().await;

    world.to_run().await.unwrap();

    assert_eq!(world.requests().await, asked);
}

/// The lists the manager wrote before it wrote sizes hold the names alone.
#[tokio::test]
async fn a_java_with_a_list_of_names_alone_is_still_good() {
    let world = World::new().await;
    world.adoptium(25, "jre", &whole_zip()).await;
    world.to_run().await.unwrap();
    let list = world.paths.java.join("adoptium-25-jre/mcsm-files");
    let written = std::fs::read_to_string(&list).unwrap();
    let names: String = written
        .lines()
        .map(|line| format!("{}\n", line.split('\t').next().unwrap()))
        .collect();
    std::fs::write(&list, names).unwrap();
    write(
        &world.paths.java.join("adoptium-25-jre/lib/modules"),
        b"mod",
    );
    let asked = world.requests().await;

    world.to_run().await.unwrap();

    assert_eq!(world.requests().await, asked);
}

#[tokio::test]
async fn a_java_that_runs_is_not_asked_for() {
    let world = World::new().await;
    // Got before lists were written: its version is all there is to ask.
    write(&world.java_exe("adoptium-25-jre"), fake_server());

    world.to_run().await.unwrap();

    assert_eq!(world.requests().await, [""; 0]);
}

#[tokio::test]
async fn a_broken_java_stays_while_no_new_one_can_be_got() {
    // The publisher cannot be asked.
    let world = World::new().await;
    world.broken("adoptium-25-jre");
    let at = "/adoptium/v3/assets/latest/25/hotspot";
    world.get(at, ResponseTemplate::new(500)).await;

    let java = world.to_run().await.unwrap();

    assert_eq!(java.exe, world.java_exe("adoptium-25-jre"));
    assert_eq!(world.requests_for("/adoptium/").await, 1);

    // The download fails.
    let world = World::new().await;
    world.broken("adoptium-25-jre");
    world
        .assets(25, "jre", &world.asset("25_jre", &whole_zip()))
        .await;
    world.bytes("/zip/25_jre.zip", b"something else").await;

    world.to_run().await.unwrap();

    assert_eq!(world.requests_for("/zip/").await, 1);
    assert!(world.read("bin/java.exe") == fake_server());
    assert_eq!(world.java_folder(), ["adoptium-25-jre"]);
}

/// Something of this PC keeps any Java from running: it is not got again and
/// again.
#[tokio::test]
async fn a_new_java_that_does_not_run_either_is_not_put_in_place_nor_got_again() {
    let world = World::new().await;
    world.broken("adoptium-25-jre");
    write(
        &world.paths.java.join("adoptium-25-jre/stale"),
        b"of the old one",
    );
    let zip = zip_of(&[
        ("jdk-25/bin/java.exe", fake_server()),
        ("jdk-25/bin/no-version", b""),
    ]);
    world.adoptium(25, "jre", &zip).await;

    world.to_run().await.unwrap();

    assert_eq!(world.read("stale"), b"of the old one");
    assert_eq!(world.java_folder(), ["adoptium-25-jre"]);
    world.to_run().await.unwrap();
    assert_eq!(world.requests_for("/zip/").await, 1);
}

/// Windows has a program for a moment after it has ended, as after it was asked for its
/// version. That is no server that runs.
#[tokio::test]
async fn a_broken_java_that_is_held_for_a_moment_is_got_anew() {
    let world = World::new().await;
    world.lacking_a_file().await;
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1 | 4) // others may read and delete, not write
        .open(world.java_exe("adoptium-25-jre"))
        .unwrap();
    let lets_go = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
    });

    world.to_run().await.unwrap();

    assert_eq!(world.read("lib/modules"), b"modules");
    lets_go.join().unwrap();
}

#[tokio::test]
async fn a_java_a_server_runs_with_is_not_touched() {
    let world = World::new().await;
    world.lacking_a_file().await;
    let mut runs = world.starts();

    let java = world.to_run().await;

    let left = world.read("lib/modules");
    let asked = world.requests_for("/zip/").await;
    runs.kill().unwrap();
    runs.wait().unwrap();
    assert_eq!(java.unwrap().exe, world.java_exe("adoptium-25-jre"));
    assert_eq!((left, asked), (Vec::new(), 1));
    // Once none runs with it.
    world.to_run().await.unwrap();
    assert_eq!(world.read("lib/modules"), b"modules");
}

#[tokio::test]
async fn a_server_that_starts_while_the_new_java_comes_keeps_the_old_one() {
    let world = World::new().await;
    world.lacking_a_file().await;
    let runs = Mutex::new(None);

    let java = world
        .to_run_telling(&|_, _| {
            runs.lock().unwrap().get_or_insert_with(|| world.starts());
        })
        .await;

    let left = world.read("lib/modules");
    let mut runs = runs.lock().unwrap().take().unwrap();
    runs.kill().unwrap();
    runs.wait().unwrap();
    assert_eq!(java.unwrap().exe, world.java_exe("adoptium-25-jre"));
    assert_eq!(left, b"");
    assert_eq!(world.java_folder(), ["adoptium-25-jre"]);
}

#[tokio::test]
async fn two_starts_get_a_broken_java_anew_once() {
    let world = World::new().await;
    world.broken("adoptium-25-jre");
    world.adoptium(25, "jre", &whole_zip()).await;

    let (one, other) = tokio::join!(world.to_run(), world.to_run());

    one.unwrap();
    other.unwrap();
    assert!(world.read("bin/java.exe") == fake_server());
    assert_eq!(world.requests_for("/zip/").await, 1);
}

impl World {
    /// Puts a Java there that says it is of version 21, whatever its folder says.
    fn another(&self, folder: &str) {
        stand_in(&self.java_exe(folder), fake_server());
        write(&self.java_exe(folder).with_file_name("is-21"), b"");
    }
}

/// What it says itself counts, not the name of its folder.
#[tokio::test]
async fn a_java_of_another_version_is_got_anew() {
    let world = World::new().await;
    world.another("adoptium-25-jre");
    world.adoptium(25, "jre", &whole_zip()).await;

    let java = world.to_run().await.unwrap();

    assert_eq!(java.exe, world.java_exe("adoptium-25-jre"));
    assert_eq!(world.requests_for("/zip/").await, 1);
    assert!(!java.exe.with_file_name("is-21").exists());
}

#[tokio::test]
async fn where_a_java_of_another_version_cannot_be_got_anew_the_next_source_is_taken() {
    // The publisher cannot be asked, and has another version again.
    for asks in [true, false] {
        let world = World::new().await;
        world.another("adoptium-25-jre");
        write(&world.java_exe("mojang-25-jre"), fake_server());
        if asks {
            let zip = zip_of(&[
                ("jdk-25/bin/java.exe", fake_server()),
                ("jdk-25/bin/is-21", b""),
            ]);
            world.adoptium(25, "jre", &zip).await;
        }

        let java = world.to_run().await.unwrap();

        assert_eq!(java.exe, world.java_exe("mojang-25-jre"), "{asks}");
        let got = world.requests_for("/zip/").await;
        world.to_run().await.unwrap();
        assert_eq!((got, world.requests_for("/zip/").await), (got, got));
    }

    // Where nobody has another one, there is none: it is not started with this one.
    let world = World::new().await;
    world.another("adoptium-25-jre");
    assert!(world.to_run().await.is_err());
}

#[tokio::test]
async fn a_java_that_comes_as_another_version_is_not_taken() {
    let world = World::new().await;
    let zip = zip_of(&[
        ("jdk-25/bin/java.exe", fake_server()),
        ("jdk-25/bin/is-21", b""),
    ]);
    world.adoptium(25, "jre", &zip).await;
    write(&world.java_exe("mojang-25-jre"), fake_server());

    let java = world.to_run().await.unwrap();

    assert_eq!(java.exe, world.java_exe("mojang-25-jre"));
    assert_eq!(world.java_folder(), ["mojang-25-jre"]);
    world.to_run().await.unwrap();
    assert_eq!(world.requests_for("/zip/").await, 1);
}

/// A virus scanner or a busy PC says nothing about the Java: the server is
/// started with it, as it was before.
#[tokio::test]
async fn a_java_that_cannot_be_started_just_now_is_not_got_anew() {
    let world = World::new().await;
    world.broken("adoptium-25-jre");
    // Held as a virus scanner does: no one else may open it, not even to run it.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(world.java_exe("adoptium-25-jre"))
        .unwrap();

    let java = world.to_run().await.unwrap();

    assert_eq!(java.exe, world.java_exe("adoptium-25-jre"));
    assert_eq!(world.requests().await, [""; 0]);
    drop(held);
}

/// Windows itself says that it is no program: nothing that will pass.
#[tokio::test]
async fn a_java_exe_that_is_no_program_is_got_anew() {
    // A program for another kind of PC: the field that names the kind is set to
    // that of ARM.
    let mut other = fake_server().to_vec();
    let header = u32::from_le_bytes(other[0x3c..0x40].try_into().unwrap()) as usize;
    other[header + 4..header + 6].copy_from_slice(&0xAA64u16.to_le_bytes());
    for (name, body) in [
        ("text", b"installed".as_slice()),
        ("empty", b""),
        ("of another PC", &other),
    ] {
        let world = World::new().await;
        write(&world.java_exe("adoptium-25-jre"), body);
        world.adoptium(25, "jre", &whole_zip()).await;

        world.to_run().await.unwrap();

        assert!(world.read("bin/java.exe") == fake_server(), "{name}");
    }
}

#[tokio::test]
async fn a_java_that_is_slow_to_answer_is_not_got_anew() {
    let world = World::new().await;
    world.broken("adoptium-25-jre");
    let bin = world.paths.java.join("adoptium-25-jre/bin");
    std::fs::remove_file(bin.join("no-version")).unwrap();
    write(&bin.join("slow-version"), b"");

    world.to_run().await.unwrap();

    assert_eq!(world.requests().await, [""; 0]);
}

#[tokio::test]
async fn what_a_new_java_writes_while_it_is_asked_is_no_file_of_its_list() {
    let world = World::new().await;
    world.broken("adoptium-25-jre");
    let zip = zip_of(&[
        ("jdk-25/bin/java.exe", fake_server()),
        ("jdk-25/bin/writes-at-version", b""),
    ]);
    world.adoptium(25, "jre", &zip).await;
    world.to_run().await.unwrap();
    let written = world.paths.java.join("adoptium-25-jre/bin/left-by-version");
    std::fs::remove_file(written).unwrap();

    world.to_run().await.unwrap();

    assert_eq!(world.requests_for("/zip/").await, 1);
}

/// A scanner that took the exe alone leaves a server running from the rest.
#[tokio::test]
async fn a_java_without_its_exe_that_a_program_runs_from_is_not_deleted() {
    let world = World::new().await;
    world.adoptium(25, "jre", &whole_zip()).await;
    let home = world.paths.java.join("adoptium-25-jre");
    write(&home.join("a-file"), b"of the one in use");
    let program = home.join("zz/run.exe");
    write(&program, fake_server());
    let mut runs = std::process::Command::new(&program)
        .current_dir(world.dir.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();

    let java = world.to_run().await;

    let left = world.read("a-file");
    runs.kill().unwrap();
    runs.wait().unwrap();
    assert!(java.is_err(), "{java:?}");
    assert_eq!(left, b"of the one in use");
    // Once none runs from it.
    world.to_run().await.unwrap();
    assert!(world.read("bin/java.exe") == fake_server());
    assert_eq!(world.java_folder(), ["adoptium-25-jre"]);
}

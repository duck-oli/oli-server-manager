//! Measures a small server with real Java, which is downloaded for that:
//!
//!     cargo test -p mcsm-core --test net_agent -- --ignored
//!
//! With `MCSM_TEST_JAVA` set to a folder the Java is kept there for the next time.
//! The server is `fixtures/NetServer.java`, which listens on 127.0.0.1 only.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use mcsm_core::http::Http;
use mcsm_core::java::{JavaHome, JavaNeed, JavaStore};
use mcsm_core::metrics::Net;
use mcsm_core::model::JavaVendor;
use mcsm_core::net_agent::{NetState, NoNet};
use mcsm_core::paths::Paths;
use mcsm_core::run::RunState;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::world::{PATIENCE, World, config};

const RECEIVED: u32 = 50_000_000;
const SENT: u32 = 40_000_000;

/// The real Java of one test.
struct Javas {
    root: PathBuf,
    _own: Option<TempDir>,
}

impl Javas {
    fn new() -> Javas {
        let kept = std::env::var_os("MCSM_TEST_JAVA").map(PathBuf::from);
        let own = kept.is_none().then(|| tempfile::tempdir().unwrap());
        Javas {
            root: kept.unwrap_or_else(|| own.as_ref().unwrap().path().to_path_buf()),
            _own: own,
        }
    }

    async fn get(&self, vendor: JavaVendor, major: u32, need: JavaNeed) -> JavaHome {
        // Two stores would get in each other's way.
        static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one = ONE.lock().await;
        let mut paths = Paths::with_roots(&self.root, &self.root);
        paths.java = self.root.clone();
        let http = Http::new(&paths).unwrap();
        let cancel = CancellationToken::new();
        let java = JavaStore::new(&paths)
            .ensure(&http, vendor, major, need, &|_, _| {}, &cancel)
            .await
            .unwrap();
        assert_eq!((java.vendor, java.major), (vendor, major));
        java
    }

    /// A program of the JDK, with what it is to do.
    async fn tool(&self, name: &str) -> Command {
        let jdk = self.get(JavaVendor::Adoptium, 25, JavaNeed::Build).await;
        Command::new(jdk.exe.with_file_name(name))
    }

    /// Builds the small server.
    async fn server_jar(&self) -> Vec<u8> {
        let build = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/NetServer.java");
        let mut javac = self.tool("javac.exe").await;
        javac.args(["-Xlint:-options", "--release", "8", "-d"]);
        done(javac.arg(build.path().join("classes")).arg(source));
        let jar = build.path().join("server.jar");
        let mut tool = self.tool("jar.exe").await;
        tool.arg("--create").arg("--file").arg(&jar);
        tool.args(["--main-class", "NetServer", "-C"]);
        done(tool.arg(build.path().join("classes")).arg("."));
        std::fs::read(jar).unwrap()
    }

    /// A world below a folder called `name` with a server `a` that runs this Java.
    /// It is not below that folder if it is `outside`.
    async fn world(
        &self,
        name: &str,
        outside: bool,
        java: &JavaHome,
        jvm_args: &str,
    ) -> (World, PathBuf) {
        let jar = self.server_jar().await;
        let world = World::in_folder(tempfile::tempdir().unwrap(), name, Some(&self.root));
        let mut config = config("a", jvm_args);
        config.java = mcsm_core::model::JavaChoice::Vendor(java.vendor);
        config.java_major = java.major;
        let dir = if outside {
            world.add_in(&world.dir.path().join("elsewhere"), &config)
        } else {
            world.add_config(&config)
        };
        std::fs::write(dir.join("server.jar"), jar).unwrap();
        (world, dir)
    }
}

fn done(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Sends a server `RECEIVED` bytes and gets `SENT` back, half of each on either of
/// its ports.
async fn traffic(world: &World) {
    let ports = world.line("a", "ports ").await;
    let ports: Vec<u16> = ports[6..].split(' ').map(|p| p.parse().unwrap()).collect();
    assert_eq!(ports.len(), 2);
    let work = move || {
        for port in ports {
            let (down, up) = (RECEIVED / 2 - 8, SENT / 2);
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream.write_all(&down.to_be_bytes()).unwrap();
            stream.write_all(&up.to_be_bytes()).unwrap();
            stream.write_all(&vec![7; down as usize]).unwrap();
            let mut got = Vec::new();
            stream.read_to_end(&mut got).unwrap();
            assert_eq!(got.len(), up as usize);
        }
    };
    tokio::task::spawn_blocking(work).await.unwrap();
}

fn total(state: NetState) -> Net {
    match state {
        NetState::Measuring { total, .. } => total,
        other => panic!("{other:?}"),
    }
}

fn is_near(counted: u64, real: u32) -> bool {
    counted.abs_diff(u64::from(real)) <= u64::from(real / 100)
}

/// The files Java keeps in a folder, and their size.
fn kept(folder: &Path) -> (usize, u64) {
    let (mut files, mut bytes) = (0, 0);
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.file_type().unwrap().is_dir() {
                folders.push(entry.path());
            } else {
                files += 1;
                bytes += std::fs::metadata(entry.path()).map_or(0, |meta| meta.len());
            }
        }
    }
    (files, bytes)
}

/// Checks that only the user, SYSTEM and administrators may do anything with a folder
/// and all that is in it.
fn only_for_the_user(folder: &Path) {
    let script = "$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
        Get-Item $env:CHECKED; Get-ChildItem $env:CHECKED -Recurse | Out-Null; \
        @(Get-Item $env:CHECKED) + @(Get-ChildItem $env:CHECKED -Recurse) | ForEach-Object { \
        $rules = $_.GetAccessControl().GetAccessRules($true, $true, \
        [Security.Principal.SecurityIdentifier]); foreach ($rule in $rules) { \
        'rule ' + ($rule.IdentityReference.Value -in $me, 'S-1-5-18', 'S-1-5-32-544') } }";
    let mut command = Command::new("powershell.exe");
    command.env_remove("PSModulePath").env("CHECKED", folder);
    let text = done(command.args(["-NoProfile", "-Command", script]));
    // Three for the folder, for that of the process and for a file in it.
    assert!(text.matches("rule True").count() >= 9, "{text}");
    assert!(!text.contains("rule False"), "{text}");
}

async fn counts_with(vendor: JavaVendor, major: u32, name: &str, outside: bool) {
    let javas = Javas::new();
    let java = javas.get(vendor, major, JavaNeed::Run).await;
    let (world, _) = javas.world(name, outside, &java, "").await;
    let shared = world.program_data.join(mcsm_core::APP_ID).join("net-agent");
    let folder = if outside {
        shared
    } else {
        world.paths.tmp.join("net-agent")
    };
    world.run("a").await;
    let ready = world.seen("a", |now| now.net != NetState::Waiting).await;
    assert_eq!(total(ready.net), Net::default());

    traffic(&world).await;
    let most = |now: &mcsm_core::metrics::Overview| {
        let total = total(now.net);
        is_near(total.up, SENT) && is_near(total.down, RECEIVED)
    };
    // The last report has the end of what was sent, and the next look tells its rate.
    let sends = |net: Net| net.up > 0;
    world
        .seen("a", |now| {
            most(now) && now.usage.is_some_and(|usage| usage.net.is_some_and(sends))
        })
        .await;

    // Files are not the network. Two more reports, whatever is still to come.
    world.supervisor.send("a", "file 50000000").unwrap();
    world.line("a", "file done").await;
    let interval = if major < 14 { 10 } else { 2 };
    tokio::time::sleep(Duration::from_secs(2 * interval + 1)).await;
    let end = world.seen("a", |_| true).await;
    let counted = total(end.net);
    let (files, bytes) = kept(&folder);
    println!("{vendor:?} {major} in {name:?}: {counted:?}, keeps {bytes} bytes in {files} files");
    assert!(most(&end), "{counted:?}");
    assert_eq!(end.usage.unwrap().net, Some(Net::default()));
    assert!(files > 0 && bytes < 64 * 1024 * 1024);

    // The server saw nothing of it.
    let lines = world.lines("a");
    let expected = [
        "class path server.jar",
        "logs class NetServer$Logs",
        "ports ",
        "[12:00:00] ",
        "file 50000000",
        "file done",
    ];
    let known = |line: &&String| expected.iter().any(|start| line.starts_with(start));
    assert!(lines.iter().all(|line| known(&line)), "{lines:?}");

    // It ends when its own threads have, and not later than without an agent.
    let start = Instant::now();
    world.supervisor.send("a", "return").unwrap();
    let mut state = world.supervisor.state("a");
    let ended = state.wait_for(|state| *state == RunState::Stopped);
    let ended = tokio::time::timeout(PATIENCE, ended).await.is_ok();
    assert!(ended, "it does not end");
    println!(
        "ended after {:?}, left {:?}",
        start.elapsed(),
        kept(&folder)
    );

    // What one that is killed leaves goes with the next start.
    world.run("a").await;
    world
        .seen("a", |now| matches!(now.net, NetState::Measuring { .. }))
        .await;
    let folders = || -> Vec<_> {
        let entries = std::fs::read_dir(&folder).unwrap().flatten();
        entries.map(|entry| entry.file_name()).collect()
    };
    let old = folders();
    assert_eq!(old.len(), 1);
    if outside {
        only_for_the_user(&folder);
    }
    world.supervisor.kill("a").unwrap();
    world.supervisor.stop("a").await.unwrap();
    println!("left {:?} when killed", kept(&folder));
    world.run("a").await;
    assert!(!folders().contains(&old[0]));
    world.supervisor.stop("a").await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn counts_exactly() {
    counts_with(JavaVendor::Adoptium, 25, "plain", false).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn counts_exactly_with_java_8() {
    counts_with(JavaVendor::Adoptium, 8, "plain", false).await;
}

/// The recorder of Java does not work in such a folder by itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn counts_exactly_in_a_korean_folder() {
    counts_with(JavaVendor::Adoptium, 25, "홍 길동", false).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn counts_exactly_in_a_korean_folder_with_java_8() {
    counts_with(JavaVendor::Adoptium, 8, "홍 길동", false).await;
}

/// As with a server on another drive. The folder is then one all users share.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn counts_exactly_outside_of_a_korean_folder() {
    counts_with(JavaVendor::Adoptium, 25, "홍 길동", true).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn counts_exactly_outside_of_a_korean_folder_with_java_8() {
    counts_with(JavaVendor::Adoptium, 8, "홍 길동", true).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn counts_exactly_with_the_javas_of_mojang() {
    let counted = [16, 17, 21, 25]
        .map(|major| tokio::spawn(counts_with(JavaVendor::Mojang, major, "plain", false)));
    for counted in counted {
        counted.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn mojang_8_is_unsupported() {
    let javas = Javas::new();
    let java = javas.get(JavaVendor::Mojang, 8, JavaNeed::Run).await;
    let (world, _) = javas.world("plain", false, &java, "").await;
    world.run("a").await;
    world
        .seen("a", |now| now.net == NetState::Unsupported(NoNet::Java))
        .await;
    traffic(&world).await;
    let seen = world.seen("a", |now| now.usage.is_some()).await;
    assert_eq!(seen.net, NetState::Unsupported(NoNet::Java));
    assert_eq!(seen.usage.unwrap().net, None);
    world.supervisor.stop("a").await.unwrap();
    assert_eq!(*world.supervisor.state("a").borrow(), RunState::Stopped);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn a_recording_of_the_user_goes_on_untouched() {
    let javas = Javas::new();
    let java = javas.get(JavaVendor::Adoptium, 25, JavaNeed::Run).await;
    let own = "-XX:StartFlightRecording=filename=mine.jfr,settings=default";
    let (world, dir) = javas.world("plain", false, &java, own).await;
    world.run("a").await;
    world
        .seen("a", |now| now.net == NetState::Unsupported(NoNet::Options))
        .await;
    traffic(&world).await;
    world.supervisor.stop("a").await.unwrap();
    let mut jfr = javas.tool("jfr.exe").await;
    let summary = done(jfr.arg("summary").arg(dir.join("mine.jfr")));
    let count = |name: &str| -> u32 {
        let line = summary.lines().find(|line| line.contains(name)).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    };
    // Hundreds of thousands if ours were there.
    let (reads, writes) = (count("jdk.SocketRead "), count("jdk.SocketWrite "));
    println!("{reads} reads, {writes} writes");
    assert!(reads + writes < 1000);
    assert!(count("jdk.CPULoad ") > 0);
}

/// Another JDK 25 than the one `build.ps1` names may make another jar of the same
/// sources.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn the_jar_comes_out_the_same() {
    let javas = Javas::new();
    let jdk = javas
        .get(JavaVendor::Adoptium, 25, JavaNeed::Build)
        .await
        .exe;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = tempfile::tempdir().unwrap();
    let jar = out.path().join("again.jar");
    let mut build = Command::new("powershell.exe");
    // One that runs these tests may have its own modules there.
    build.env_remove("PSModulePath");
    build.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
    build.arg(root.join("agent/build.ps1"));
    build
        .arg("-Jdk")
        .arg(jdk.parent().unwrap().parent().unwrap());
    done(build.arg("-Out").arg(&jar));
    let kept = std::fs::read(root.join("assets/net-agent.jar")).unwrap();
    assert!(std::fs::read(jar).unwrap() == kept);
}

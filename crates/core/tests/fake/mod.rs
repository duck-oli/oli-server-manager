//! What tests of servers that run have in common. In place of Java runs
//! `examples/fake_server.rs`: no real server is ever started.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;

mod port;
// Not all of the tests want one.
#[allow(unused_imports)]
pub use port::free_port;
mod stand_in;
pub use stand_in::stand_in;

/// The built `fake_server`. It is built here, because `cargo test --test run`
/// builds no examples, and in a folder of its own, because another run of these
/// tests may do the same.
pub fn fake_server() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let exe = folder.path().join("fake_server.exe");
        let made = Command::new(Path::new(env!("CARGO")).with_file_name("rustc.exe"))
            .args(["--edition", "2024", "-o"])
            .arg(&exe)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fake_server.rs"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let program = std::fs::read(&exe).unwrap();
        folder.close().unwrap();
        program
    })
}

pub fn java_exe(paths: &Paths) -> PathBuf {
    paths.java.join("mojang-25-jre").join("bin/java.exe")
}

pub fn config(id: &str, jvm_args: &str) -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: id.to_string(),
        name: format!("서버 {id}"),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".to_string(),
        build: "7".to_string(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 2048,
        jvm_args: jvm_args.to_string(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: false,
    }
}

/// A folder in which nothing can be made, until dropped; also if the test fails.
#[allow(dead_code)]
pub struct Unwritable(PathBuf);

#[allow(dead_code)]
impl Unwritable {
    pub fn new(folder: &Path) -> Unwritable {
        std::fs::create_dir_all(folder).unwrap();
        // Everyone may make neither files nor folders.
        icacls(folder, &["/deny", "*S-1-1-0:(OI)(CI)(WD,AD)"]);
        Unwritable(folder.to_path_buf())
    }
}

impl Drop for Unwritable {
    fn drop(&mut self) {
        icacls(&self.0, &["/remove:d", "*S-1-1-0", "/T"]);
    }
}

#[allow(dead_code)]
fn icacls(folder: &Path, told: &[&str]) {
    let done = Command::new("icacls")
        .arg(folder)
        .args(told)
        .arg("/Q")
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

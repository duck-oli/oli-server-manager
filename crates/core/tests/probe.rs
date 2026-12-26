//! `probe` against a stand-in: this very program, copied under another name,
//! answers `-version` the way its name says. No Java of this PC is run.
//!
//! It has no test harness, so that it can be that program.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mcsm_core::Error;
use mcsm_core::java::probe;

fn main() {
    if std::env::args().any(|arg| arg == "-version") {
        stand_in();
        return;
    }
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(probe_tests());
    println!("probe: ok");
}

/// What a `java.exe` would do, chosen by the name this copy was given.
fn stand_in() {
    let exe = std::env::current_exe().unwrap();
    match exe.file_stem().unwrap().to_str().unwrap() {
        "java" => eprintln!("openjdk version \"25.0.5\" 2026-10-20"),
        "old" => eprintln!("java version \"1.8.0_513\""),
        "other" => println!("hello"),
        "failing" => {
            eprintln!("openjdk version \"25.0.5\" 2026-10-20");
            std::process::exit(1);
        }
        "noisy" => {
            // More than a pipe holds, so it blocks unless all of it is read.
            std::io::stdout().write_all(&vec![b'x'; 1 << 20]).unwrap();
            eprintln!("openjdk version \"21.0.13\" 2026-10-20");
        }
        "version_first" => {
            eprintln!("openjdk version \"17.0.2\" 2022-01-18");
            std::io::stderr().write_all(&vec![b'x'; 1 << 20]).unwrap();
        }
        "hang" => std::thread::sleep(Duration::from_secs(60)),
        other => panic!("no stand-in called {other}"),
    }
}

fn copy_of_this(dir: &Path, name: &str) -> PathBuf {
    let copy = dir.join(name);
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    copy
}

async fn probe_tests() {
    let dir = tempfile::tempdir().unwrap();
    let stand_in = |name: &str| copy_of_this(dir.path(), &format!("{name}.exe"));

    for (name, major) in [
        ("java", 25),
        ("old", 8),
        ("noisy", 21),
        ("version_first", 17),
    ] {
        let result = probe(&stand_in(name)).await;
        assert!(
            matches!(result, Ok(got) if got == major),
            "{name}: {result:?}"
        );
    }

    for name in ["other", "failing"] {
        let result = probe(&stand_in(name)).await;
        assert!(
            matches!(result, Err(Error::NotJava(_))),
            "{name}: {result:?}"
        );
    }

    // One that never answers is given up on, and stopped.
    let hang = stand_in("hang");
    let started = Instant::now();
    let result = probe(&hang).await;
    assert!(matches!(result, Err(Error::NotJava(_))), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    // A running program cannot be deleted.
    let stopped = Instant::now();
    while std::fs::remove_file(&hang).is_err() {
        assert!(stopped.elapsed() < Duration::from_secs(5), "still running");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let missing = probe(&dir.path().join("missing.exe")).await;
    assert!(
        matches!(&missing, Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound),
        "{missing:?}"
    );

    // Only a program named in full: a bare name would be searched for, and a
    // script would be run by another program.
    let script = dir.path().join("java.bat");
    std::fs::write(&script, "@echo openjdk version \"25\"").unwrap();
    for path in [Path::new("java.exe"), &script] {
        let result = probe(path).await;
        assert!(
            matches!(&result, Err(Error::Io { source, .. }) if source.kind() == ErrorKind::InvalidInput),
            "{path:?}: {result:?}"
        );
    }
}

//! The exchange of two versions with programs that run: this test is its own old
//! and new version. Each is told apart by the last bytes of its exe, and writes
//! into a report how it was started.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mcsm_core::{
    handover::{Became, Origin, came_up_well, exchange},
    single::{self, Guard, Instance},
    update::{Places, Release},
};

/// The value that follows `name`.
fn value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let at = args.iter().position(|arg| arg == name)?;
    args.get(at + 1).map(String::as_str)
}

/// What a version that was started does: the new one says that it is up, unless it
/// is told to stay silent.
fn version(args: &[String], report: &str) {
    let exe = std::env::current_exe().unwrap();
    let bytes = std::fs::read(exe).unwrap();
    let which = String::from_utf8_lossy(&bytes[bytes.len() - 3..]).into_owned();
    let mut report = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(report)
        .unwrap();
    writeln!(report, "{which} {}", args[0]).unwrap();
    drop(report);
    let origin = Origin::of(args.iter().cloned());
    if !args.iter().any(|arg| arg == "--silent") {
        origin.say_up(value(args, "--app").unwrap());
    }
}

fn first(app: &str) -> Guard {
    match single::acquire(app, true, || {}) {
        Ok(Instance::First(guard)) => guard,
        _ => panic!("another one runs"),
    }
}

/// An old version in its place and a new one beside it, both of them this test.
fn put(dir: &Path) -> (Places, Release, Vec<u8>, Vec<u8>) {
    let own = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let old = [own.as_slice(), b"old"].concat();
    let new = [own.as_slice(), b"new"].concat();
    let exe = dir.join("app.exe");
    std::fs::write(&exe, &old).unwrap();
    std::fs::write(dir.join("app.exe.update-new"), &new).unwrap();
    let release = Release::made_up("9.0.0".parse().unwrap(), &new);
    (Places::of(&exe), release, old, new)
}

fn read_until(report: &Path, line: &str) -> String {
    let began = Instant::now();
    loop {
        let said = std::fs::read_to_string(report).unwrap_or_default();
        if said.contains(line) || began.elapsed() > Duration::from_secs(30) {
            return said;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Exchanges with a new version that is started with `how` beside the rest.
fn run(name: &str, how: &[&str]) -> (tempfile::TempDir, Places, Became, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let (places, release, ..) = put(dir.path());
    let report = dir.path().join("report.txt");
    let app = format!("mcsm-test-{}-{name}", std::process::id());
    let mut passed = vec!["--app", &app, "--report", report.to_str().unwrap()];
    passed.extend(how);
    let became = exchange(&places, &release, first(&app), &app, &passed);
    // It is let go of in the end, for whichever version runs.
    drop(first(&app));
    (dir, places, became, report)
}

fn a_new_version_that_says_it_is_up_stays() {
    let (dir, places, became, report) = run("up", &[]);
    assert_eq!(became, Became::Up);
    let said = read_until(&report, "new --updated");
    assert_eq!(said, "new --updated\n");
    assert!(std::fs::read(places.exe()).unwrap().ends_with(b"new"));
    came_up_well(&places);
    assert!(!dir.path().join("app.exe.update-old").exists());
}

fn a_new_version_that_does_not_come_up_gives_way_to_the_old_one_which_is_started() {
    let (dir, places, became, report) = run("silent", &["--silent"]);
    assert_eq!(became, Became::TakenBack);
    let said = read_until(&report, "old --update-failed");
    assert_eq!(said, "new --updated\nold --update-failed\n");
    assert!(std::fs::read(places.exe()).unwrap().ends_with(b"old"));
    assert!(!dir.path().join("app.exe.update-old").exists());
    // Once the old one that was started is gone, so that its folder can go.
    std::thread::sleep(Duration::from_millis(500));
}

fn a_new_version_that_is_not_the_signed_one_leaves_the_old_one_in_place_and_started() {
    let dir = tempfile::tempdir().unwrap();
    let (places, release, old, _) = put(dir.path());
    std::fs::write(dir.path().join("app.exe.update-new"), b"changed since").unwrap();
    let report = dir.path().join("report.txt");
    let app = format!("mcsm-test-{}-changed", std::process::id());
    let passed = ["--app", &app, "--report", report.to_str().unwrap()];
    let became = exchange(&places, &release, first(&app), &app, &passed);
    assert_eq!(became, Became::TakenBack);
    assert_eq!(read_until(&report, "old"), "old --update-failed\n");
    assert_eq!(std::fs::read(places.exe()).unwrap(), old);
    std::thread::sleep(Duration::from_millis(500));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(report) = value(&args, "--report") {
        return version(&args, report);
    }
    for (name, test) in [
        (
            "a_new_version_that_says_it_is_up_stays",
            a_new_version_that_says_it_is_up_stays as fn(),
        ),
        (
            "a_new_version_that_does_not_come_up_gives_way_to_the_old_one_which_is_started",
            a_new_version_that_does_not_come_up_gives_way_to_the_old_one_which_is_started,
        ),
        (
            "a_new_version_that_is_not_the_signed_one_leaves_the_old_one_in_place_and_started",
            a_new_version_that_is_not_the_signed_one_leaves_the_old_one_in_place_and_started,
        ),
    ] {
        test();
        println!("test {name} ... ok");
    }
}

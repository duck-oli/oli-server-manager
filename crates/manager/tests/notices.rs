//! The licenses in the exes are those of the crates that are in them: one text for
//! the server manager and the launcher.

use std::{collections::BTreeSet, process::Command};

use mcsm_manager::notices::NOTICES;

/// The lines below a heading of the first part.
fn listed(heading: &str) -> BTreeSet<String> {
    let mut lines = NOTICES.lines().skip_while(|line| *line != heading).skip(2);
    let names = lines.by_ref().take_while(|line| line.starts_with("  "));
    names
        .map(|line| line.trim().split(':').next().unwrap().to_string())
        .collect()
}

/// The apps' own license comes first, in one line and as the first of the texts.
#[test]
fn the_license_of_the_apps_goes_before_those_of_others() {
    let own = include_str!("../../../LICENSE");
    assert!(own.contains("GNU GENERAL PUBLIC LICENSE\n                       Version 3"));
    assert_eq!(
        NOTICES.lines().next().unwrap(),
        "oli server manager, oli launcher: GPL-3.0-only, \
         https://github.com/duck-oli/oli-server-manager"
    );
    let rule = format!("{}\n", "=".repeat(78));
    let first = NOTICES.split(rule.as_str()).nth(2).unwrap();
    assert_eq!(first.trim(), own.trim());
    let ours = listed("Rust crates");
    assert!(!ours.iter().any(|name| name.starts_with("mcsm-")));
}

#[test]
fn every_crate_of_the_apps_is_under_that_license() {
    let all = include_str!("../../../Cargo.toml");
    assert!(all.contains("license = \"GPL-3.0-only\"\n"));
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent();
    let crates = std::fs::read_dir(crates.unwrap()).unwrap();
    let own = crates.map(|one| std::fs::read_to_string(one.unwrap().path().join("Cargo.toml")));
    let own: Vec<String> = own.map(Result::unwrap).collect();
    assert_eq!(own.len(), 5);
    assert!(
        own.iter()
            .all(|one| one.contains("license.workspace = true\n"))
    );
}

/// The folder of the app may hold a file of the user's by any other name. The text is
/// in the exe, and setup has no page to accept it.
#[test]
fn setup_puts_nothing_but_the_app_in_its_folder() {
    let setup = include_str!("../../../tools/installer.iss");
    let files: Vec<&str> = setup
        .lines()
        .filter(|line| line.starts_with("Source:"))
        .collect();
    let app =
        r##"Source: "{#Exe}"; DestDir: "{app}"; DestName: "{#ExeName}"; Flags: ignoreversion"##;
    assert_eq!(files, [app]);
    assert!(!setup.contains("LicenseFile"));
}

/// Fails after a change of `Cargo.lock` until `tools/third_party_notices.py` has run.
#[test]
fn every_crate_that_is_linked_is_named() {
    let tree = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "tree",
            "--package",
            "mcsm-manager",
            "--package",
            "mcsm-launcher",
        ])
        .args(["--edges", "normal,no-proc-macro"])
        .args(["--target", "x86_64-pc-windows-msvc"])
        .args(["--prefix", "none", "--format", "{p}"])
        .args(["--offline", "--locked"])
        .output()
        .unwrap();
    assert!(tree.status.success(), "{tree:?}");
    let linked: BTreeSet<String> = String::from_utf8(tree.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with("mcsm-"))
        .map(|line| {
            let mut words = line.split(' ');
            let (name, version) = (words.next().unwrap(), words.next().unwrap());
            format!("{name} {}", version.trim_start_matches('v'))
        })
        .collect();
    assert!(linked.len() > 100, "{linked:?}");
    assert!(
        linked.contains("iroh 1.7.0"),
        "the launcher's are not asked for"
    );
    assert_eq!(
        listed("Rust crates"),
        linked,
        "run tools/third_party_notices.py"
    );
}

#[test]
fn what_is_no_crate_is_named_too() {
    // Both apps are told of.
    let head: Vec<&str> = NOTICES.lines().skip(2).take(6).collect();
    assert!(head.join(" ").contains("oli launcher"), "{head:?}");
    let others = listed("Fonts and icons");
    assert_eq!(
        others.iter().map(String::as_str).collect::<Vec<_>>(),
        ["D2Coding", "Lucide", "Pretendard"]
    );
    for text in [
        "with Reserved Font Name Pretendard.",
        "Lucide Icons and Contributors",
        "Copyright (c) 2013-present Cole Bemis",
        "SIL OPEN FONT LICENSE Version 1.1",
    ] {
        assert!(NOTICES.contains(text), "{text}");
    }
    let toolchain = include_str!("../../../rust-toolchain.toml");
    let own = listed("Rust standard library");
    let own = own
        .iter()
        .find_map(|name| name.strip_prefix("Rust standard library "))
        .unwrap();
    assert!(toolchain.contains(own), "{own}");
}

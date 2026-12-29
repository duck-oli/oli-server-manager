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
    let head: Vec<&str> = NOTICES.lines().take(6).collect();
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

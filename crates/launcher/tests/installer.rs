//! `tools/launcher.iss` names by hand what the launcher goes by: its mutex, the
//! address it is opened by, and its folders. Setup itself is tried by hand.

use std::{collections::BTreeSet, fs, path::Path};

use mcsm_launcher::paths::{APP_ID, Paths};

fn script() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/launcher.iss");
    fs::read_to_string(path).unwrap()
}

/// The lines of a section that say something: no comments, and nothing for the preprocessor.
fn section<'a>(script: &'a str, name: &str) -> Vec<&'a str> {
    let head = format!("[{name}]");
    let lines = script.lines().skip_while(|line| *line != head).skip(1);
    lines
        .take_while(|line| !line.starts_with('['))
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with([';', '#']))
        .collect()
}

#[test]
fn setup_waits_for_a_launcher_that_runs_and_asks_for_no_rights() {
    let script = script();
    let setup = section(&script, "Setup");
    // The mutex `mcsm_core::single` makes for who runs.
    let mutex = format!("AppMutex={APP_ID}-running");
    assert!(setup.contains(&mutex.as_str()), "{setup:?}");
    assert!(setup.contains(&"PrivilegesRequired=lowest"), "{setup:?}");
    assert!(!script.contains("PrivilegesRequiredOverridesAllowed"));
    assert!(setup.contains(&"CloseApplications=no"), "{setup:?}");
}

#[test]
fn the_address_of_a_link_opens_the_launcher_and_goes_with_it() {
    let script = script();
    let registry = section(&script, "Registry");
    let key = format!(r#"Root: HKCU; Subkey: "Software\Classes\{APP_ID}"#);
    let named = |below: &str, value: &str| {
        let start = format!(r#"{key}{below}"; ValueType: string; "#);
        let found = registry
            .iter()
            .any(|line| line.starts_with(&start) && line.contains(value));
        assert!(found, "{below} {value} in {registry:#?}");
    };
    named("", r#"ValueData: "URL:{#AppName}"; Flags: uninsdeletekey"#);
    named("", r#"ValueName: "URL Protocol"; ValueData: """#);
    // The exe and what it is given, each in quotes of its own: an address with a
    // space in it stays one argument.
    named(
        r"\shell\open\command",
        r#"ValueData: """{app}\{#ExeName}"" ""%1""""#,
    );
    // Nothing of another user, and nothing that takes an administrator.
    assert!(
        registry.iter().all(|line| line.starts_with("Root: HKCU;")),
        "{registry:#?}"
    );
}

#[test]
fn every_folder_of_the_launcher_goes_only_by_its_own_question() {
    let script = script();
    let code = section(&script, "Code");
    let gone: BTreeSet<(&str, &str)> = code
        .iter()
        .filter_map(|line| {
            let (asked, folder) = line.strip_prefix("if Remove")?.split_once(" then Gone('")?;
            Some((folder.strip_suffix("');")?, asked))
        })
        .collect();
    assert_eq!(
        gone.iter().copied().collect::<Vec<_>>(),
        [
            ("cache", "Downloads"),
            ("games", "Games"),
            ("java", "Downloads"),
            ("log", "Records"),
            ("minecraft", "Downloads"),
            ("state", "Records"),
            ("tmp", "Downloads"),
        ]
    );
    // No folder the launcher makes is left out of the questions.
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    for folder in fs::read_dir(&paths.root).unwrap() {
        let name = folder.unwrap().file_name().into_string().unwrap();
        assert!(gone.iter().any(|(one, _)| *one == name), "{name}");
    }
    // What the friend made stays unless it is chosen.
    for kept in ["RemoveRecords := False;", "RemoveGames := False;"] {
        assert!(code.contains(&kept), "{kept}");
    }
    assert!(!code.contains(&"RemoveGames := True;"));
    assert!(!code.contains(&"RemoveRecords := True;"));
}

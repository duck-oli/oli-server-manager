use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::install::private::tests::{folder_with, is_as_new, junction};

struct Home {
    root: TempDir,
    base: Paths,
}

impl Home {
    fn new() -> Home {
        let root = tempfile::tempdir().unwrap();
        let base = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
        std::fs::create_dir_all(&base.app).unwrap();
        Home { root, base }
    }

    /// Of the user, with a name in Korean and a space.
    fn place(&self, name: &str) -> PathBuf {
        let place = simplified(std::fs::canonicalize(self.root.path()).unwrap());
        let place = place.join("내 자료").join(name);
        std::fs::create_dir_all(&place).unwrap();
        place
    }

    fn paths(&self) -> Paths {
        open(&self.base).unwrap()
    }

    fn fill(&self, folder: &Path) {
        for (name, text) in [("mojang-25-jre/bin/java.exe", "java"), ("a b/가", "")] {
            let file = folder.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
    }

    fn note(&self, chosen: &Chosen) {
        std::fs::create_dir_all(&self.base.state).unwrap();
        write_json(&file_of(&self.base.app), chosen).unwrap();
    }

    fn list(&self, dir: &Path) {
        std::fs::create_dir_all(&self.base.state).unwrap();
        std::fs::create_dir_all(dir).unwrap();
        let list = serde_json::json!([{ "id": "a", "dir": dir }]);
        std::fs::write(self.base.state.join("servers.json"), list.to_string()).unwrap();
    }

    fn spots(&self) -> Spots {
        Spots::present(&self.base)
    }
}

fn is_full(folder: &Path) -> bool {
    std::fs::read(folder.join("mojang-25-jre/bin/java.exe")).is_ok_and(|text| text == b"java")
        && folder.join("a b/가").is_file()
}

fn refused(result: Result<()>) -> Refused {
    match result {
        Err(Error::BadPlace(why)) => why,
        other => panic!("{other:?}"),
    }
}

#[test]
fn without_a_choice_all_is_where_it_was() {
    let home = Home::new();
    let paths = home.paths();
    assert_eq!(paths, home.base);
    assert_eq!(paths.java, home.base.app.join("java"));
    paths.present().unwrap();
    // Nor is anything written for it.
    assert!(!home.base.state.exists());
}

#[test]
fn java_and_the_cache_move_with_what_is_in_them() {
    let home = Home::new();
    let (java, cache) = (home.place("자바"), home.place("캐시"));
    std::fs::write(java.join("mine.txt"), "mine").unwrap();
    home.fill(&home.base.java);
    home.fill(&home.base.cache);
    std::fs::create_dir_all(home.base.tmp.join("x")).unwrap();

    change(&home.base, Kind::Java, &java).unwrap();
    change(&home.base, Kind::Cache, &cache).unwrap();

    let paths = home.paths();
    assert_eq!(paths.java, java.join(JAVA_FOLDER));
    let own = cache.join(CACHE_FOLDER);
    assert_eq!(paths.cache, own.join("cache"));
    assert_eq!(paths.tmp, own.join("tmp"));
    assert_eq!(paths.buildtools, own.join("buildtools"));
    assert!(is_full(&paths.java) && is_full(&paths.cache));
    assert!(is_as_new(&own));
    paths.present().unwrap();
    for gone in ["java", "cache", "tmp"] {
        assert!(!home.base.app.join(gone).exists(), "{gone}");
    }
    assert_eq!(std::fs::read(java.join("mine.txt")).unwrap(), b"mine");
    for own in [&home.base.app, &paths.java, &own] {
        assert!(paths.own.contains(own), "{own:?}");
    }
    let store = Store::open(&paths).unwrap();
    for inside in [&paths.java, &paths.tmp] {
        let result = store.check_parent(inside);
        assert!(matches!(result, Err(Error::OwnFolder(_))), "{result:?}");
    }

    // From one chosen place to another, and back to the app's own.
    let other = home.place("other");
    change(&paths, Kind::Java, &other).unwrap();
    change(&paths, Kind::Cache, &other).unwrap();
    let paths = home.paths();
    assert!(is_full(&other.join(JAVA_FOLDER)) && is_full(&paths.cache));
    assert!(!java.join(JAVA_FOLDER).exists() && !own.exists());
    change(&paths, Kind::Java, &home.base.app).unwrap();
    change(&paths, Kind::Cache, &home.base.app).unwrap();
    let paths = home.paths();
    assert_eq!((&paths.java, &paths.tmp), (&home.base.java, &home.base.tmp));
    assert!(is_full(&paths.java) && is_full(&paths.cache));
    assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0);
}

#[test]
fn a_folder_others_can_write_to_is_copied_into_one_they_cannot() {
    let home = Home::new();
    folder_with(&home.base.java, "(A;OICI;FA;;;WD)");
    home.fill(&home.base.java);
    let place = home.place("d");
    change(&home.base, Kind::Java, &place).unwrap();
    let java = place.join(JAVA_FOLDER);
    assert!(is_full(&java) && is_as_new(&java));
    assert!(!home.base.java.exists());
    home.paths().present().unwrap();
}

#[test]
fn a_copy_that_differs_is_noticed() {
    let home = Home::new();
    let (from, to) = (home.place("from"), home.place("to").join("copy"));
    home.fill(&from);
    copy(&from, &to).unwrap();
    compare(&from, &to).unwrap();
    std::fs::write(to.join("a b/more"), "").unwrap();
    assert!(compare(&from, &to).is_err());
    std::fs::remove_file(to.join("a b/more")).unwrap();
    std::fs::write(to.join("mojang-25-jre/bin/java.exe"), "jave").unwrap();
    assert!(compare(&from, &to).is_err());
}

#[test]
fn a_move_that_fails_leaves_all_where_it_was() {
    let home = Home::new();
    folder_with(&home.base.java, "(A;OICI;FA;;;WD)");
    home.fill(&home.base.java);
    let place = home.place("d");
    // Cannot be read, so it cannot be copied.
    let held = {
        use std::os::windows::fs::OpenOptionsExt as _;
        let file = home.base.java.join("mojang-25-jre/bin/java.exe");
        let mut options = File::options();
        options.read(true).share_mode(0).open(file).unwrap()
    };
    change(&home.base, Kind::Java, &place).unwrap_err();
    drop(held);
    assert_eq!(home.paths().java, home.base.java);
    assert!(is_full(&home.base.java));
    assert_eq!(std::fs::read_dir(&place).unwrap().count(), 0);
}

#[test]
fn an_end_while_copying_leaves_the_folder_it_came_from() {
    let home = Home::new();
    home.fill(&home.base.java);
    let place = home.place("d");
    let half = place.join(JAVA_FOLDER);
    std::fs::create_dir_all(half.join("mojang-25-jre")).unwrap();
    home.note(&Chosen {
        moving: Some(Moving {
            what: Kind::Java,
            to: Some(place.clone()),
            copy: true,
        }),
        ..Chosen::default()
    });
    let paths = home.paths();
    assert_eq!(paths.java, home.base.java);
    // Still ours until it is gone.
    assert!(paths.own.contains(&half));
    clean(&paths);
    assert!(!half.exists());
    assert!(is_full(&paths.java));
    assert_eq!(Chosen::read(&home.base.app).unwrap(), Chosen::default());
}

#[test]
fn an_end_around_renaming_is_told_by_where_the_folder_is() {
    for renamed in [false, true] {
        let home = Home::new();
        let place = home.place("d");
        let new = place.join(JAVA_FOLDER);
        home.fill(if renamed { &new } else { &home.base.java });
        home.note(&Chosen {
            moving: Some(Moving {
                what: Kind::Java,
                to: Some(place),
                copy: false,
            }),
            ..Chosen::default()
        });
        let paths = home.paths();
        assert_eq!(
            paths.java,
            if renamed { new } else { home.base.java.clone() }
        );
        assert!(is_full(&paths.java));
    }
}

#[test]
fn an_end_after_the_switch_only_leaves_what_is_removed_later() {
    let home = Home::new();
    let place = home.place("d");
    home.fill(&home.base.java);
    std::fs::create_dir_all(&home.base.state).unwrap();
    home.note(&Chosen {
        java: Some(place.clone()),
        old: vec![home.base.java.clone()],
        ..Chosen::default()
    });
    make(Kind::Java, &place).unwrap();
    let paths = home.paths();
    assert_eq!(paths.java, place.join(JAVA_FOLDER));
    clean(&paths);
    assert!(!home.base.java.exists());
}

#[test]
fn a_folder_that_is_not_there_is_told_and_not_made() {
    let home = Home::new();
    let place = home.place("usb");
    change(&home.base, Kind::Cache, &place).unwrap();
    std::fs::remove_dir_all(&place).unwrap();
    let paths = home.paths();
    let result = paths.present();
    assert!(
        matches!(result, Err(Error::PlaceAway(Kind::Cache))),
        "{result:?}"
    );
    paths.kind_present(Kind::Java).unwrap();
    assert!(!place.exists());
    // Another place can be chosen without it.
    change(&paths, Kind::Cache, &home.place("new")).unwrap();
    home.paths().present().unwrap();
}

#[test]
fn a_folder_that_was_exchanged_for_one_of_someone_else_is_not_used() {
    let home = Home::new();
    let place = home.place("d");
    change(&home.base, Kind::Java, &place).unwrap();
    let own = place.join(JAVA_FOLDER);
    std::fs::remove_dir(&own).unwrap();
    folder_with(&own, "(A;OICI;FA;;;WD)");
    let result = home.paths().present();
    assert!(matches!(result, Err(Error::UnsafeFolder(_))), "{result:?}");
    std::fs::remove_dir(&own).unwrap();
    junction(&own, &home.place("elsewhere"));
    let result = home.paths().present();
    assert!(matches!(result, Err(Error::PlaceAway(_))), "{result:?}");
}

#[test]
fn a_folder_is_not_moved_into_itself() {
    let home = Home::new();
    home.fill(&home.base.java);
    let result = change(
        &home.base,
        Kind::Java,
        &home.base.java.join("mojang-25-jre"),
    );
    assert_eq!(refused(result), Refused::Nested(Spot::Java, Spot::App));
    let place = home.place("d");
    change(&home.base, Kind::Java, &place).unwrap();
    let own = place.join(JAVA_FOLDER);
    let result = change(&home.base, Kind::Java, &own.join("a b"));
    assert_eq!(refused(result), Refused::Nested(Spot::Java, Spot::App));
    // Its own name means the folder it is in.
    let mut wanted = home.spots();
    wanted.java = own.clone();
    check(&home.base, &home.spots(), &wanted).unwrap();
    change(&home.base, Kind::Java, &own).unwrap();
    assert!(is_full(&own));
    assert_eq!(home.paths().java, own);
}

#[test]
fn a_damaged_file_is_told_and_an_unknown_folder_in_it_never_removed() {
    let home = Home::new();
    std::fs::create_dir_all(&home.base.state).unwrap();
    let mine = home.place("mine");
    std::fs::write(mine.join("a"), "").unwrap();
    let file = file_of(&home.base.app);
    let named = serde_json::json!({ "old": [mine] }).to_string();
    let relative = r#"{"java":"java"}"#.to_string();
    for text in ["{".to_string(), String::new(), named, relative] {
        std::fs::write(&file, &text).unwrap();
        assert!(
            matches!(open(&home.base), Err(Error::PlacesDamaged)),
            "{text}"
        );
        clean(&home.base);
        assert!(mine.join("a").exists());
    }
    // The installer takes the places the user chooses then.
    let mut wanted = home.spots();
    wanted.java = home.place("d");
    take(&home.base, &wanted).unwrap();
    assert_eq!(home.paths().java, wanted.java.join(JAVA_FOLDER));
    assert!(file.with_extension("damaged-1.json").exists());
}

#[test]
fn a_server_in_a_folder_of_the_app_keeps_it_there() {
    let home = Home::new();
    home.fill(&home.base.java);
    std::fs::write(home.base.java.join("server.json"), "{}").unwrap();
    let result = change(&home.base, Kind::Java, &home.place("d"));
    assert!(matches!(result, Err(Error::HoldsServer(_))), "{result:?}");
    assert!(is_full(&home.base.java));
    let all = Removal {
        downloads: true,
        records: true,
    };
    let result = remove(&home.base, all);
    assert!(matches!(result, Err(Error::HoldsServer(_))), "{result:?}");
    assert!(is_full(&home.base.java));
}

#[test]
fn places_that_overlap_or_cannot_be_written_to_are_refused() {
    let home = Home::new();
    let base = &home.base;
    let present = home.spots();
    let place = home.place("games");
    let with = |change: &dyn Fn(&mut Spots)| {
        let mut wanted = Spots {
            program: Some(home.place("app")),
            ..present.clone()
        };
        change(&mut wanted);
        check(base, &present, &wanted)
    };
    with(&|_| {}).unwrap();
    // Side by side in one folder is fine.
    with(&|w| (w.java, w.cache) = (place.clone(), place.clone())).unwrap();

    use Refused::{Locked, Nested, NoDrive, NotFull, Root, Taken};
    use Spot::{App, Cache, Java, Program, Server, Servers};
    let is = |change: &dyn Fn(&mut Spots), why: Refused| assert_eq!(refused(with(change)), why);
    is(&|w| w.program = Some(r"C:\".into()), Root(Program));
    is(&|w| w.program = Some("app".into()), NotFull(Program));
    is(&|w| w.java = "java".into(), NotFull(Java));
    is(&|w| w.cache = r"B:\no\such".into(), NoDrive(Cache));
    is(
        &|w| (w.servers, w.java) = (place.clone(), place.clone()),
        Nested(Java, Servers),
    );
    is(
        &|w| w.program = Some(w.servers.join("app")),
        Nested(Program, Servers),
    );
    is(
        &|w| (w.servers, w.program) = (place.join("a"), Some(place.clone())),
        Nested(Servers, Program),
    );
    is(
        &|w| w.program = Some(base.app.join("x")),
        Nested(Program, App),
    );
    is(&|w| w.servers = base.java.clone(), Nested(Servers, App));
    is(&|w| w.cache = base.app.join("java"), Nested(Cache, App));
    is(
        &|w| (w.java, w.cache) = (place.clone(), place.join(JAVA_FOLDER)),
        Nested(Cache, Java),
    );

    home.list(&place.join("server"));
    is(&|w| w.java = place.join("server/x"), Nested(Java, Server));
    is(
        &|w| w.program = Some(place.join("SERVER")),
        Nested(Program, Server),
    );

    home.fill(&base.java);
    home.fill(&place.join(JAVA_FOLDER));
    is(&|w| w.java = place.clone(), Taken(Java));

    let mut guarded = base.clone();
    guarded.protected.locked.push(place.clone());
    let mut wanted = present.clone();
    wanted.cache = place.join("x");
    assert_eq!(refused(check(&guarded, &present, &wanted)), Locked(Cache));
}

#[test]
fn what_the_user_has_already_is_not_refused() {
    let home = Home::new();
    // Servers beside everything, as the settings allow.
    let store = Store::open(&home.base).unwrap();
    let mut settings = store.settings();
    settings.servers_dir = home.root.path().to_path_buf();
    store.save_settings(&settings).unwrap();
    let present = home.spots();
    assert_eq!(present.servers, home.root.path());
    check(&home.base, &present, &present).unwrap();
    take(&home.base, &present).unwrap();
}

#[test]
fn the_installer_hands_over_all_places() {
    let home = Home::new();
    let wanted = Spots {
        program: Some(home.place("프로그램")),
        servers: home.place("서버 모음"),
        java: home.place("자바"),
        cache: home.place("캐시"),
    };
    take(&home.base, &wanted).unwrap();
    let now = home.spots();
    assert_eq!((&now.servers, &now.java), (&wanted.servers, &wanted.java));
    let paths = home.paths();
    paths.present().unwrap();
    assert_eq!(
        Store::open(&paths).unwrap().settings().servers_dir,
        wanted.servers
    );
    // A second time nothing changes, and a folder that was removed is made anew.
    std::fs::remove_dir(&paths.java).unwrap();
    take(&home.base, &wanted).unwrap();
    assert_eq!(home.paths(), paths);
    paths.present().unwrap();
}

#[test]
fn only_what_the_user_names_is_removed_and_nothing_of_others() {
    for (downloads, records) in [(false, false), (true, false), (false, true), (true, true)] {
        let home = Home::new();
        let base = &home.base;
        let (java, elsewhere) = (home.place("자바"), home.place("elsewhere"));
        std::fs::write(java.join("mine"), "").unwrap();
        std::fs::write(elsewhere.join("mine"), "").unwrap();
        home.fill(&base.java);
        change(base, Kind::Java, &java).unwrap();
        home.fill(&base.cache);
        junction(&base.cache.join("link"), &elsewhere);
        std::fs::create_dir_all(base.logs.join("x")).unwrap();
        std::fs::create_dir_all(&base.agent).unwrap();
        std::fs::write(base.app.join(NOTICES), "").unwrap();
        home.list(&base.servers.join("a"));

        let what = Removal { downloads, records };
        assert!(remove(base, what).unwrap());

        assert_eq!(java.join(JAVA_FOLDER).exists(), !downloads);
        assert_eq!(base.cache.exists(), !downloads);
        assert_eq!(base.agent.exists(), !downloads);
        assert_eq!(base.state.exists(), !records);
        assert_eq!(base.logs.exists(), !records);
        assert_eq!(base.app.join(NOTICES).exists(), !records);
        assert_eq!(base.app.exists(), !(downloads && records));
        assert!(java.join("mine").exists() && elsewhere.join("mine").exists());
        assert!(base.servers.join("a").exists());
    }
}

#[test]
fn a_file_someone_else_put_beside_ours_stays() {
    let home = Home::new();
    std::fs::write(home.base.app.join("mine"), "").unwrap();
    std::fs::create_dir_all(&home.base.state).unwrap();
    let all = Removal {
        downloads: true,
        records: true,
    };
    assert!(remove(&home.base, all).unwrap());
    assert!(home.base.app.join("mine").exists());
    assert!(!home.base.state.exists());
}

#[test]
fn an_app_folder_that_is_a_link_is_not_followed() {
    let home = Home::new();
    let real = home.place("real");
    home.fill(&real.join("java"));
    std::fs::remove_dir(&home.base.app).unwrap();
    junction(&home.base.app, &real);
    let all = Removal {
        downloads: true,
        records: true,
    };
    assert!(!remove(&home.base, all).unwrap());
    assert!(is_full(&real.join("java")));
}

#[test]
fn while_a_server_runs_nothing_is_moved_or_removed() {
    let home = Home::new();
    let dir = home.base.servers.join("참나무");
    home.list(&dir);
    home.fill(&home.base.java);
    // This process stands in for the server.
    let this = crate::run::Process::open(std::process::id(), false);
    let started = this.unwrap().unwrap().started().unwrap();
    let record = serde_json::json!([
        { "server_id": "a", "pid": std::process::id(), "started": started, "dir": dir }
    ]);
    std::fs::write(home.base.state.join(RUN_FILE), record.to_string()).unwrap();
    let why = Refused::Runs("참나무".to_string());
    assert_eq!(
        refused(change(&home.base, Kind::Java, &home.place("d"))),
        why
    );
    let downloads = Removal {
        downloads: true,
        records: false,
    };
    assert_eq!(refused(check_removal(&home.base, downloads)), why);
    assert!(remove(&home.base, downloads).is_err());
    assert!(is_full(&home.base.java));
    // To leave all as it is, is always possible.
    check_removal(&home.base, Removal::default()).unwrap();
}

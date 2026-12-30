use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::install::private::tests::{
    access_of, folder_for_all, folder_with, is_as_new, junction, others_only_read,
};
use crate::rights::testing::{self, Locked};
use crate::rights::{Elevation, Never, Use};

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
fn the_program_junction_can_be_identified_without_traversing_it() {
    let home = Home::new();
    let real = home.place("program");
    let alias = home.root.path().join("alias");
    junction(&alias, &real);
    let child = real.join("folder");
    std::fs::create_dir(&child).unwrap();
    assert_eq!(
        program_identity(&alias).unwrap(),
        program_identity(&real).unwrap()
    );
    let resolved = program_link_target(&alias.join("folder")).unwrap();
    assert!(same_name(&resolved, &child));
}

#[test]
fn an_unclaimed_reserved_folder_with_content_is_refused_even_with_nothing_to_move() {
    let home = Home::new();
    let parent = home.place("unclaimed");
    let root = parent.join(JAVA_FOLDER);
    private::make_new(&root).unwrap();
    std::fs::write(root.join("mine"), "keep").unwrap();
    let before = home.spots();
    let wanted = Spots {
        java: parent.clone(),
        ..before.clone()
    };
    assert_eq!(
        refused(check(&home.base, &before, &wanted)),
        Refused::Taken(Spot::Java)
    );
    assert_eq!(
        refused(change(&home.base, Kind::Java, &parent)),
        Refused::Taken(Spot::Java)
    );
    assert_eq!(std::fs::read(root.join("mine")).unwrap(), b"keep");
}

#[test]
fn a_replacement_at_a_registered_path_is_neither_used_nor_removed() {
    let home = Home::new();
    let parent = home.place("chosen");
    change(&home.base, Kind::Cache, &parent).unwrap();
    let real = home.place("another volume");
    let root = real.join(CACHE_FOLDER);
    private::make_new(&root).unwrap();
    std::fs::write(root.join("mine"), "keep").unwrap();
    std::fs::rename(&parent, parent.with_extension("away")).unwrap();
    junction(&parent, &real);
    let not_present = home.paths().kind_present(Kind::Cache).is_err();
    let removed = remove(
        &home.base,
        Removal {
            downloads: true,
            records: false,
        },
    );
    assert_eq!(std::fs::read(root.join("mine")).unwrap(), b"keep");
    assert!(not_present);
    assert!(!removed.unwrap());
    change(&home.base, Kind::Cache, &home.place("new cache")).unwrap();
    clean(&home.paths());
    assert_eq!(std::fs::read(root.join("mine")).unwrap(), b"keep");
}

#[test]
fn recovery_does_not_sweep_a_destination_the_move_never_created() {
    let home = Home::new();
    home.fill(&home.base.java);
    let parent = home.place("destination");
    let target = parent.join(JAVA_FOLDER);
    private::make_new(&target).unwrap();
    let source = Owned::read(&home.base.java).unwrap();
    home.note(&Chosen {
        moving: Some(Moving {
            what: Kind::Java,
            to: Some(parent),
            target: Owned {
                path: target.clone(),
                id: source.id,
            },
            source,
            wrapper: None,
            leaves: Vec::new(),
            copy: false,
        }),
        ..Chosen::default()
    });
    std::fs::write(target.join("mine"), "keep").unwrap();
    let paths = home.paths();
    clean(&paths);
    assert!(is_full(&paths.java));
    assert_eq!(std::fs::read(target.join("mine")).unwrap(), b"keep");
}

#[test]
fn recovery_does_not_adopt_an_unrelated_destination_when_the_source_is_missing() {
    let home = Home::new();
    let parent = home.place("destination");
    let target = parent.join(JAVA_FOLDER);
    home.fill(&home.base.java);
    let source = Owned::read(&home.base.java).unwrap();
    std::fs::rename(&source.path, home.base.app.join("away")).unwrap();
    private::make_new(&target).unwrap();
    std::fs::write(target.join("mine"), "keep").unwrap();
    home.note(&Chosen {
        moving: Some(Moving {
            what: Kind::Java,
            to: Some(parent),
            target: Owned {
                path: target.clone(),
                id: source.id,
            },
            source,
            wrapper: None,
            leaves: Vec::new(),
            copy: false,
        }),
        ..Chosen::default()
    });
    let paths = home.paths();
    clean(&paths);
    assert_eq!(paths.java, home.base.java);
    assert_eq!(std::fs::read(target.join("mine")).unwrap(), b"keep");
}

#[test]
fn removal_checks_a_listed_server_in_shared_buildtools_before_taking_state() {
    let mut home = Home::new();
    let shared = home.place("ProgramData").join(crate::APP_ID);
    private::make_new(&shared).unwrap();
    let builds = shared.join("buildtools");
    private::make_new(&builds).unwrap();
    let server = builds.join("listed");
    home.list(&server);
    std::fs::write(server.join("world"), "keep").unwrap();
    home.base.shared = Some(shared);
    let what = Removal {
        downloads: true,
        records: true,
    };
    assert!(matches!(
        remove(&home.base, what),
        Err(Error::HoldsServer(_))
    ));
    assert!(home.base.state.join("servers.json").is_file());
    assert_eq!(std::fs::read(server.join("world")).unwrap(), b"keep");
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
            source: Owned::read(&home.base.java).unwrap(),
            target: Owned::read(&half).unwrap(),
            wrapper: None,
            leaves: Vec::new(),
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
        home.fill(&home.base.java);
        let source = Owned::read(&home.base.java).unwrap();
        if renamed {
            std::fs::rename(&home.base.java, &new).unwrap();
        }
        home.note(&Chosen {
            moving: Some(Moving {
                what: Kind::Java,
                to: Some(place),
                target: Owned {
                    path: new.clone(),
                    id: source.id,
                },
                source,
                wrapper: None,
                leaves: Vec::new(),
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
    let current = new_root(&place.join(JAVA_FOLDER), true).unwrap();
    home.note(&Chosen {
        java: Some(Choice {
            parent: place.clone(),
            id: current.id,
            name: Some(JAVA_FOLDER.to_string()),
        }),
        old: vec![Owned::read(&home.base.java).unwrap()],
        ..Chosen::default()
    });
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
    // A name the app never gives one of its folders.
    let id = Owned::read(&mine).unwrap().id;
    let choice = serde_json::json!({ "parent": home.place("p"), "id": id, "name": "mine" });
    let odd = serde_json::json!({ "java": choice }).to_string();
    for text in ["{".to_string(), String::new(), named, relative, odd] {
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
    take(&home.base, None, &wanted).unwrap();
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
fn no_place_is_taken_in_or_around_a_backup_folder() {
    let home = Home::new();
    let base = &home.base;
    let present = home.spots();
    let place = home.place("d");
    let backups = place.join("backups").join("oak");
    std::fs::create_dir_all(&backups).unwrap();
    let plans = crate::plans::PlanStore::open(base);
    let planned = plans.change("a", |plans| {
        plans.backup.dir = Some(backups.clone());
        Ok(())
    });
    planned.unwrap();
    let with = |change: &dyn Fn(&mut Spots)| {
        let mut wanted = present.clone();
        change(&mut wanted);
        check(base, &present, &wanted)
    };
    use Refused::Nested;
    use Spot::{Backups, Cache, Java, Program, Servers};
    let is = |change: &dyn Fn(&mut Spots), why: Refused| assert_eq!(refused(with(change)), why);
    // What the app keeps there is moved and removed as a whole.
    is(&|w| w.java = backups.clone(), Nested(Java, Backups));
    is(
        &|w| w.cache = backups.join("manual"),
        Nested(Cache, Backups),
    );
    is(
        &|w| w.program = Some(backups.join("app")),
        Nested(Program, Backups),
    );
    is(
        &|w| w.program = Some(place.clone()),
        Nested(Backups, Program),
    );
    // Servers made in a backup folder would keep its backups from being used.
    is(&|w| w.servers = backups.clone(), Nested(Servers, Backups));
    is(&|w| w.servers = backups.join("x"), Nested(Servers, Backups));
    // The backups are in the folder of the servers unless the user chooses.
    with(&|w| w.servers = place.clone()).unwrap();
    with(&|w| w.java = place.join("other")).unwrap();

    // Records that cannot be read refuse nothing.
    std::fs::write(base.state.join("plans").join("a.json"), "{").unwrap();
    with(&|w| w.java = backups.clone()).unwrap();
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
    take(&home.base, None, &present).unwrap();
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
    take(&home.base, None, &wanted).unwrap();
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
    take(&home.base, None, &wanted).unwrap();
    let repaired = home.paths();
    assert_eq!(repaired.java, paths.java);
    assert_ne!(repaired.chosen, paths.chosen);
    repaired.present().unwrap();
}

#[test]
fn sweep_and_recovery_refuse_a_replacement_at_the_same_resolved_path() {
    let home = Home::new();
    let place = home.place("destination");
    let current = place.join(JAVA_FOLDER);
    let old = new_root(&current, true).unwrap();
    let copy = Owned::read(&current).unwrap();
    std::fs::rename(&current, place.join("original")).unwrap();
    private::make_new(&current).unwrap();
    std::fs::write(current.join("mine"), "keep").unwrap();
    home.fill(&home.base.java);
    let source = Owned::read(&home.base.java).unwrap();
    home.note(&Chosen {
        old: vec![old],
        moving: Some(Moving {
            what: Kind::Java,
            to: Some(place),
            target: copy,
            source,
            wrapper: None,
            leaves: Vec::new(),
            copy: true,
        }),
        ..Chosen::default()
    });
    let paths = home.paths();
    clean(&paths);
    assert_eq!(std::fs::read(current.join("mine")).unwrap(), b"keep");
    assert!(is_full(&paths.java));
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

#[test]
fn new_choices_are_named_java_and_cache() {
    let home = Home::new();
    let place = home.place("d");
    home.fill(&home.base.java);
    home.fill(&home.base.cache);
    change(&home.base, Kind::Java, &place).unwrap();
    change(&home.base, Kind::Cache, &place).unwrap();
    let paths = home.paths();
    assert_eq!(paths.java, place.join("java"));
    assert_eq!(paths.cache, place.join("cache").join("cache"));
    assert_eq!(paths.tmp, place.join("cache").join("tmp"));
    assert_eq!(paths.buildtools, place.join("cache").join("buildtools"));
    assert!(is_full(&paths.java) && is_full(&paths.cache));
    paths.present().unwrap();
}

/// What 0.1.0 writes in `places.json`: the parent and the identity, no name.
fn choice_of_old(parent: &Path, name: &str) -> serde_json::Value {
    let owned = new_root(&parent.join(name), true).unwrap();
    serde_json::json!({ "parent": parent, "id": owned.id })
}

fn write_old(home: &Home, places: &serde_json::Value) {
    std::fs::create_dir_all(&home.base.state).unwrap();
    std::fs::write(file_of(&home.base.app), places.to_string()).unwrap();
}

const OLD_JAVA: &str = "oli-server-manager-java";
const OLD_CACHE: &str = "oli-server-manager-cache";

#[test]
fn what_0_1_0_chose_stays_where_it_is() {
    let home = Home::new();
    let (java, cache) = (home.place("j"), home.place("c"));
    let places = serde_json::json!({
        "java": choice_of_old(&java, OLD_JAVA),
        "cache": choice_of_old(&cache, OLD_CACHE),
    });
    home.fill(&java.join(OLD_JAVA));
    home.fill(&cache.join(OLD_CACHE).join("cache"));
    write_old(&home, &places);
    let written = std::fs::read(file_of(&home.base.app)).unwrap();

    let paths = home.paths();
    assert_eq!(paths.java, java.join(OLD_JAVA));
    assert_eq!(paths.cache, cache.join(OLD_CACHE).join("cache"));
    assert_eq!(paths.tmp, cache.join(OLD_CACHE).join("tmp"));
    paths.present().unwrap();
    for own in [java.join(OLD_JAVA), cache.join(OLD_CACHE)] {
        assert!(paths.own.contains(&own), "{own:?}");
    }
    // Installed over, with the same places: nothing moves and nothing is written.
    take(&home.base, None, &home.spots()).unwrap();
    assert_eq!(std::fs::read(file_of(&home.base.app)).unwrap(), written);
    assert!(is_full(&paths.java) && is_full(&paths.cache));
    assert!(!java.join("java").exists() && !cache.join("cache").exists());

    // A later move takes the long-named folder.
    let other = home.place("other");
    change(&paths, Kind::Java, &other).unwrap();
    change(&paths, Kind::Cache, &other).unwrap();
    let paths = home.paths();
    assert_eq!(paths.java, other.join("java"));
    assert_eq!(paths.cache, other.join("cache").join("cache"));
    assert!(is_full(&paths.java) && is_full(&paths.cache));
    assert!(!java.join(OLD_JAVA).exists() && !cache.join(OLD_CACHE).exists());
}

#[test]
fn what_0_1_0_chose_is_removed_with_the_downloads() {
    let home = Home::new();
    let (java, cache) = (home.place("j"), home.place("c"));
    let places = serde_json::json!({
        "java": choice_of_old(&java, OLD_JAVA),
        "cache": choice_of_old(&cache, OLD_CACHE),
    });
    home.fill(&java.join(OLD_JAVA));
    write_old(&home, &places);
    // Not ours, though named as ours would be now.
    for folder in [java.join("java"), cache.join("cache")] {
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("mine"), "keep").unwrap();
    }
    let all = Removal {
        downloads: true,
        records: false,
    };
    assert!(remove(&home.base, all).unwrap());
    assert!(!java.join(OLD_JAVA).exists() && !cache.join(OLD_CACHE).exists());
    assert!(java.join("java/mine").is_file() && cache.join("cache/mine").is_file());
}

#[test]
fn a_move_0_1_0_left_cut_off_is_finished_with_its_names() {
    let home = Home::new();
    let (from, to) = (home.place("from"), home.place("to"));
    let cache = choice_of_old(&from, OLD_CACHE);
    home.fill(&from.join(OLD_CACHE).join("cache"));
    let source = Owned::read(&from.join(OLD_CACHE).join("cache")).unwrap();
    let wrapper = new_root(&to.join(OLD_CACHE), true).unwrap();
    let target = wrapper.path.join("cache");
    std::fs::rename(&source.path, &target).unwrap();
    let leaves = Owned::read(&from.join(OLD_CACHE)).unwrap();
    write_old(
        &home,
        &serde_json::json!({
            "cache": cache,
            "moving": {
                "what": "cache",
                "to": to,
                "source": source,
                "target": { "path": target, "id": source.id },
                "wrapper": wrapper,
                "leaves": [leaves],
                "copy": false,
            },
        }),
    );
    let paths = home.paths();
    assert_eq!(paths.cache, target);
    assert!(is_full(&paths.cache));
    paths.present().unwrap();
    assert!(paths.own.contains(&to.join(OLD_CACHE)));
    clean(&paths);
    assert!(!from.join(OLD_CACHE).exists());
    assert_eq!(home.paths().cache, target);
}

#[test]
fn folders_0_1_0_left_to_be_removed_are() {
    let home = Home::new();
    let (now, before) = (home.place("now"), home.place("before"));
    let java = choice_of_old(&now, OLD_JAVA);
    let old = new_root(&before.join(OLD_CACHE), true).unwrap();
    home.fill(&old.path);
    write_old(&home, &serde_json::json!({ "java": java, "old": [old] }));
    let paths = home.paths();
    assert_eq!(paths.java, now.join(OLD_JAVA));
    assert!(paths.own.contains(&old.path));
    clean(&paths);
    assert!(!before.join(OLD_CACHE).exists());
    assert!(now.join(OLD_JAVA).exists());
}

#[test]
fn a_java_or_cache_of_someone_else_is_not_taken_over() {
    for (kind, spot, name) in [
        (Kind::Java, Spot::Java, "java"),
        (Kind::Cache, Spot::Cache, "cache"),
    ] {
        let home = Home::new();
        home.fill(&home.base.java);
        home.fill(&home.base.cache);
        let parent = home.place("theirs");
        let theirs = parent.join(name);
        std::fs::create_dir(&theirs).unwrap();
        std::fs::write(theirs.join("mine"), "keep").unwrap();
        let mut wanted = home.spots();
        match kind {
            Kind::Java => wanted.java.clone_from(&parent),
            Kind::Cache => wanted.cache.clone_from(&parent),
        }
        let why = Refused::Taken(spot);
        assert_eq!(refused(check(&home.base, &home.spots(), &wanted)), why);
        assert_eq!(refused(change(&home.base, kind, &parent)), why);
        assert_eq!(refused(take(&home.base, None, &wanted)), why);
        // A file of that name is refused too.
        std::fs::remove_dir_all(&theirs).unwrap();
        std::fs::write(&theirs, "keep").unwrap();
        assert_eq!(refused(change(&home.base, kind, &parent)), why);
        assert_eq!(std::fs::read(&theirs).unwrap(), b"keep");
        assert!(is_full(&home.base.java) && is_full(&home.base.cache));

        // An empty one is used, as before.
        std::fs::remove_file(&theirs).unwrap();
        std::fs::create_dir(&theirs).unwrap();
        change(&home.base, kind, &parent).unwrap();
        home.paths().present().unwrap();
    }
}

#[test]
fn a_folder_the_user_happens_to_call_java_is_only_a_place_for_ours() {
    let home = Home::new();
    home.fill(&home.base.java);
    let theirs = home.place("java");
    std::fs::write(theirs.join("mine"), "keep").unwrap();
    change(&home.base, Kind::Java, &theirs).unwrap();
    let paths = home.paths();
    assert_eq!(paths.java, theirs.join("java"));
    assert!(is_full(&paths.java));
    assert_eq!(std::fs::read(theirs.join("mine")).unwrap(), b"keep");
    // Picking ours itself changes nothing, and the app's own one means the app's.
    change(&paths, Kind::Java, &paths.java).unwrap();
    assert_eq!(home.paths().java, theirs.join("java"));
    change(&paths, Kind::Java, &home.base.java).unwrap();
    assert_eq!(home.paths().java, home.base.java);
    assert_eq!(std::fs::read(theirs.join("mine")).unwrap(), b"keep");
}

#[test]
fn a_java_of_someone_else_where_ours_was_is_theirs() {
    let home = Home::new();
    let (first, second) = (home.place("first"), home.place("second"));
    change(&home.base, Kind::Java, &first).unwrap();
    let ours = first.join("java");
    // Ours is taken away and another of the same name is there.
    std::fs::rename(&ours, first.join("kept")).unwrap();
    std::fs::create_dir(&ours).unwrap();
    std::fs::write(ours.join("mine"), "keep").unwrap();
    change(&home.base, Kind::Java, &second).unwrap();
    let paths = home.paths();
    clean(&paths);
    assert_eq!(std::fs::read(ours.join("mine")).unwrap(), b"keep");
    assert!(!paths.own.contains(&ours), "{:?}", paths.own);
    let all = Removal {
        downloads: true,
        records: true,
    };
    let _ = remove(&home.base, all).unwrap();
    assert_eq!(std::fs::read(ours.join("mine")).unwrap(), b"keep");
}

#[test]
fn installed_again_after_a_removal_the_folders_are_made_anew() {
    let home = Home::new();
    let one = home.place("oli server manager");
    let wanted = Spots {
        program: Some(one.join("app")),
        servers: one.join("servers"),
        java: one.clone(),
        cache: one.clone(),
    };
    take(&home.base, None, &wanted).unwrap();
    let downloads = Removal {
        downloads: true,
        records: false,
    };
    assert!(remove(&home.base, downloads).unwrap());
    // Both were empty then, so the installer's removal took them too.
    std::fs::remove_dir(one.join("app")).unwrap();
    std::fs::remove_dir(&one).unwrap();
    take(&home.base, None, &wanted).unwrap();
    let paths = home.paths();
    paths.present().unwrap();
    assert_eq!(paths.java, one.join("java"));
}

#[test]
fn one_folder_holds_all_four_side_by_side() {
    let home = Home::new();
    let one = home.place("oli server manager");
    std::fs::write(one.join("mine"), "keep").unwrap();
    let wanted = in_one_folder(&one, "oli server manager").unwrap();
    let all = Spots {
        program: Some(one.join("app")),
        servers: one.join("servers"),
        java: one.clone(),
        cache: one.clone(),
    };
    assert_eq!(wanted, all);
    take(&home.base, None, &wanted).unwrap();
    let paths = home.paths();
    assert_eq!(paths.java, one.join("java"));
    assert_eq!(paths.cache, one.join("cache").join("cache"));
    let settings = Store::open(&paths).unwrap().settings();
    assert_eq!(settings.servers_dir, one.join("servers"));
    assert_eq!(std::fs::read(one.join("mine")).unwrap(), b"keep");
}

#[test]
fn a_drive_is_given_a_folder_and_only_a_full_path_will_do() {
    for drive in [r"D:\", "D:/", r"\\nas\share", r"\\nas\share\"] {
        let spots = in_one_folder(Path::new(drive), "oli server manager").unwrap();
        let one = std::path::absolute(drive)
            .unwrap()
            .join("oli server manager");
        assert_eq!(spots.java, one, "{drive}");
        assert_eq!(spots.cache, one);
        assert_eq!(spots.servers, one.join("servers"));
        assert_eq!(spots.program, Some(one.join("app")));
    }
    // Written in other ways it is the same folder.
    for written in [
        r"C:\a b\one",
        r"C:\a b\one\",
        "C:/a b/one",
        r"C:\a b\x\..\one",
    ] {
        let spots = in_one_folder(Path::new(written), "n").unwrap();
        assert_eq!(spots.java, Path::new(r"C:\a b\one"), "{written}");
    }
    for wrong in ["", "games", "D:", r"D:games", r"\games"] {
        assert_eq!(
            refused(in_one_folder(Path::new(wrong), "n").map(drop)),
            Refused::NotFull(Spot::Program),
            "{wrong}"
        );
    }
}

#[test]
fn a_world_without_a_file_of_the_app_keeps_a_recorded_folder() {
    for level in ["level.dat", "Level.dat_old"] {
        let home = Home::new();
        let (first, second) = (home.place("first"), home.place("second"));
        change(&home.base, Kind::Cache, &first).unwrap();
        // Put there by hand: nothing of the app is in it.
        let world = first.join("cache").join("my-world");
        std::fs::create_dir_all(world.join("region")).unwrap();
        std::fs::write(world.join(level), "mine").unwrap();

        let downloads = Removal {
            downloads: true,
            records: false,
        };
        let result = remove(&home.base, downloads);
        assert!(matches!(result, Err(Error::HoldsServer(_))), "{result:?}");
        let result = change(&home.base, Kind::Cache, &second);
        assert!(matches!(result, Err(Error::HoldsServer(_))), "{result:?}");
        assert_eq!(std::fs::read(world.join(level)).unwrap(), b"mine");
        assert_eq!(home.paths().chosen(Kind::Cache), Some(first.as_path()));
    }
}

#[test]
fn a_download_that_stays_keeps_the_records_that_say_it_is_ours() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let home = Home::new();
    home.fill(&home.base.java);
    let first = home.place("first");
    change(&home.base, Kind::Java, &first).unwrap();
    // Open in another program, which lets no one delete it.
    let file = first.join("java").join("mojang-25-jre/bin/java.exe");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&file)
        .unwrap();
    let all = Removal {
        downloads: true,
        records: true,
    };
    assert!(!remove(&home.base, all).unwrap());
    assert!(home.base.state.join("places.json").is_file());
    // So setup into the same folder knows it, and the next removal takes it.
    assert_eq!(home.paths().java, first.join("java"));
    drop(held);
    assert!(remove(&home.base, all).unwrap());
    assert!(!first.join("java").exists() && !home.base.state.exists());
}

#[test]
fn a_rename_of_which_neither_end_is_found_keeps_the_records() {
    let home = Home::new();
    let place = home.place("d");
    let new = place.join(JAVA_FOLDER);
    home.fill(&home.base.java);
    let source = Owned::read(&home.base.java).unwrap();
    std::fs::rename(&home.base.java, &new).unwrap();
    home.note(&Chosen {
        moving: Some(Moving {
            what: Kind::Java,
            to: Some(place.clone()),
            target: Owned {
                path: new.clone(),
                id: source.id,
            },
            source,
            wrapper: None,
            leaves: Vec::new(),
            copy: false,
        }),
        ..Chosen::default()
    });
    // It is not found where the journal says it went.
    let aside = place.join("aside");
    std::fs::rename(&new, &aside).unwrap();
    let all = Removal {
        downloads: true,
        records: true,
    };
    assert!(!remove(&home.base, all).unwrap());
    assert!(file_of(&home.base.app).is_file());
    // Found again, it goes, and the records with it.
    std::fs::rename(&aside, &new).unwrap();
    assert!(remove(&home.base, all).unwrap());
    assert!(!new.exists() && !home.base.state.exists());
}

/// Java was renamed from `a` to `b` and that was not written down, and it is not
/// found at `b`, as on a drive that is away: it is beside. Gives `a`, where it
/// belongs and where it is for now.
fn out_of_sight(home: &Home) -> (PathBuf, PathBuf, PathBuf) {
    let (a, b) = (home.place("a"), home.place("b"));
    let from = new_root(&a.join(JAVA_FOLDER), true).unwrap();
    home.fill(&from.path);
    let (to, aside) = (b.join(JAVA_FOLDER), b.join("aside"));
    std::fs::rename(&from.path, &aside).unwrap();
    home.note(&Chosen {
        java: Some(Choice {
            parent: a.clone(),
            id: from.id,
            name: Some(JAVA_FOLDER.to_string()),
        }),
        moving: Some(Moving {
            what: Kind::Java,
            to: Some(b),
            target: Owned {
                path: to.clone(),
                id: from.id,
            },
            leaves: vec![from.clone()],
            source: from,
            wrapper: None,
            copy: false,
        }),
        ..Chosen::default()
    });
    (a, to, aside)
}

/// What setup over an installation hands on when nothing is named.
fn as_it_is() -> Spots {
    Spots {
        program: None,
        servers: PathBuf::new(),
        java: PathBuf::new(),
        cache: PathBuf::new(),
    }
}

#[test]
fn a_move_that_can_be_settled_only_later_is_not_taken_back() {
    for (servers, cache) in [(false, false), (true, false), (false, true)] {
        let home = Home::new();
        let (a, to, aside) = out_of_sight(&home);
        let mut wanted = as_it_is();
        if servers {
            wanted.servers = home.place("servers");
        }
        if cache {
            wanted.cache = home.place("cache");
        }
        // The drive is back after the first look at the journal.
        let _ = take_with(&home.base, None, &wanted, || {
            std::fs::rename(&aside, &to).unwrap();
        });
        assert_eq!(home.paths().java, to, "{servers} {cache}");
        assert!(is_full(&to) && !a.join(JAVA_FOLDER).exists());
    }
}

#[test]
fn while_a_move_is_still_open_no_wish_is_taken() {
    let home = Home::new();
    let _ = out_of_sight(&home);
    let before = std::fs::read(file_of(&home.base.app)).unwrap();
    let mut wanted = as_it_is();
    wanted.servers = home.place("servers");
    let result = take(&home.base, None, &wanted);
    assert!(
        matches!(result, Err(Error::PlaceAway(Kind::Java))),
        "{result:?}"
    );
    assert!(!home.base.state.join(SETTINGS_FILE).exists());
    assert_eq!(std::fs::read(file_of(&home.base.app)).unwrap(), before);
    // Without one setup goes on.
    take(&home.base, None, &as_it_is()).unwrap();
}

#[test]
fn a_download_found_only_after_the_plan_was_made_keeps_the_records() {
    let home = Home::new();
    let (_, to, aside) = out_of_sight(&home);
    let all = Removal {
        downloads: true,
        records: true,
    };
    let whole = remove_with(
        &home.base,
        all,
        || {
            std::fs::rename(&aside, &to).unwrap();
        },
        |_| {},
    );
    assert!(!whole.unwrap());
    assert!(file_of(&home.base.app).is_file() && is_full(&to));
    installed_again(&home, false).unwrap();
}

const DOWNLOADS: Removal = Removal {
    downloads: true,
    records: false,
};

/// Whether an installation goes through that names every place, as a first one
/// does: the ones in use, or others.
fn installed_again(home: &Home, others: bool) -> Result<()> {
    let mut wanted = home.spots();
    if others {
        wanted.servers = home.place("new servers");
        wanted.java = home.place("new java");
        wanted.cache = home.place("new cache");
    }
    take(&home.base, None, &wanted)?;
    home.paths().present()
}

fn open_move(home: &Home) -> bool {
    Chosen::read(&home.base.app).unwrap().moving.is_some()
}

/// A rename that was not begun, and one that was done and not written down.
#[test]
fn a_removal_leaves_no_move_of_which_it_took_an_end() {
    for done in [false, true] {
        for others in [false, true] {
            let home = Home::new();
            let (a, to, aside) = out_of_sight(&home);
            let at = if done { to } else { a.join(JAVA_FOLDER) };
            std::fs::rename(&aside, at).unwrap();
            assert!(remove(&home.base, DOWNLOADS).unwrap());
            assert!(file_of(&home.base.app).is_file());
            assert!(!open_move(&home), "{done}");
            installed_again(&home, others).unwrap();
        }
    }
}

#[test]
fn a_source_that_is_back_only_after_the_plan_leaves_no_open_move() {
    for others in [false, true] {
        let home = Home::new();
        let (a, _, aside) = out_of_sight(&home);
        let all = Removal {
            downloads: true,
            records: true,
        };
        let source = a.join(JAVA_FOLDER);
        let whole = remove_with(
            &home.base,
            all,
            || {
                std::fs::rename(&aside, &source).unwrap();
            },
            |_| {},
        );
        // It was not found when what goes was decided, so the records stay.
        assert!(!whole.unwrap());
        assert!(!source.exists() && !open_move(&home));
        installed_again(&home, others).unwrap();
    }
}

#[test]
fn a_move_of_which_no_end_was_taken_stays_until_it_is_found() {
    let home = Home::new();
    let (_, to, aside) = out_of_sight(&home);
    let before = std::fs::read(file_of(&home.base.app)).unwrap();
    assert!(!remove(&home.base, DOWNLOADS).unwrap());
    assert_eq!(std::fs::read(file_of(&home.base.app)).unwrap(), before);
    let result = installed_again(&home, false);
    assert!(matches!(result, Err(Error::PlaceAway(_))), "{result:?}");
    // Connected again, it goes through.
    std::fs::rename(&aside, &to).unwrap();
    installed_again(&home, false).unwrap();
}

#[test]
fn after_a_removal_over_a_copy_that_was_cut_off_an_installation_goes_through() {
    for others in [false, true] {
        let home = Home::new();
        let (a, to, aside) = out_of_sight(&home);
        let source = a.join(JAVA_FOLDER);
        std::fs::rename(&aside, &source).unwrap();
        let target = new_root(&to, true).unwrap();
        std::fs::write(target.path.join("half"), "").unwrap();
        let mut chosen = Chosen::read(&home.base.app).unwrap();
        let moving = chosen.moving.as_mut().unwrap();
        (moving.target, moving.copy) = (target, true);
        home.note(&chosen);
        assert!(remove(&home.base, DOWNLOADS).unwrap());
        assert!(!source.exists() && !to.exists());
        installed_again(&home, others).unwrap();
    }
}

/// Java or the cache has a file that another program lets no one delete.
#[test]
fn after_a_removal_past_a_held_file_an_installation_goes_through() {
    use std::os::windows::fs::OpenOptionsExt as _;
    for (done, java_held) in [(false, true), (false, false), (true, true), (true, false)] {
        let home = Home::new();
        home.fill(&home.base.cache);
        let (a, to, aside) = out_of_sight(&home);
        let java = if done { to } else { a.join(JAVA_FOLDER) };
        std::fs::rename(&aside, &java).unwrap();
        let of = if java_held { &java } else { &home.base.cache };
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(of.join("mojang-25-jre/bin/java.exe"))
            .unwrap();
        assert!(!remove(&home.base, DOWNLOADS).unwrap());
        installed_again(&home, false).unwrap();
        drop(held);
        installed_again(&home, true).unwrap();
    }
}

#[test]
fn a_source_that_is_back_only_after_the_settling_stays_with_its_move() {
    for records in [false, true] {
        let home = Home::new();
        home.fill(&home.base.cache);
        let (a, _, aside) = out_of_sight(&home);
        let source = a.join(JAVA_FOLDER);
        let what = Removal {
            downloads: true,
            records,
        };
        let back = |next: &Path| {
            if next == source && aside.exists() {
                std::fs::rename(&aside, &source).unwrap();
            }
        };
        assert!(!remove_with(&home.base, what, || {}, back).unwrap());
        assert!(is_full(&source), "{records}");
        // With the records, what comes after it settles the move.
        assert_eq!(open_move(&home), !records);
        assert!(!home.base.cache.exists());
        installed_again(&home, records).unwrap();
    }
}

/// `places.json`, open in another program that lets no one replace it.
fn hold_places(home: &Home) -> File {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(file_of(&home.base.app))
        .unwrap()
}

#[test]
fn while_the_places_cannot_be_written_only_the_ends_of_a_move_stay() {
    let all = Removal {
        downloads: true,
        records: true,
    };
    for (done, midway) in [(false, false), (true, false), (false, true)] {
        let home = Home::new();
        home.fill(&home.base.cache);
        let (a, to, aside) = out_of_sight(&home);
        let end = if done { to } else { a.join(JAVA_FOLDER) };
        let mut held = None;
        let mut hold = || {
            std::fs::rename(&aside, &end).unwrap();
            held = Some(hold_places(&home));
        };
        // From the start, or once the first downloads are gone.
        let whole = if midway {
            let agent = home.base.app.join("agent");
            let at_agent = |next: &Path| {
                if next == agent {
                    hold();
                }
            };
            remove_with(&home.base, all, || {}, at_agent)
        } else {
            hold();
            remove(&home.base, all)
        };
        assert!(!whole.unwrap(), "{done} {midway}");
        assert!(!home.base.cache.exists());
        assert!(is_full(&end) && open_move(&home), "{done} {midway}");
        drop(held);
        assert!(remove(&home.base, all).unwrap());
        assert!(!end.exists() && !home.base.state.exists());
    }
}

#[test]
fn without_an_open_move_a_removal_needs_not_write_the_places() {
    let home = Home::new();
    home.fill(&home.base.java);
    let first = home.place("first");
    change(&home.base, Kind::Java, &first).unwrap();
    let held = hold_places(&home);
    assert!(remove(&home.base, DOWNLOADS).unwrap());
    assert!(!first.join("java").exists());
    drop(held);
    installed_again(&home, false).unwrap();
}

/// The backups of a server, however they came to lie in a folder of the app:
/// the worlds in them are in no other place.
#[test]
fn the_home_of_backups_in_a_folder_of_the_app_keeps_it_there() {
    for mark in ["Backup.json", "auto/lists/1-1.json", "auto/pieces/0a/0a"] {
        let home = Home::new();
        let (first, second) = (home.place("first"), home.place("second"));
        change(&home.base, Kind::Cache, &first).unwrap();
        let mark = first.join("cache").join("oak").join(mark);
        std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
        std::fs::write(&mark, "a backup").unwrap();

        let downloads = Removal {
            downloads: true,
            records: false,
        };
        let result = remove(&home.base, downloads);
        assert!(matches!(result, Err(Error::HoldsBackups(_))), "{result:?}");
        let result = change(&home.base, Kind::Cache, &second);
        assert!(matches!(result, Err(Error::HoldsBackups(_))), "{result:?}");
        assert_eq!(std::fs::read(&mark).unwrap(), b"a backup");
        assert_eq!(home.paths().chosen(Kind::Cache), Some(first.as_path()));
    }
}

/// What was asked before can be otherwise by the time the folder is taken.
#[test]
fn no_folder_of_the_app_is_moved_into_a_backup_folder_chosen_meanwhile() {
    let home = Home::new();
    let place = home.place("d");
    let plans = crate::plans::PlanStore::open(&home.base);
    let planned = plans.change("a", |plans| {
        plans.backup.dir = Some(place.clone());
        Ok(())
    });
    planned.unwrap();
    for (kind, spot) in [(Kind::Cache, Spot::Cache), (Kind::Java, Spot::Java)] {
        let result = change(&home.base, kind, &place);
        assert_eq!(refused(result), Refused::Nested(spot, Spot::Backups));
        assert_eq!(home.paths().chosen(kind), None);
    }
    assert_eq!(std::fs::read_dir(&place).unwrap().count(), 0);
}

/// What a restore that was cut off has put aside is found again only by its
/// record: without it the server does not start, and the world is not put back.
#[test]
fn the_records_stay_while_a_restore_is_unfinished() {
    let home = Home::new();
    home.fill(&home.base.java);
    let record = home.base.state.join("restoring").join("a.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, "{}").unwrap();
    // Its folder is away, and may come back.
    let list = r#"[{"id": "a", "dir": "C:/none/a"}]"#;
    std::fs::write(home.base.state.join("servers.json"), list).unwrap();
    let records = |downloads: bool| Removal {
        downloads,
        records: true,
    };
    let unfinished = |result: Result<()>| {
        assert!(
            matches!(&result, Err(Error::RestoreUnfinished(id)) if id == "a"),
            "{result:?}"
        );
    };
    for downloads in [false, true] {
        unfinished(check_removal(&home.base, records(downloads)));
        unfinished(remove(&home.base, records(downloads)).map(drop));
    }
    assert!(record.is_file());
    assert!(home.base.state.join("servers.json").is_file());
    assert!(is_full(&home.base.java));

    // What was downloaded can go all the same, and all of it once that is done.
    let downloads = Removal {
        downloads: true,
        records: false,
    };
    assert!(remove(&home.base, downloads).unwrap());
    assert!(record.is_file());
    std::fs::remove_file(&record).unwrap();
    assert!(remove(&home.base, records(true)).unwrap());
    assert!(!home.base.state.exists());
}

/// The record of a server that was taken off the list, whose folder was gone,
/// stays in case that comes back, and is in nobody's way.
#[test]
fn a_record_of_a_server_that_is_neither_listed_nor_there_does_not_count() {
    let home = Home::new();
    let store = Store::open(&home.base).unwrap();
    let dir = home.base.servers.join("a");
    let config = crate::store::tests::config("a");
    store.add(&dir, &config).unwrap();
    let record = home.base.state.join("restoring").join("a.json");
    let list = home.base.state.join("content").join("a.next.json");
    for file in [&record, &list] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "{}").unwrap();
    }
    let away = home.base.servers.with_file_name("away");
    std::fs::rename(&dir, &away).unwrap();
    let records = Removal {
        downloads: false,
        records: true,
    };
    assert!(check_removal(&home.base, records).is_err(), "it is listed");
    store.forget("a").unwrap();
    assert!(record.is_file() && list.is_file());
    // Its folder is back, and nobody has listed it yet.
    std::fs::rename(&away, &dir).unwrap();
    assert!(check_removal(&home.base, records).is_err(), "it is there");
    std::fs::rename(&dir, &away).unwrap();
    check_removal(&home.base, records).unwrap();
}

/// Whether a restore is unfinished is not known while its records cannot be
/// listed: then they stay, as they do for one that is.
#[test]
fn the_records_stay_while_they_cannot_be_listed() {
    let home = Home::new();
    // Something else of that name: what is in it cannot be asked.
    let folder = home.base.state.join("restoring");
    std::fs::create_dir_all(&home.base.state).unwrap();
    std::fs::write(&folder, "").unwrap();
    std::fs::write(home.base.state.join("servers.json"), "[]").unwrap();
    let records = Removal {
        downloads: false,
        records: true,
    };
    let unfinished = |result: Result<()>| {
        assert!(
            matches!(&result, Err(Error::RestoreUnfinished(_))),
            "{result:?}"
        );
    };
    unfinished(check_removal(&home.base, records));
    unfinished(remove(&home.base, records).map(drop));
    assert!(home.base.state.join("servers.json").is_file());

    // Without the folder there is none.
    std::fs::remove_file(&folder).unwrap();
    assert!(remove(&home.base, records).unwrap());
    assert!(!home.base.state.exists());
}

#[test]
fn java_and_the_cache_say_that_rights_are_needed_before_anything_is_moved() {
    let mut home = Home::new();
    let drive = testing::stand_in(home.root.path(), &mut home.base);
    let programs = drive.join("Program Files");
    home.base.protected.locked.push(programs.clone());
    home.fill(&home.base.java);
    let before = home.spots();
    let wanting = |kind, parent: &Path| {
        let mut wanted = before.clone();
        match kind {
            Kind::Java => wanted.java = parent.to_path_buf(),
            Kind::Cache => wanted.cache = parent.to_path_buf(),
        }
        check(&home.base, &before, &wanted)
    };
    let _locked = Locked::new(&drive);

    for parent in [drive.join("oli"), programs.join("oli"), drive.join("empty")] {
        for (kind, what) in [(Kind::Java, Use::Java), (Kind::Cache, Use::Cache)] {
            for told in [wanting(kind, &parent), change(&home.base, kind, &parent)] {
                assert!(
                    matches!(
                        &told,
                        Err(Error::NeedsRights { folder, what: of })
                            if *folder == parent && *of == what
                    ),
                    "{told:?}"
                );
            }
        }
    }
    for (parent, why) in [
        (programs.join("Other"), Never::OthersFiles),
        (drive.join(r"empty\deeper"), Never::Deeper),
    ] {
        for told in [
            wanting(Kind::Java, &parent),
            change(&home.base, Kind::Java, &parent),
        ] {
            assert!(
                matches!(told, Err(Error::NoRights(told)) if told == why),
                "{told:?}"
            );
        }
    }
    // The folder of the programs itself stays what it was.
    assert_eq!(
        refused(wanting(Kind::Java, &programs)),
        Refused::Locked(Spot::Java)
    );
    // Nothing was moved and nothing made.
    assert!(is_full(&home.base.java));
    assert_eq!(home.spots(), before);
    assert!(!drive.join("oli").exists() && !programs.join("oli").exists());
}

#[test]
fn a_folder_among_the_programs_that_the_user_can_write_to_takes_java() {
    let mut home = Home::new();
    let drive = testing::stand_in(home.root.path(), &mut home.base);
    let programs = drive.join("Program Files");
    let data = drive.join("ProgramData");
    home.base
        .protected
        .locked
        .extend([programs.clone(), data.clone()]);
    let before = home.spots();
    let wanting = |parent: PathBuf| {
        let wanted = Spots {
            java: parent,
            ..before.clone()
        };
        check(&home.base, &before, &wanted)
    };
    // As it is once the user has been given it.
    wanting(programs.join("empty")).unwrap();
    assert_eq!(
        refused(wanting(data.join("x"))),
        Refused::Locked(Spot::Java)
    );
}

#[test]
fn a_new_folder_right_below_a_drive_takes_java_and_is_for_this_user_alone() {
    let mut home = Home::new();
    let drive = testing::stand_in(home.root.path(), &mut home.base);
    home.fill(&home.base.java);
    let before = home.spots();
    let wanting = |parent: PathBuf| {
        let wanted = Spots {
            java: parent,
            ..before.clone()
        };
        check(&home.base, &before, &wanted)
    };
    // The top of a drive takes folders from a user, but no files.
    let _locked = Locked::to(&drive, "(RX,AD)");
    let parent = drive.join("oli");

    wanting(parent.clone()).unwrap();
    change(&home.base, Kind::Java, &parent).unwrap();

    assert!(is_as_new(&parent));
    assert!(is_full(&home.paths().java));
    // The drive itself is refused as it was.
    assert_eq!(refused(wanting(drive.clone())), Refused::Locked(Spot::Java));
}

/// As when the installer runs again after a removal took the empty folder.
#[test]
fn a_chosen_folder_that_went_is_made_again_for_this_user_alone() {
    let mut home = Home::new();
    let drive = testing::stand_in(home.root.path(), &mut home.base);
    let parent = drive.join("oli");
    let wanted = Spots {
        java: parent.clone(),
        ..home.spots()
    };
    take(&home.base, None, &wanted).unwrap();
    std::fs::remove_dir_all(&parent).unwrap();

    take(&home.base, None, &wanted).unwrap();

    assert!(is_as_new(&parent), "{}", access_of(&parent));
}

#[test]
fn a_folder_of_another_program_among_the_programs_is_not_taken() {
    let mut home = Home::new();
    let drive = testing::stand_in(home.root.path(), &mut home.base);
    let programs = drive.join("Program Files");
    home.base.protected.locked.push(programs.clone());
    let before = home.spots();
    let wanting = |parent: PathBuf| {
        let wanted = Spots {
            java: parent,
            ..before.clone()
        };
        check(&home.base, &before, &wanted)
    };
    // All of it can be written to.
    assert_eq!(
        refused(wanting(programs.join("Other"))),
        Refused::Locked(Spot::Java)
    );
    // Nothing there, or a folder of the app's already.
    wanting(programs.join("new")).unwrap();
    std::fs::create_dir(programs.join("held")).unwrap();
    std::fs::create_dir(programs.join("held").join(CACHE_FOLDER)).unwrap();
    std::fs::write(programs.join("held").join("more.txt"), "more").unwrap();
    wanting(programs.join("held")).unwrap();
}

/// A stand-in drive with what Windows uses on it, as the folders of Windows are
/// named to the checks.
fn a_pc(home: &mut Home) -> PathBuf {
    let drive = testing::stand_in(home.root.path(), &mut home.base);
    home.base
        .protected
        .locked
        .extend(["Windows", "Program Files", "ProgramData"].map(|name| drive.join(name)));
    drive
}

/// What the installer asks about the one folder `one`, before an installation.
fn setup_of(home: &Home, one: &Path) -> (Spots, Spots) {
    let present = Spots {
        program: Some(PathBuf::new()),
        ..home.spots()
    };
    (present, in_one_folder(one, "oli server manager").unwrap())
}

fn setup_check(home: &Home, one: &Path) -> Result<()> {
    let (present, wanted) = setup_of(home, one);
    check(&home.base, &present, &wanted)
}

/// The program as the installer lays it into the one folder.
fn lay_program(one: &Path) {
    std::fs::create_dir_all(one.join("app")).unwrap();
    std::fs::write(one.join("app").join(crate::update::EXE), "the app").unwrap();
}

#[test]
fn the_one_folder_of_the_installer_says_that_rights_are_needed() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let programs = drive.join("Program Files");
    let _locked = Locked::new(&drive);
    // Missing or empty, right among the programs or right on the drive.
    for one in [
        programs.join("oli"),
        programs.join("empty"),
        drive.join("oli"),
        drive.join("empty"),
    ] {
        let told = setup_check(&home, &one);
        assert!(
            matches!(
                &told,
                Err(Error::NeedsRights { folder, what: Use::Program }) if *folder == one
            ),
            "{told:?}"
        );
    }
    assert!(!programs.join("oli").exists() && !drive.join("oli").exists());
}

#[test]
fn the_one_folder_that_is_given_takes_every_place_also_a_second_time() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let one = drive.join("Program Files").join("oli");
    std::fs::create_dir(&one).unwrap();
    // As the run with rights leaves it: the user may change what is in the folder
    // and nothing above it.
    let _locked = Locked::new(&drive);
    let _given = Locked::to(&one, "(OI)(CI)M");

    setup_check(&home, &one).unwrap();
    let (_, wanted) = setup_of(&home, &one);
    take(&home.base, None, &wanted).unwrap();
    let paths = home.paths();
    paths.present().unwrap();
    assert_eq!(paths.java, one.join("java"));
    assert_eq!(paths.cache, one.join("cache").join("cache"));
    let settings = Store::open(&paths).unwrap().settings();
    assert_eq!(settings.servers_dir, one.join("servers"));

    // Installed again over it, with the registration lost: the program and the
    // folders of the app are there by now.
    lay_program(&one);
    std::fs::create_dir(one.join("servers")).unwrap();
    setup_check(&home, &one).unwrap();
    take(&home.base, None, &wanted).unwrap();

    // And where the app is asked to keep Java there again, after it was elsewhere.
    change(&home.base, Kind::Java, &home.place("java")).unwrap();
    change(&home.base, Kind::Cache, &home.place("cache")).unwrap();
    let before = home.spots();
    let back = Spots {
        java: one.clone(),
        cache: one.clone(),
        ..before.clone()
    };
    check(&home.base, &before, &back).unwrap();
}

#[test]
fn what_stays_after_a_removal_does_not_keep_the_app_from_coming_back() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let one = drive.join("Program Files").join("oli");
    // The worlds of the user, in the folder the app made for them.
    std::fs::create_dir_all(one.join("servers").join("oak").join("world")).unwrap();
    let _locked = Locked::new(&drive);
    let _given = Locked::to(&one, "(OI)(CI)M");

    setup_check(&home, &one).unwrap();
    let (_, wanted) = setup_of(&home, &one);
    take(&home.base, None, &wanted).unwrap();
    assert!(one.join("servers").join("oak").join("world").is_dir());
}

#[test]
fn a_folder_of_another_program_is_not_taken_for_the_one_folder() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let programs = drive.join("Program Files");
    // One with names like the app's own and something else in it, one with a
    // program of its own in `app`, and a link.
    std::fs::create_dir_all(programs.join("mixed").join("servers")).unwrap();
    std::fs::write(programs.join("mixed").join("theirs.txt"), "theirs").unwrap();
    std::fs::create_dir_all(programs.join("theirs").join("app")).unwrap();
    std::fs::write(programs.join(r"theirs\app\theirs.exe"), "theirs").unwrap();
    crate::install::private::tests::junction(&programs.join("linked"), &drive.join("empty"));
    let others = [
        programs.join("Other"),
        programs.join("mixed"),
        programs.join("theirs"),
    ];
    let deeper = programs.join("Other").join("oli");
    // All of it can be written to, as by an administrator.
    for one in others.iter().chain([&deeper, &programs.join("linked")]) {
        assert_eq!(
            refused(setup_check(&home, one)),
            Refused::Locked(Spot::Program),
            "{}",
            one.display()
        );
    }
    let _locked = Locked::new(&drive);
    let filled = others.iter().map(|one| (one, Never::OthersFiles));
    for (one, why) in filled.chain([(&deeper, Never::Deeper)]) {
        let told = setup_check(&home, one);
        assert!(
            matches!(told, Err(Error::NoRights(told)) if told == why),
            "{}: {told:?}",
            one.display()
        );
    }
}

/// Setup without windows shows no page that checks before: what writes checks the
/// same, also of the program.
#[test]
fn a_fresh_setup_that_only_writes_refuses_what_the_page_refuses() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let programs = drive.join("Program Files");
    let elsewhere = home.place("data").join("new");
    // All of it can be written to, as by an administrator.
    for one in [
        programs.join("Other").join("oli"),
        programs.join("Other"),
        drive.join(r"ProgramData\oli"),
    ] {
        let (present, mut wanted) = setup_of(&home, &one);
        // Only the program is to go there.
        wanted.servers = elsewhere.join("servers");
        wanted.java.clone_from(&elsewhere);
        wanted.cache.clone_from(&elsewhere);
        let page = refused(check(&home.base, &present, &wanted));
        assert_eq!(page, Refused::Locked(Spot::Program));
        assert_eq!(refused(take(&home.base, None, &wanted)), page);
        // Nothing was made or written by that.
        assert!(!one.join("app").exists() && !elsewhere.exists());

        // An installation that is there already is not refused for where it is.
        let before = wanted.program.as_deref();
        take(&home.base, before, &wanted).unwrap();
        change(&home.base, Kind::Java, &home.base.app).unwrap();
        change(&home.base, Kind::Cache, &home.base.app).unwrap();
        std::fs::remove_dir_all(&elsewhere).unwrap();
        std::fs::remove_file(home.base.state.join("settings.json")).unwrap();
    }
}

#[test]
fn a_one_folder_that_is_windows_own_is_never_given() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    // What is Windows' own is named although it can be written to, and nothing is
    // tried there; the rest of what can be written to stays refused as it was.
    for one in [drive.join(r"Windows\oli"), drive.join("Program Files")] {
        let told = setup_check(&home, &one);
        assert!(
            matches!(told, Err(Error::NoRights(Never::System))),
            "{}: {told:?}",
            one.display()
        );
    }
    assert_eq!(
        refused(setup_check(&home, &drive.join(r"ProgramData\oli"))),
        Refused::Locked(Spot::Program)
    );
    let _locked = Locked::new(&drive);
    for (one, why) in [
        (drive.join(r"Windows\oli"), Never::System),
        (drive.join(r"ProgramData\oli"), Never::Deeper),
        (drive.join(r"Users\me\oli"), Never::Deeper),
    ] {
        let told = setup_check(&home, &one);
        assert!(
            matches!(told, Err(Error::NoRights(told)) if told == why),
            "{}: {told:?}",
            one.display()
        );
    }
}

#[test]
fn a_new_one_folder_right_below_a_drive_is_for_this_user_alone() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let elsewhere = home.place("downloads");
    // The top of a drive takes folders from a user, but no files.
    let _locked = Locked::to(&drive, "(RX,AD)");
    let one = drive.join("oli");
    let (present, mut wanted) = setup_of(&home, &one);
    // Nothing else of the app is to be in it, so only the program brings it.
    wanted.java.clone_from(&elsewhere);
    wanted.cache.clone_from(&elsewhere);

    check(&home.base, &present, &wanted).unwrap();
    take(&home.base, None, &wanted).unwrap();

    assert!(is_as_new(&one), "{}", access_of(&one));
}

#[test]
fn others_may_only_read_the_folder_of_the_program_wherever_it_is_made() {
    let home = Home::new();
    let theirs = home.place("games");
    // There already, and new, as the installer adds the name of the app.
    let there = theirs.join("there");
    folder_for_all(&there);
    let before = access_of(&there);
    let above = theirs.join("above");
    folder_for_all(&above);
    for one in [there.clone(), above.join("oli")] {
        let (_, wanted) = setup_of(&home, &one);
        take(&home.base, None, &wanted).unwrap();
        let app = one.join("app");
        assert!(others_only_read(&app), "{}", access_of(&app));
        // Over what is there nothing is changed, and it is no hindrance.
        take(&home.base, None, &wanted).unwrap();
        assert!(others_only_read(&app), "{}", access_of(&app));
    }
    assert_eq!(access_of(&there), before);
    assert!(others_only_read(&above.join("oli")));
}

#[test]
fn an_empty_folder_for_the_program_is_made_anew_before_the_program_is_laid_into_it() {
    let mut home = Home::new();
    home.base.alone = true;
    let one = home.place("games").join("oli");
    folder_for_all(&one);
    let app = one.join("app");
    let (_, wanted) = setup_of(&home, &one);

    // Somebody was there first.
    folder_for_all(&app);
    take(&home.base, None, &wanted).unwrap();
    assert!(others_only_read(&app), "{}", access_of(&app));

    // As a link to where they can change it. What it leads to stays.
    std::fs::remove_dir(&app).unwrap();
    let elsewhere = home.place("elsewhere");
    junction(&app, &elsewhere);
    take(&home.base, None, &wanted).unwrap();
    assert!(others_only_read(&app), "{}", access_of(&app));
    assert!(elsewhere.is_dir());

    // An installation that is there stays as it is.
    std::fs::remove_dir(&app).unwrap();
    folder_for_all(&app);
    lay_program(&one);
    let before = access_of(&app);
    take(&home.base, None, &wanted).unwrap();
    assert_eq!(access_of(&app), before);
}

#[test]
fn nothing_is_installed_into_a_folder_another_account_made() {
    let mut home = Home::new();
    let one = home.place("oli");
    let (present, wanted) = setup_of(&home, &one);
    std::fs::create_dir(one.join("app")).unwrap();
    std::fs::write(one.join("app").join("theirs.dll"), "theirs").unwrap();
    for theirs in [one.clone(), one.join("app")] {
        home.base.of_another = Some(theirs);
        for told in [
            check(&home.base, &present, &wanted),
            take(&home.base, None, &wanted),
        ] {
            assert_eq!(refused(told), Refused::Locked(Spot::Program));
        }
    }
    // Over an installation nobody is asked whose it is.
    lay_program(&one);
    check(&home.base, &present, &wanted).unwrap();
}

/// What the run with rights leaves the user with is enough for what comes after:
/// the folder above lets nothing of the user's be changed.
#[test]
fn in_a_folder_that_was_given_the_app_is_updated_and_the_folder_removed() {
    use crate::update::{Places, Release};

    let temp = tempfile::tempdir().unwrap();
    let drive = testing::drive(temp.path());
    let one = drive.join("Program Files").join("oli");
    lay_program(&one);
    let _locked = Locked::new(&drive);
    let _given = Locked::to(&one, "(OI)(CI)M");

    let app = one.join("app");
    let places = Places::of(&app.join(crate::update::EXE));
    let mut new = app.join(crate::update::EXE).into_os_string();
    new.push(".update-new");
    std::fs::write(new, "newer").unwrap();
    let release = Release::made_up("9.0.0".parse().unwrap(), b"newer");
    places.swap(&release).unwrap();
    assert_eq!(std::fs::read(places.exe()).unwrap(), b"newer");
    assert!(places.clean_old());

    std::fs::remove_file(places.exe()).unwrap();
    std::fs::remove_dir(&app).unwrap();
    std::fs::remove_dir(&one).unwrap();
    assert!(!one.exists());
    // What the folder above lets the user do is nothing.
    assert!(std::fs::create_dir(&one).is_err());
}

/// The records stay, so nothing but the program counts as new: the one folder is
/// gone all the same and has to be given again.
#[test]
fn installed_again_after_a_removal_the_one_folder_takes_rights_again() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let one = drive.join("Program Files").join("oli");
    let (_, wanted) = setup_of(&home, &one);
    take(&home.base, None, &wanted).unwrap();
    let downloads = Removal {
        downloads: true,
        records: false,
    };
    assert!(remove(&home.base, downloads).unwrap());
    std::fs::remove_dir_all(&one).unwrap();
    let _locked = Locked::new(&drive);

    let (present, wanted) = setup_of(&home, &one);
    assert_eq!(
        (&present.servers, &present.java, &present.cache),
        (&wanted.servers, &wanted.java, &wanted.cache)
    );
    let told = check(&home.base, &present, &wanted);
    assert!(
        matches!(
            &told,
            Err(Error::NeedsRights { folder, what: Use::Program }) if *folder == one
        ),
        "{told:?}"
    );
}

#[test]
fn a_denied_program_folder_is_refused_also_where_no_other_place_is_new() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let other = drive.join("Program Files").join("Other");
    let _locked = Locked::new(&drive);
    let present = Spots {
        program: Some(PathBuf::new()),
        ..home.spots()
    };
    let wanted = Spots {
        program: Some(other.join("app")),
        ..present.clone()
    };
    let told = check(&home.base, &present, &wanted);
    assert!(
        matches!(told, Err(Error::NoRights(Never::OthersFiles))),
        "{told:?}"
    );
}

/// Only the folder right among the programs is given, so what lies deeper is
/// refused before anyone is asked, not after.
#[test]
fn a_one_folder_deeper_among_the_programs_is_refused_before_rights_are_asked_for() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let programs = drive.join("Program Files");
    let one = programs.join(r"oli\games");
    std::fs::create_dir(programs.join("oli")).unwrap();
    {
        let _locked = Locked::new(&drive);
        let _given = Locked::to(&programs.join("oli"), "(OI)(CI)M");
        // As after a prompt had been agreed to: still not taken.
        assert_eq!(
            refused(setup_check(&home, &one)),
            Refused::Locked(Spot::Program)
        );
    }
    std::fs::remove_dir(programs.join("oli")).unwrap();
    let _locked = Locked::new(&drive);
    let told = setup_check(&home, &one);
    assert!(
        matches!(told, Err(Error::NoRights(Never::Deeper))),
        "{told:?}"
    );
}

/// Right below a drive the upper one of two folders is given, and the one below
/// it is made in it: asked for before, taken afterwards.
#[test]
fn a_one_folder_two_levels_below_a_drive_takes_rights_and_then_is_taken() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let one = drive.join(r"oli\games");
    std::fs::create_dir(drive.join("oli")).unwrap();
    {
        let _locked = Locked::new(&drive);
        let _given = Locked::to(&drive.join("oli"), "(OI)(CI)M");
        setup_check(&home, &one).unwrap();
    }
    std::fs::remove_dir(drive.join("oli")).unwrap();
    let _locked = Locked::new(&drive);
    let told = setup_check(&home, &one);
    assert!(
        matches!(&told, Err(Error::NeedsRights { folder, .. }) if *folder == one),
        "{told:?}"
    );
}

/// The installer has Windows asked for the one folder alone, and not before all
/// else will do.
#[test]
fn what_another_folder_takes_rights_for_is_refused_and_nothing_is_asked() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let programs = drive.join("Program Files");
    let writable = home.place("one");
    let _locked = Locked::new(&drive);
    for one in [programs.join("oli"), writable] {
        let (present, mut wanted) = setup_of(&home, &one);
        wanted.java = drive.join("empty");
        let told = check(&home.base, &present, &wanted);
        assert!(
            matches!(&told, Err(Error::BadPlace(Refused::Locked(Spot::Java)))),
            "{}: {told:?}",
            one.display()
        );
        // What is never given keeps its own words.
        wanted.java = programs.join("Other").join("java");
        let told = check(&home.base, &present, &wanted);
        assert!(
            matches!(told, Err(Error::NoRights(Never::Deeper))),
            "{told:?}"
        );
    }
}

#[test]
fn a_refused_place_elsewhere_is_not_told_with_what_is_wrong_with_the_one_folder() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let _locked = Locked::new(&drive);
    // The one folder has another program's files, and is not among the protected.
    let (present, mut wanted) = setup_of(&home, &drive.join("brought"));
    wanted.java = drive.join("Windows");
    assert_eq!(
        refused(check(&home.base, &present, &wanted)),
        Refused::Locked(Spot::Java)
    );
}

#[test]
fn setup_with_administrator_rights_has_a_new_folder_among_the_programs_given() {
    let mut home = Home::new();
    let drive = a_pc(&mut home);
    let programs = drive.join("Program Files");
    home.base.elevation = Elevation::Elevated;
    // All of it can be written to, as by an administrator.
    for one in [programs.join("oli"), programs.join("empty")] {
        let told = setup_check(&home, &one);
        assert!(
            matches!(
                &told,
                Err(Error::NeedsRights { folder, what: Use::Program }) if *folder == one
            ),
            "{told:?}"
        );
    }
    let one = programs.join("oli");
    testing::give(&drive, &one);
    setup_check(&home, &one).unwrap();
    let (_, wanted) = setup_of(&home, &one);
    take(&home.base, None, &wanted).unwrap();
    // Theirs by name, whoever makes them.
    assert!(is_as_new(&one.join("java")));
    assert!(is_as_new(&one.join("cache")));
    setup_check(&home, &one).unwrap();

    // An installation that is there, and a folder right below a drive.
    lay_program(&programs.join("held"));
    setup_check(&home, &programs.join("held")).unwrap();
    setup_check(&home, &drive.join("oli")).unwrap();

    // Who is logged on would not be who the folder is for.
    home.base.elevation = Elevation::ByAnother;
    let told = setup_check(&home, &programs.join("new"));
    assert!(matches!(told, Err(Error::RightsNotTaken)), "{told:?}");

    home.base.elevation = Elevation::AsUsual;
    setup_check(&home, &programs.join("new")).unwrap();
}

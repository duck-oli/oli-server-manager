//! What is remembered for each server: its backup settings and its schedules.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use mcsm_core::Error;
use mcsm_core::paths::Paths;
use mcsm_core::plans::{
    AUTO_BACKUP, BackupPlan, BadSchedule, Days, LastRun, PlanStore, Plans, Power, RunResult,
    Schedule, Step, TimeOfDay, When,
};
use tempfile::TempDir;

struct World {
    dir: TempDir,
    paths: Paths,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        World { dir, paths }
    }

    fn store(&self) -> PlanStore {
        PlanStore::open(&self.paths)
    }

    fn file(&self, id: &str) -> PathBuf {
        self.paths.state.join("plans").join(format!("{id}.json"))
    }
}

fn schedule(id: &str) -> Schedule {
    Schedule {
        id: id.to_string(),
        name: "매일 다시 시작".to_string(),
        on: true,
        when: When::Daily {
            at: TimeOfDay { hour: 6, minute: 0 },
        },
        steps: vec![
            Step::Say {
                text: "5분 뒤 서버를 다시 시작합니다".to_string(),
            },
            Step::Wait { seconds: 300 },
            Step::Power {
                action: Power::Restart,
            },
        ],
        only_running: true,
        last: None,
    }
}

fn add(store: &PlanStore, id: &str, one: Schedule) -> mcsm_core::Result<Plans> {
    store.change(id, |plans| {
        plans.schedules.push(one);
        Ok(())
    })
}

#[test]
fn a_server_without_a_file_has_nothing_switched_on() {
    let world = World::new();
    let plans = world.store().get("a").unwrap();
    assert_eq!(plans, Plans::default());
    assert_eq!(plans.auto_backup(), None);
    assert!(plans.schedules.is_empty());
    assert_eq!(
        plans.backup,
        BackupPlan {
            dir: None,
            on_stop: false,
            keep_days: Some(14),
            limit_gb: Some(20),
        }
    );
    // Looking makes no file.
    assert!(!world.file("a").exists());
}

#[test]
fn a_new_server_is_backed_up_every_three_hours_and_when_it_stops() {
    let plans = Plans::for_new_server();
    let auto = plans.auto_backup().unwrap();
    assert_eq!(auto.id, AUTO_BACKUP);
    assert_eq!(auto.name, "자동 백업");
    assert_eq!(auto.when, When::Every { minutes: 180 });
    assert!(auto.on);
    assert!(auto.only_running);
    assert_eq!(auto.steps, [Step::Backup]);
    assert_eq!(auto.last, None);
    auto.check().unwrap();
    assert!(plans.backup.on_stop);
    assert_eq!(plans.backup.dir, None);
    assert_eq!(plans.backup.keep_days, Some(14));
    assert_eq!(plans.backup.limit_gb, Some(20));
}

#[test]
fn plans_survive_a_restart_and_are_not_in_the_server_folder() {
    let world = World::new();
    let mut run = schedule("s1");
    run.last = Some(LastRun {
        at: UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        result: RunResult::Failed {
            step: 2,
            kind: "io".to_string(),
        },
    });
    let every_kind = [
        When::Every { minutes: 15 },
        When::Weekly {
            days: Days(0b101),
            at: TimeOfDay {
                hour: 23,
                minute: 59,
            },
        },
        When::Monthly {
            day: 31,
            at: TimeOfDay { hour: 0, minute: 0 },
        },
    ];
    let written = world
        .store()
        .change("a", |plans| {
            plans.backup.dir = Some(PathBuf::from(r"E:\backups\a"));
            plans.backup.keep_days = None;
            plans.backup.limit_gb = None;
            plans.schedules.push(run.clone());
            for (at, when) in every_kind.into_iter().enumerate() {
                let mut other = schedule(&format!("k{at}"));
                other.when = when;
                other.steps = vec![
                    Step::Command {
                        text: "list".to_string(),
                    },
                    Step::Backup,
                ];
                plans.schedules.push(other);
            }
            Ok(())
        })
        .unwrap();

    assert_eq!(world.store().get("a").unwrap(), written);
    // Only in the app's own folder, in a file of the server's id.
    assert!(world.file("a").is_file());
    let text = fs::read_to_string(world.file("a")).unwrap();
    // As seconds since 1970.
    assert!(text.contains("1800000000"), "{text}");
    assert!(!world.dir.path().join("home").exists());
}

#[test]
fn an_unreadable_file_is_an_error_and_is_never_overwritten() {
    let world = World::new();
    let store = world.store();
    fs::create_dir_all(world.file("a").parent().unwrap()).unwrap();
    fs::write(world.file("a"), "{").unwrap();

    assert!(matches!(store.get("a"), Err(Error::Json { .. })));
    let mut asked = false;
    let changed = store.change("a", |plans| {
        asked = true;
        *plans = Plans::for_new_server();
        Ok(())
    });
    assert!(matches!(changed, Err(Error::Json { .. })));
    assert!(!asked);
    assert_eq!(fs::read(world.file("a")).unwrap(), b"{");
}

#[test]
fn a_change_that_fails_writes_nothing() {
    let world = World::new();
    let store = world.store();
    let changed = store.change("a", |plans| {
        plans.backup.on_stop = true;
        Err(Error::Cancelled)
    });
    assert!(matches!(changed, Err(Error::Cancelled)));
    assert!(!world.file("a").exists());
    assert_eq!(store.get("a").unwrap(), Plans::default());
}

#[test]
fn an_id_that_is_a_path_is_refused() {
    let world = World::new();
    let store = world.store();
    for id in ["..\\x", "a/b", "", "con", "..", "C:x"] {
        assert!(matches!(store.get(id), Err(Error::BadName(_))), "{id:?}");
        let changed = store.change(id, |plans| {
            plans.backup.on_stop = true;
            Ok(())
        });
        assert!(matches!(changed, Err(Error::BadName(_))), "{id:?}");
    }
    assert!(!world.paths.state.exists());
}

#[test]
fn two_changes_at_once_are_both_kept() {
    let world = World::new();
    let store = Arc::new(world.store());
    let threads: Vec<_> = (0..8)
        .map(|number| {
            let store = store.clone();
            std::thread::spawn(move || {
                add(&store, "a", schedule(&format!("s{number}"))).unwrap();
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(store.get("a").unwrap().schedules.len(), 8);
    assert_eq!(world.store().get("a").unwrap().schedules.len(), 8);
}

#[test]
fn a_change_is_told_to_those_who_watch() {
    let world = World::new();
    let store = world.store();
    let mut watched = store.changed();
    assert!(!watched.has_changed().unwrap());
    add(&store, "a", schedule("s")).unwrap();
    assert!(watched.has_changed().unwrap());
    watched.mark_unchanged();
    // Nothing is different, so there is nothing to read again.
    store.change("a", |_| Ok(())).unwrap();
    assert!(!watched.has_changed().unwrap());
}

#[test]
fn a_schedule_is_checked() {
    let refused = |one: &Schedule| match one.check() {
        Err(Error::BadSchedule(why)) => Some(why),
        Ok(()) => None,
        Err(other) => panic!("{other}"),
    };
    let with = |edit: &dyn Fn(&mut Schedule)| {
        let mut one = schedule("s");
        edit(&mut one);
        refused(&one)
    };
    let step = |step: Step| with(&|one| one.steps = vec![step.clone()]);
    let when = |when: When| with(&|one| one.when = when);
    let at = |hour, minute| TimeOfDay { hour, minute };

    assert_eq!(refused(&schedule("s")), None);

    for name in ["", "   ", "a\nb", &"가".repeat(65)] {
        assert_eq!(
            with(&|one| one.name = name.to_string()),
            Some(BadSchedule::Name),
            "{name:?}"
        );
    }
    assert_eq!(with(&|one| one.name = "가".repeat(64)), None);

    for minutes in [15, 30, 60, 180, 360, 720] {
        assert_eq!(when(When::Every { minutes }), None, "{minutes}");
    }
    for minutes in [0, 7, 14, 1440] {
        assert_eq!(
            when(When::Every { minutes }),
            Some(BadSchedule::Minutes),
            "{minutes}"
        );
    }

    assert_eq!(when(When::Daily { at: at(23, 59) }), None);
    assert_eq!(when(When::Daily { at: at(24, 0) }), Some(BadSchedule::Time));
    assert_eq!(when(When::Daily { at: at(0, 60) }), Some(BadSchedule::Time));
    let weekly = |days| When::Weekly {
        days: Days(days),
        at: at(6, 0),
    };
    assert_eq!(when(weekly(0b111_1111)), None);
    assert_eq!(when(weekly(0)), Some(BadSchedule::NoDays));
    // There is no eighth day.
    assert_eq!(when(weekly(0b1000_0000)), Some(BadSchedule::NoDays));
    assert_eq!(
        when(When::Weekly {
            days: Days(1),
            at: at(24, 0)
        }),
        Some(BadSchedule::Time)
    );
    let monthly = |day| When::Monthly { day, at: at(6, 0) };
    assert_eq!(when(monthly(1)), None);
    assert_eq!(when(monthly(31)), None);
    assert_eq!(when(monthly(0)), Some(BadSchedule::Day));
    assert_eq!(when(monthly(32)), Some(BadSchedule::Day));
    assert_eq!(
        when(When::Monthly {
            day: 1,
            at: at(6, 60)
        }),
        Some(BadSchedule::Time)
    );

    for text in ["", "  ", "say a\nop b", "say a\r", "\ta", &"가".repeat(257)] {
        let text = text.to_string();
        assert_eq!(
            step(Step::Command { text: text.clone() }),
            Some(BadSchedule::Text),
            "{text:?}"
        );
        assert_eq!(
            step(Step::Say { text: text.clone() }),
            Some(BadSchedule::Text),
            "{text:?}"
        );
    }
    assert_eq!(
        step(Step::Say {
            text: "가".repeat(256)
        }),
        None
    );

    assert_eq!(step(Step::Wait { seconds: 0 }), Some(BadSchedule::Wait));
    assert_eq!(step(Step::Wait { seconds: 1 }), None);
    assert_eq!(step(Step::Wait { seconds: 7200 }), None);
    assert_eq!(step(Step::Wait { seconds: 7201 }), Some(BadSchedule::Wait));

    assert_eq!(with(&|one| one.steps = vec![Step::Backup; 32]), None);
    assert_eq!(
        with(&|one| one.steps = vec![Step::Backup; 33]),
        Some(BadSchedule::TooMany)
    );
    for id in ["", "a b", "..", "한글", &"a".repeat(65)] {
        let bad = with(&|one| one.id = id.to_string());
        assert_eq!(bad, Some(BadSchedule::Id), "{id}");
    }
    assert_eq!(with(&|one| one.id = "aZ-9".repeat(16)), None);
    assert_eq!(with(&|one| one.steps.clear()), Some(BadSchedule::NoSteps));
    // One that is off may still be put together.
    assert_eq!(
        with(&|one| {
            one.steps.clear();
            one.on = false;
        }),
        None
    );
}

#[test]
fn a_change_that_would_not_pass_the_check_is_not_written() {
    let world = World::new();
    let store = world.store();
    for number in 0..32 {
        add(&store, "a", schedule(&format!("s{number}"))).unwrap();
    }
    let before = fs::read(world.file("a")).unwrap();

    assert!(matches!(
        add(&store, "a", schedule("one too many")),
        Err(Error::BadSchedule(BadSchedule::TooMany))
    ));
    let renamed = store.change("a", |plans| {
        plans.schedules[0].name.clear();
        Ok(())
    });
    assert!(matches!(
        renamed,
        Err(Error::BadSchedule(BadSchedule::Name))
    ));
    assert_eq!(fs::read(world.file("a")).unwrap(), before);
}

#[test]
fn a_record_that_would_not_pass_the_check_is_not_read() {
    let world = World::new();
    let store = world.store();
    add(&store, "a", schedule("s")).unwrap();
    // Parses, but the line break would make a second command.
    let text = fs::read_to_string(world.file("a")).unwrap();
    let text = text.replace("5분 뒤 서버를", "a\\nop b");
    fs::write(world.file("a"), &text).unwrap();

    assert!(matches!(store.get("a"), Err(Error::Json { .. })));
    let changed = store.change("a", |plans| {
        plans.schedules.clear();
        Ok(())
    });
    assert!(matches!(changed, Err(Error::Json { .. })));
    assert_eq!(fs::read_to_string(world.file("a")).unwrap(), text);
}

#[test]
fn the_automatic_backup_keeps_its_name_and_its_step() {
    let good = Plans::for_new_server().auto_backup().unwrap().clone();
    let mut renamed = good.clone();
    renamed.name = "other".to_string();
    let mut commanding = good.clone();
    commanding.steps = vec![Step::Command {
        text: "stop".to_string(),
    }];
    let mut longer = good.clone();
    longer.steps.push(Step::Backup);
    for one in [renamed, commanding, longer] {
        assert!(matches!(
            one.check(),
            Err(Error::BadSchedule(BadSchedule::Reserved))
        ));
        let mut plans = Plans {
            schedules: vec![one],
            ..Plans::default()
        };
        plans.set_auto_backup(Some(good.when));
        assert_eq!(plans.auto_backup(), Some(&good));
    }
}

#[test]
fn setting_the_interval_and_the_schedule_are_one_thing() {
    let mut plans = Plans::for_new_server();
    plans.schedules.insert(0, schedule("other"));
    plans.schedules[1].on = false;
    let last = Some(LastRun {
        at: UNIX_EPOCH,
        result: RunResult::Done,
    });
    plans.schedules[1].last = last.clone();

    plans.set_auto_backup(Some(When::Every { minutes: 60 }));
    let auto = plans.auto_backup().unwrap();
    assert_eq!(auto.when, When::Every { minutes: 60 });
    assert!(auto.on);
    assert_eq!(auto.last, last);
    assert_eq!(plans.schedules.len(), 2);

    plans.set_auto_backup(None);
    assert_eq!(plans.auto_backup(), None);
    assert_eq!(plans.schedules, [schedule("other")]);

    plans.set_auto_backup(Some(When::Every { minutes: 360 }));
    let auto = plans.auto_backup().unwrap();
    assert_eq!(auto.when, When::Every { minutes: 360 });
    assert_eq!(auto.steps, [Step::Backup]);
    assert_eq!(plans.schedules.len(), 2);
}

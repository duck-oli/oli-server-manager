use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::install::private::tests::{access_of, folder_with};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

struct State {
    _dir: tempfile::TempDir,
    state: PathBuf,
    friends: Friends,
}

impl State {
    fn new() -> State {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let friends = Friends::at(&state);
        State {
            _dir: dir,
            state,
            friends,
        }
    }

    fn file(&self) -> PathBuf {
        self.state.join("friends.json")
    }

    /// The same as the app finds it when it is started again.
    fn again(&self) -> Friends {
        Friends::at(&self.state)
    }
}

/// One moment for all of a test run, to the second. Close to the clock, by which
/// what is too old goes whenever anything is written.
fn now() -> SystemTime {
    static NOW: LazyLock<u64> = LazyLock::new(|| {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        since.unwrap().as_secs()
    });
    UNIX_EPOCH + Duration::from_secs(*NOW)
}

fn player(name: &str, number: u128) -> Account {
    Account {
        name: name.to_string(),
        uuid: Uuid::from_u128(number),
    }
}

fn names(friends: &Friends, server: &str, at: SystemTime) -> Vec<String> {
    let asked = friends.asked(server, at).unwrap();
    asked.into_iter().map(|one| one.name).collect()
}

#[test]
fn nothing_is_made_before_a_link_is_asked_for() {
    let state = State::new();
    let friends = &state.friends;
    assert!(friends.keys().unwrap().is_none());
    friends
        .keep_address([1; 32], [127, 1, 0, 1].into())
        .unwrap();
    friends
        .came("a", [1; 32], &player("Steve", 1), now())
        .unwrap();
    friends.says([1; 32], "Steve").unwrap();
    friends.answered("a", &["Steve".to_string()]).unwrap();
    friends.tidy(now()).unwrap();
    assert!(friends.addresses().unwrap().is_empty());
    assert!(friends.asked("a", now()).unwrap().is_empty());
    assert!(!state.file().exists());
}

#[test]
fn a_link_is_made_once_and_stays() {
    let state = State::new();
    let first = state.friends.invite().unwrap();
    let again = state.friends.invite().unwrap();
    let read = state.again().keys().unwrap().unwrap();
    for keys in [again, read] {
        assert_eq!(keys.key, first.key);
        assert!(keys.secret == first.secret);
    }
    // Made by chance, not by rule.
    let other = State::new().friends.invite().unwrap();
    assert_ne!(other.key, first.key);
    assert!(other.secret != first.secret);
    assert_ne!(first.key, *first.secret.bytes());
}

#[test]
fn a_new_link_has_a_new_secret_and_the_same_key() {
    let state = State::new();
    let first = state.friends.invite().unwrap();
    state
        .friends
        .keep_address([1; 32], [127, 1, 0, 1].into())
        .unwrap();

    let new = state.friends.renew().unwrap();

    assert_eq!(new.key, first.key);
    assert!(new.secret != first.secret);
    assert!(state.again().keys().unwrap().unwrap().secret == new.secret);
    assert_eq!(
        state.friends.addresses().unwrap().len(),
        1,
        "the rest stays"
    );
}

#[test]
fn the_port_of_the_link_is_picked_once_and_stays() {
    let state = State::new();
    assert_eq!(state.friends.port(true).unwrap(), None, "there is no link");
    let first = state.friends.invite().unwrap();
    assert_eq!(state.friends.port(false).unwrap(), None);

    let port = state.friends.port(true).unwrap().unwrap();

    assert!((30_000..48_000).contains(&port), "{port}");
    state.friends.renew().unwrap();
    for new in [true, false] {
        assert_eq!(state.again().port(new).unwrap(), Some(port));
    }
    assert_eq!(state.friends.keys().unwrap().unwrap().key, first.key);
    // By chance, so that two PCs behind one router do not want the same.
    let others: std::collections::HashSet<_> = (0..8)
        .map(|_| {
            let other = State::new();
            other.friends.invite().unwrap();
            other.friends.port(true).unwrap().unwrap()
        })
        .collect();
    assert!(others.len() > 1);
}

#[test]
fn a_secret_that_cannot_be_saved_does_not_count() {
    let state = State::new();
    let first = state.friends.invite().unwrap();
    let mut rights = std::fs::metadata(state.file()).unwrap().permissions();
    rights.set_readonly(true);
    std::fs::set_permissions(state.file(), rights.clone()).unwrap();

    let renewed = state.friends.renew();

    #[allow(clippy::permissions_set_readonly_false)]
    rights.set_readonly(false);
    std::fs::set_permissions(state.file(), rights).unwrap();
    assert!(renewed.is_err());
    assert!(state.friends.keys().unwrap().unwrap().secret == first.secret);
    let left: Vec<_> = std::fs::read_dir(&state.state).unwrap().collect();
    assert_eq!(left.len(), 1, "nothing with a secret is left beside it");
}

#[test]
fn the_record_is_for_this_user_alone() {
    let state = State::new();
    // As a folder is that others may read, and hands that down.
    std::fs::create_dir_all(state.state.parent().unwrap()).unwrap();
    folder_with(&state.state, "(A;OICI;GR;;;BU)(A;OICI;GR;;;WD)");
    for write in [Friends::invite, Friends::renew] {
        write(&state.friends).unwrap();
        let access = access_of(&state.file());
        assert!(!access.contains("BU") && !access.contains("WD"), "{access}");
    }
}

#[test]
fn a_record_that_cannot_be_read_is_told_and_never_written_over() {
    let state = State::new();
    std::fs::create_dir_all(&state.state).unwrap();
    for broken in [
        "not a record",
        r#"{"schema":1,"key":"hunter2","secret":[1]}"#,
        r#"{"schema":2,"key":[],"secret":[]}"#,
        "",
    ] {
        std::fs::write(state.file(), broken).unwrap();
        for read in [
            state.friends.keys().map(|_| ()),
            state.friends.invite().map(|_| ()),
            state.friends.renew().map(|_| ()),
            state.friends.addresses().map(|_| ()),
            state.friends.keep_address([1; 32], [127, 1, 0, 1].into()),
            state.friends.came("a", [1; 32], &player("Steve", 1), now()),
        ] {
            let error = read.expect_err(broken);
            assert!(matches!(error, Error::Json { .. }), "{error:?}");
            let said = format!("{error} {error:?}");
            assert!(!said.contains("hunter2"), "{said}");
        }
        assert_eq!(std::fs::read_to_string(state.file()).unwrap(), broken);
    }
}

#[test]
fn neither_key_nor_secret_is_shown() {
    let keys = State::new().friends.invite().unwrap();
    assert_eq!(format!("{keys:?}"), "Keys(..)");
}

#[test]
fn an_address_is_kept_for_the_next_time() {
    let state = State::new();
    state.friends.invite().unwrap();
    let at = |last| Ipv4Addr::new(127, 9, 0, last);
    state.friends.keep_address([1; 32], at(1)).unwrap();
    state.friends.keep_address([2; 32], at(2)).unwrap();
    state.friends.keep_address([1; 32], at(3)).unwrap();

    let kept = state.again().addresses().unwrap();

    assert_eq!(kept, HashMap::from([([1; 32], at(3)), ([2; 32], at(2))]));
}

#[test]
fn twenty_of_a_server_are_kept_and_the_latest_first() {
    let state = State::new();
    state.friends.invite().unwrap();
    for n in 0..25u8 {
        let at = now() + Duration::from_secs(n.into());
        let who = player(&format!("p{n}"), n.into());
        state.friends.came("a", [n; 32], &who, at).unwrap();
    }
    state
        .friends
        .came("b", [1; 32], &player("other", 99), now())
        .unwrap();

    let asked = names(&state.friends, "a", now() + DAY);

    let expected: Vec<String> = (5..25).rev().map(|n| format!("p{n}")).collect();
    assert_eq!(asked, expected);
    assert_eq!(names(&state.again(), "b", now()), ["other"]);
    let first = &state.friends.asked("b", now()).unwrap()[0];
    assert_eq!((first.claimed, first.at), (Uuid::from_u128(99), now()));
}

#[test]
fn a_launcher_waits_with_the_last_name_it_said_only() {
    let state = State::new();
    state.friends.invite().unwrap();
    let friends = &state.friends;
    friends
        .came("a", [1; 32], &player("Steve", 1), now())
        .unwrap();
    friends
        .came("b", [1; 32], &player("Steve", 1), now())
        .unwrap();
    friends
        .came("a", [2; 32], &player("Kim", 2), now())
        .unwrap();

    // Another account on the same launcher, which may be on every list.
    friends.says([1; 32], "Alex").unwrap();
    assert_eq!(names(friends, "a", now()), ["Kim"]);
    assert!(names(friends, "b", now()).is_empty());

    friends
        .came("a", [1; 32], &player("Alex", 3), now())
        .unwrap();
    friends.came("a", [1; 32], &player("Bo", 4), now()).unwrap();
    assert_eq!(names(friends, "a", now()), ["Bo", "Kim"]);
    // Saying the same again takes nothing away.
    friends.says([1; 32], "bo").unwrap();
    assert_eq!(names(friends, "a", now()), ["Bo", "Kim"]);
    // The same player with a launcher that was set up anew is one.
    friends
        .came("a", [3; 32], &player("kim", 2), now())
        .unwrap();
    assert_eq!(names(friends, "a", now()), ["kim", "Bo"]);
}

#[test]
fn who_came_is_gone_after_thirty_days() {
    let state = State::new();
    state.friends.invite().unwrap();
    let friends = &state.friends;
    friends
        .came("a", [1; 32], &player("old", 1), now())
        .unwrap();
    friends
        .came("a", [2; 32], &player("new", 2), now() + DAY)
        .unwrap();

    assert_eq!(names(friends, "a", now() + DAY * 30), ["new", "old"]);
    let after = now() + DAY * 30 + Duration::from_secs(1);
    assert_eq!(names(friends, "a", after), ["new"]);
    assert!(names(friends, "a", now() + DAY * 40).is_empty());
}

#[test]
fn who_waited_too_long_goes_from_the_file() {
    let state = State::new();
    state.friends.invite().unwrap();
    let friends = &state.friends;
    let written = || std::fs::read_to_string(state.file()).unwrap();
    // Written down as of then.
    let came = |name: &str, at| {
        friends.came("a", [9; 32], &player(name, 9), at).unwrap();
        assert!(written().contains(name), "{name}");
    };
    let long_ago = now() - DAY * 31;

    // At the start.
    came("first", long_ago);
    friends.tidy(now()).unwrap();
    assert!(!written().contains("first"));
    // And whenever something else is written.
    came("second", long_ago);
    friends
        .keep_address([1; 32], [127, 1, 0, 1].into())
        .unwrap();
    assert!(!written().contains("second"));
    came("third", long_ago);
    friends.renew().unwrap();
    assert!(!written().contains("third"));
}

#[test]
fn what_is_said_again_soon_writes_nothing() {
    let state = State::new();
    state.friends.invite().unwrap();
    let friends = &state.friends;
    let steve = player("Steve", 1);
    friends.came("a", [1; 32], &steve, now() - DAY).unwrap();
    let written = std::fs::read(state.file()).unwrap();

    let soon = now() - DAY + Duration::from_secs(3600);
    friends.came("a", [1; 32], &steve, soon).unwrap();
    friends.says([1; 32], "Steve").unwrap();
    assert!(std::fs::read(state.file()).unwrap() == written);

    // A day later it counts as having come again.
    friends.came("a", [1; 32], &steve, now()).unwrap();
    assert_eq!(friends.asked("a", now()).unwrap()[0].at, now());
}

#[test]
fn what_came_together_is_written_in_the_order_it_was_said() {
    let state = State::new();
    state.friends.invite().unwrap();
    let after = |seconds| now() + Duration::from_secs(seconds);
    let mut noted = Noted::default();
    noted.address([1; 32], [127, 1, 0, 1].into());
    noted.came("a", [1; 32], &player("Steve", 1), now());
    noted.came("a", [2; 32], &player("Kim", 2), after(1));
    noted.came("a", [3; 32], &player("Bo", 3), after(2));
    // Another login on the first, and Kim put on the list.
    noted.says([1; 32], "Alex");
    noted.came("a", [1; 32], &player("Alex", 4), after(3));
    noted.answered("a", "kim");

    state
        .friends
        .write_down(&noted, after(4), |_| true)
        .unwrap();

    assert_eq!(names(&state.friends, "a", after(5)), ["Alex", "Bo"]);
    assert_eq!(state.friends.addresses().unwrap().len(), 1);
}

fn numbered(number: u32) -> [u8; 32] {
    let mut id = [0; 32];
    id[..4].copy_from_slice(&number.to_be_bytes());
    id
}

#[test]
fn what_could_not_be_written_is_kept_and_what_came_since_wins() {
    let state = State::new();
    state.friends.invite().unwrap();
    let at = |last| Ipv4Addr::new(127, 9, 0, last);
    let mut older = Noted::default();
    older.address([1; 32], at(1));
    older.address([2; 32], at(2));
    older.came("a", [1; 32], &player("Steve", 1), now());
    older.came("a", [2; 32], &player("Kim", 2), now());
    older.came("a", [3; 32], &player("Bo", 3), now());
    let mut newer = Noted::default();
    newer.address([1; 32], at(9));
    // Who was on the first launcher is not who is there now.
    newer.says([1; 32], "Alex");
    newer.answered("a", "kim");

    newer.keep(older);
    state.friends.write_down(&newer, now(), |_| true).unwrap();

    let addresses = state.friends.addresses().unwrap();
    assert_eq!(
        addresses,
        HashMap::from([([1; 32], at(9)), ([2; 32], at(2))])
    );
    assert_eq!(names(&state.friends, "a", now()), ["Bo"]);
}

#[test]
fn only_so_much_waits_to_be_written() {
    let mut noted = Noted::default();
    for n in 0..6_000 {
        let name = format!("p{n}");
        noted.address(numbered(n), Ipv4Addr::new(127, 9, 0, 1));
        noted.says(numbered(n), &name);
        noted.came("a", numbered(n), &player(&name, n.into()), now());
        noted.answered("b", &name);
    }
    let full = noted.len();
    assert!(full <= 4 * 4096, "{full}");

    let mut newer = Noted::default();
    newer.address([9; 32], Ipv4Addr::new(127, 9, 0, 9));
    newer.keep(noted);

    assert!(newer.len() <= 4 * 4096, "{}", newer.len());
    let state = State::new();
    state.friends.invite().unwrap();
    state.friends.write_down(&newer, now(), |_| true).unwrap();
    let kept = state.friends.addresses().unwrap();
    assert!(kept.contains_key(&[9; 32]), "what is newer has its room");
}

#[test]
fn nothing_waits_of_a_server_that_is_removed() {
    let mut noted = Noted::default();
    noted.came("a", [1; 32], &player("Steve", 1), now());
    noted.answered("a", "Kim");
    noted.came("b", [1; 32], &player("Steve", 1), now());

    noted.forget("a");

    assert_eq!(noted.len(), 1, "only what is of the other one");
}

#[test]
fn nothing_is_noted_of_a_server_that_is_gone_by_then() {
    let state = State::new();
    state.friends.invite().unwrap();
    let mut noted = Noted::default();
    noted.came("a", [1; 32], &player("Steve", 1), now());
    noted.came("gone", [2; 32], &player("Kim", 2), now());

    state
        .friends
        .write_down(&noted, now(), |id| id == "a")
        .unwrap();

    assert_eq!(names(&state.friends, "a", now()), ["Steve"]);
    assert!(names(&state.friends, "gone", now()).is_empty());
}

#[test]
fn who_is_answered_waits_no_longer() {
    let state = State::new();
    state.friends.invite().unwrap();
    let friends = &state.friends;
    friends
        .came("a", [1; 32], &player("Steve", 1), now())
        .unwrap();
    friends
        .came("a", [2; 32], &player("Alex", 2), now())
        .unwrap();
    friends
        .came("b", [1; 32], &player("Steve", 1), now())
        .unwrap();

    friends.answered("a", &["STEVE".to_string()]).unwrap();

    assert_eq!(names(friends, "a", now()), ["Alex"]);
    assert_eq!(names(friends, "b", now()), ["Steve"]);
}

#[test]
fn nobody_waits_for_a_server_that_is_removed() {
    let state = State::new();
    state.friends.invite().unwrap();
    let friends = &state.friends;
    friends
        .came("a", [1; 32], &player("Steve", 1), now())
        .unwrap();
    friends
        .came("b", [1; 32], &player("Steve", 1), now())
        .unwrap();

    friends.forget("a").unwrap();

    assert!(names(friends, "a", now()).is_empty());
    assert_eq!(names(friends, "b", now()), ["Steve"]);
}

#[test]
fn one_who_was_taken_off_can_be_put_back() {
    let state = State::new();
    let friends = &state.friends;
    friends.invite().unwrap();
    for (launcher, name, number) in [([1; 32], "Steve", 1), ([2; 32], "Alex", 2)] {
        friends
            .came("a", launcher, &player(name, number), now())
            .unwrap();
    }

    let gone = friends.take_asked("a", "steve").unwrap().unwrap();
    assert_eq!(names(friends, "a", now()), ["Alex"]);
    assert!(friends.take_asked("a", "Steve").unwrap().is_none());

    friends.restore_asked(&gone).unwrap();
    assert_eq!(names(friends, "a", now()), ["Alex", "Steve"]);
    // Neither its name nor its launcher gets into a log.
    assert_eq!(format!("{gone:?}"), "Waited(..)");
}

#[test]
fn one_who_came_again_since_is_not_put_back_over_that() {
    let state = State::new();
    let friends = &state.friends;
    friends.invite().unwrap();
    friends
        .came("a", [1; 32], &player("Steve", 1), now())
        .unwrap();
    let gone = friends.take_asked("a", "Steve").unwrap().unwrap();
    friends
        .came("a", [1; 32], &player("Steve", 3), now() + DAY)
        .unwrap();

    friends.restore_asked(&gone).unwrap();

    let asked = friends.asked("a", now() + DAY).unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].claimed, Uuid::from_u128(3));
}

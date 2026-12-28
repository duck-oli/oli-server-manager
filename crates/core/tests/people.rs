//! The lists of a server that is off: who is an operator, who may join and who may
//! not. A running server is in these tests the fake one of the tests of running.

mod fake;

use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcsm_core::catalog::Catalog;
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::paths::Paths;
use mcsm_core::people::lists::{Ban, Edit, IpBan, List, Lists, Op, edit, holds, read, undo};
use mcsm_core::people::{Account, is_player_name, reason_of};
use mcsm_core::plans::PlanStore;
use mcsm_core::run::{Options, RunState, Supervisor};
use mcsm_core::store::Store;
use mcsm_core::{CoreCtx, Error};
use tempfile::TempDir;
use uuid::Uuid;

use fake::{config, fake_server, free_port, java_exe};

const PROPERTIES: &str = "server.properties";
const OPS: &str = "ops.json";
const WHITELIST: &str = "whitelist.json";
const BANNED: &str = "banned-players.json";
const BANNED_IPS: &str = "banned-ips.json";
const ALL: [(List, &str); 4] = [
    (List::Ops, OPS),
    (List::Whitelist, WHITELIST),
    (List::Banned, BANNED),
    (List::BannedIps, BANNED_IPS),
];

const JEB: &str = "853c80ef-3c37-49fd-aa49-938b674adae6";
const NOTCH: &str = "069a79f4-44e9-4726-a5be-fca90e38aaf5";
const ALEX: &str = "00000000-0000-0000-0000-0000000000a1";

/// What a server writes: its own shape, with no line at the end.
const REAL_OPS: &str = r#"[
  {
    "uuid": "853c80ef-3c37-49fd-aa49-938b674adae6",
    "name": "jeb_",
    "level": 4,
    "bypassesPlayerLimit": false
  }
]"#;
const REAL_WHITELIST: &str = r#"[
  {
    "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
    "name": "Notch"
  }
]"#;
const REAL_BANNED: &str = r#"[
  {
    "uuid": "853c80ef-3c37-49fd-aa49-938b674adae6",
    "name": "jeb_",
    "created": "2026-12-28 21:00:00 +0900",
    "source": "Server",
    "expires": "forever",
    "reason": "Banned by an operator."
  },
  {
    "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
    "name": "Notch",
    "created": "2026-12-28 21:00:00 +0900",
    "source": "Server",
    "expires": "2020-01-01 00:00:00 +0000",
    "reason": "griefing"
  }
]"#;
const REAL_BANNED_IPS: &str = r#"[
  {
    "ip": "203.0.113.7",
    "created": "2026-12-28 21:00:00 +0900",
    "source": "Server",
    "expires": "forever",
    "reason": "Banned by an operator."
  }
]"#;

/// 2026-12-28 12:34:56 UTC.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_798_461_296)
}

fn server(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, contents) in files {
        fs::write(dir.path().join(name), contents).unwrap();
    }
    dir
}

fn text(dir: &TempDir, name: &str) -> String {
    fs::read_to_string(dir.path().join(name)).unwrap()
}

fn account(name: &str, uuid: &str) -> Account {
    Account {
        name: name.to_string(),
        uuid: Uuid::parse_str(uuid).unwrap(),
    }
}

fn jeb() -> Account {
    account("jeb_", JEB)
}

fn alex() -> Account {
    account("Alex", ALEX)
}

fn ip(written: &str) -> IpAddr {
    written.parse().unwrap()
}

fn done(dir: &TempDir, change: &Edit) -> mcsm_core::people::lists::Undo {
    edit(dir.path(), change, now()).unwrap().unwrap()
}

/// The names in a folder, sorted.
fn names(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn junction(link: &Path, to: &Path) {
    // `mklink` takes a `/` for the start of an option.
    let plain = |path: &Path| path.components().collect::<PathBuf>();
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([plain(link), plain(to)])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

fn unreadable(result: mcsm_core::Result<impl std::fmt::Debug>, name: &str) {
    assert!(
        matches!(&result, Err(Error::ListUnreadable { file }) if *file == name),
        "{result:?}"
    );
}

#[test]
fn the_lists_of_a_real_server_are_read() {
    let dir = server(&[
        (PROPERTIES, "white-list=true\nonline-mode=false\n"),
        (OPS, REAL_OPS),
        (WHITELIST, REAL_WHITELIST),
        (BANNED, REAL_BANNED),
        (BANNED_IPS, REAL_BANNED_IPS),
    ]);
    let created = Some("2026-12-28 21:00:00 +0900".to_string());
    let expected = Lists {
        ops: vec![Op {
            who: jeb(),
            level: 4,
        }],
        whitelist: vec![account("Notch", NOTCH)],
        // Notch's ran out.
        banned: vec![Ban {
            who: jeb(),
            reason: None,
            created: created.clone(),
        }],
        banned_ips: vec![IpBan {
            ip: "203.0.113.7".to_string(),
            reason: None,
            created,
        }],
        whitelist_on: true,
        online_mode: false,
        unread: Vec::new(),
    };
    assert_eq!(read(dir.path()).unwrap(), expected);

    let fresh = read(server(&[]).path()).unwrap();
    assert!(fresh.ops.is_empty() && fresh.whitelist.is_empty() && fresh.unread.is_empty());
    assert!(!fresh.whitelist_on);
    assert!(fresh.online_mode);
    let empty = server(&[(OPS, "")]);
    assert!(read(empty.path()).unwrap().unread.is_empty());
}

/// Only `true` is on, and what is not said is as the game would have it.
#[test]
fn the_switches_are_read_as_the_game_reads_them() {
    for (settings, whitelist_on, online_mode) in [
        ("motd=x\n", false, true),
        ("white-list=TRUE\nonline-mode=True\n", true, true),
        ("white-list=false\nonline-mode=FALSE\n", false, false),
        ("white-list=yes\nonline-mode=yes\n", false, false),
        ("white-list=\nonline-mode=\n", false, false),
    ] {
        let dir = server(&[(PROPERTIES, settings)]);
        let lists = read(dir.path()).unwrap();
        assert_eq!(
            (lists.whitelist_on, lists.online_mode),
            (whitelist_on, online_mode),
            "{settings:?}"
        );
    }
}

const PAST: &str = "2020-01-01 00:00:00 +0900";
const FUTURE: &str = "2999-01-01 00:00:00 +0000";

/// An entry of a ban that lasts until then: of a player, or else of an address.
fn ban_until(whom: &str, expires: &str) -> String {
    let who = match whom {
        "Alex" => format!("\"uuid\":\"{ALEX}\",\"name\":\"Alex\""),
        "Notch" => format!("\"uuid\":\"{NOTCH}\",\"name\":\"Notch\""),
        "jeb_" => format!("\"uuid\":\"{JEB}\",\"name\":\"jeb_\""),
        ip => format!("\"ip\":\"{ip}\""),
    };
    format!("{{{who},\"expires\":\"{expires}\"}}")
}

#[test]
fn a_ban_that_ran_out_is_none() {
    let players = format!(
        "[{},{},{}]",
        ban_until("Alex", PAST),
        ban_until("Notch", FUTURE),
        // What is no time is for ever.
        ban_until("jeb_", "someday"),
    );
    let addresses = format!(
        "[{},{}]",
        ban_until("203.0.113.7", PAST),
        ban_until("203.0.113.8", FUTURE)
    );
    let files = [(BANNED, players.as_str()), (BANNED_IPS, addresses.as_str())];
    let dir = server(&files);
    let lists = read(dir.path()).unwrap();
    let banned: Vec<&str> = lists.banned.iter().map(|ban| &*ban.who.name).collect();
    assert_eq!(banned, ["Notch", "jeb_"]);
    let banned: Vec<&str> = lists.banned_ips.iter().map(|ban| &*ban.ip).collect();
    assert_eq!(banned, ["203.0.113.8"]);

    let ban = |who| Edit::Ban { who, reason: None };
    let ban_ip = |written| Edit::BanIp {
        ip: ip(written),
        reason: None,
    };
    for (change, held) in [
        (ban(alex()), false),
        (Edit::Pardon(alex()), true),
        (ban(account("Notch", NOTCH)), true),
        (ban(jeb()), true),
        (ban_ip("203.0.113.7"), false),
        (Edit::PardonIp("203.0.113.7".to_string()), true),
        (ban_ip("203.0.113.8"), true),
    ] {
        assert_eq!(holds(dir.path(), &change).unwrap(), held, "{change:?}");
    }
    // One that still runs stays as it is.
    for change in [ban(account("Notch", NOTCH)), ban_ip("203.0.113.8")] {
        assert!(edit(dir.path(), &change, now()).unwrap().is_none());
    }

    // The new one goes to the end: the server takes the last one of a number.
    let added = [done(&dir, &ban(alex())), done(&dir, &ban_ip("203.0.113.7"))];
    for (name, before) in files {
        let after = text(&dir, name);
        assert!(after.starts_with(before.trim_end_matches(']')), "{after}");
    }
    let lists = read(dir.path()).unwrap();
    assert_eq!(lists.banned.last().unwrap().who, alex());
    assert_eq!(lists.banned_ips.last().unwrap().ip, "203.0.113.7");
    // Taking it back leaves what ran out.
    for added in &added {
        undo(dir.path(), added).unwrap();
    }
    for (name, before) in files {
        assert_eq!(text(&dir, name), before);
    }

    // Pardoning takes out all there is of them, also what ran out.
    done(&dir, &ban(alex()));
    done(&dir, &Edit::Pardon(alex()));
    assert!(!text(&dir, BANNED).contains("Alex"));
    let dir = server(&files);
    let pardoned = done(&dir, &Edit::PardonIp("203.0.113.7".to_string()));
    assert!(!text(&dir, BANNED_IPS).contains("203.0.113.7"));
    undo(dir.path(), &pardoned).unwrap();
    assert!(text(&dir, BANNED_IPS).contains(&ban_until("203.0.113.7", PAST)));
}

/// So one for ever that is followed by one that ran out is none for the server.
#[test]
fn of_two_bans_of_one_player_the_last_counts() {
    let ran_out_last = format!(
        "[{{\"uuid\":\"{ALEX}\",\"name\":\"Alex\"}},{}]",
        ban_until("Alex", PAST)
    );
    let dir = server(&[(BANNED, ran_out_last.as_str())]);
    let ban = Edit::Ban {
        who: alex(),
        reason: None,
    };
    assert!(read(dir.path()).unwrap().banned.is_empty());
    assert!(!holds(dir.path(), &ban).unwrap());
    done(&dir, &ban);
    assert!(holds(dir.path(), &ban).unwrap());
    assert!(!read(dir.path()).unwrap().banned.is_empty());

    let runs_last = format!(
        "[{},{}]",
        ban_until("Alex", PAST),
        ban_until("Alex", FUTURE)
    );
    let dir = server(&[(BANNED, runs_last.as_str())]);
    assert_eq!(read(dir.path()).unwrap().banned.len(), 1);
    assert!(edit(dir.path(), &ban, now()).unwrap().is_none());
}

#[test]
fn an_entry_is_added_and_the_rest_stays_to_the_byte() {
    // Unknown keys and entries, the same person twice, tabs and CRLF.
    let odd = "[\r\n\t7,\r\n\t{\"uuid\":\"853c80ef-3c37-49fd-aa49-938b674adae6\",\"name\":\"jeb_\"},\r\n\t{\r\n\t\t\"uuid\": \"853c80ef-3c37-49fd-aa49-938b674adae6\",\r\n\t\t\"name\": \"jeb_\",\r\n\t\t\"note\": [1, {\"a\": null}],\r\n\t\t\"big\": 123456789012345678901234567890\r\n\t}\r\n]\r\n";
    let dir = server(&[(WHITELIST, odd)]);
    done(&dir, &Edit::Allow(alex()));
    let added = format!(",\r\n\t{{\r\n\t\t\"uuid\": \"{ALEX}\",\r\n\t\t\"name\": \"Alex\"\r\n\t}}");
    let expected = odd.replace("\r\n\t}\r\n]", &format!("\r\n\t}}{added}\r\n]"));
    assert_eq!(text(&dir, WHITELIST), expected);
    // What it was is kept beside it.
    assert_eq!(text(&dir, "whitelist.json.bak"), odd);

    // An array in one line stays one.
    let line = r#"[{"uuid":"853c80ef-3c37-49fd-aa49-938b674adae6","name":"jeb_"}, {"name":"x"}]"#;
    let dir = server(&[(WHITELIST, line)]);
    done(&dir, &Edit::Allow(alex()));
    let expected = line.replace(
        r#"{"name":"x"}]"#,
        &format!(r#"{{"name":"x"}}, {{"uuid":"{ALEX}","name":"Alex"}}]"#),
    );
    assert_eq!(text(&dir, WHITELIST), expected);

    // The first entry is written as the server writes it, also where there was
    // no file, or nothing in it.
    let first = format!(
        "[\n  {{\n    \"uuid\": \"{ALEX}\",\n    \"name\": \"Alex\",\n    \"level\": 4,\n    \"bypassesPlayerLimit\": false\n  }}\n]"
    );
    for before in [None, Some(""), Some("[]"), Some("[ ]")] {
        let dir = server(&[]);
        if let Some(before) = before {
            fs::write(dir.path().join(OPS), before).unwrap();
        }
        done(&dir, &Edit::Op(alex()));
        assert_eq!(text(&dir, OPS), first, "{before:?}");
    }
    // What is around the brackets stays, and so does a byte order mark, which the
    // game reads over.
    let dir = server(&[(OPS, "\u{feff}[]\r\n")]);
    done(&dir, &Edit::Op(alex()));
    assert_eq!(text(&dir, OPS), format!("\u{feff}{first}\r\n"));
    let marked = format!("\u{feff}{REAL_WHITELIST}");
    let dir = server(&[(WHITELIST, marked.as_str())]);
    done(&dir, &Edit::Allow(alex()));
    let added = format!(",\n  {{\n    \"uuid\": \"{ALEX}\",\n    \"name\": \"Alex\"\n  }}");
    assert_eq!(
        text(&dir, WHITELIST),
        marked.replace("\n  }\n]", &format!("\n  }}{added}\n]"))
    );

    // Bans say when, by what, for how long and why.
    let dir = server(&[]);
    done(
        &dir,
        &Edit::Ban {
            who: alex(),
            reason: Some(" spam \"bot\" ".to_string()),
        },
    );
    done(
        &dir,
        &Edit::BanIp {
            ip: ip("203.0.113.9"),
            reason: None,
        },
    );
    let banned = format!(
        "[\n  {{\n    \"uuid\": \"{ALEX}\",\n    \"name\": \"Alex\",\n    \"created\": \"2026-12-28 12:34:56 +0000\",\n    \"source\": \"oli server manager\",\n    \"expires\": \"forever\",\n    \"reason\": \"spam \\\"bot\\\"\"\n  }}\n]"
    );
    assert_eq!(text(&dir, BANNED), banned);
    let banned_ip = "[\n  {\n    \"ip\": \"203.0.113.9\",\n    \"created\": \"2026-12-28 12:34:56 +0000\",\n    \"source\": \"oli server manager\",\n    \"expires\": \"forever\",\n    \"reason\": \"Banned by an operator.\"\n  }\n]";
    assert_eq!(text(&dir, BANNED_IPS), banned_ip);
    let lists = read(dir.path()).unwrap();
    assert_eq!(lists.banned[0].reason.as_deref(), Some("spam \"bot\""));
    assert_eq!(lists.banned_ips[0].reason, None);
}

#[test]
fn taking_out_and_undoing_gives_the_same_bytes_for_the_entry() {
    let first = "{\n    \"uuid\": \"069a79f4-44e9-4726-a5be-fca90e38aaf5\",\n    \"name\": \"Notch\",\n    \"level\": 4\n  }";
    let second = "{\n    \"uuid\": \"853c80ef-3c37-49fd-aa49-938b674adae6\",\n    \"name\": \"jeb_\",\n    \"level\": 2,\n    \"bypassesPlayerLimit\": true,\n    \"custom\": \"\\u0041\"\n  }";
    let third = "{\"name\":\"other\"}";
    let all = format!("[\n  {first},\n  {second},\n  {third}\n]");
    let dir = server(&[(OPS, all.as_str())]);

    let taken = done(&dir, &Edit::Deop(jeb()));
    assert_eq!(text(&dir, OPS), format!("[\n  {first},\n  {third}\n]"));
    undo(dir.path(), &taken).unwrap();
    // At the end, with the level it had.
    assert_eq!(
        text(&dir, OPS),
        format!("[\n  {first},\n  {third},\n  {second}\n]")
    );
    assert_eq!(read(dir.path()).unwrap().ops[1].level, 2);

    // The first and the only one can be taken out too.
    let dir = server(&[(OPS, all.as_str())]);
    done(&dir, &Edit::Deop(account("Notch", NOTCH)));
    assert_eq!(text(&dir, OPS), format!("[\n  {second},\n  {third}\n]"));
    let dir = server(&[(OPS, format!("[\n  {second}\n]\n").as_str())]);
    let taken = done(&dir, &Edit::Deop(jeb()));
    assert_eq!(text(&dir, OPS), "[]\n");
    undo(dir.path(), &taken).unwrap();
    assert_eq!(text(&dir, OPS), format!("[\n  {second}\n]\n"));

    // Someone who is back meanwhile stays as they are now.
    let taken = done(&dir, &Edit::Deop(jeb()));
    done(&dir, &Edit::Op(jeb()));
    let now_there = text(&dir, OPS);
    undo(dir.path(), &taken).unwrap();
    assert_eq!(text(&dir, OPS), now_there);

    // What was added is taken out again, and the rest is as it was.
    for change in [
        Edit::Op(alex()),
        Edit::Allow(alex()),
        Edit::Ban {
            who: alex(),
            reason: None,
        },
        Edit::BanIp {
            ip: ip("::1"),
            reason: None,
        },
    ] {
        let dir = server(&[
            (OPS, REAL_OPS),
            (WHITELIST, REAL_WHITELIST),
            (BANNED, REAL_BANNED),
            (BANNED_IPS, REAL_BANNED_IPS),
        ]);
        let added = done(&dir, &change);
        undo(dir.path(), &added).unwrap();
        for (name, before) in [
            (OPS, REAL_OPS),
            (WHITELIST, REAL_WHITELIST),
            (BANNED, REAL_BANNED),
            (BANNED_IPS, REAL_BANNED_IPS),
        ] {
            assert_eq!(text(&dir, name), before, "{change:?}");
        }
        // Undone once more there is nothing to do.
        undo(dir.path(), &added).unwrap();
    }
}

#[test]
fn a_person_is_taken_out_as_often_as_they_are_there() {
    let same = format!("{{\"uuid\":\"{JEB}\",\"name\":\"jeb_\"}}");
    let renamed = format!("{{\"uuid\":\"{}\",\"name\":\"old\"}}", JEB.to_uppercase());
    let unnumbered = "{\"name\":\"JEB_\"}";
    let broken = "{\"uuid\":\"-\",\"name\":\"Jeb_\"}";
    // The number of the other kind of server: another player as far as it goes.
    let namesake = format!("{{\"uuid\":\"{NOTCH}\",\"name\":\"jeb_\"}}");
    let all = format!("[{same},{namesake},{renamed},{unnumbered},{broken}]");
    let dir = server(&[(WHITELIST, all.as_str())]);
    let taken = done(&dir, &Edit::Disallow(jeb()));
    assert_eq!(text(&dir, WHITELIST), format!("[{namesake}]"));
    undo(dir.path(), &taken).unwrap();
    assert_eq!(
        text(&dir, WHITELIST),
        format!("[{namesake},{same},{renamed},{unnumbered},{broken}]")
    );

    // An address is the same however it is written; one that is none, only as it is.
    let ips =
        r#"[{"ip":"0:0:0:0:0:0:0:1"},{"ip":"host.example"},{"ip":"::1"},{"ip":"203.0.113.7"}]"#;
    let dir = server(&[(BANNED_IPS, ips)]);
    done(&dir, &Edit::PardonIp("::1".to_string()));
    assert_eq!(
        text(&dir, BANNED_IPS),
        r#"[{"ip":"host.example"},{"ip":"203.0.113.7"}]"#
    );
    done(&dir, &Edit::PardonIp("host.example".to_string()));
    assert_eq!(text(&dir, BANNED_IPS), r#"[{"ip":"203.0.113.7"}]"#);
}

/// The server reads no entry without a number, so one does not stand for the ban
/// that is asked for.
#[test]
fn an_entry_the_server_does_not_read_does_not_count_as_there() {
    let unread = r#"[{"name":"Alex"},{"uuid":"000000000000000000000000000000a1","name":"Alex"}]"#;
    let dir = server(&[(BANNED, unread)]);
    let ban = Edit::Ban {
        who: alex(),
        reason: None,
    };
    assert!(read(dir.path()).unwrap().banned.is_empty());
    assert!(!holds(dir.path(), &ban).unwrap());
    let added = done(&dir, &ban);
    assert!(holds(dir.path(), &ban).unwrap());
    assert!(text(&dir, BANNED).starts_with(unread.trim_end_matches(']')));
    undo(dir.path(), &added).unwrap();
    assert_eq!(text(&dir, BANNED), unread);
    // Taking out takes these too.
    done(&dir, &Edit::Pardon(alex()));
    assert_eq!(text(&dir, BANNED), "[]");
}

#[test]
fn a_list_that_cannot_be_read_is_told_and_not_written() {
    let too_large = format!("[{}]", " ".repeat(5 * 1024 * 1024));
    let bad: [&[u8]; 6] = [
        b"[{\"uuid\":",
        b"{}",
        b"[] []",
        b"[{},]",
        b"[\"\xff\"]",
        too_large.as_bytes(),
    ];
    for (list, name) in ALL {
        for contents in bad {
            let dir = server(&[(OPS, REAL_OPS), (WHITELIST, REAL_WHITELIST)]);
            fs::write(dir.path().join(name), contents).unwrap();
            let files = names(&dir);
            let lists = read(dir.path()).unwrap();
            assert_eq!(lists.unread, [list]);
            assert_eq!(lists.ops.len(), usize::from(list != List::Ops));
            assert_eq!(lists.whitelist.len(), usize::from(list != List::Whitelist));

            for change in changes_of(list) {
                unreadable(edit(dir.path(), &change, now()), name);
                unreadable(holds(dir.path(), &change), name);
            }
            assert!(
                fs::read(dir.path().join(name)).unwrap() == contents,
                "{name}"
            );
            assert_eq!(names(&dir), files);
        }
    }
}

/// One change that adds to the list and one that takes from it.
fn changes_of(list: List) -> [Edit; 2] {
    match list {
        List::Ops => [Edit::Op(alex()), Edit::Deop(jeb())],
        List::Whitelist => [Edit::Allow(alex()), Edit::Disallow(jeb())],
        List::Banned => [
            Edit::Ban {
                who: alex(),
                reason: None,
            },
            Edit::Pardon(jeb()),
        ],
        List::BannedIps => [
            Edit::BanIp {
                ip: ip("203.0.113.9"),
                reason: None,
            },
            Edit::PardonIp("203.0.113.7".to_string()),
        ],
    }
}

/// Undoing does not write into a list that has broken since.
#[test]
fn a_list_that_broke_meanwhile_is_not_written_by_undoing() {
    let dir = server(&[(OPS, REAL_OPS)]);
    let taken = done(&dir, &Edit::Deop(jeb()));
    fs::write(dir.path().join(OPS), "[{").unwrap();
    unreadable(undo(dir.path(), &taken), OPS);
    assert_eq!(text(&dir, OPS), "[{");
}

#[test]
fn old_lists_are_left_to_the_server() {
    for (list, name, old) in [
        (List::Ops, OPS, "ops.txt"),
        (List::Whitelist, WHITELIST, "white-list.txt"),
        (List::Banned, BANNED, "banned-players.txt"),
        (List::BannedIps, BANNED_IPS, "banned-ips.txt"),
    ] {
        let dir = server(&[(old, "jeb_\n")]);
        assert_eq!(read(dir.path()).unwrap().unread, [list]);
        for change in changes_of(list) {
            unreadable(edit(dir.path(), &change, now()), name);
            unreadable(holds(dir.path(), &change), name);
        }
        assert_eq!(names(&dir), [old]);
        // Once the server has made the new one, that counts.
        fs::write(dir.path().join(name), "[]").unwrap();
        assert!(read(dir.path()).unwrap().unread.is_empty());
        let [add, _] = changes_of(list);
        done(&dir, &add);
    }
}

#[test]
fn an_edit_that_holds_already_writes_nothing() {
    let dir = server(&[
        (PROPERTIES, "white-list=True\n"),
        (OPS, REAL_OPS),
        (WHITELIST, REAL_WHITELIST),
        (BANNED, REAL_BANNED),
        (BANNED_IPS, REAL_BANNED_IPS),
    ]);
    let old = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let files = names(&dir);
    for name in &files {
        let file = fs::File::options()
            .write(true)
            .open(dir.path().join(name))
            .unwrap();
        file.set_modified(old).unwrap();
    }
    for change in [
        Edit::Op(jeb()),
        Edit::Deop(alex()),
        Edit::Allow(account("Notch", NOTCH)),
        Edit::Disallow(alex()),
        Edit::WhitelistOn(true),
        Edit::Ban {
            who: jeb(),
            reason: Some("again".to_string()),
        },
        Edit::Pardon(alex()),
        Edit::BanIp {
            ip: ip("203.0.113.7"),
            reason: None,
        },
        Edit::PardonIp("203.0.113.8".to_string()),
    ] {
        assert!(holds(dir.path(), &change).unwrap(), "{change:?}");
        assert!(edit(dir.path(), &change, now()).unwrap().is_none());
    }
    assert!(!holds(dir.path(), &Edit::Op(alex())).unwrap());
    assert!(!holds(dir.path(), &Edit::Deop(jeb())).unwrap());
    assert!(!holds(dir.path(), &Edit::WhitelistOn(false)).unwrap());
    assert_eq!(names(&dir), files);
    for name in &files {
        let written = fs::metadata(dir.path().join(name)).unwrap().modified();
        assert_eq!(written.unwrap(), old, "{name}");
    }

    // A list that is not there is not made for what holds without it.
    let dir = server(&[]);
    for change in [
        Edit::Deop(alex()),
        Edit::Disallow(alex()),
        Edit::Pardon(alex()),
        Edit::PardonIp("203.0.113.8".to_string()),
        Edit::WhitelistOn(false),
    ] {
        assert!(edit(dir.path(), &change, now()).unwrap().is_none());
    }
    assert!(names(&dir).is_empty());
}

#[test]
fn a_list_behind_a_link_is_not_written() {
    let dir = server(&[(WHITELIST, REAL_WHITELIST)]);
    let away = tempfile::tempdir().unwrap();
    // Windows lets only some users make links to files; a junction in their
    // place is one too.
    junction(&dir.path().join(OPS), away.path());
    let link = |result: mcsm_core::Result<bool>| {
        assert!(matches!(result, Err(Error::Link { .. })), "{result:?}");
    };
    link(edit(dir.path(), &Edit::Op(alex()), now()).map(|undo| undo.is_some()));
    link(holds(dir.path(), &Edit::Op(alex())));
    assert_eq!(read(dir.path()).unwrap().unread, [List::Ops]);
    assert_eq!(fs::read_dir(away.path()).unwrap().count(), 0);

    // Nor when what was kept of it would be written through one.
    junction(&dir.path().join("whitelist.json.bak"), away.path());
    link(edit(dir.path(), &Edit::Allow(alex()), now()).map(|undo| undo.is_some()));
    assert_eq!(text(&dir, WHITELIST), REAL_WHITELIST);
    assert_eq!(fs::read_dir(away.path()).unwrap().count(), 0);
}

#[test]
fn the_level_of_a_new_op_is_that_of_the_settings() {
    for (settings, level) in [
        ("op-permission-level=2\n", 2),
        ("op-permission-level=1\n", 1),
        ("motd=x\n", 4),
        ("op-permission-level=abc\n", 4),
        ("op-permission-level=0\n", 4),
        ("op-permission-level=5\n", 4),
    ] {
        let dir = server(&[(PROPERTIES, settings)]);
        done(&dir, &Edit::Op(alex()));
        assert_eq!(read(dir.path()).unwrap().ops[0].level, level, "{settings}");
    }
}

#[test]
fn the_whitelist_is_switched_and_nothing_else_of_the_settings() {
    let before = "#Minecraft server properties\r\nmotd=A\\u0020b\r\nwhite-list=false\r\nenforce-whitelist=false\r\n";
    let dir = server(&[(PROPERTIES, before)]);
    let on = done(&dir, &Edit::WhitelistOn(true));
    assert_eq!(
        text(&dir, PROPERTIES),
        before.replace("white-list=false\r\ne", "white-list=true\r\ne")
    );
    assert!(read(dir.path()).unwrap().whitelist_on);
    assert!(!dir.path().join(WHITELIST).exists());
    undo(dir.path(), &on).unwrap();
    assert_eq!(text(&dir, PROPERTIES), before);

    let dir = server(&[(PROPERTIES, "white-list=true\n")]);
    let off = done(&dir, &Edit::WhitelistOn(false));
    assert_eq!(text(&dir, PROPERTIES), "white-list=false\n");
    undo(dir.path(), &off).unwrap();
    assert_eq!(text(&dir, PROPERTIES), "white-list=true\n");
}

#[test]
fn names_reasons_and_addresses_with_line_breaks_are_refused() {
    for name in [
        "a",
        "jeb_",
        "A_1234567890abcd",
        ".Bedrock_123",
        ".A_1234567890abcd",
    ] {
        assert!(is_player_name(name), "{name}");
    }
    for name in [
        "a\nop b",
        "\u{7}",
        "abcdefghijklmnopq",
        ".abcdefghijklmnopq",
        "..a",
        ".",
        "",
        "a b",
        "jeb\r",
        "영희",
        "a.b",
    ] {
        assert!(!is_player_name(name), "{name:?}");
    }

    assert_eq!(
        reason_of("  spam 광고  ").unwrap().as_deref(),
        Some("spam 광고")
    );
    assert_eq!(reason_of("   ").unwrap(), None);
    assert_eq!(reason_of("").unwrap(), None);
    let long = "가".repeat(200);
    assert_eq!(reason_of(&long).unwrap().as_deref(), Some(long.as_str()));
    let too_long = "가".repeat(201);
    let bad_reasons = [
        too_long.as_str(),
        "a\nop b",
        "a\n",
        "\u{7}",
        "a\tb",
        "a\u{2028}b",
        "a\u{85}b",
    ];
    for reason in bad_reasons {
        assert!(
            matches!(reason_of(reason), Err(Error::BadValue { .. })),
            "{reason:?}"
        );
    }

    let dir = server(&[(PROPERTIES, "")]);
    let bad_name = account("a\nop b", ALEX);
    let mut changes = vec![
        Edit::Op(bad_name.clone()),
        Edit::Deop(bad_name.clone()),
        Edit::Allow(bad_name.clone()),
        Edit::Allow(account("a b", ALEX)),
        Edit::Disallow(bad_name.clone()),
        Edit::Ban {
            who: bad_name.clone(),
            reason: None,
        },
        Edit::Pardon(bad_name),
        Edit::PardonIp("1.2.3.4\n".to_string()),
    ];
    for reason in bad_reasons {
        let reason = Some(reason.to_string());
        changes.push(Edit::Ban {
            who: alex(),
            reason: reason.clone(),
        });
        changes.push(Edit::BanIp {
            ip: ip("1.2.3.4"),
            reason,
        });
    }
    for change in changes {
        let refused = edit(dir.path(), &change, now());
        assert!(matches!(refused, Err(Error::BadValue { .. })), "{change:?}");
        // What is refused is not repeated in what may be logged.
        let said = refused.unwrap_err().to_string();
        assert!(
            !said.contains("op b") && !said.contains("1.2.3.4"),
            "{said}"
        );
    }
    assert_eq!(names(&dir), [PROPERTIES]);

    // One that is written in the file and is no name can still be taken out.
    let dir = server(&[(WHITELIST, r#"[{"name":"a b"}]"#)]);
    done(&dir, &Edit::Disallow(account("a b", ALEX)));
    assert_eq!(text(&dir, WHITELIST), "[]");
}

#[tokio::test]
async fn a_running_server_is_not_edited_by_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
    let http = Arc::new(Http::new(&paths).unwrap());
    let java = JavaStore::new(&paths)
        .with_sources("http://127.0.0.1:9/all.json", "http://127.0.0.1:9/adoptium");
    let ctx = CoreCtx {
        paths: paths.clone(),
        store: Arc::new(Store::open(&paths).unwrap()),
        java: Arc::new(java),
        catalog: Catalog::open(&paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
        plans: Arc::new(PlanStore::open(&paths)),
        cores: mcsm_core::cores::Cores::open(&paths),
        http,
    };
    let exe = java_exe(&paths);
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, fake_server()).unwrap();
    let options = Options {
        free_memory_mb: Arc::new(|| Some(64_000)),
        program_data: None,
        ..Options::default()
    };
    let supervisor = Supervisor::with_options(ctx.clone(), options);
    let folder = paths.servers.join("a");
    ctx.store.add(&folder, &config("a", "")).unwrap();
    let port = free_port();
    fs::write(folder.join("server.jar"), "").unwrap();
    // For the fake server, which is all that reads it.
    fs::write(folder.join("eula.txt"), "eula=true\n").unwrap();
    let settings = format!("server-ip=127.0.0.1\nserver-port={port}\n");
    fs::write(folder.join(PROPERTIES), &settings).unwrap();
    fs::write(folder.join(OPS), REAL_OPS).unwrap();

    let before = supervisor
        .edit_lists("a", &Edit::Deop(jeb()))
        .unwrap()
        .unwrap();
    supervisor.undo_lists("a", &before).unwrap();
    let ops = fs::read(folder.join(OPS)).unwrap();

    supervisor.start("a", false).await.unwrap();
    let mut state = supervisor.state("a");
    let running = state.wait_for(|snapshot| matches!(snapshot.state, RunState::Running { .. }));
    let running = tokio::time::timeout(Duration::from_secs(30), running).await;
    running.unwrap().unwrap();
    for refused in [
        supervisor.edit_lists("a", &Edit::Op(alex())).map(drop),
        supervisor
            .edit_lists("a", &Edit::WhitelistOn(true))
            .map(drop),
        supervisor.undo_lists("a", &before),
    ] {
        assert!(
            matches!(&refused, Err(Error::AlreadyRunning(id)) if id == "a"),
            "{refused:?}"
        );
    }
    assert_eq!(fs::read(folder.join(OPS)).unwrap(), ops);
    assert_eq!(
        fs::read_to_string(folder.join(PROPERTIES)).unwrap(),
        settings
    );

    supervisor.stop("a").await.unwrap();
    supervisor
        .edit_lists("a", &Edit::Op(alex()))
        .unwrap()
        .unwrap();
}

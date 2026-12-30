//! The people of a server: the lists of who is an operator, who may join and who may
//! not, whom a name stands for and who was there. A running server is in these
//! tests the fake one of the tests of running, and Mojang a local one.

mod fake;
mod on_tokio;

use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcsm_core::catalog::Catalog;
use mcsm_core::config::{self, ConfigFile, Format};
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::paths::Paths;
use mcsm_core::people::lists::{Ban, Edit, IpBan, List, Lists, Op, edit, holds, read, undo};
use mcsm_core::people::{
    Account, Found, Names, Person, is_player_name, offline_uuid, people, reason_of,
    whitelist_by_default,
};
use mcsm_core::plans::PlanStore;
use mcsm_core::run::{Options, RunState, Supervisor};
use mcsm_core::store::Store;
use mcsm_core::{CoreCtx, Error};
use tempfile::TempDir;
use uuid::Uuid;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

use fake::{config, fake_server, free_port, java_exe};
use on_tokio::on_tokio;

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
        whitelist_on: Some(true),
        online_mode: false,
        unread: Vec::new(),
    };
    assert_eq!(read(dir.path()).unwrap(), expected);

    let fresh = read(server(&[]).path()).unwrap();
    assert!(fresh.ops.is_empty() && fresh.whitelist.is_empty() && fresh.unread.is_empty());
    assert_eq!(fresh.whitelist_on, None, "nothing says it");
    assert!(fresh.online_mode);
    let empty = server(&[(OPS, "")]);
    assert!(read(empty.path()).unwrap().unread.is_empty());
}

/// Only `true` is on, and what is not said is as the game would have it.
#[test]
fn the_switches_are_read_as_the_game_reads_them() {
    for (settings, whitelist_on, online_mode) in [
        ("motd=x\n", None, true),
        ("white-list=TRUE\nonline-mode=True\n", Some(true), true),
        ("white-list=false\nonline-mode=FALSE\n", Some(false), false),
        ("white-list=yes\nonline-mode=yes\n", Some(false), false),
        ("white-list=\nonline-mode=\n", Some(false), false),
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
fn undoing_takes_out_only_what_was_written() {
    let history = format!(
        "[{},{}]",
        ban_until("Alex", "forever"),
        ban_until("Alex", PAST)
    );
    let dir = server(&[(BANNED, history.as_str())]);
    let added = done(
        &dir,
        &Edit::Ban {
            who: alex(),
            reason: None,
        },
    );
    undo(dir.path(), &added).unwrap();
    // The ban for ever, which the one that ran out follows, is still there.
    assert_eq!(text(&dir, BANNED), history);

    // Somebody else's entry for the same player is not what was written.
    let theirs = history.replace(
        ']',
        &format!(",{{\"uuid\":\"{ALEX}\",\"name\":\"Alex\",\"reason\":\"theirs\"}}]"),
    );
    fs::write(dir.path().join(BANNED), &theirs).unwrap();
    undo(dir.path(), &added).unwrap();
    assert_eq!(text(&dir, BANNED), theirs);

    // Nor is one of an address, or one of a player on another list.
    for (name, change) in [
        (
            BANNED_IPS,
            Edit::BanIp {
                ip: ip("203.0.113.9"),
                reason: None,
            },
        ),
        (OPS, Edit::Op(alex())),
    ] {
        let dir = server(&[]);
        let added = done(&dir, &change);
        let written = text(&dir, name);
        let written_anew = written.replace("\n  {\n", "\n  {\n    \"note\": 1,\n");
        assert_ne!(written_anew, written);
        fs::write(dir.path().join(name), &written_anew).unwrap();
        undo(dir.path(), &added).unwrap();
        assert_eq!(text(&dir, name), written_anew);
    }
}

#[test]
fn a_zone_is_read_as_java_reads_it() {
    let ban = Edit::Ban {
        who: alex(),
        reason: None,
    };
    for (expires, over) in [
        ("2020-01-01 00:00:00 UTC", true),
        ("2020-01-01 00:00:00 GMT", true),
        ("2020-01-01 00:00:00 GMT+09:00", true),
        ("2020-01-01 00:00:00 gmt-9:00", true),
        // None of these is a time, and so for ever.
        ("2020-01-01 00:00:00 +0060", false),
        ("2020-01-01 00:00:00 +2400", false),
        ("2020-02-30 00:00:00 +0000", false),
        ("2020-01-01 24:00:00 +0000", false),
        ("2020-01-01 00:00:00 KST", false),
    ] {
        let dir = server(&[(BANNED, &format!("[{}]", ban_until("Alex", expires)))]);
        assert_eq!(
            read(dir.path()).unwrap().banned.is_empty(),
            over,
            "{expires}"
        );
        assert_eq!(holds(dir.path(), &ban).unwrap(), !over, "{expires}");
    }
}

#[test]
fn the_last_entry_of_an_address_is_found_however_it_is_written() {
    const SHORT: &str = "2001:db8::1";
    const LONG: &str = "2001:0db8:0:0:0:0:0:1";
    let ban = Edit::BanIp {
        ip: ip(SHORT),
        reason: None,
    };
    for (first, second) in [(SHORT, LONG), (LONG, SHORT)] {
        let ran_out_last = format!(
            "[{},{}]",
            ban_until(first, "forever"),
            ban_until(second, PAST)
        );
        let dir = server(&[(BANNED_IPS, ran_out_last.as_str())]);
        assert!(read(dir.path()).unwrap().banned_ips.is_empty(), "{first}");
        assert!(!holds(dir.path(), &ban).unwrap());
        done(&dir, &ban);
        assert!(holds(dir.path(), &ban).unwrap());

        let runs_last = format!(
            "[{},{}]",
            ban_until(first, PAST),
            ban_until(second, "forever")
        );
        let dir = server(&[(BANNED_IPS, runs_last.as_str())]);
        assert_eq!(read(dir.path()).unwrap().banned_ips.len(), 1);
        assert!(edit(dir.path(), &ban, now()).unwrap().is_none());
    }
}

/// It could be about anybody, so it is not passed over.
#[test]
fn an_entry_that_cannot_be_taken_in_whole_makes_the_list_unreadable() {
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    for custom in ["1e400", deep.as_str()] {
        let ops = format!(r#"[{{"uuid":"{JEB}","name":"jeb_","level":2,"custom":{custom}}}]"#);
        let dir = server(&[(OPS, ops.as_str()), (WHITELIST, REAL_WHITELIST)]);
        let lists = read(dir.path()).unwrap();
        assert_eq!(lists.unread, [List::Ops]);
        assert_eq!(lists.whitelist.len(), 1);
        for change in changes_of(List::Ops) {
            unreadable(edit(dir.path(), &change, now()), OPS);
            unreadable(holds(dir.path(), &change), OPS);
        }
        assert_eq!(text(&dir, OPS), ops);
    }
}

#[test]
fn many_doubles_are_taken_out_at_once() {
    let doubles = vec![r#"{"name":"jeb_","note":"the same again"}"#; 10_000];
    let all = format!("[{}]", doubles.join(","));
    let dir = server(&[(WHITELIST, all.as_str())]);
    let started = std::time::Instant::now();
    let taken = done(&dir, &Edit::Disallow(jeb()));
    assert_eq!(text(&dir, WHITELIST), "[]");
    undo(dir.path(), &taken).unwrap();
    // The first of them is now written as the server writes it, the rest follow.
    assert_eq!(
        text(&dir, WHITELIST),
        format!("[\n  {}\n]", doubles.join(",\n  "))
    );
    // One pass takes a moment; a pass for each of them takes minutes.
    let took = started.elapsed();
    assert!(took < Duration::from_secs(20), "{took:?}");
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
    assert_eq!(read(dir.path()).unwrap().whitelist_on, Some(true));
    assert!(!dir.path().join(WHITELIST).exists());
    undo(dir.path(), &on).unwrap();
    assert_eq!(text(&dir, PROPERTIES), before);

    let dir = server(&[(PROPERTIES, "white-list=true\n")]);
    let off = done(&dir, &Edit::WhitelistOn(false));
    assert_eq!(text(&dir, PROPERTIES), "white-list=false\n");
    undo(dir.path(), &off).unwrap();
    assert_eq!(text(&dir, PROPERTIES), "white-list=true\n");
}

/// The game has a way of its own for what the file does not say, and it is not
/// the same in every version. So what is asked for is written, whichever it is.
#[test]
fn a_whitelist_the_settings_do_not_name_is_written_either_way() {
    for settings in [None, Some("motd=x\n")] {
        for on in [false, true] {
            let dir = server(&[]);
            if let Some(settings) = settings {
                fs::write(dir.path().join(PROPERTIES), settings).unwrap();
            }
            let edit = Edit::WhitelistOn(on);
            assert!(!holds(dir.path(), &edit).unwrap(), "{settings:?} {on}");

            let back = done(&dir, &edit);

            assert_eq!(read(dir.path()).unwrap().whitelist_on, Some(on));
            assert!(holds(dir.path(), &edit).unwrap());
            // The way back is to what was in effect, which was not this.
            undo(dir.path(), &back).unwrap();
            assert_eq!(read(dir.path()).unwrap().whitelist_on, Some(!on));
        }
    }
}

#[test]
fn the_game_has_the_whitelist_on_by_itself_since_26_3() {
    for game in ["26.3", "26.3.1", "26.3-rc-1", "26.4", "26.4.1", "27.1"] {
        assert!(whitelist_by_default(game), "{game}");
    }
    for game in [
        "26.2",
        "26.2.1",
        "26.1.1",
        "1.21.11",
        "1.20.1",
        "1.8.9",
        "3D Shareware v1.34",
        "",
    ] {
        assert!(!whitelist_by_default(game), "{game}");
    }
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
        // Nor is it asked about.
        let asked = holds(dir.path(), &change);
        assert!(matches!(asked, Err(Error::BadValue { .. })), "{change:?}");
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
    let store = Arc::new(Store::open(&paths).unwrap());
    let modrinth =
        mcsm_core::content::modrinth::Modrinth::at(http.clone(), "http://127.0.0.1:9".into());
    let contents = mcsm_core::content::Contents::new(&paths, store.clone(), http.clone(), modrinth);
    let ctx = CoreCtx {
        paths: paths.clone(),
        contents,
        store,
        java: Arc::new(java),
        catalog: Catalog::open(&paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
        plans: Arc::new(PlanStore::open(&paths)),
        cores: mcsm_core::cores::Cores::open(&paths),
        reach: mcsm_core::reach::Reach::open(&paths),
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
    let supervisor = on_tokio(|| Supervisor::with_options(ctx.clone(), options));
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

/// A server "a" that is listed and off, with these settings and `REAL_OPS`.
fn off_server(settings: &str) -> (Arc<Supervisor>, PathBuf, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
    let http = Arc::new(Http::new(&paths).unwrap());
    let java = JavaStore::new(&paths)
        .with_sources("http://127.0.0.1:9/all.json", "http://127.0.0.1:9/adoptium");
    let store = Arc::new(Store::open(&paths).unwrap());
    let modrinth =
        mcsm_core::content::modrinth::Modrinth::at(http.clone(), "http://127.0.0.1:9".into());
    let contents = mcsm_core::content::Contents::new(&paths, store.clone(), http.clone(), modrinth);
    let ctx = CoreCtx {
        paths: paths.clone(),
        contents,
        store,
        java: Arc::new(java),
        catalog: Catalog::open(&paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
        plans: Arc::new(PlanStore::open(&paths)),
        cores: mcsm_core::cores::Cores::open(&paths),
        reach: mcsm_core::reach::Reach::open(&paths),
        http,
    };
    let supervisor = on_tokio(|| Supervisor::with_options(ctx.clone(), Options::default()));
    let folder = paths.servers.join("a");
    ctx.store.add(&folder, &config("a", "")).unwrap();
    fs::write(folder.join(PROPERTIES), settings).unwrap();
    fs::write(folder.join(OPS), REAL_OPS).unwrap();
    (supervisor, folder, dir)
}

/// The lock the game holds on the world it has open, while this is kept.
fn game_holds(folder: &Path, world: &str) -> fs::File {
    fs::create_dir_all(folder.join(world)).unwrap();
    let lock = fs::File::create(folder.join(world).join("session.lock")).unwrap();
    lock.try_lock().unwrap();
    lock
}

/// `server.properties` as the settings page names it.
fn properties_file() -> ConfigFile {
    ConfigFile {
        path: PROPERTIES.to_string(),
        label: PROPERTIES.to_string(),
        format: Format::Properties,
    }
}

fn set(key: &str, value: &str) -> Vec<(Vec<String>, config::Value)> {
    vec![(
        vec![key.to_string()],
        config::Value::Text(value.to_string()),
    )]
}

// Another program runs it: it keeps the lists it read at its start.
#[test]
fn who_may_come_in_is_not_written_while_the_world_is_open_elsewhere() {
    let settings = "level-name=my world\nwhite-list=false\nmotd=a\n";
    let (supervisor, folder, _dir) = off_server(settings);
    let before = supervisor
        .edit_lists("a", &Edit::Deop(jeb()))
        .unwrap()
        .unwrap();
    let ops = fs::read(folder.join(OPS)).unwrap();
    let held = game_holds(&folder, "my world");

    let elsewhere = |refused: Result<(), Error>| {
        assert!(
            matches!(&refused, Err(Error::RunsElsewhere(id)) if id == "a"),
            "{refused:?}"
        );
    };
    let properties = properties_file();
    elsewhere(supervisor.edit_lists("a", &Edit::Op(alex())).map(drop));
    elsewhere(
        supervisor
            .edit_lists("a", &Edit::WhitelistOn(true))
            .map(drop),
    );
    elsewhere(supervisor.undo_lists("a", &before));
    for key in [
        "white-list",
        "enforce-whitelist",
        "online-mode",
        "op-permission-level",
    ] {
        elsewhere(
            supervisor
                .save_config("a", &properties, &set(key, "true"))
                .map(drop),
        );
    }
    let raw = settings.replace("white-list=false", "white-list=true");
    elsewhere(
        supervisor
            .save_config_raw("a", &properties, settings, &raw)
            .map(drop),
    );
    assert_eq!(fs::read(folder.join(OPS)).unwrap(), ops);
    assert_eq!(
        fs::read_to_string(folder.join(PROPERTIES)).unwrap(),
        settings
    );

    // What says nothing of who may come in is saved as ever.
    supervisor
        .save_config("a", &properties, &set("motd", "b"))
        .unwrap();
    drop(held);
    supervisor
        .edit_lists("a", &Edit::Op(alex()))
        .unwrap()
        .unwrap();
    supervisor
        .save_config("a", &properties, &set("white-list", "true"))
        .unwrap();
}

#[test]
fn a_lock_that_cannot_be_judged_stops_nothing() {
    let (supervisor, folder, _dir) = off_server("white-list=false\n");
    // No world yet, then one that was never locked, then a folder in its place.
    supervisor.edit_lists("a", &Edit::Deop(jeb())).unwrap();
    fs::create_dir_all(folder.join("world")).unwrap();
    fs::write(folder.join("world/session.lock"), "").unwrap();
    supervisor.edit_lists("a", &Edit::Op(jeb())).unwrap();
    fs::remove_file(folder.join("world/session.lock")).unwrap();
    fs::create_dir(folder.join("world/session.lock")).unwrap();
    supervisor.edit_lists("a", &Edit::Op(alex())).unwrap();
}

// Whom a name stands for.

const ONLINE: &str = "online-mode=true\n";
const OFFLINE: &str = "online-mode=false\n";
const CACHE: &str = "usercache.json";
/// What a server without accounts makes of "Notch".
const NOTCH_OFFLINE: &str = "b50ad385-829d-3141-a216-7e7d7539ba7f";
/// Such as Geyser gives its players.
const BEDROCK: &str = "00000000-0000-0000-0009-01f2e3d4c5b6";

/// A `usercache.json` of these names, numbers and ends.
fn cache(entries: &[(&str, &str, &str)]) -> String {
    let entries: Vec<String> = entries
        .iter()
        .map(|(name, uuid, expires)| {
            format!(r#"{{"name":"{name}","uuid":"{uuid}","expiresOn":"{expires}"}}"#)
        })
        .collect();
    format!("[{}]", entries.join(","))
}

/// A list of these names and numbers.
fn listed(entries: &[(&str, &str)]) -> String {
    let entries: Vec<String> = entries
        .iter()
        .map(|(name, uuid)| format!(r#"{{"uuid":"{uuid}","name":"{name}"}}"#))
        .collect();
    format!("[{}]", entries.join(","))
}

/// Mojang as these tests have it, which answers everything alike.
async fn mojang(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any()).respond_with(answer).mount(&server).await;
    server
}

fn answer(id: &str, name: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_string(format!(r#"{{"id":"{id}","name":"{name}"}}"#))
}

/// Asks at `base`, where a test that expects no question has nothing to hear it.
fn names_at(base: String) -> Names {
    let paths = Paths::with_roots(Path::new("home"), Path::new("local"));
    Names::new(Arc::new(Http::new(&paths).unwrap())).with_base(base)
}

async fn find(mojang: &MockServer, dir: &TempDir, name: &str) -> Found {
    names_at(mojang.uri()).find(dir.path(), name).await.unwrap()
}

async fn questions(mojang: &MockServer) -> usize {
    mojang.received_requests().await.unwrap().len()
}

fn found(name: &str, uuid: &str) -> Found {
    Found::Account(account(name, uuid))
}

fn computed(name: &str) -> Found {
    Found::Account(Account {
        name: name.to_string(),
        uuid: offline_uuid(name),
    })
}

#[test]
fn an_offline_number_is_what_the_server_makes() {
    assert_eq!(
        offline_uuid("Notch"),
        Uuid::parse_str(NOTCH_OFFLINE).unwrap()
    );
}

#[tokio::test]
async fn a_name_is_found_on_the_disk_first() {
    let mojang = mojang(ResponseTemplate::new(500)).await;
    let used = cache(&[
        ("Notch", NOTCH, FUTURE),
        ("Notch", JEB, PAST),
        // A name that changed hands: the later end counts, wherever it stands.
        ("Alex", JEB, "2999-05-01 00:00:00 +0000"),
        ("Alex", NOTCH, "2999-04-01 00:00:00 +0000"),
    ]);
    let dir = server(&[(PROPERTIES, ONLINE), (CACHE, &used)]);
    // By the name in any case, and as it is written there.
    assert_eq!(find(&mojang, &dir, "nOTCH").await, found("Notch", NOTCH));
    assert_eq!(find(&mojang, &dir, "alex").await, found("Alex", JEB));

    // Without accounts, and behind a proxy, the files are believed however old.
    for (proxy, sent) in [("false", None), ("true", Some(NOTCH))] {
        let number = |name| sent.map_or_else(|| offline_uuid(name).to_string(), String::from);
        let used = cache(&[("Alex", &number("Alex"), PAST)]);
        let ops = listed(&[("jeb_", &number("jeb_"))]);
        let banned = listed(&[("Dinnerbone", &number("Dinnerbone"))]);
        let proxy = format!("settings:\n  bungeecord: {proxy}\n");
        let dir = server(&[
            (PROPERTIES, OFFLINE),
            ("spigot.yml", &proxy),
            (CACHE, &used),
            (OPS, &ops),
            (BANNED, &banned),
        ]);
        for name in ["Alex", "jeb_", "Dinnerbone"] {
            let expected = found(name, &number(name));
            assert_eq!(find(&mojang, &dir, name).await, expected);
        }
    }
    assert_eq!(questions(&mojang).await, 0);
}

/// The number of another account than any the files of these tests have.
const NEW_HOLDER: &str = "c06f8906-4c8a-4911-9c29-ea1dbd1aab82";
const NEW_HOLDER_PLAIN: &str = "c06f89064c8a49119c29ea1dbd1aab82";

/// An entry that ran out, or says no time, is of one who may not have the name
/// any more.
#[tokio::test]
async fn with_accounts_an_entry_that_ran_out_is_asked_anew() {
    let mojang = mojang(answer(NEW_HOLDER_PLAIN, "Notch")).await;
    let ran_out = cache(&[("Notch", NOTCH, PAST)]);
    let no_time = cache(&[("Notch", NOTCH, "someday")]);
    let none = listed(&[("Notch", NOTCH)]);
    let ops = listed(&[("Notch", NOTCH)]);
    for (at, used) in [&ran_out, &no_time, &none].into_iter().enumerate() {
        let dir = server(&[(PROPERTIES, ONLINE), (CACHE, used), (OPS, &ops)]);
        let found_now = find(&mojang, &dir, "Notch").await;
        assert_eq!(found_now, found("Notch", NEW_HOLDER), "{used}");
        assert_eq!(questions(&mojang).await, at + 1);
    }
}

/// What is given to a name from a row of the players goes to whoever has the
/// name now, which only the number of the row can be checked against.
#[tokio::test]
async fn the_name_of_a_row_is_asked_anew_where_it_can_have_passed_on() {
    let holds = mojang(answer(NEW_HOLDER_PLAIN, "Notch")).await;
    let anew = |mojang: &MockServer, dir: &TempDir, who: Account| {
        let (names, path) = (names_at(mojang.uri()), dir.path().to_path_buf());
        async move { names.anew(&path, &who).await.unwrap() }
    };
    let row = account("Notch", NOTCH);
    let fresh = cache(&[("Notch", NOTCH, FUTURE)]);
    let dir = server(&[(PROPERTIES, ONLINE), (CACHE, &fresh)]);
    assert_eq!(anew(&holds, &dir, row.clone()).await, found("Notch", NOTCH));
    assert_eq!(questions(&holds).await, 0);

    let ran_out = cache(&[("Notch", NOTCH, PAST)]);
    let dir = server(&[(PROPERTIES, ONLINE), (CACHE, &ran_out)]);
    let now = anew(&holds, &dir, row.clone()).await;
    assert_eq!(now, found("Notch", NEW_HOLDER));
    assert_eq!(questions(&holds).await, 1);
    let silent = mojang(ResponseTemplate::new(500)).await;
    assert_eq!(anew(&silent, &dir, row.clone()).await, Found::StartFirst);

    // Where the number is not that of an account it is the player's for good,
    // and so is that of a bridge.
    let computed = Account {
        name: "Notch".to_string(),
        uuid: offline_uuid("Notch"),
    };
    let dir = server(&[(PROPERTIES, OFFLINE), (CACHE, &ran_out)]);
    let number = Found::Account(computed.clone());
    assert_eq!(anew(&silent, &dir, computed).await, number);
    let bridged = account(".Alex", BEDROCK);
    let dir = server(&[(PROPERTIES, ONLINE)]);
    let number = Found::Account(bridged.clone());
    assert_eq!(anew(&silent, &dir, bridged).await, number);
    assert_eq!(questions(&silent).await, 1);
}

#[tokio::test]
async fn with_accounts_a_name_only_on_a_list_is_asked() {
    let mojang = mojang(answer(NEW_HOLDER_PLAIN, "Notch")).await;
    let list = listed(&[("Notch", NOTCH)]);
    for (at, file) in [OPS, WHITELIST, BANNED].into_iter().enumerate() {
        let dir = server(&[(PROPERTIES, ONLINE), (file, &list)]);
        let found_now = find(&mojang, &dir, "Notch").await;
        assert_eq!(found_now, found("Notch", NEW_HOLDER), "{file}");
        assert_eq!(questions(&mojang).await, at + 1);
    }
}

#[tokio::test]
async fn without_an_answer_a_number_that_may_have_changed_hands_gets_nothing() {
    let used = cache(&[("Notch", NOTCH, PAST)]);
    let list = listed(&[("Notch", NOTCH)]);
    let dir = server(&[
        (PROPERTIES, ONLINE),
        (CACHE, &used),
        (OPS, &list),
        (WHITELIST, &list),
        (BANNED, &list),
    ]);
    let broken = mojang(ResponseTemplate::new(500)).await;
    assert_eq!(find(&broken, &dir, "Notch").await, Found::StartFirst);
    let nobody = mojang(ResponseTemplate::new(404)).await;
    assert_eq!(find(&nobody, &dir, "Notch").await, Found::NoSuchPlayer);
    let gone = names_at(format!("http://127.0.0.1:{}", free_port()));
    assert_eq!(
        gone.find(dir.path(), "Notch").await.unwrap(),
        Found::StartFirst
    );
}

#[tokio::test]
async fn a_number_of_the_other_mode_is_not_taken() {
    let mojang = mojang(answer("069a79f444e94726a5befca90e38aaf5", "Notch")).await;
    let used = cache(&[("Notch", NOTCH_OFFLINE, FUTURE)]);
    let list = listed(&[("Notch", NOTCH_OFFLINE)]);
    let dir = server(&[(PROPERTIES, ONLINE), (CACHE, &used), (OPS, &list)]);
    assert_eq!(find(&mojang, &dir, "Notch").await, found("Notch", NOTCH));
    assert_eq!(questions(&mojang).await, 1);

    let used = cache(&[("Notch", NOTCH, FUTURE)]);
    let list = listed(&[("Notch", NOTCH)]);
    let dir = server(&[(PROPERTIES, OFFLINE), (CACHE, &used), (WHITELIST, &list)]);
    assert_eq!(find(&mojang, &dir, "Notch").await, computed("Notch"));
    assert_eq!(questions(&mojang).await, 1);
}

#[tokio::test]
async fn lists_that_name_two_numbers_are_not_believed() {
    let mojang = mojang(answer("069a79f444e94726a5befca90e38aaf5", "Notch")).await;
    let (ops, allowed) = (listed(&[("Notch", JEB)]), listed(&[("Notch", NOTCH)]));
    let files = |settings| {
        server(&[
            (PROPERTIES, settings),
            (OPS, ops.as_str()),
            (WHITELIST, allowed.as_str()),
        ])
    };
    assert_eq!(
        find(&mojang, &files(ONLINE), "Notch").await,
        found("Notch", NOTCH)
    );
    assert_eq!(questions(&mojang).await, 1);
    let dir = files(OFFLINE);
    fs::write(
        dir.path().join("spigot.yml"),
        "settings:\n  bungeecord: true\n",
    )
    .unwrap();
    assert_eq!(find(&mojang, &dir, "Notch").await, Found::StartFirst);
}

/// Without accounts "steve" and "Steve" are two people.
#[tokio::test]
async fn without_accounts_the_spelling_tells_players_apart() {
    let mojang = mojang(ResponseTemplate::new(500)).await;
    let big = offline_uuid("Steve").to_string();
    let small = offline_uuid("steve").to_string();
    let used = cache(&[
        ("Steve", &big, "2027-05-01 00:00:00 +0000"),
        ("steve", &small, "2027-04-01 00:00:00 +0000"),
    ]);
    let dir = server(&[(PROPERTIES, OFFLINE), (CACHE, &used)]);
    assert_eq!(find(&mojang, &dir, "steve").await, computed("steve"));
    assert_eq!(find(&mojang, &dir, "Steve").await, computed("Steve"));
    // Neither is it: the later one, as it is written.
    assert_eq!(find(&mojang, &dir, "STEVE").await, computed("Steve"));
    let allowed = listed(&[("Steve", &big)]);
    let operators = listed(&[("steve", &small)]);
    let dir = server(&[
        (PROPERTIES, OFFLINE),
        (WHITELIST, &allowed),
        (OPS, &operators),
    ]);
    assert_eq!(find(&mojang, &dir, "Steve").await, computed("Steve"));
    assert_eq!(find(&mojang, &dir, "steve").await, computed("steve"));
}

#[tokio::test]
async fn mojang_is_asked_for_nothing_but_the_name() {
    let mojang = mojang(answer("069a79f444e94726a5befca90e38aaf5", "Notch")).await;
    let dir = server(&[(PROPERTIES, ONLINE)]);
    assert_eq!(find(&mojang, &dir, "notch").await, found("Notch", NOTCH));
    let asked = mojang.received_requests().await.unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].method.as_str(), "GET");
    assert_eq!(asked[0].url.path(), "/minecraft/profile/lookup/name/notch");
    assert_eq!(asked[0].url.query(), None);
    assert!(asked[0].body.is_empty());
}

#[tokio::test]
async fn a_name_nobody_has_is_told() {
    let mojang = mojang(ResponseTemplate::new(404)).await;
    let dir = server(&[(PROPERTIES, ONLINE)]);
    assert_eq!(find(&mojang, &dir, "nobody").await, Found::NoSuchPlayer);
}

#[tokio::test]
async fn without_an_answer_the_server_has_to_run() {
    const ID: &str = "069a79f444e94726a5befca90e38aaf5";
    let dir = server(&[(PROPERTIES, ONLINE)]);
    let long = format!(
        r#"{{"id":"{ID}","name":"Notch","more":"{}"}}"#,
        "a".repeat(4096)
    );
    let answers = [
        ResponseTemplate::new(500),
        ResponseTemplate::new(429),
        ResponseTemplate::new(403),
        ResponseTemplate::new(204),
        ResponseTemplate::new(200).set_body_string("<html></html>"),
        ResponseTemplate::new(200).set_body_string(long),
        answer(ID, "jeb_"),
        answer(&ID[1..], "Notch"),
        answer(NOTCH, "Notch"),
        answer("069a79f444e94726a5befca90e38aafz", "Notch"),
    ];
    for (at, answer) in answers.into_iter().enumerate() {
        let mojang = mojang(answer).await;
        let found = find(&mojang, &dir, "Notch").await;
        assert_eq!(found, Found::StartFirst, "answer {at}");
    }
    let nobody = names_at(format!("http://127.0.0.1:{}", free_port()));
    assert_eq!(
        nobody.find(dir.path(), "Notch").await.unwrap(),
        Found::StartFirst
    );
}

#[tokio::test]
async fn behind_a_proxy_only_the_disk_is_asked() {
    let mojang = mojang(ResponseTemplate::new(500)).await;
    let used = cache(&[("Notch", NOTCH, FUTURE), ("jeb_", NOTCH_OFFLINE, FUTURE)]);
    let proxies = [
        (
            "config/paper-global.yml",
            "proxies:\n  velocity:\n    enabled: true\n",
        ),
        (
            "paper.yml",
            "settings:\n  velocity-support:\n    enabled: true\n",
        ),
        ("spigot.yml", "settings:\n  bungeecord: true\n"),
        // What cannot be read may say so.
        ("spigot.yml", "settings: [\n"),
        ("config/paper-global.yml", "a: b: c\n"),
        ("spigot.yml", "settings: &kept\n  bungeecord: false\n"),
        (
            "config/paper-global.yml",
            "proxies: !!map\n  velocity:\n    enabled: false\n",
        ),
        (
            "paper.yml",
            "off: &off\n  enabled: false\nsettings:\n  velocity-support: *off\n",
        ),
        (
            "spigot.yml",
            "off: &off\n  bungeecord: false\nsettings:\n  <<: *off\n",
        ),
        ("spigot.yml", "- settings\n"),
    ];
    for (file, text) in proxies {
        let dir = server(&[(PROPERTIES, OFFLINE), (CACHE, &used)]);
        fs::create_dir_all(dir.path().join("config")).unwrap();
        fs::write(dir.path().join(file), text).unwrap();
        // Whatever kind the proxy gave them.
        assert_eq!(find(&mojang, &dir, "Notch").await, found("Notch", NOTCH));
        assert_eq!(
            find(&mojang, &dir, "jeb_").await,
            found("jeb_", NOTCH_OFFLINE)
        );
        assert_eq!(
            find(&mojang, &dir, "Alex").await,
            Found::StartFirst,
            "{file}: {text:?}"
        );
    }
    // None of them says so.
    let dir = server(&[
        (PROPERTIES, OFFLINE),
        (
            "spigot.yml",
            // What is not followed beside the switch does not hide it.
            "a: &a 1\nsettings:\n  bungeecord: false\n  other: *a\n",
        ),
        (
            "paper.yml",
            "settings:\n  velocity-support:\n    enabled: false\n",
        ),
    ]);
    fs::create_dir_all(dir.path().join("config")).unwrap();
    fs::write(
        dir.path().join("config/paper-global.yml"),
        "proxies:\n  velocity:\n    enabled: false\n    online-mode: true\n",
    )
    .unwrap();
    assert_eq!(find(&mojang, &dir, "Alex").await, computed("Alex"));
    assert_eq!(questions(&mojang).await, 0);
}

#[tokio::test]
async fn a_bedrock_name_is_only_found_on_the_disk() {
    let mojang = mojang(ResponseTemplate::new(404)).await;
    let used = cache(&[(".Steve", BEDROCK, PAST)]);
    let allowed = listed(&[(".Kai", BEDROCK)]);
    for settings in [ONLINE, OFFLINE] {
        let dir = server(&[
            (PROPERTIES, settings),
            (CACHE, &used),
            (WHITELIST, &allowed),
        ]);
        assert_eq!(
            find(&mojang, &dir, ".steve").await,
            found(".Steve", BEDROCK)
        );
        assert_eq!(find(&mojang, &dir, ".kai").await, found(".Kai", BEDROCK));
        assert_eq!(find(&mojang, &dir, ".Alex").await, Found::StartFirst);
    }
    assert_eq!(questions(&mojang).await, 0);
}

#[tokio::test]
async fn a_bad_name_is_refused_before_any_question() {
    let mojang = mojang(ResponseTemplate::new(404)).await;
    let dir = server(&[(PROPERTIES, ONLINE)]);
    let names = names_at(mojang.uri());
    for name in ["", "a b", "Notch\n", "../x", "..a", "seventeen_letters"] {
        let refused = names.find(dir.path(), name).await;
        assert!(
            matches!(&refused, Err(Error::BadValue { key, .. }) if key == "name"),
            "{name:?}: {refused:?}"
        );
    }
    assert_eq!(questions(&mojang).await, 0);
}

// Who was there.

/// A player file in `folder` of the server, written `day` days after 1970.
fn player_file(dir: &TempDir, folder: &str, uuid: &str, day: u64) {
    let folder = dir.path().join(folder);
    fs::create_dir_all(&folder).unwrap();
    let file = fs::File::create(folder.join(format!("{uuid}.dat"))).unwrap();
    file.set_modified(day_of(day)).unwrap();
}

fn day_of(day: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(day * 86_400)
}

/// A number of its own, of the kind accounts have.
fn numbered(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn person_names(persons: &[Person]) -> Vec<&str> {
    persons.iter().map(|person| &*person.name).collect()
}

#[test]
fn everyone_is_listed_once_in_order() {
    let [jeb_n, alice, bob, carol, zed] = [1, 2, 3, 4, 5].map(numbered);
    let used = cache(&[
        ("jeb_", &jeb_n, FUTURE),
        ("Carol", &carol, FUTURE),
        ("Alice", &alice, FUTURE),
        ("Bob", &bob, FUTURE),
    ]);
    // Twice, as the server takes it too: the last one counts.
    let ops = format!(
        r#"[{{"uuid":"{jeb_n}","name":"jeb_","level":4}},{{"uuid":"{jeb_n}","name":"jeb_","level":2}}]"#
    );
    // Under an older name: the one of the cache is newer.
    let allowed = listed(&[("Zed", &zed), ("OldAlice", &alice)]);
    let banned = format!(r#"[{{"uuid":"{bob}","name":"Bob","reason":"griefing"}}]"#);
    let addresses = r#"[{"ip":"2001:db8::1","reason":"a"},{"ip":"203.0.113.7"},
        {"ip":"2001:0db8::0001","reason":"b"}]"#;
    let dir = server(&[
        (PROPERTIES, "online-mode=true\nwhite-list=true\n"),
        (CACHE, &used),
        (OPS, &ops),
        (WHITELIST, &allowed),
        (BANNED, &banned),
        (BANNED_IPS, addresses),
    ]);
    player_file(&dir, "world/playerdata", &jeb_n, 10);
    player_file(&dir, "world/playerdata", &bob, 20);
    player_file(&dir, "world/playerdata", &alice, 30);
    // Whose name nothing says.
    player_file(&dir, "world/playerdata", &numbered(99), 40);

    let online = ["JEB_", "Newcomer", "Newcomer"].map(String::from);
    let found = people(dir.path(), &online).unwrap();
    assert_eq!(
        person_names(&found.persons),
        ["JEB_", "Newcomer", "Alice", "Bob", "Carol", "Zed"]
    );
    let person = |name: &str, number: Option<&String>| Person {
        name: name.to_string(),
        uuid: number.map(|number| Uuid::parse_str(number).unwrap()),
        trusted: number.is_some(),
        online: false,
        last: None,
        op: None,
        allowed: false,
        ban: None,
    };
    let expected = [
        Person {
            online: true,
            last: Some(day_of(10)),
            op: Some(2),
            ..person("JEB_", Some(&jeb_n))
        },
        Person {
            online: true,
            ..person("Newcomer", None)
        },
        Person {
            last: Some(day_of(30)),
            allowed: true,
            ..person("Alice", Some(&alice))
        },
        Person {
            last: Some(day_of(20)),
            ban: Some(Ban {
                who: account("Bob", &bob),
                reason: Some("griefing".to_string()),
                created: None,
            }),
            ..person("Bob", Some(&bob))
        },
        person("Carol", Some(&carol)),
        Person {
            allowed: true,
            ..person("Zed", Some(&zed))
        },
    ];
    assert_eq!(found.persons, expected);
    let addresses: Vec<_> = found
        .banned_ips
        .iter()
        .map(|ban| (&*ban.ip, ban.reason.as_deref()))
        .collect();
    assert_eq!(
        addresses,
        [("2001:0db8::0001", Some("b")), ("203.0.113.7", None)]
    );
    assert_eq!(found.whitelist_on, Some(true));
    assert!(found.online_mode);
    assert!(found.unread.is_empty());

    fs::write(dir.path().join(OPS), "[").unwrap();
    assert_eq!(people(dir.path(), &[]).unwrap().unread, [List::Ops]);
}

/// Review focus 1: the mode was switched, and the files still have the numbers of
/// the other one.
#[test]
fn a_number_of_the_other_mode_gets_no_rights_from_the_people() {
    let gone = offline_uuid("Gone").to_string();
    let used = cache(&[("Gone", &gone, FUTURE)]);
    let ops = listed(&[("Old", NOTCH_OFFLINE)]);
    let allowed = listed(&[(".Steve", BEDROCK)]);
    let dir = server(&[
        (PROPERTIES, ONLINE),
        (CACHE, &used),
        (OPS, &ops),
        (WHITELIST, &allowed),
    ]);
    let found = people(dir.path(), &["old".to_string()]).unwrap().persons;
    // Who is there now is not the one on the list, and who only the cache knows
    // under such a number is nobody.
    assert_eq!(person_names(&found), ["old", ".Steve", "Old"]);
    assert_eq!((found[0].uuid, found[0].trusted), (None, false));
    assert!(found[0].online && found[0].op.is_none());
    // Kept with its number, so that it can be taken off the list.
    assert_eq!(found[2].uuid, Some(Uuid::parse_str(NOTCH_OFFLINE).unwrap()));
    assert!(!found[2].trusted);
    assert_eq!(found[2].op, Some(0));
    assert!(found[1].trusted);
}

#[test]
fn who_is_there_is_the_one_the_server_now_means() {
    // A name that changed hands: of the two, the one who was there later.
    let (before, since) = (numbered(1), numbered(2));
    let used = cache(&[
        ("Bob", &since, "2027-05-01 00:00:00 +0000"),
        ("Bob", &before, "2027-04-01 00:00:00 +0000"),
    ]);
    let ops = listed(&[("Bob", &since)]);
    let dir = server(&[(CACHE, &used), (OPS, &ops)]);
    let found = people(dir.path(), &["Bob".to_string()]).unwrap().persons;
    assert_eq!(found.len(), 2);
    assert!(found[0].online && !found[1].online);
    assert_eq!(found[0].uuid, Some(Uuid::parse_str(&since).unwrap()));

    // Without accounts "steve" is not "Steve".
    let big = offline_uuid("Steve").to_string();
    let used = cache(&[("Steve", &big, FUTURE)]);
    let dir = server(&[(PROPERTIES, OFFLINE), (CACHE, &used)]);
    let found = people(dir.path(), &["steve".to_string()]).unwrap().persons;
    assert_eq!(person_names(&found), ["steve", "Steve"]);
}

#[test]
fn without_accounts_who_is_there_has_the_number_of_their_very_name() {
    let (big, small) = (offline_uuid("Steve"), offline_uuid("steve"));
    let ops = listed(&[("Steve", &big.to_string())]);
    let used = cache(&[("Steve", &big.to_string(), FUTURE)]);
    let dir = server(&[(PROPERTIES, OFFLINE), (CACHE, &used), (OPS, &ops)]);
    player_file(&dir, "world/playerdata", &small.to_string(), 10);
    let found = people(dir.path(), &["steve".to_string()]).unwrap().persons;
    let rows: Vec<_> = found
        .iter()
        .map(|p| (&*p.name, p.uuid, p.trusted, p.online, p.op))
        .collect();
    assert_eq!(
        rows,
        [
            ("steve", Some(small), true, true, None),
            ("Steve", Some(big), true, false, Some(0)),
        ]
    );
    assert_eq!(found[0].last, Some(day_of(10)));

    // The very name is the row on the disk.
    let found = people(dir.path(), &["Steve".to_string()]).unwrap().persons;
    assert_eq!(person_names(&found), ["Steve"]);
    assert!(found[0].online && found[0].trusted && found[0].op.is_some());
    // What cannot be a name is given no number.
    let found = people(dir.path(), &["Welcome home!".to_string()]).unwrap();
    assert_eq!(found.persons[0].uuid, None);
    assert!(!found.persons[0].trusted);
}

#[tokio::test]
async fn without_accounts_a_number_is_that_of_the_name_written_with_it() {
    let mojang = mojang(ResponseTemplate::new(500)).await;
    let other = offline_uuid("Alice").to_string();
    let used = cache(&[("Bob", &other, FUTURE)]);
    let ops = listed(&[("Bob", &other)]);
    let dir = server(&[(PROPERTIES, OFFLINE), (CACHE, &used), (OPS, &ops)]);
    assert_eq!(find(&mojang, &dir, "Bob").await, computed("Bob"));
    let found = people(dir.path(), &[]).unwrap().persons;
    assert_eq!(person_names(&found), ["Bob"]);
    assert_eq!(found[0].uuid, Some(offline_uuid("Alice")));
    assert!(!found[0].trusted);
}

#[test]
fn a_name_with_a_dot_is_matched_in_any_case() {
    let used = cache(&[(".Steve", BEDROCK, FUTURE)]);
    let dir = server(&[(PROPERTIES, OFFLINE), (CACHE, &used)]);
    let online = [".steve", ".Kai"].map(String::from);
    let found = people(dir.path(), &online).unwrap().persons;
    assert_eq!(person_names(&found), [".Kai", ".steve"]);
    assert_eq!(found[1].uuid, Some(Uuid::parse_str(BEDROCK).unwrap()));
    // Only Geyser knows the number of the other one.
    assert_eq!(found[0].uuid, None);
}

/// The game writes the newest first, and may write two of the same time.
#[tokio::test]
async fn of_entries_of_the_same_time_the_first_written_is_the_latest() {
    let mojang = mojang(ResponseTemplate::new(500)).await;
    for end in [FUTURE, ""] {
        let used = cache(&[("Alex", JEB, end), ("Alex", NOTCH, end)]);
        let dir = server(&[
            (PROPERTIES, OFFLINE),
            ("spigot.yml", "settings:\n  bungeecord: true\n"),
            (CACHE, &used),
        ]);
        assert_eq!(find(&mojang, &dir, "Alex").await, found("Alex", JEB));
        let persons = people(dir.path(), &["Alex".to_string()]).unwrap().persons;
        assert!(persons[0].online);
        assert_eq!(persons[0].uuid, Some(Uuid::parse_str(JEB).unwrap()));
    }
    assert_eq!(questions(&mojang).await, 0);
}

#[test]
fn the_last_time_is_that_of_the_newer_player_file() {
    let (a, b) = (numbered(1), numbered(2));
    let used = cache(&[("A", &a, FUTURE), ("B", &b, FUTURE)]);
    let dir = server(&[(PROPERTIES, "level-name=realm\n"), (CACHE, &used)]);
    // Where they were before 26.1, and where they are since.
    player_file(&dir, "realm/playerdata", &a, 10);
    player_file(&dir, "realm/players/data", &a, 20);
    player_file(&dir, "realm/playerdata", &b, 40);
    player_file(&dir, "realm/players/data", &b, 30);
    player_file(&dir, "world/playerdata", &a, 99);
    fs::write(dir.path().join(format!("realm/playerdata/{a}.dat_old")), "").unwrap();
    let found = people(dir.path(), &[]).unwrap().persons;
    let times: Vec<_> = found
        .iter()
        .map(|person| (&*person.name, person.last))
        .collect();
    assert_eq!(times, [("B", Some(day_of(40))), ("A", Some(day_of(20)))]);
}

#[test]
fn only_plain_files_of_the_server_give_times() {
    let a = numbered(1);
    let used = cache(&[("A", &a, FUTURE)]);
    let elsewhere = server(&[]);
    player_file(&elsewhere, "playerdata", &a, 10);
    player_file(&elsewhere, "players/data", &a, 10);
    let last = |dir: &TempDir| people(dir.path(), &[]).unwrap().persons[0].last;

    // The world is a link.
    let dir = server(&[(CACHE, &used)]);
    junction(&dir.path().join("world"), elsewhere.path());
    assert_eq!(last(&dir), None);
    // Folders in it are.
    let dir = server(&[(CACHE, &used)]);
    let world = dir.path().join("world");
    fs::create_dir(&world).unwrap();
    junction(
        &world.join("playerdata"),
        &elsewhere.path().join("playerdata"),
    );
    junction(&world.join("players"), &elsewhere.path().join("players"));
    assert_eq!(last(&dir), None);
    // A folder and a link where a file would be.
    let dir = server(&[(CACHE, &used)]);
    fs::create_dir_all(dir.path().join(format!("world/playerdata/{a}.dat"))).unwrap();
    fs::create_dir_all(dir.path().join("world/players/data")).unwrap();
    let link = dir.path().join(format!("world/players/data/{a}.dat"));
    junction(&link, elsewhere.path());
    assert_eq!(last(&dir), None);
}

#[test]
fn those_on_a_list_are_never_cut_off() {
    let entries: Vec<(String, String)> = (0..250)
        .map(|n| (format!("p{n:03}"), numbered(n)))
        .collect();
    let used: Vec<(&str, &str, &str)> = entries
        .iter()
        .map(|(name, uuid)| (name.as_str(), uuid.as_str(), FUTURE))
        .collect();
    let ops = listed(&[("p000", &entries[0].1)]);
    let dir = server(&[(CACHE, &cache(&used)), (OPS, &ops)]);
    for (n, (_, uuid)) in entries.iter().enumerate() {
        player_file(&dir, "world/playerdata", uuid, n as u64 + 1);
    }
    let found = people(dir.path(), &["p001".to_string()]).unwrap().persons;
    let names = person_names(&found);
    // The one who is there, the 200 latest of the others, and the operator.
    assert_eq!(names.len(), 202);
    assert_eq!(names[..2], ["p001", "p249"]);
    assert_eq!(names[200..], ["p050", "p000"]);
}

#[test]
fn a_broken_cache_does_not_hide_the_lists() {
    let ops = listed(&[("jeb_", JEB)]);
    let whole = cache(&[("Notch", NOTCH, FUTURE)]);
    let large = format!("{whole}{}", " ".repeat(5 * 1024 * 1024));
    let odd = format!(r#"[1,null,{{"name":"x"}},{}"#, &whole[1..]);
    for (used, read) in [
        (&whole[..whole.len() - 3], false),
        ("{}", false),
        (&large, false),
        // Entries that are none are passed over.
        (&odd, true),
    ] {
        let dir = server(&[(CACHE, used), (OPS, &ops)]);
        let found = people(dir.path(), &[]).unwrap();
        let expected: &[&str] = if read { &["jeb_", "Notch"] } else { &["jeb_"] };
        assert_eq!(person_names(&found.persons), expected);
        assert!(found.unread.is_empty());
    }
}

#[test]
fn the_time_of_a_ban_is_told_as_the_file_writes_it() {
    let dir = server(&[
        (
            BANNED,
            &format!(
                r#"[{{"uuid":"{NOTCH}","name":"Notch","created":"2026-12-18 09:30:00 +0900"}},
            {{"uuid":"{JEB}","name":"jeb_","created":"the other day"}}]"#
            ),
        ),
        (
            BANNED_IPS,
            r#"[{"ip":"203.0.113.50","created":"2026-12-18 00:30:00 +0000"}]"#,
        ),
    ]);
    let lists = read(dir.path()).unwrap();
    // The same moment, written in two zones.
    let moment = UNIX_EPOCH + Duration::from_secs(1_797_553_800);
    assert_eq!(lists.banned[0].created_at(), Some(moment));
    assert_eq!(lists.banned[1].created_at(), None);
    assert_eq!(lists.banned_ips[0].created_at(), Some(moment));
}

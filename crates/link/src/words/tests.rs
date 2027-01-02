use serde_json::{Value, json};

use super::*;

const URL: &str = "https://cdn.modrinth.com/data/AANobbMI/versions/x1/sodium%2B1.jar";
const PAGE: &str = "https://www.curseforge.com/minecraft/mc-mods/jei/files/1";

fn card() -> ServerCard {
    ServerCard {
        id: "0b9c7f6e-2a9d-4d5c-9a43-0d8f3b1f2a10".to_string(),
        name: "참나무 마을".to_string(),
        kind: Kind::Arclight,
        game: "1.20.1".to_string(),
        loader: Some(Loader {
            kind: LoaderKind::NeoForge,
            version: Some("47.1.106".to_string()),
        }),
        state: State::On,
        online: 3,
        address: Some("203.0.113.7:25565".to_string()),
        forward: None,
        ports: vec![
            Port {
                number: 25565,
                proto: Proto::Tcp,
            },
            Port {
                number: 24454,
                proto: Proto::Udp,
            },
        ],
        list: 7,
        let_in: Some(false),
        max: 20,
    }
}

/// A card with an id of its own.
fn numbered_card(at: usize) -> ServerCard {
    ServerCard {
        id: at.to_string(),
        ..card()
    }
}

fn told() -> Told {
    Told {
        version: VERSION,
        servers: vec![card()],
        left_out: 0,
        sees: false,
    }
}

fn file() -> File {
    File {
        place: Place::Mod,
        name: "sodium+1.jar".to_string(),
        title: "Sodium".to_string(),
        number: Some("0.5.8".to_string()),
        size: 1234,
        sha512: std::array::from_fn(|at| at as u8),
        must: true,
        from: Source::Modrinth {
            url: URL.to_string(),
            project: "AANobbMI".to_string(),
            version: "x1".to_string(),
        },
    }
}

fn pack() -> Pack {
    Pack {
        list: 7,
        memory_mb: 4096,
        jvm: vec!["-XX:+UseG1GC".to_string()],
        modpack: Some(Modpack {
            title: "A pack".to_string(),
            number: None,
            size: 10,
            sha512: [9; 64],
            must: false,
            from: Source::Host,
        }),
        files: vec![
            file(),
            File {
                place: Place::ResourcePack,
                name: "a.zip".to_string(),
                number: None,
                must: false,
                from: Source::Host,
                ..file()
            },
            File {
                place: Place::Shader,
                name: "b.zip".to_string(),
                from: Source::Web {
                    page: PAGE.to_string(),
                },
                ..file()
            },
        ],
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    }
}

fn body(frame: Vec<u8>) -> Vec<u8> {
    let (head, body) = frame.split_at(4);
    assert_eq!(body_length(head.try_into().unwrap()), Ok(body.len()));
    body.to_vec()
}

fn json_of(frame: Result<Vec<u8>>) -> Value {
    serde_json::from_slice(&body(frame.unwrap())).unwrap()
}

fn read_told(json: &Value) -> Result<Told> {
    Told::read(&serde_json::to_vec(json).unwrap())
}

fn read_pack(json: &Value) -> Result<Pack> {
    Pack::read(&serde_json::to_vec(json).unwrap())
}

/// What is written of a good list, with one part of it replaced.
fn told_with(at: &str, value: Value) -> Result<Told> {
    let mut json = json_of(told().frame());
    *json.pointer_mut(at).expect(at) = value;
    read_told(&json)
}

fn pack_with(at: &str, value: Value) -> Result<Pack> {
    let mut json = json_of(pack().frame());
    *json.pointer_mut(at).expect(at) = value;
    read_pack(&json)
}

#[test]
fn what_is_said_is_read_as_it_was_written() {
    assert_eq!(Told::read(&body(told().frame().unwrap())), Ok(told()));
    assert_eq!(Pack::read(&body(pack().frame().unwrap())), Ok(pack()));
    let id = || "a1".to_string();
    for ask in [
        Ask::Servers,
        Ask::Watch,
        Ask::Pack { id: id() },
        Ask::Bytes {
            sha512: [255; 64],
            from: 9,
        },
        Ask::Game {
            id: id(),
            port: 25565,
        },
        Ask::Udp {
            id: id(),
            port: 24454,
        },
    ] {
        assert_eq!(Ask::read(&body(ask.frame().unwrap())), Ok(ask));
    }
}

#[test]
fn the_words_are_the_same_from_one_build_to_the_next() {
    let ask = Ask::Bytes {
        sha512: [0xab; 64],
        from: 1,
    };
    assert_eq!(
        json_of(ask.frame()),
        json!({"ask": "bytes", "sha512": "ab".repeat(64), "from": 1})
    );
    let json = json_of(pack().frame());
    assert_eq!(json.pointer("/files/0/place"), Some(&json!("mod")));
    assert_eq!(json.pointer("/files/1/place"), Some(&json!("resourcepack")));
    assert_eq!(json.pointer("/files/1/from"), Some(&json!({"at": "host"})));
    let json = json_of(told().frame());
    assert_eq!(json.pointer("/servers/0/kind"), Some(&json!("arclight")));
    assert_eq!(
        json.pointer("/servers/0/loader/kind"),
        Some(&json!("neoforge"))
    );
    assert_eq!(json.pointer("/version"), Some(&json!(1)));
    assert_eq!(json.pointer("/left_out"), None);
}

#[test]
fn what_a_newer_one_adds_passes() {
    let mut json = json_of(told().frame());
    json["motd"] = json!("new");
    json["servers"][0]["icon"] = json!({"a": [1]});
    json["servers"][0]["loader"]["channel"] = json!("beta");
    json["servers"][0]["ports"][0]["name"] = json!("game");
    assert_eq!(read_told(&json), Ok(told()));
    let mut json = json_of(pack().frame());
    json["files"][0]["icon"] = json!("x");
    json["files"][0]["from"]["mirror"] = json!("x");
    json["modpack"]["loader"] = json!("x");
    assert_eq!(read_pack(&json), Ok(pack()));
}

#[test]
fn a_value_that_is_not_known_leaves_out_only_what_has_it() {
    for at in ["/kind", "/loader/kind"] {
        let mut json = json_of(told().frame());
        let other = json["servers"][0].clone();
        json["servers"].as_array_mut().unwrap().push(other);
        *json.pointer_mut(&format!("/servers/0{at}")).unwrap() = json!("from the future");
        let read = read_told(&json).unwrap();
        assert_eq!(read.servers, [card()], "{at}");
        assert_eq!(read.left_out, 1, "{at}");
    }

    let read = told_with("/servers/0/state", json!("sleeping")).unwrap();
    assert_eq!(read.servers[0].state, State::Off);
    assert_eq!(read.left_out, 0);

    let read = told_with("/servers/0/ports/1/proto", json!("quic")).unwrap();
    assert_eq!(read.servers[0].ports, card().ports[..1]);
    assert_eq!(read.left_out, 1);

    for at in ["/files/0/place", "/files/0/from/at"] {
        let read = pack_with(at, json!("from the future")).unwrap();
        assert_eq!(read.files, pack().files[1..], "{at}");
        assert_eq!(read.left_out, 1, "{at}");
    }

    let read = pack_with("/modpack/from/at", json!("from the future")).unwrap();
    assert_eq!(read.modpack, None);
    assert_eq!(read.left_out, 1);
    assert_eq!(read.files, pack().files);
}

#[test]
fn what_is_not_understood_is_refused() {
    let bad = |read: Result<Told>| assert!(matches!(read, Err(Error::Bad(_))), "{read:?}");
    bad(Told::read(b""));
    bad(Told::read(b"[]"));
    bad(Told::read(b"{\"version\":1}"));
    bad(told_with("/servers/0", json!([1])));
    bad(told_with("/servers/0", json!("text")));
    bad(told_with("/servers/0/kind", json!(3)));
    bad(told_with("/servers/0/state", json!(null)));
    bad(told_with("/servers/0/ports", json!(3)));
    bad(told_with("/servers/0/ports/0", json!(3)));
    bad(told_with("/servers/0/ports/0/number", json!(65536)));
    let sha512 = pack_with("/files/0/sha512", json!("ab"));
    assert!(matches!(sha512, Err(Error::Bad(_))), "{sha512:?}");
    let sha512 = pack_with("/files/0/sha512", json!("zz".repeat(64)));
    assert!(matches!(sha512, Err(Error::Bad(_))), "{sha512:?}");
    assert!(matches!(
        Ask::read(b"{\"ask\":\"new\"}"),
        Err(Error::Bad(_))
    ));
    // Deeper than a list ever is.
    let deep = format!("{{\"version\":1,\"servers\":{}", "[".repeat(100_000));
    bad(Told::read(deep.as_bytes()));
}

#[test]
fn a_name_cannot_leave_its_folder() {
    for name in [
        "../a.jar", "a\\b.jar", "C:a.jar", "..", "con.jar", "a.jar.", "a\nb",
    ] {
        let read = pack_with("/files/0/name", json!(name));
        assert!(matches!(read, Err(Error::Bad(_))), "{name:?}: {read:?}");
        let mut bad = pack();
        bad.files[0].name = name.to_string();
        assert!(matches!(bad.frame(), Err(Error::Bad(_))), "{name:?}");
    }
    for id in ["", "../a", "a/b", "..", "con"] {
        let read = told_with("/servers/0/id", json!(id));
        assert!(matches!(read, Err(Error::Bad(_))), "{id:?}: {read:?}");
        let body = serde_json::to_vec(&json!({"ask": "pack", "id": id})).unwrap();
        assert!(matches!(Ask::read(&body), Err(Error::Bad(_))), "{id:?}");
    }
    // These go into folders and addresses of the launcher.
    for version in [
        "", "..", "../1", "1/2", "1\\2", "1?a", "1#a", "1%2e", "-1", "1.",
    ] {
        for at in ["/servers/0/game", "/servers/0/loader/version"] {
            let read = told_with(at, json!(version));
            assert!(matches!(read, Err(Error::Bad(_))), "{version:?}: {read:?}");
        }
    }
    for version in ["26.4.1", "23w31a", "1.14 Pre-Release 5", "0.1.0+build.1"] {
        assert!(
            told_with("/servers/0/game", json!(version)).is_ok(),
            "{version}"
        );
    }
    // A project and a version go into addresses of Modrinth.
    for at in ["/files/0/from/project", "/files/0/from/version"] {
        for id in ["", "..", "a/b", "a?b"] {
            let read = pack_with(at, json!(id));
            assert!(matches!(read, Err(Error::Bad(_))), "{id:?}: {read:?}");
        }
    }
}

#[test]
fn only_addresses_of_modrinth_and_curseforge_are_taken() {
    for url in [
        "",
        "http://cdn.modrinth.com/a",
        "https://cdn.modrinth.com.example.com/a",
        "https://cdn.modrinth.com@example.com/a",
        "https://example.com/https://cdn.modrinth.com/a",
        "file:///C:/a.jar",
        "https://cdn.modrinth.com/a\nb",
    ] {
        let read = pack_with("/files/0/from/url", json!(url));
        assert!(matches!(read, Err(Error::Bad(_))), "{url:?}: {read:?}");
    }
    for page in [
        "",
        "http://www.curseforge.com/a",
        "https://www.curseforge.com.example.com/a",
        "https://example.com/a",
        "https://www.curseforge.com/a b",
        "https://www.curseforge.com/a\" --flag",
        "https://www.curseforge.com/a\\..\\b",
        "file:///C:/a",
        "calc.exe",
    ] {
        let read = pack_with("/files/2/from/page", json!(page));
        assert!(matches!(read, Err(Error::Bad(_))), "{page:?}: {read:?}");
    }
    assert!(pack_with("/files/2/from/page", json!("https://curseforge.com/a")).is_ok());
    for address in ["", "-a", "a b", "a/b", "a\"b", "a\nb"] {
        let read = told_with("/servers/0/address", json!(address));
        assert!(matches!(read, Err(Error::Bad(_))), "{address:?}: {read:?}");
    }
    for address in [
        "example.com",
        "my-host.example.com:25565",
        "[2001:db8::1]:25565",
    ] {
        assert!(
            told_with("/servers/0/address", json!(address)).is_ok(),
            "{address}"
        );
    }
}

#[test]
fn more_than_the_limit_is_refused() {
    let refused = |result: Result<Vec<u8>>| {
        assert!(
            matches!(result, Err(Error::Bad(_))),
            "{:?}",
            result.map(|f| f.len())
        )
    };
    let name = |length: usize| "가".repeat(length);

    let mut many = told();
    many.servers = (0..MAX_SERVERS).map(numbered_card).collect();
    assert!(many.frame().is_ok());
    many.servers.push(numbered_card(MAX_SERVERS));
    refused(many.frame());

    let mut many = pack();
    let numbered = |at: usize| named(Place::Mod, &format!("{at}.jar"), true);
    many.files = (0..MAX_FILES).map(numbered).collect();
    assert!(many.frame().is_ok());
    many.files.push(numbered(MAX_FILES));
    refused(many.frame());

    for at in ["/servers/0/name", "/servers/0/id"] {
        assert!(told_with(at, json!("a".repeat(MAX_NAME))).is_ok(), "{at}");
        assert!(
            told_with(at, json!("a".repeat(MAX_NAME + 1))).is_err(),
            "{at}"
        );
    }
    for at in [
        "/files/0/name",
        "/files/0/title",
        "/files/0/number",
        "/modpack/title",
    ] {
        assert!(pack_with(at, json!(name(MAX_NAME))).is_ok(), "{at}");
        assert!(pack_with(at, json!(name(MAX_NAME + 1))).is_err(), "{at}");
    }
    assert!(told_with("/servers/0/name", json!("a\nb")).is_err());

    let port = card().ports[0];
    let mut many = told();
    many.servers[0].ports = vec![port; MAX_PORTS];
    assert!(many.frame().is_ok());
    many.servers[0].ports.push(port);
    refused(many.frame());
    // Also where ports that are not known would be left out.
    let unknown = vec![json!({"number": 1, "proto": "new"}); MAX_PORTS + 1];
    assert!(told_with("/servers/0/ports", Value::from(unknown)).is_err());
    assert!(told_with("/servers/0/ports/0/number", json!(0)).is_err());

    for at in ["/files/0/size", "/modpack/size"] {
        assert!(pack_with(at, json!(MAX_SIZE)).is_ok(), "{at}");
        assert!(pack_with(at, json!(MAX_SIZE + 1)).is_err(), "{at}");
    }
    let far = Ask::Bytes {
        sha512: [0; 64],
        from: MAX_SIZE + 1,
    };
    refused(far.frame());
    refused(
        Ask::Game {
            id: "a".to_string(),
            port: 0,
        }
        .frame(),
    );

    let mut many = pack();
    many.jvm = vec!["-XX:+UseZGC".to_string(); MAX_OPTIONS];
    assert!(many.frame().is_ok());
    many.jvm.push("-XX:+UseZGC".to_string());
    refused(many.frame());
}

#[test]
fn a_body_longer_than_the_limit_is_refused_by_its_head_alone() {
    assert_eq!(body_length((MAX_FRAME as u32).to_be_bytes()), Ok(MAX_FRAME));
    assert_eq!(
        body_length((MAX_FRAME as u32 + 1).to_be_bytes()),
        Err(Error::TooLong)
    );
    assert_eq!(body_length([255; 4]), Err(Error::TooLong));
    let long = vec![b' '; MAX_FRAME + 1];
    assert_eq!(Told::read(&long), Err(Error::TooLong));
    assert_eq!(Pack::read(&long), Err(Error::TooLong));
    assert_eq!(Ask::read(&long), Err(Error::TooLong));
    let mut big = pack();
    let long_url = format!("{URL}{}", "a".repeat(1900));
    let from = Source::Modrinth {
        url: long_url,
        project: "AANobbMI".to_string(),
        version: "b".to_string(),
    };
    big.files = (0..2000)
        .map(|at| File {
            name: format!("{at}.jar"),
            from: from.clone(),
            ..file()
        })
        .collect();
    assert_eq!(big.frame(), Err(Error::TooLong));
}

#[test]
fn the_words_of_a_newer_one_are_told_as_outdated() {
    // One apart still speaks.
    assert!(told_with("/version", json!(VERSION + 1)).is_ok());
    let newer = Err(Error::Outdated { who: Who::Launcher });
    assert_eq!(told_with("/version", json!(VERSION + 2)), newer);
    // Whatever shape the rest has by then.
    assert_eq!(Told::read(b"{\"version\":9,\"servers\":{}}"), newer);
    assert_eq!(outdated(4, 3), None);
    assert_eq!(outdated(2, 3), None);
    assert_eq!(outdated(5, 3), Some(Who::Launcher));
    assert_eq!(outdated(1, 3), Some(Who::Manager));
    assert_eq!(outdated(6, 3), Some(Who::Launcher));
    assert_eq!(outdated(u32::MAX, 1), Some(Who::Launcher));
    assert_eq!(outdated(0, u32::MAX), Some(Who::Manager));
    // There was none before the first.
    assert_eq!(outdated(0, 1), Some(Who::Manager));
    let none = Err(Error::Outdated { who: Who::Manager });
    assert_eq!(told_with("/version", json!(0)), none);
}

#[test]
fn options_that_start_a_program_are_neither_sent_nor_taken() {
    let both = ["-javaagent:a.jar", "-XX:+UseG1GC", "@a"];
    let read = pack_with("/jvm", json!(both)).unwrap();
    assert_eq!(read.jvm, ["-XX:+UseG1GC"]);
    let mut sent = pack();
    sent.jvm = both.map(String::from).to_vec();
    assert_eq!(json_of(sent.frame())["jvm"], json!(["-XX:+UseG1GC"]));
}

/// The body of a message as text, with `old` in it, once, turned into `new`.
fn body_with(frame: Result<Vec<u8>>, old: &str, new: &str) -> Vec<u8> {
    let text = String::from_utf8(body(frame.unwrap())).unwrap();
    assert!(text.contains(old), "{old} in {text}");
    text.replacen(old, new, 1).into_bytes()
}

fn named(place: Place, name: &str, must: bool) -> File {
    File {
        place,
        name: name.to_string(),
        must,
        from: Source::Host,
        ..file()
    }
}

#[test]
fn a_file_under_a_short_name_is_left_out() {
    let mut sent = pack();
    let kept = named(Place::Mod, "kept.jar", true);
    sent.files = vec![named(Place::Mod, "SODIUM~1.JAR", false), kept.clone()];
    let read = Pack::read(&body(sent.frame().unwrap())).unwrap();
    assert_eq!(read.files, [kept]);
    assert_eq!((read.left_out, read.left_out_needed), (1, false));

    sent.files[0].must = true;
    let read = Pack::read(&body(sent.frame().unwrap())).unwrap();
    assert_eq!((read.left_out, read.left_out_needed), (1, true));
}

#[test]
fn names_that_windows_takes_for_one_are_refused() {
    let twice = |one: (Place, &str), two: (Place, &str)| {
        let mut sent = pack();
        sent.files = vec![named(one.0, one.1, true), named(two.0, two.1, true)];
        let mut json = json_of(pack().frame());
        json["files"] = serde_json::to_value(&sent.files).unwrap();
        (sent.frame(), read_pack(&json))
    };
    for (one, two) in [
        ("a.jar", "a.jar"),
        ("a.jar", "A.JAR"),
        ("모드ä.jar", "모드Ä.jar"),
        // One letter in upper case is written with two.
        ("\u{1f80}.jar", "\u{1f88}.jar"),
    ] {
        let (sent, read) = twice((Place::Mod, one), (Place::Mod, two));
        assert!(matches!(sent, Err(Error::Bad(_))), "{one} {two}");
        assert!(matches!(read, Err(Error::Bad(_))), "{one} {two}: {read:?}");
    }
    // Other folders, and names that Windows keeps apart.
    for ((place, one), (other, two)) in [
        ((Place::ResourcePack, "a.zip"), (Place::Shader, "A.zip")),
        ((Place::Mod, "ß.jar"), (Place::Mod, "SS.jar")),
    ] {
        let (sent, read) = twice((place, one), (other, two));
        assert!(sent.is_ok() && read.is_ok(), "{one} {two}: {read:?}");
    }

    let mut sent = told();
    let mut other = card();
    other.id = other.id.to_ascii_uppercase();
    sent.servers.push(other);
    assert!(matches!(sent.frame(), Err(Error::Bad(_))));
    let mut json = json_of(told().frame());
    json["servers"] = serde_json::to_value(&sent.servers).unwrap();
    let read = read_told(&json);
    assert!(matches!(read, Err(Error::Bad(_))), "{read:?}");
}

#[test]
fn the_address_of_a_file_of_modrinth_names_its_project() {
    let at = "https://cdn.modrinth.com/data/AANobbMI";
    let url = |url: &str| pack_with("/files/0/from/url", json!(url));
    for bad in [
        "https://cdn.modrinth.com/".to_string(),
        "https://cdn.modrinth.com/data/OTHERpro/versions/x1/a.jar".to_string(),
        "https://cdn.modrinth.com/data/aanobbmi/versions/x1/a.jar".to_string(),
        at.to_string(),
        format!("{at}/a.jar"),
        format!("{at}/x1/a.jar"),
        format!("{at}/versions/x1"),
        format!("{at}/versions/x1/"),
        format!("{at}/versions//a.jar"),
        format!("{at}/versions/x1/b/a.jar"),
        format!("{at}/versions/../a.jar"),
        format!("{at}/versions/%2E%2e/a.jar"),
        format!("{at}/versions/x1/.."),
        format!("{at}/versions/x1/.%2e"),
        // A space at the end of an address is cut off, which leaves `..`.
        format!("{at}/versions/x1/.. "),
        format!("{at}/versions/x1/a.jar?b"),
        format!("{at}/versions/x1/a.jar#b"),
        format!("{at}/versions/x1/..\\a.jar"),
    ] {
        let read = url(&bad);
        assert!(matches!(read, Err(Error::Bad(_))), "{bad:?}: {read:?}");
    }
    // Old files do not have the id of their version there.
    for good in [
        format!("{at}/versions/0.5.8%2Bmc1.20/a..b.jar"),
        format!("{at}/versions/mc1.20.1-0.5.8/a.jar"),
    ] {
        assert!(url(&good).is_ok(), "{good}");
    }
}

#[test]
fn the_memory_is_held_to_what_a_game_can_have() {
    for (said, held) in [
        (0, 512),
        (511, 512),
        (512, 512),
        (4096, 4096),
        (65536, 65536),
        (65537, 65536),
        (u32::MAX, 65536),
    ] {
        let read = pack_with("/memory_mb", json!(said)).unwrap();
        assert_eq!(read.memory_mb, held, "{said}");
    }
}

/// A body of about `MAX_FRAME` with `entry` over and over, after `start`. Its
/// last entry is a number that nothing can hold: who reads as far as that says
/// that the words are not taken, and who stops at the limit that there are too
/// many.
fn full_of(start: &str, entry: &str, end: &str) -> Vec<u8> {
    let mut body = start.to_string();
    while body.len() + entry.len() + end.len() + 16 < MAX_FRAME {
        body.push_str(entry);
        body.push(',');
    }
    body.push_str("1e999");
    body.push_str(end);
    assert!(body.len() > MAX_FRAME - 1024 && body.len() <= MAX_FRAME);
    body.into_bytes()
}

#[test]
fn a_frame_of_tiny_entries_stops_at_the_limit() {
    let too_many = Error::Bad("too many");
    let card = serde_json::to_string(&card()).unwrap();
    let file = serde_json::to_string(&file()).unwrap();
    let port = r#"{"number":1,"proto":"tcp"}"#;

    let body = full_of(r#"{"version":1,"servers":["#, &card, "]}");
    assert_eq!(Told::read(&body), Err(too_many));
    let start = r#"{"version":1,"servers":[{"kind":"paper","ports":["#;
    let body = full_of(start, port, "]}]}");
    assert_eq!(Told::read(&body), Err(too_many));
    let start = r#"{"list":1,"memory_mb":1,"jvm":[],"files":["#;
    assert_eq!(Pack::read(&full_of(start, &file, "]}")), Err(too_many));
    let start = r#"{"list":1,"memory_mb":1,"files":[],"jvm":["#;
    assert_eq!(Pack::read(&full_of(start, r#""""#, "]}")), Err(too_many));
}

#[test]
fn options_are_counted_before_they_are_sieved() {
    let junk = vec!["-javaagent:a.jar"; MAX_OPTIONS + 1];
    let read = pack_with("/jvm", json!(junk));
    assert_eq!(read, Err(Error::Bad("too many")));
    let read = pack_with("/jvm", json!(junk[1..])).unwrap();
    assert!(read.jvm.is_empty());
}

#[test]
fn what_is_not_known_is_passed_over_without_being_read() {
    // A number nothing can hold: it is refused by whoever reads it.
    let new = r#"{"new":1e999,"#;
    for old in [r#"{"id":"#, r#"{"kind":"#, r#"{"number":"#] {
        let text = body_with(told().frame(), old, &old.replacen('{', new, 1));
        assert_eq!(Told::read(&text), Ok(told()), "{old}");
    }
    for old in [r#"{"place":"#, r#"{"at":"#, r#"{"title":"#] {
        let text = body_with(pack().frame(), old, &old.replacen('{', new, 1));
        assert_eq!(Pack::read(&text), Ok(pack()), "{old}");
    }
    let text = body_with(Ask::Servers.frame(), "{", new);
    assert_eq!(Ask::read(&text), Ok(Ask::Servers));
}

#[test]
fn what_is_new_may_nest_as_deeply_as_the_frame_lets_it() {
    // Complete, and far deeper than a stack would bear.
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    for old in [r#"{"version":"#, r#"{"id":"#, r#"{"number":"#] {
        let new = old.replacen('{', &format!(r#"{{"new":{deep},"#), 1);
        let text = body_with(told().frame(), old, &new);
        assert_eq!(Told::read(&text), Ok(told()), "{old}");
    }
    // Where something is known, nothing deeper than it is read.
    for old in [r#""name":"#, r#""ports":"#, r#""kind":"#] {
        let text = body_with(told().frame(), old, &format!("{old}{deep},\"new\":"));
        let read = Told::read(&text);
        assert!(matches!(read, Err(Error::Bad(_))), "{old}: {read:?}");
    }
    let url = format!(r#""url":"{URL}""#);
    let text = body_with(pack().frame(), &url, &format!(r#""url":{deep}"#));
    let read = Pack::read(&text);
    assert!(matches!(read, Err(Error::Bad(_))), "{read:?}");
    // As a part of a new kind of source it is passed over.
    let text = String::from_utf8(text).unwrap();
    let text = text.replacen(r#""at":"modrinth""#, r#""at":"new""#, 1);
    assert_eq!(Pack::read(text.as_bytes()).unwrap().left_out, 1);
}

#[test]
fn a_field_that_is_said_twice_is_refused() {
    for old in [r#""name":"#, r#""number":"#, r#""kind":"#, r#""version":"#] {
        let text = body_with(told().frame(), old, &format!("{old}null,{old}"));
        let read = Told::read(&text);
        assert!(matches!(read, Err(Error::Bad(_))), "{old}: {read:?}");
    }
    for old in [r#""at":"#, r#""url":"#, r#""must":"#, r#""jvm":"#] {
        let text = body_with(pack().frame(), old, &format!("{old}null,{old}"));
        let read = Pack::read(&text);
        assert!(matches!(read, Err(Error::Bad(_))), "{old}: {read:?}");
    }
}

#[test]
fn what_is_left_out_says_whether_it_is_needed() {
    let new = json!("from the future");
    // The first file is one the game may not be without, the second not.
    let mut sent = pack();
    sent.files[1].must = false;
    let with = |at: &str| {
        let mut json = json_of(sent.frame());
        *json.pointer_mut(at).unwrap() = new.clone();
        read_pack(&json).unwrap()
    };
    for at in ["/files/1/place", "/files/1/from/at"] {
        let read = with(at);
        assert_eq!((read.left_out, read.left_out_needed), (1, false), "{at}");
    }
    for at in ["/files/0/place", "/files/0/from/at", "/modpack/from/at"] {
        let read = with(at);
        assert_eq!((read.left_out, read.left_out_needed), (1, true), "{at}");
    }
}

#[test]
fn a_new_kind_of_source_may_have_parts_of_any_shape() {
    let from = json!({"at": "new", "url": 3, "project": [1], "version": {"a": 1}, "page": null});
    let read = pack_with("/files/0/from", from).unwrap();
    assert_eq!(read.left_out, 1);
    // What is known has all of its parts, each as it should be.
    for from in [
        json!({"at": "web"}),
        json!({"at": "web", "page": 3}),
        json!({"at": "modrinth", "url": URL, "project": "AANobbMI"}),
        json!({"at": 3}),
        json!({}),
    ] {
        let read = pack_with("/files/0/from", from.clone());
        assert!(matches!(read, Err(Error::Bad(_))), "{from}: {read:?}");
    }
}

#[test]
fn every_kind_of_source_and_question_is_read_as_it_was_written() {
    let sources = [
        file().from,
        Source::Host,
        Source::Web {
            page: PAGE.to_string(),
        },
    ];
    for source in sources {
        // A new one does not build until it is added here.
        match &source {
            Source::Modrinth { .. } | Source::Host | Source::Web { .. } => {}
        }
        let mut sent = pack();
        sent.files = vec![File {
            from: source,
            ..file()
        }];
        assert_eq!(Pack::read(&body(sent.frame().unwrap())), Ok(sent));
    }
    for body in [
        r#"{"ask":"pack"}"#,
        r#"{"ask":"bytes","from":1}"#,
        r#"{"ask":"game","id":"a"}"#,
        r#"{"ask":"udp","port":1}"#,
        r#"{"id":"a"}"#,
    ] {
        let read = Ask::read(body.as_bytes());
        assert!(matches!(read, Err(Error::Bad(_))), "{body}: {read:?}");
    }
}

#[test]
fn what_turns_the_direction_of_writing_is_not_shown() {
    let turned = "a\u{61c}\u{200e}\u{200f}\u{202a}\u{202e}\u{2066}\u{2069}b";
    let read = told_with("/servers/0/name", json!(turned)).unwrap();
    assert_eq!(read.servers[0].name, "ab");
    let mut json = json_of(pack().frame());
    for at in ["/files/0/title", "/files/0/number", "/modpack/title"] {
        *json.pointer_mut(at).unwrap() = json!(turned);
    }
    json["modpack"]["number"] = json!(turned);
    let read = read_pack(&json).unwrap();
    assert_eq!(read.files[0].title, "ab");
    assert_eq!(read.files[0].number.as_deref(), Some("ab"));
    let modpack = read.modpack.unwrap();
    assert_eq!(
        (modpack.title.as_str(), modpack.number.as_deref()),
        ("ab", Some("ab"))
    );

    // Nor what is not drawn at all.
    let unseen =
        "\u{200b}a\u{ad}\u{200d}\u{2060}\u{feff}\u{3164}\u{115f}\u{180e}\u{fe0f}\u{e0041}b";
    let read = told_with("/servers/0/name", json!(unseen)).unwrap();
    assert_eq!(read.servers[0].name, "ab");
    // Of a name that nothing is left of its own id or file tells.
    for nothing in ["\u{202e}", " \u{200b}\u{3164} ", ""] {
        let read = told_with("/servers/0/name", json!(nothing)).unwrap();
        assert_eq!(read.servers[0].name, read.servers[0].id);
        let mut json = json_of(pack().frame());
        *json.pointer_mut("/files/0/title").unwrap() = json!(nothing);
        *json.pointer_mut("/files/0/number").unwrap() = json!(nothing);
        let read = read_pack(&json).unwrap();
        assert_eq!(read.files[0].title, read.files[0].name);
        assert_eq!(read.files[0].number, None);
    }

    // Nor may that be blank.
    let mut json = json_of(told().frame());
    json["servers"][0]["name"] = json!("");
    json["servers"][0]["id"] = json!("\u{3164}");
    assert_eq!(read_told(&json).unwrap().servers[0].name, "서버");
    let mut json = json_of(pack().frame());
    json["files"][0]["title"] = json!("");
    json["files"][0]["name"] = json!("\u{3164}");
    let read = read_pack(&json).unwrap();
    assert_eq!(read.files[0].title, "파일");
    assert_eq!(read.files[0].name, "\u{3164}");

    // A name of a file or an id is used as it is, so it cannot be changed.
    for name in ["a\u{202e}raj.exe", "a\u{200f}.jar", "a\u{2067}.jar"] {
        let read = pack_with("/files/0/name", json!(name));
        assert!(matches!(read, Err(Error::Bad(_))), "{name:?}: {read:?}");
        let read = told_with("/servers/0/id", json!(name));
        assert!(matches!(read, Err(Error::Bad(_))), "{name:?}: {read:?}");
    }
}

/// Sign by sign, in every text of a list that comes to the screen: a title and what
/// its maker names a version are cleaned as the name of a server is, and the version
/// of a game or a loader, and an address, are not taken with one.
#[test]
fn every_text_that_is_shown_is_without_what_turns_or_hides() {
    let signs = [
        '\u{61c}',
        '\u{200f}',
        '\u{202e}',
        '\u{2066}',
        '\u{ad}',
        '\u{200b}',
        '\u{2060}',
        '\u{3164}',
        '\u{feff}',
        '\u{e0041}',
    ];
    for sign in signs {
        let text = format!("1{sign}2");
        let read = told_with("/servers/0/name", json!(text)).unwrap();
        assert_eq!(read.servers[0].name, "12", "{sign:?}");
        let mut json = json_of(pack().frame());
        for at in ["/files/0/title", "/files/0/number", "/modpack/title"] {
            *json.pointer_mut(at).unwrap() = json!(text);
        }
        json["modpack"]["number"] = json!(text);
        let read = read_pack(&json).unwrap();
        let modpack = read.modpack.unwrap();
        let shown = [
            Some(&read.files[0].title),
            read.files[0].number.as_ref(),
            Some(&modpack.title),
            modpack.number.as_ref(),
        ];
        assert_eq!(shown, [Some(&"12".to_string()); 4], "{sign:?}");
        for at in [
            "/servers/0/game",
            "/servers/0/loader/version",
            "/servers/0/address",
        ] {
            let read = told_with(at, json!(text));
            assert!(
                matches!(read, Err(Error::Bad(_))),
                "{at} {sign:?}: {read:?}"
            );
        }
    }
}

#[test]
fn what_is_under_a_new_tag_may_have_any_shape() {
    // Ports.
    let mut json = json_of(told().frame());
    json["servers"][0]["ports"][0] = json!({"proto": "new", "number": {"a": 1}});
    let read = read_told(&json).unwrap();
    assert_eq!(read.left_out, 1);
    assert_eq!(
        read.servers[0].ports.len(),
        told().servers[0].ports.len() - 1
    );

    // Servers, by their own kind and by that of their loader.
    for new in [
        json!({"kind": "new", "id": 3, "loader": [1], "ports": {}, "state": 4}),
        json!({"kind": "paper", "loader": {"kind": "new", "version": 3}, "ports": 1}),
    ] {
        let mut json = json_of(told().frame());
        json["servers"][0] = new.clone();
        let read = read_told(&json).unwrap_or_else(|error| panic!("{new}: {error}"));
        assert_eq!((read.servers.len(), read.left_out), (0, 1), "{new}");
    }

    // Files and the modpack. Without a `must` that can be read, one is needed.
    for (new, needed) in [
        (json!({"place": "new", "from": [1], "must": false}), false),
        (json!({"place": "new", "from": [1], "must": true}), true),
        (json!({"place": "new", "name": 3}), true),
        (json!({"place": "new", "must": "no"}), true),
        (
            json!({"place": "mod", "from": {"at": "new"}, "must": false, "size": "big"}),
            false,
        ),
    ] {
        let mut json = json_of(pack().frame());
        json["files"][0] = new.clone();
        let read = read_pack(&json).unwrap_or_else(|error| panic!("{new}: {error}"));
        assert_eq!((read.left_out, read.left_out_needed), (1, needed), "{new}");
    }
    let mut json = json_of(pack().frame());
    json["modpack"] = json!({"from": {"at": "new"}, "title": 3, "sha512": []});
    let read = read_pack(&json).unwrap();
    assert_eq!((read.modpack, read.left_out_needed), (None, true));

    // Under a tag that is known, a wrong shape is still refused, and so is a
    // list in the place of an entry.
    for (at, wrong) in [
        ("/files/0/from", json!(["host"])),
        ("/files/0/from", json!({"at": "web", "page": [1]})),
        ("/files/0", json!(["mod"])),
        ("/files/0/size", json!({})),
    ] {
        let read = pack_with(at, wrong.clone());
        assert!(matches!(read, Err(Error::Bad(_))), "{at} {wrong}: {read:?}");
    }
}

#[test]
fn a_question_is_read_by_the_parts_of_its_own_kind() {
    for body in [
        r#"{"ask":"watch","from":"a cursor"}"#,
        r#"{"ask":"watch","id":3,"port":"a","sha512":[]}"#,
    ] {
        assert_eq!(Ask::read(body.as_bytes()), Ok(Ask::Watch), "{body}");
    }
    let body = r#"{"ask":"pack","id":"a","from":"x","port":-1}"#;
    let pack = Ask::Pack {
        id: "a".to_string(),
    };
    assert_eq!(Ask::read(body.as_bytes()), Ok(pack));
    // A list is not taken for the parts in their order.
    for body in [r#"["watch"]"#, r#"["pack"]"#] {
        let read = Ask::read(body.as_bytes());
        assert!(matches!(read, Err(Error::Bad(_))), "{body}: {read:?}");
    }
}

#[test]
fn what_is_past_the_limit_is_counted_and_not_looked_into() {
    let too_many = Error::Bad("too many");
    let mut json = json_of(told().frame());
    let mut servers = vec![json["servers"][0].clone(); MAX_SERVERS];
    servers.push(json!(1));
    json["servers"] = json!(servers);
    assert_eq!(read_told(&json), Err(too_many));

    let mut json = json_of(pack().frame());
    let mut options = vec![json!("-server"); MAX_OPTIONS];
    options.push(json!(1));
    json["jvm"] = json!(options);
    assert_eq!(read_pack(&json), Err(too_many));
}

#[test]
fn a_frame_that_is_not_utf8_is_not_read() {
    // Also where nothing would look: in a part that is passed over.
    let spoilt = |frame: Result<Vec<u8>>| {
        let mut body = body_with(frame, "{", r#"{"new":["@"],"#);
        let at = body.iter().position(|&b| b == b'@').unwrap();
        body[at] = 0xff;
        body
    };
    let refused = Error::Bad("not the words");
    assert_eq!(Told::read(&spoilt(told().frame())), Err(refused));
    assert_eq!(Pack::read(&spoilt(pack().frame())), Err(refused));
    assert_eq!(Ask::read(&spoilt(Ask::Servers.frame())), Err(refused));
}

#[test]
fn the_search_of_curseforge_by_a_name_is_a_page_that_is_taken() {
    // As the manager writes it for a file of which no page is known.
    for page in [
        "https://www.curseforge.com/minecraft/search?class=mc-mods&search=Just+Enough+Items",
        "https://www.curseforge.com/minecraft/search?class=texture-packs&search=%EA%B0%80%26%22",
        "https://www.curseforge.com/minecraft/search?class=shaders&search=a%27s+%5Bb%5D",
        "https://www.curseforge.com/minecraft/search?class=modpacks&search=A.B-1_2*",
    ] {
        let read = pack_with("/files/2/from/page", json!(page));
        assert!(read.is_ok(), "{page}: {read:?}");
        let from = Source::Web { page: page.into() };
        assert!(from.is_sendable(), "{page}");
    }
}

#[test]
fn a_sender_can_tell_what_the_other_side_would_not_take() {
    let named = |name: &str| File {
        name: name.to_string(),
        ..file()
    };
    assert!(named("sodium.jar").is_sendable());
    for name in [
        "",
        "../a.jar",
        "CON.jar",
        "SODIUM~1.JAR",
        "a\u{202e}b.jar",
        "a\nb.jar",
    ] {
        assert!(!named(name).is_sendable(), "{name:?}");
    }
    assert!(!named(&format!("{}.jar", "a".repeat(MAX_NAME))).is_sendable());
    let elsewhere = File {
        from: Source::Modrinth {
            url: "https://github.com/a.jar".to_string(),
            project: "a".to_string(),
            version: "b".to_string(),
        },
        ..file()
    };
    assert!(!elsewhere.is_sendable());

    let shown = shown_text(&format!("a\nb\u{202e}c{}", "d".repeat(MAX_NAME)));
    assert_eq!(shown.chars().count(), MAX_NAME);
    assert!(shown.starts_with("abcd"), "{shown}");
    assert_eq!(folded_name("Sodium.JAR"), folded_name("sodium.jar"));
    assert_ne!(folded_name("a.jar"), folded_name("b.jar"));
    assert!(is_version("47.4.0"));
    assert!(!is_version("../1"));
}

#[test]
fn what_the_sender_left_out_is_told_with_the_list() {
    let mut sent = pack();
    sent.files[1].must = false;
    sent.left_out = 3;
    sent.left_out_needed = true;
    let read = Pack::read(&body(sent.frame().unwrap()));
    assert_eq!(read, Ok(sent.clone()));
    // What the other side does not know is counted on top, and one that is
    // not needed takes nothing back.
    for (needed, at) in [(true, "/files/1/place"), (false, "/files/1/place")] {
        sent.left_out_needed = needed;
        let mut json = json_of(sent.frame());
        *json.pointer_mut(at).unwrap() = json!("new");
        let read = read_pack(&json).unwrap();
        assert_eq!((read.left_out, read.left_out_needed), (4, needed));
    }
}

fn me(name: &str) -> Ask {
    let who = Player {
        name: name.to_string(),
        id: std::array::from_fn(|at| at as u8 + 1),
    };
    Ask::Me {
        number: 7,
        who: Some(who),
    }
}

#[test]
fn a_launcher_that_nobody_is_signed_in_to_says_so() {
    let nobody = Ask::Me {
        number: 8,
        who: None,
    };
    assert_eq!(json_of(nobody.frame()), json!({ "ask": "me", "number": 8 }));
    assert_eq!(Ask::read(&body(nobody.frame().unwrap())), Ok(nobody));
    let read = |sent: serde_json::Value| Ask::read(&serde_json::to_vec(&sent).unwrap());
    let id = "0102030405060708090a0b0c0d0e0f10";
    let whole = json!({ "ask": "me", "number": 7, "name": "Alex", "id": id });
    assert_eq!(read(whole), Ok(me("Alex")));
    // One of the name and the number of the account alone says nothing, and so
    // does a word without its own number.
    for half in [
        json!({ "ask": "me", "number": 7, "name": "Alex" }),
        json!({ "ask": "me", "number": 7, "id": id }),
        json!({ "ask": "me", "name": "Alex", "id": id }),
        json!({ "ask": "me" }),
    ] {
        assert!(matches!(read(half.clone()), Err(Error::Bad(_))), "{half}");
    }
}

#[test]
fn who_plays_is_said_with_a_name_of_minecraft_and_a_number() {
    let said = me("Steve_1234567890");
    assert_eq!(Ask::read(&body(said.frame().unwrap())), Ok(said));
    let written = json_of(me("Alex").frame());
    assert_eq!(written["ask"], "me");
    assert_eq!(written["id"], "0102030405060708090a0b0c0d0e0f10");
}

#[test]
fn a_name_that_minecraft_does_not_give_is_not_taken() {
    let names = [
        "",
        "Steve Jobs",
        "a-b",
        "Steve.",
        "\u{d55c}\u{ae00}",
        "Steve\n",
        "abcdefghijklmnopq",
    ];
    for name in names {
        assert!(matches!(me(name).frame(), Err(Error::Bad(_))), "{name:?}");
        let sent = json!({ "ask": "me", "number": 1, "name": name, "id": "00".repeat(16) });
        let read = Ask::read(&serde_json::to_vec(&sent).unwrap());
        assert!(matches!(read, Err(Error::Bad(_))), "{name:?}");
    }
    for id in ["", "00", &"00".repeat(17), &"0g".repeat(16)] {
        let sent = json!({ "ask": "me", "number": 1, "name": "Steve", "id": id });
        let read = Ask::read(&serde_json::to_vec(&sent).unwrap());
        assert!(matches!(read, Err(Error::Bad(_))), "{id:?}");
    }
}

#[test]
fn a_manager_that_does_not_tell_who_is_let_in_is_still_read() {
    let mut json = json_of(told().frame());
    let server = json["servers"][0].as_object_mut().unwrap();
    server.remove("let_in");
    server.remove("max");
    let told = read_told(&json).unwrap();
    assert_eq!((told.servers[0].let_in, told.servers[0].max), (None, 0));
    let said = told_with("/servers/0/let_in", json!(true)).unwrap();
    assert_eq!(said.servers[0].let_in, Some(true));
}

#[test]
fn how_many_needed_files_are_lacking_is_told_as_far_as_it_is_known() {
    let mut sent = pack();
    (sent.left_out, sent.left_out_needed, sent.needed_out) = (5, true, 3);
    let read = |json: &Value| {
        let read = read_pack(json).unwrap();
        (read.needed_out, read.unread_out)
    };
    let mut json = json_of(sent.frame());
    assert_eq!(read(&json), (3, 0));
    // What only this program does not know is counted by itself.
    json["files"][0]["place"] = json!("new");
    json["modpack"]["from"] = json!({"at": "new"});
    json["files"][1]["from"] = json!({"at": "new"});
    assert_eq!(read(&json), (3, 2));

    // More than are left out cannot be needed.
    json["left_out"] = json!(2);
    assert_eq!(read(&json).0, 2);
    // A manager of before tells only that there are some.
    json.as_object_mut().unwrap().remove("needed_out");
    assert_eq!(read(&json).0, 0);
    json["left_out"] = json!(1);
    assert_eq!(read(&json).0, 1);
    json["left_out_needed"] = json!(false);
    assert_eq!(read(&json).0, 0);

    // Nothing of it is sent where there is nothing to say, so that a list is
    // the one it was before.
    let json = json_of(pack().frame());
    assert!(json.get("needed_out").is_none() && json.get("unread_out").is_none());
    assert!(json["modpack"].get("must").is_none());
}

#[test]
fn a_modpack_says_whether_the_game_may_be_without_it() {
    let mut sent = pack();
    sent.modpack.as_mut().unwrap().must = true;
    let read = Pack::read(&body(sent.frame().unwrap())).unwrap();
    assert!(read.modpack.unwrap().must);
}

/// A launcher of before passes over what it does not know, and takes the rest.
#[test]
fn what_only_newer_ones_say_is_left_out_where_there_is_nothing_to_say() {
    let old = String::from_utf8(told().frame().unwrap()[4..].to_vec()).unwrap();
    assert!(!old.contains("sees") && !old.contains("forward"), "{old}");
    let read = Told::read(old.as_bytes()).unwrap();
    assert!(!read.sees && read.servers[0].forward.is_none());

    let mut new = told();
    new.sees = true;
    new.servers[0].forward = Some("mc.example.com:25570".into());
    assert_eq!(Told::read(&new.frame().unwrap()[4..]).unwrap(), new);
    new.servers[0].forward = Some("no address".into());
    assert!(new.frame().is_err());

    let ask = Ask::Seen {
        id: "lab".into(),
        offer: u64::MAX,
    };
    assert_eq!(Ask::read(&ask.frame().unwrap()[4..]).unwrap(), ask);
}

#[test]
fn another_way_to_a_server_is_another_offer() {
    let card = told().servers[0].clone();
    let of = |address: Option<&str>, forward: Option<&str>| {
        let (address, forward) = (address.map(str::to_string), forward.map(str::to_string));
        let card = ServerCard {
            address,
            forward,
            ..card.clone()
        };
        card.offer()
    };
    let (one, other) = (Some("198.51.100.7"), Some("198.51.100.8"));
    let all = [
        of(None, None),
        of(one, None),
        of(None, one),
        of(other, None),
        of(None, other),
        of(one, other),
        of(other, one),
    ];
    for (at, offer) in all.iter().enumerate() {
        assert!(!all[..at].contains(offer), "{at}");
    }
    // Launchers and managers of other versions count the same.
    assert_eq!(of(None, None), 0xa99c907b6f64763);
}

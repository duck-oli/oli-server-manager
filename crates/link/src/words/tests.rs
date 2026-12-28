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
    }
}

fn told() -> Told {
    Told {
        version: VERSION,
        servers: vec![card()],
        left_out: 0,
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
    many.servers = vec![card(); MAX_SERVERS];
    assert!(many.frame().is_ok());
    many.servers.push(card());
    refused(many.frame());

    let mut many = pack();
    many.files = vec![
        File {
            from: Source::Host,
            ..file()
        };
        MAX_FILES
    ];
    assert!(many.frame().is_ok());
    many.files.push(file());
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
    many.jvm = vec!["-Xss1M".to_string(); MAX_OPTIONS];
    assert!(many.frame().is_ok());
    many.jvm.push("-Xss1M".to_string());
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
        project: "a".to_string(),
        version: "b".to_string(),
    };
    big.files = vec![File { from, ..file() }; 2000];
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

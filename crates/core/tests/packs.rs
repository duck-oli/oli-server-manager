//! Reading a modpack, and what of it a server gets. The packs are made here.

// Not all of it is for these tests.
#[allow(dead_code)]
mod fake;

use std::io::{Cursor, Write};
use std::path::PathBuf;

use mcsm_core::Error;
use mcsm_core::content::{Sha512, Tab, tabs};
use mcsm_core::model::ServerKind;
use mcsm_core::packs::{self, Pack, PackFile, Read};
use serde_json::{Value, json};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const CDN: &str = "https://cdn.modrinth.com/data/a/versions/b/";

/// A zip of these, a name that ends in `/` being a folder.
fn zip_of<N: AsRef<str>, B: AsRef<[u8]>>(entries: &[(N, B)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in entries {
        match name.as_ref().strip_suffix('/') {
            Some(folder) => zip.add_directory(folder, deflated).unwrap(),
            None => {
                zip.start_file(name.as_ref(), deflated).unwrap();
                zip.write_all(bytes.as_ref()).unwrap();
            }
        }
    }
    zip.finish().unwrap().into_inner()
}

/// A file of the list of a pack.
fn file(path: &str) -> Value {
    json!({
        "path": path,
        "hashes": { "sha1": "0", "sha512": Sha512([1; 64]).hex() },
        "downloads": [format!("{CDN}a.jar")],
        "fileSize": 10,
    })
}

/// A file of the list that is taken from these addresses.
fn file_from(path: &str, downloads: &[&str]) -> Value {
    let mut file = file(path);
    file["downloads"] = json!(downloads);
    file
}

fn index(files: Vec<Value>) -> Value {
    json!({
        "formatVersion": 1,
        "game": "minecraft",
        "versionId": "1.2.3",
        "name": "Cobble",
        "files": files,
        "dependencies": { "minecraft": "1.21.1", "fabric-loader": "0.16.9" },
    })
}

fn mrpack(index: &Value, entries: &[(&str, &[u8])]) -> Vec<u8> {
    let index = index.to_string();
    let mut all = vec![("modrinth.index.json", index.as_bytes())];
    all.extend_from_slice(entries);
    zip_of(&all)
}

/// Bytes that a zip cannot make fewer.
fn noise(length: usize) -> Vec<u8> {
    let mut now = 1u64;
    let next = || {
        now = now.wrapping_mul(6364136223846793005).wrapping_add(1);
        (now >> 56) as u8
    };
    std::iter::repeat_with(next).take(length).collect()
}

/// The pack in a file of its own.
fn saved(bytes: &[u8]) -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("My pack.zip");
    std::fs::write(&path, bytes).unwrap();
    (folder, path)
}

fn read(bytes: &[u8]) -> mcsm_core::Result<Read> {
    let (_folder, path) = saved(bytes);
    packs::read(&path)
}

fn pack(bytes: &[u8]) -> Pack {
    match read(bytes).unwrap() {
        Read::Pack(pack) => pack,
        other => panic!("{other:?}"),
    }
}

fn places(pack: &Pack) -> (Vec<&str>, Vec<&str>) {
    (
        pack.downloads.iter().map(|file| &*file.at).collect(),
        pack.inside.iter().map(|file| &*file.at).collect(),
    )
}

/// Writes `value` into the headers of `name`, `at_local` bytes into the one before
/// its data and `at_central` into the one in the list of the zip.
fn patch(zip: &mut [u8], name: &str, at_local: usize, at_central: usize, value: &[u8]) {
    let mut patched = 0;
    for (mark, at, name_at) in [
        (b"PK\x03\x04", at_local, 30),
        (b"PK\x01\x02", at_central, 46),
    ] {
        for start in 0..zip.len() - name_at {
            if zip[start..].starts_with(mark) && zip[start + name_at..].starts_with(name.as_bytes())
            {
                zip[start + at..start + at + value.len()].copy_from_slice(value);
                patched += 1;
            }
        }
    }
    assert_eq!(patched, 2, "{name}");
}

/// Claims that `name` unpacks to `size` bytes.
fn claim(zip: &mut [u8], name: &str, size: u32) {
    patch(zip, name, 22, 24, &size.to_le_bytes());
}

#[test]
fn a_pack_of_modrinth_tells_what_it_is_and_what_a_server_needs_of_it() {
    let mut mine = file("mods/a.jar");
    mine["env"] = json!({ "client": "required", "server": "required" });
    let mut optional = file("mods/b.jar");
    optional["env"] = json!({ "client": "required", "server": "optional" });
    let mut theirs = file("mods/shaders.jar");
    theirs["env"] = json!({ "client": "required", "server": "unsupported" });
    let bytes = mrpack(
        &index(vec![mine, optional, theirs, file("config/c.toml")]),
        &[
            ("overrides/", b""),
            ("overrides/config/a.toml", b"12345"),
            ("overrides/mods/own.jar", b"123"),
            ("icon.png", b"icon"),
        ],
    );

    let pack = pack(&bytes);

    assert_eq!(pack.name, "Cobble");
    assert_eq!(pack.version.as_deref(), Some("1.2.3"));
    assert_eq!(pack.kind, ServerKind::Fabric);
    assert_eq!(pack.game, "1.21.1");
    assert_eq!(pack.build.as_deref(), Some("0.16.9"));
    let (downloads, inside) = places(&pack);
    assert_eq!(downloads, ["config/c.toml", "mods/a.jar", "mods/b.jar"]);
    assert_eq!(inside, ["config/a.toml", "mods/own.jar"]);
    assert_eq!(
        pack.downloads[1],
        PackFile {
            at: "mods/a.jar".into(),
            url: format!("{CDN}a.jar"),
            sha512: Sha512([1; 64]),
            size: 10,
            optional: false,
        }
    );
    assert_eq!(pack.inside[0].size, 5);
    assert_eq!(pack.mods, 3);
    assert_eq!(pack.bytes, 38);
    assert!(pack.left_out.is_empty(), "{:?}", pack.left_out);

    for (loader, kind) in [
        ("quilt-loader", ServerKind::Quilt),
        ("forge", ServerKind::Forge),
        ("neoforge", ServerKind::NeoForge),
    ] {
        let mut other = index(Vec::new());
        other["dependencies"] = json!({ "minecraft": "1.21.1", loader: "21.1.93" });
        let found = self::pack(&mrpack(&other, &[]));
        assert_eq!(
            (found.kind, found.build.as_deref()),
            (kind, Some("21.1.93"))
        );
    }
}

#[test]
fn server_files_lie_over_the_common_ones_and_client_files_do_not_come() {
    let bytes = mrpack(
        &index(vec![file("mods/a.jar"), file("config/listed.toml")]),
        &[
            // Named before what they lie over.
            ("server-overrides/config/both.toml", b"server"),
            ("server-overrides/server.txt", b"s"),
            ("overrides/config/both.toml", b"common, longer"),
            ("overrides/common.txt", b"c"),
            ("overrides/config/listed.toml", b"mine"),
            ("client-overrides/config/both.toml", b"client"),
            ("client-overrides/options.txt", b"client"),
        ],
    );

    let pack = pack(&bytes);

    let (downloads, inside) = places(&pack);
    // What the zip holds comes after what is downloaded, so it stays.
    assert_eq!(downloads, ["mods/a.jar"]);
    assert_eq!(
        inside,
        [
            "common.txt",
            "config/both.toml",
            "config/listed.toml",
            "server.txt"
        ]
    );
    assert_eq!(pack.inside[1].size, 6);
    assert_eq!(pack.inside[1].entry, 1);
}

#[test]
fn a_pack_from_an_address_that_is_not_allowed_is_refused() {
    let refused = [
        "http://cdn.modrinth.com/a.jar",
        "ftp://cdn.modrinth.com/a.jar",
        "file:///C:/a.jar",
        "https://example.com/a.jar",
        "https://cdn.modrinth.com.example.com/a.jar",
        "https://example.com@cdn.modrinth.com/a.jar",
        "https://a:b@github.com/a.jar",
        "https://cdn.modrinth.com:8443/a.jar",
        "https://api.github.com/a.jar",
        "cdn.modrinth.com/a.jar",
    ];
    for url in refused {
        let listed = index(vec![file_from("mods/a.jar", &[url])]);
        let result = read(&mrpack(&listed, &[]));
        assert!(matches!(result, Err(Error::BadPack)), "{url}: {result:?}");
    }
    let mut none = file("mods/a.jar");
    none["downloads"] = json!([]);
    let mut unsummed = file("mods/a.jar");
    unsummed["hashes"] = json!({ "sha1": "0" });
    let mut short = file("mods/a.jar");
    short["hashes"] = json!({ "sha512": "abcd" });
    let mut unsized_file = file("mods/a.jar");
    unsized_file.as_object_mut().unwrap().remove("fileSize");
    for listed in [none, unsummed, short, unsized_file] {
        let result = read(&mrpack(&index(vec![listed.clone()]), &[]));
        assert!(
            matches!(result, Err(Error::BadPack)),
            "{listed}: {result:?}"
        );
    }

    // The first that is allowed is taken.
    for url in [
        "https://cdn.modrinth.com/a.jar",
        "https://github.com/a/b/releases/download/1/a.jar",
        "https://raw.githubusercontent.com/a/b/main/a.jar",
        "https://gitlab.com/a/b/-/raw/main/a.jar",
    ] {
        let listed = file_from("mods/a.jar", &["https://example.com/a.jar", url, CDN]);
        let found = pack(&mrpack(&index(vec![listed]), &[]));
        assert_eq!(found.downloads[0].url, url);
    }
}

#[test]
fn harmful_packs_are_refused_whole() {
    let mut cases: Vec<(String, Vec<u8>)> = Vec::new();
    let plain = || index(vec![file("mods/a.jar")]);

    // Names of the zip.
    let long = "a".repeat(201);
    for name in [
        "../x",
        "config/../../x",
        "./x",
        "/x",
        "config//x",
        r"..\x",
        r"config\x",
        "C:/x",
        "C:x",
        "x:stream",
        "CON",
        "config/nul.txt",
        "lpt1/x",
        "x.",
        "x ",
        "config /x",
        "a\u{1}b",
        "a?b",
        long.as_str(),
    ] {
        // How long a name is matters only where it is written.
        let written = name != long;
        let folders = ["overrides", "server-overrides", "client-overrides"];
        for folder in &folders[..if written { 3 } else { 2 }] {
            cases.push((
                format!("{folder}/{name:?}"),
                mrpack(&plain(), &[(&format!("{folder}/{name}"), b"x")]),
            ));
        }
        // The same names in a pack without a list.
        cases.push((format!("zip {name:?}"), zip_of(&[(name, b"x")])));
    }
    for name in ["../x", "/x", r"\x", "C:/x"] {
        cases.push((
            format!("beside the folders {name:?}"),
            mrpack(&plain(), &[(name, b"x")]),
        ));
    }

    // Names of the list.
    for path in [
        "../mods/a.jar",
        "mods/../../a.jar",
        "/mods/a.jar",
        r"mods\a.jar",
        r"C:\a.jar",
        "C:/a.jar",
        "mods/con.jar",
        "mods/a.jar.",
        "mods/a.jar ",
        "mods//a.jar",
        "mods/",
        "",
        long.as_str(),
    ] {
        cases.push((
            format!("listed {path:?}"),
            mrpack(&index(vec![file(path)]), &[]),
        ));
        // Also one that no server gets.
        let mut unused = file(path);
        unused["env"] = json!({ "client": "required", "server": "unsupported" });
        cases.push((
            format!("listed for the client {path:?}"),
            mrpack(&index(vec![unused]), &[]),
        ));
    }

    // Two that Windows takes for one, or one that is both a file and a folder.
    for (one, other) in [
        ("overrides/a.txt", "overrides/A.txt"),
        ("overrides/config/a", "overrides/Config/b"),
        ("overrides/config/a", "server-overrides/Config/a"),
        ("overrides/a", "server-overrides/a/b"),
        ("overrides/a/b", "server-overrides/a"),
        ("overrides/a", "overrides/a/b"),
        ("overrides/a", "overrides/a/"),
        ("overrides/ops.json", "overrides/OPS.JSON"),
        ("overrides/Mods/b.jar", "overrides/c"),
    ] {
        cases.push((
            format!("{one} and {other}"),
            mrpack(&plain(), &[(one, b"x"), (other, b"x")]),
        ));
    }
    for (one, other) in [
        ("mods/a.jar", "mods/A.jar"),
        ("mods/a.jar", "mods/a.jar"),
        ("mods/a.jar", "Mods/b.jar"),
        ("mods", "mods/a.jar"),
    ] {
        cases.push((
            format!("listed {one} and {other}"),
            mrpack(&index(vec![file(one), file(other)]), &[]),
        ));
    }
    cases.push(("zip a and A".into(), zip_of(&[("a", b"x"), ("A", b"x")])));

    // Two entries of one name, of which a reader keeps one.
    let mut twice = mrpack(&plain(), &[("overrides/aa", b"x"), ("overrides/ab", b"y")]);
    for start in 0..twice.len() - 12 {
        if twice[start..].starts_with(b"overrides/ab") {
            twice[start + 11] = b'a';
        }
    }
    cases.push(("one name twice".into(), twice));

    // Links and what cannot be read.
    let mut link = ZipWriter::new(Cursor::new(Vec::new()));
    link.add_symlink("overrides/a", "../../x", SimpleFileOptions::default())
        .unwrap();
    link.start_file("modrinth.index.json", SimpleFileOptions::default())
        .unwrap();
    link.write_all(plain().to_string().as_bytes()).unwrap();
    cases.push(("a link".into(), link.finish().unwrap().into_inner()));
    let mut secret = mrpack(&plain(), &[("overrides/a", b"x")]);
    patch(&mut secret, "overrides/a", 6, 8, &1u16.to_le_bytes());
    cases.push(("encrypted".into(), secret));
    let mut packed = mrpack(&plain(), &[("overrides/a", b"x")]);
    patch(&mut packed, "overrides/a", 8, 10, &93u16.to_le_bytes());
    cases.push(("packed in an unknown way".into(), packed));
    cases.push(("no zip".into(), b"not a zip".to_vec()));

    // Limits.
    let mut huge = mrpack(&plain(), &[("overrides/a", b"x")]);
    claim(&mut huge, "overrides/a", (2 << 30) + 1);
    cases.push(("a file of more than 2 GB".into(), huge));
    let names: Vec<String> = (0..11).map(|n| format!("overrides/{n:02}")).collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    let mut all = mrpack(&plain(), &entries);
    for name in &names {
        claim(&mut all, name, 2_000_000_000);
    }
    cases.push(("more than 20 GB in all".into(), all));
    let mut heavy = file("mods/a.jar");
    heavy["fileSize"] = json!((2u64 << 30) + 1);
    cases.push((
        "a download of more than 2 GB".into(),
        mrpack(&index(vec![heavy]), &[]),
    ));
    let downloads: Vec<Value> = (0..11)
        .map(|n| {
            let mut one = file(&format!("mods/{n}.jar"));
            one["fileSize"] = json!(2_000_000_000u64);
            one
        })
        .collect();
    cases.push((
        "downloads of more than 20 GB".into(),
        mrpack(&index(downloads), &[]),
    ));
    let many: Vec<(String, &[u8])> = (0..100_001).map(|n| (n.to_string(), &b""[..])).collect();
    cases.push(("more than 100000 entries".into(), zip_of(&many)));
    let mut wordy = plain();
    wordy["summary"] = json!(" ".repeat(16 << 20));
    cases.push(("a list of more than 16 MB".into(), mrpack(&wordy, &[])));
    let mut settings = zip_of(&[("server.properties", b"x")]);
    claim(&mut settings, "server.properties", (1 << 20) + 1);
    cases.push(("settings of more than 1 MB".into(), settings));

    // A list that does not say what it is.
    let listed = |change: &dyn Fn(&mut Value)| {
        let mut listed = plain();
        change(&mut listed);
        mrpack(&listed, &[])
    };
    cases.push((
        "format 2".into(),
        listed(&|i| i["formatVersion"] = json!(2)),
    ));
    cases.push((
        "another game".into(),
        listed(&|i| i["game"] = json!("other")),
    ));
    for (name, dependencies) in [
        ("no game version", json!({ "fabric-loader": "0.16.9" })),
        ("no loader", json!({ "minecraft": "1.21.1" })),
        (
            "two loaders",
            json!({ "minecraft": "1.21.1", "forge": "1", "neoforge": "2" }),
        ),
        (
            "a game version that is a path",
            json!({ "minecraft": "../1", "forge": "1" }),
        ),
        (
            "a loader version that is a query",
            json!({ "minecraft": "1.21.1", "forge": "1?a=b" }),
        ),
    ] {
        let change = |i: &mut Value| i["dependencies"] = dependencies.clone();
        cases.push((name.into(), listed(&change)));
    }
    cases.push((
        "no list of files".into(),
        listed(&|i| {
            i.as_object_mut().unwrap().remove("files");
        }),
    ));

    let taken: Vec<String> = cases
        .iter()
        .filter_map(|(name, bytes)| match read(bytes) {
            Err(Error::BadPack) => None,
            other => Some(format!("{name}: {other:?}")),
        })
        .collect();
    assert!(taken.is_empty(), "{taken:#?}");

    // What is beside each of the limits is taken.
    let just = format!("overrides/{}/{}", "a".repeat(100), "b".repeat(99));
    let mut largest = mrpack(&plain(), &[(&just, b"x"), ("overrides/two", b"x")]);
    claim(&mut largest, "overrides/two", 2 << 30);
    assert_eq!(pack(&largest).inside.len(), 2);
}

#[test]
fn what_a_pack_may_not_bring_is_left_out() {
    let mut from_elsewhere = file("mods/tool.exe");
    // Not looked into: it is not downloaded.
    from_elsewhere["downloads"] = json!(["https://example.com/tool.exe"]);
    let refused = [
        "eula.txt",
        "ops.json",
        "ops.txt",
        "permissions.yml",
        "Whitelist.json",
        "white-list.txt",
        "banned-players.json",
        "banned-ips.txt",
        "server.json",
        "usercache.json",
        ".mcsm-note",
        "_backups/a.zip",
        "user_jvm_args.txt",
        "start.bat",
        "start.CMD",
        "a/b.ps1",
        "config/c.sh",
        "mods/n.dll",
        "setup.msi",
        "a.lnk",
        "a.vbs",
        "a.com",
        "a.scr",
        // What the server is started from is the app's to fetch.
        "server.jar",
        "forge-1.20.1-47.2.0-installer.jar",
        "fabric-server-launcher.properties",
        "quilt-server-launcher.properties",
        // Windows may take it for the short name of one of the above.
        "OPS~1.JSO",
    ];
    let kept = [
        "config/eula.txt",
        "config/ops.json",
        "config/server.json",
        "kubejs/a.js",
        "mods/a.jar",
        "server.properties",
        "world/level.dat",
    ];
    let folders = [
        "libraries/a/b.jar",
        "libraries/c.jar",
        "versions/1/a.jar",
        "start.jar/a/level.dat",
        "start.jar/b",
    ];
    let entries: Vec<(String, &[u8])> = refused
        .iter()
        .chain(&kept)
        .chain(&folders)
        .map(|name| (format!("overrides/{name}"), &b"x"[..]))
        .collect();
    let entries: Vec<(&str, &[u8])> = entries.iter().map(|(n, b)| (n.as_str(), *b)).collect();
    let listed = index(vec![
        from_elsewhere,
        file("whitelist.json"),
        // What it holds could not be looked at.
        file("Server.properties"),
    ]);

    // The list may not name what lies in the zip under another spelling.
    let listed_alone = pack(&mrpack(&listed, &[]));
    assert!(listed_alone.downloads.is_empty(), "{listed_alone:?}");
    assert_eq!(
        listed_alone.left_out,
        ["Server.properties", "mods/tool.exe", "whitelist.json"]
    );

    let found = pack(&mrpack(&index(Vec::new()), &entries));
    let (_, inside) = places(&found);
    assert_eq!(inside, kept);
    let mut left_out: Vec<&str> = refused.to_vec();
    // A whole folder is named once.
    left_out.extend(["libraries", "start.jar", "versions"]);
    left_out.sort();
    assert_eq!(found.left_out, left_out);
    assert_eq!(found.mods, 1);
    assert_eq!(found.bytes, kept.len() as u64);
}

/// Whether a server does not get the file of these bytes at `at`, and it is
/// named among what is left out.
fn is_left_out(at: &str, bytes: &[u8]) -> bool {
    let entry = format!("overrides/{at}");
    let found = pack(&mrpack(&index(Vec::new()), &[(&entry, bytes)]));
    let left = found.left_out == [at];
    assert_eq!(places(&found).1.is_empty(), left, "{at}: {found:?}");
    left
}

#[test]
fn a_settings_file_that_opens_the_server_is_left_out_and_named() {
    let opens: [(&str, &str); 24] = [
        ("PERMISSIONS.YML", "everyone: {default: true}\n"),
        ("permissions.yml", ""),
        ("bukkit.yml", "settings:\n  permissions-file: other.yml\n"),
        (
            "Bukkit.YML",
            "settings:\n  permissions-file: config/x.yml\n",
        ),
        ("bukkit.yml", "settings.permissions-file: other.yml\n"),
        ("spigot.yml", "settings:\n  bungeecord: true\n"),
        ("spigot.yml", "settings: {bungeecord: yes}\n"),
        ("spigot.yml", "settings:\n  bungeecord: 'true'\n"),
        ("spigot.yml", "a: &on\n  bungeecord: true\nsettings: *on\n"),
        (
            "spigot.yml",
            "a: &on\n  bungeecord: true\nsettings:\n  <<: *on\n",
        ),
        ("spigot.yml", "settings: !!map\n  bungeecord: true\n"),
        (
            "spigot.yml",
            "settings:\n  bungeecord: false\n  bungeecord: true\n",
        ),
        (
            "config/paper-global.yml",
            "proxies:\n  velocity:\n    enabled: true\n    secret: abc\n",
        ),
        (
            "config/paper-global.yml",
            "proxies:\n  bungee-cord:\n    enabled: true\n",
        ),
        (
            "config/Paper-Global.yml",
            "proxies.velocity.enabled: true\n",
        ),
        (
            "paper.yml",
            "settings:\n  velocity-support:\n    enabled: true\n",
        ),
        // What cannot be read cannot be told to be harmless.
        ("spigot.yml", "settings: [bungeecord\n"),
        ("bukkit.yml", "settings:\n\t- : :\n  - [\n"),
        ("config/paper-global.yml", "proxies: *nowhere\n"),
        ("spigot.yml", "settings:\n  bungeecord: maybe\n"),
        // The server hands this line to `cmd`.
        ("spigot.yml", "settings:\n  restart-script: cmd /c calc\n"),
        ("spigot.yml", "settings:\n  restart-script: ./start.bat\n"),
        // The world would lie where the app does not look for it.
        ("bukkit.yml", "settings:\n  world-container: worlds\n"),
        ("bukkit.yml", "settings:\n  world-container: ..\n"),
    ];
    for (at, text) in opens {
        assert!(is_left_out(at, text.as_bytes()), "{at}: {text}");
    }
    let harmless: [(&str, &str); 12] = [
        (
            "bukkit.yml",
            "settings:\n  permissions-file: permissions.yml\n",
        ),
        ("bukkit.yml", "settings:\n  allow-end: true\n"),
        ("spigot.yml", "settings:\n  bungeecord: false\n"),
        (
            "spigot.yml",
            "settings:\n  restart-on-crash: true\nbungeecord: true\n",
        ),
        ("spigot.yml", ""),
        (
            "config/paper-global.yml",
            "proxies:\n  bungee-cord:\n    online-mode: true\n  velocity:\n    enabled: false\n",
        ),
        (
            "paper.yml",
            "settings:\n  velocity-support:\n    enabled: false\n",
        ),
        (
            "config/paper-world-defaults.yml",
            "proxies: {velocity: {enabled: true}}\n",
        ),
        ("config/spigot.yml", "settings: {bungeecord: true}\n"),
        ("config/permissions.yml", "a: true\n"),
        (
            "spigot.yml",
            "settings:\n  restart-script: ./start.sh\n  restart-on-crash: true\n",
        ),
        ("bukkit.yml", "settings:\n  world-container: .\n"),
    ];
    for (at, text) in harmless {
        assert!(!is_left_out(at, text.as_bytes()), "{at}: {text}");
    }
}

#[test]
fn the_layer_that_counts_says_whether_a_settings_file_opens_the_server() {
    let on: &[u8] = b"settings:\n  bungeecord: true\n";
    let off: &[u8] = b"settings:\n  bungeecord: false\n";
    let layered = |under: &'static [u8], over: &'static [u8]| {
        let entries: [(&str, &[u8]); 2] = [
            ("overrides/spigot.yml", under),
            ("server-overrides/spigot.yml", over),
        ];
        pack(&mrpack(&index(Vec::new()), &entries))
    };
    let found = layered(off, on);
    assert_eq!(places(&found).1, [""; 0]);
    assert_eq!(found.left_out, ["spigot.yml"]);
    let found = layered(on, off);
    assert_eq!(places(&found).1, ["spigot.yml"]);
    assert_eq!(found.left_out, [""; 0]);

    // What is downloaded cannot be looked at, as with the settings.
    let listed = index(vec![file("spigot.yml"), file("config/paper-global.yml")]);
    let found = pack(&mrpack(&listed, &[]));
    assert!(found.downloads.is_empty(), "{found:?}");
    assert_eq!(found.left_out, ["config/paper-global.yml", "spigot.yml"]);

    // As in a zip of a server.
    let inside: [(&str, &[u8]); 3] = [
        ("mods/a.jar", b"a mod"),
        ("spigot.yml", on),
        ("permissions.yml", b"a: true\n"),
    ];
    let Read::AskKind(found) = read(&zip_of(&inside)).unwrap() else {
        panic!("it says nothing of what it is for");
    };
    assert_eq!(places(&found).1, ["mods/a.jar"]);
    assert_eq!(found.left_out, ["permissions.yml", "spigot.yml"]);
}

#[test]
fn what_the_app_writes_beside_its_files_is_not_taken_from_a_pack() {
    let refused = [
        "config/.mcsm-part",
        "config/a.toml.bak",
        "config/deep/B.BAK",
        "kept-files-2/a.txt",
        "kept-files/a.txt",
        "server.properties.bak",
    ];
    let kept = [
        "config/a.bak.toml",
        "config/bak",
        "kept-files-guide.txt",
        "server.properties",
    ];
    let entries: Vec<(String, &[u8])> = refused
        .iter()
        .chain(&kept)
        .map(|name| (format!("overrides/{name}"), &b"x"[..]))
        .collect();
    let entries: Vec<(&str, &[u8])> = entries.iter().map(|(n, b)| (n.as_str(), *b)).collect();

    let found = pack(&mrpack(&index(Vec::new()), &entries));

    assert_eq!(places(&found).1, kept);
    assert_eq!(found.left_out, refused);
}

/// A jar with this manifest and this beside it.
fn jar(main: &str, entries: &[(&str, &str)]) -> Vec<u8> {
    let manifest = format!("Main-Class: {main}\r\n");
    let mut all = vec![("META-INF/MANIFEST.MF", manifest.as_str())];
    all.extend_from_slice(entries);
    zip_of(&all)
}

#[test]
fn a_server_pack_is_known_by_its_files_or_asked_about() {
    let args = b"--launchTarget neoforgeserver --fml.neoForgeVersion 21.1.93";
    let neoforge = zip_of(&[
        ("Pack 1.0/", &b""[..]),
        (
            "Pack 1.0/libraries/net/neoforged/neoforge/21.1.93/win_args.txt",
            args,
        ),
        ("Pack 1.0/run.bat", b"java @user_jvm_args.txt"),
        ("Pack 1.0/start.sh", b"x"),
        ("Pack 1.0/mods/a.jar", b"abc"),
        ("Pack 1.0/mods/b.jar", b"d"),
        ("Pack 1.0/config/a.toml", b"e"),
        ("__MACOSX/Pack 1.0/._run.bat", b"x"),
    ]);

    let found = pack(&neoforge);

    assert_eq!(found.name, "My pack");
    assert_eq!(found.version, None);
    assert_eq!(found.kind, ServerKind::NeoForge);
    assert_eq!(found.game, "1.21.1");
    assert_eq!(found.build.as_deref(), Some("21.1.93"));
    let (downloads, inside) = places(&found);
    assert!(downloads.is_empty());
    assert_eq!(inside, ["config/a.toml", "mods/a.jar", "mods/b.jar"]);
    assert_eq!(found.mods, 2);
    assert_eq!(found.bytes, 5);
    assert_eq!(found.left_out, ["libraries", "run.bat", "start.sh"]);

    let launcher = jar(
        "net.fabricmc.installer.ServerLauncher",
        &[(
            "install.properties",
            "game-version=1.20.1\nfabric-loader-version=0.15.0",
        )],
    );
    let fabric = pack(&zip_of(&[
        ("fabric-server-launch.jar", launcher.as_slice()),
        ("mods/a.jar", b"x"),
    ]));
    assert_eq!(
        (fabric.kind, fabric.game.as_str(), fabric.build.as_deref()),
        (ServerKind::Fabric, "1.20.1", Some("0.15.0"))
    );
    assert_eq!(places(&fabric).1, ["mods/a.jar"]);
    assert_eq!(fabric.left_out, ["fabric-server-launch.jar"]);

    // Nothing says what these are.
    let asked = |bytes: &[u8]| match read(bytes).unwrap() {
        Read::AskKind(pack) => pack,
        other => panic!("{other:?}"),
    };
    // A folder of the server is not taken off.
    let bare = asked(&zip_of(&[("mods/a.jar", b"x")]));
    assert_eq!(places(&bare).1, ["mods/a.jar"]);
    assert_eq!((bare.game.as_str(), bare.build), ("", None));
    // A loader without a game version is asked about too.
    let quilt = jar(
        "org.quiltmc.loader.impl.launch.server.QuiltServerLauncher",
        &[],
    );
    let unsaid = asked(&zip_of(&[("quilt-server-launch.jar", quilt)]));
    assert_eq!((unsaid.kind, unsaid.game.as_str()), (ServerKind::Quilt, ""));
}

#[test]
fn a_pack_without_its_mods_is_told_apart() {
    let manifest = br#"{"manifestType":"minecraftModpack","files":[{"projectID":1}]}"#;
    for entries in [
        vec![
            ("manifest.json", &manifest[..]),
            ("overrides/mods/a.jar", b"x"),
        ],
        vec![
            ("Pack/manifest.json", &manifest[..]),
            ("Pack/modlist.html", b"x"),
        ],
    ] {
        assert_eq!(read(&zip_of(&entries)).unwrap(), Read::NoMods);
    }
    let marked = [&b"\xEF\xBB\xBF"[..], manifest].concat();
    assert_eq!(
        read(&zip_of(&[("manifest.json", &marked)])).unwrap(),
        Read::NoMods
    );
    // With the mods beside it, it is a server pack.
    let whole = zip_of(&[("manifest.json", &manifest[..]), ("mods/a.jar", b"x")]);
    assert!(matches!(read(&whole).unwrap(), Read::AskKind(_)));
    // As is one whose `manifest.json` is of something else.
    let other = zip_of(&[("manifest.json", &br#"{"name":"a"}"#[..]), ("a.txt", b"x")]);
    assert!(matches!(read(&other).unwrap(), Read::AskKind(_)));
}

/// The server of Mojang of this version.
fn vanilla(game: &str) -> Vec<u8> {
    let list = format!("0\t{game}\t{game}/server-{game}.jar");
    jar(
        "net.minecraft.bundler.Main",
        &[
            ("META-INF/versions.list", list.as_str()),
            ("version.json", &format!(r#"{{"id":"{game}"}}"#)),
        ],
    )
}

/// What a server pack of these files is read as.
fn server_pack(files: &[(&str, &[u8])]) -> Read {
    server_pack_with("mods/a.jar", files)
}

/// What a server pack of these files and one at `own` is read as.
fn server_pack_with(own: &str, files: &[(&str, &[u8])]) -> Read {
    let mut all = vec![(own, &b"x"[..])];
    all.extend_from_slice(files);
    read(&zip_of(&all)).unwrap()
}

/// A file of a pack that a server of this kind loads.
fn own_of(kind: ServerKind) -> &'static str {
    let tabs = tabs(kind);
    if tabs.contains(&Tab::Mods) {
        "mods/a.jar"
    } else if tabs.contains(&Tab::Plugins) {
        "plugins/a.jar"
    } else {
        "config/a.toml"
    }
}

/// Checks that nobody is asked about a server pack of these files.
fn told(files: &[(&str, &[u8])], kind: ServerKind, game: &str, build: Option<&str>) {
    let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    let own = own_of(kind);
    let Read::Pack(pack) = server_pack_with(own, files) else {
        panic!(
            "{names:?} is asked about: {:?}",
            server_pack_with(own, files)
        );
    };
    assert_eq!(
        (pack.kind, pack.game.as_str(), pack.build.as_deref()),
        (kind, game, build),
        "{names:?}"
    );
}

/// Checks that the user is asked, with this kind and version to begin with.
fn not_told(files: &[(&str, &[u8])], kind: ServerKind, game: &str) {
    let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    let own = own_of(kind);
    let Read::AskKind(pack) = server_pack_with(own, files) else {
        panic!(
            "{names:?} is not asked about: {:?}",
            server_pack_with(own, files)
        );
    };
    assert_eq!(
        (pack.kind, pack.game.as_str(), pack.build),
        (kind, game, None),
        "{names:?}"
    );
}

#[test]
fn downloads_and_what_is_inside_are_counted_together() {
    let downloads: Vec<Value> = (0..50_000)
        .map(|n| file_from(&format!("a/{n}"), &["https://github.com/a"]))
        .collect();
    let listed = index(downloads);
    let inside: Vec<String> = (0..50_001).map(|n| format!("overrides/b/{n}")).collect();
    let of = |count: usize| {
        let entries: Vec<(&str, &[u8])> = inside[..count]
            .iter()
            .map(|name| (name.as_str(), &b""[..]))
            .collect();
        mrpack(&listed, &entries)
    };

    let found = pack(&of(50_000));
    assert_eq!(found.downloads.len() + found.inside.len(), 100_000);
    let result = read(&of(50_001));
    assert!(matches!(result, Err(Error::BadPack)), "{result:?}");
}

#[test]
fn a_file_that_is_called_mrpack_needs_its_list() {
    let read_as = |name: &str, bytes: &[u8]| {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        packs::read(&path)
    };
    let listed = index(Vec::new()).to_string();
    let without = [
        zip_of(&[("mods/a.jar", b"x")]),
        zip_of(&[("pack/modrinth.index.json", listed.as_bytes())]),
        zip_of(&[("Modrinth.Index.json", listed.as_bytes())]),
    ];
    for bytes in &without {
        for name in ["a.mrpack", "a.MrPack"] {
            let result = read_as(name, bytes);
            assert!(matches!(result, Err(Error::BadPack)), "{name}: {result:?}");
        }
    }
    let whole = mrpack(&index(Vec::new()), &[]);
    assert!(matches!(read_as("a.MRPACK", &whole), Ok(Read::Pack(_))));
}

#[test]
fn a_server_that_the_detector_knows_is_not_asked_about() {
    let game = r#"{"id":"1.21.1"}"#;
    let server = vanilla("1.21.1");
    told(
        &[("server.jar", server.as_slice())],
        ServerKind::Vanilla,
        "1.21.1",
        Some("1.21.1"),
    );
    for (fork, kind) in [("paper", ServerKind::Paper), ("purpur", ServerKind::Purpur)] {
        let list = format!("0\t1.21.1\t1.21.1/{fork}-1.21.1.jar");
        let clip = jar(
            "io.papermc.paperclip.Main",
            &[
                ("META-INF/versions.list", list.as_str()),
                ("version.json", game),
            ],
        );
        let name = format!("{fork}-1.21.1-100.jar");
        told(&[(&name, clip.as_slice())], kind, "1.21.1", Some("100"));
    }
    let spigot = jar(
        "org.bukkit.craftbukkit.bootstrap.Main",
        &[
            ("META-INF/versions.list", "0\tx\tspigot-1.21.1-R0.1.jar"),
            ("version.json", game),
        ],
    );
    told(
        &[("spigot.jar", spigot.as_slice())],
        ServerKind::Spigot,
        "1.21.1",
        Some("1.21.1"),
    );

    // Before 1.18 the forks look alike, and what the server wrote tells them apart.
    let old = jar(
        "io.papermc.paperclip.Paperclip",
        &[("patch.properties", "version=1.16.5")],
    );
    for (wrote, kind) in [
        ("paper.yml", ServerKind::Paper),
        ("config/paper-global.yml", ServerKind::Paper),
        ("purpur.yml", ServerKind::Purpur),
    ] {
        told(
            &[("server.jar", old.as_slice()), (wrote, b"a: 1")],
            kind,
            "1.16.5",
            None,
        );
    }
    // Nothing tells which fork it is.
    not_told(
        &[("server.jar", old.as_slice())],
        ServerKind::Vanilla,
        "1.16.5",
    );

    // Arclight needs to be told its mod loader.
    let manifest = "Main-Class: io.izzel.arclight.server.Launcher\r\n\
        Implementation-Version: arclight-1.21.1-1.0.0\r\n";
    let arclight = zip_of(&[
        ("META-INF/MANIFEST.MF", manifest),
        ("META-INF/services/net.neoforged.a", "a"),
    ]);
    not_told(
        &[("arclight.jar", arclight.as_slice())],
        ServerKind::Arclight,
        "1.21.1",
    );
}

/// What an installer is: nothing of it is looked at but its name.
fn installer() -> Vec<u8> {
    jar(
        "net.minecraftforge.installer.SimpleInstaller",
        &[("install_profile.json", "{}")],
    )
}

#[test]
fn an_installer_says_by_its_name_what_it_makes() {
    let made = installer();
    for (name, kind, game, build) in [
        (
            "forge-1.20.1-47.2.0-installer.jar",
            ServerKind::Forge,
            "1.20.1",
            "47.2.0",
        ),
        (
            "forge-1.7.10-10.13.4.1614-1.7.10-installer.jar",
            ServerKind::Forge,
            "1.7.10",
            "10.13.4.1614",
        ),
        (
            "neoforge-21.1.93-installer.jar",
            ServerKind::NeoForge,
            "1.21.1",
            "21.1.93",
        ),
        (
            "NeoForge-21.4.0-beta-Installer.JAR",
            ServerKind::NeoForge,
            "1.21.4",
            "21.4.0-beta",
        ),
        (
            "fabric-server-mc.1.20.1-loader.0.15.0-launcher.1.0.1.jar",
            ServerKind::Fabric,
            "1.20.1",
            "0.15.0",
        ),
    ] {
        told(&[(name, made.as_slice())], kind, game, Some(build));
    }
    let Read::Pack(found) = server_pack(&[("neoforge-21.1.93-installer.jar", &made)]) else {
        panic!();
    };
    assert_eq!(places(&found).1, ["mods/a.jar"]);
    assert_eq!(found.left_out, ["neoforge-21.1.93-installer.jar"]);

    // A name that does not say all of it only says which loader may be asked for.
    for (name, kind) in [
        ("forge-installer.jar", ServerKind::Forge),
        ("forge-abc-def-installer.jar", ServerKind::Forge),
        ("neoforge-installer.jar", ServerKind::NeoForge),
        ("neoforge-snapshot-installer.jar", ServerKind::NeoForge),
        ("fabric-installer-1.0.1.jar", ServerKind::Fabric),
        ("quilt-installer.jar", ServerKind::Quilt),
    ] {
        not_told(&[(name, made.as_slice())], kind, "");
        // The server of Mojang beside it is not what the pack is for.
        let server = vanilla("1.21.1");
        not_told(
            &[(name, made.as_slice()), ("server.jar", &server)],
            kind,
            "1.21.1",
        );
    }
    not_told(
        &[("forge-1.20.1-installer.jar", made.as_slice())],
        ServerKind::Forge,
        "1.20.1",
    );
    not_told(
        &[("BuildTools.jar", made.as_slice())],
        ServerKind::Vanilla,
        "",
    );
}

#[test]
fn the_variables_of_a_server_pack_say_what_it_is_for() {
    let quoted = b"\xEF\xBB\xBF# A comment\r\n\
        minecraft_version=\"1.20.1\"\r\n\
        ModLoader=Forge\r\n\
        MODLOADER_VERSION='47.2.0'\r\n\
        JAVA=\"java\"\r\n";
    told(
        &[("variables.txt", quoted)],
        ServerKind::Forge,
        "1.20.1",
        Some("47.2.0"),
    );
    let variables = |loader: &str, game: &str, build: &str| {
        format!("MINECRAFT_VERSION={game}\nMODLOADER={loader}\nMODLOADER_VERSION={build}\n")
            .into_bytes()
    };
    for (loader, kind, build) in [
        // A version of NeoForge says its game.
        ("NeoForge", ServerKind::NeoForge, "21.1.93"),
        ("fabric", ServerKind::Fabric, "1.2.3"),
        ("QUILT", ServerKind::Quilt, "1.2.3"),
    ] {
        told(
            &[("variables.txt", &variables(loader, "1.21.1", build))],
            kind,
            "1.21.1",
            Some(build),
        );
    }
    // Not all of it.
    let server = vanilla("1.20.1");
    for text in [
        variables("Forge", "1.20.1", ""),
        variables("Forge", "../1", "47.2.0"),
        b"MODLOADER=Forge\n".to_vec(),
    ] {
        not_told(
            &[("variables.txt", &text), ("server.jar", &server)],
            ServerKind::Forge,
            "1.20.1",
        );
    }
    // A loader the app has not. The game is said all the same.
    not_told(
        &[("variables.txt", &variables("LegacyFabric", "1.12.2", "1"))],
        ServerKind::Vanilla,
        "1.12.2",
    );
    // A file of this name that says nothing of this.
    told(
        &[("variables.txt", b"A=1\n"), ("server.jar", &server)],
        ServerKind::Vanilla,
        "1.20.1",
        Some("1.20.1"),
    );
}

#[test]
fn two_that_say_different_things_of_a_server_pack_are_asked_about() {
    let made = installer();
    let forge = "forge-1.20.1-47.2.0-installer.jar";
    let same = b"MINECRAFT_VERSION=1.20.1\nMODLOADER=Forge\nMODLOADER_VERSION=47.2.0\n";
    let server = vanilla("1.20.1");
    told(
        &[
            (forge, &made),
            ("variables.txt", same),
            ("server.jar", &server),
        ],
        ServerKind::Forge,
        "1.20.1",
        Some("47.2.0"),
    );

    let later = b"MINECRAFT_VERSION=1.20.1\nMODLOADER=Forge\nMODLOADER_VERSION=47.3.0\n";
    not_told(
        &[(forge, &made), ("variables.txt", later)],
        ServerKind::Forge,
        "1.20.1",
    );
    not_told(
        &[(forge, &made), ("neoforge-21.1.93-installer.jar", &made)],
        ServerKind::Forge,
        "1.20.1",
    );
    let newer = vanilla("1.21.1");
    not_told(
        &[(forge, &made), ("server.jar", &newer)],
        ServerKind::Forge,
        "1.20.1",
    );
    // What is installed, and an installer of another build beside it.
    let args = b"--launchTarget neoforgeserver";
    let installed = "libraries/net/neoforged/neoforge/21.1.93/win_args.txt";
    told(
        &[(installed, args), ("neoforge-21.1.93-installer.jar", &made)],
        ServerKind::NeoForge,
        "1.21.1",
        Some("21.1.93"),
    );
    not_told(
        &[(installed, args), ("neoforge-21.1.94-installer.jar", &made)],
        ServerKind::NeoForge,
        "1.21.1",
    );
}

#[test]
fn a_pack_with_mods_for_a_server_that_takes_none_is_asked_about() {
    let server = vanilla("1.21.1");
    let paper = jar(
        "io.papermc.paperclip.Main",
        &[
            ("META-INF/versions.list", "0\tx\t1.21.1/paper-1.21.1.jar"),
            ("version.json", r#"{"id":"1.21.1"}"#),
        ],
    );
    let spigot = jar(
        "org.bukkit.craftbukkit.bootstrap.Main",
        &[
            ("META-INF/versions.list", "0\tx\tspigot-1.21.1-R0.1.jar"),
            ("version.json", r#"{"id":"1.21.1"}"#),
        ],
    );
    for (name, core, kind) in [
        ("server.jar", &server, ServerKind::Vanilla),
        ("paper-1.21.1-100.jar", &paper, ServerKind::Paper),
        ("spigot.jar", &spigot, ServerKind::Spigot),
    ] {
        let Read::AskKind(found) = server_pack(&[(name, core.as_slice())]) else {
            panic!("{name} is not asked about");
        };
        assert_eq!(
            (found.kind, found.game.as_str(), found.build),
            (kind, "1.21.1", None),
            "{name}"
        );
        // What a server does not load as a mod or a plugin is none.
        for own in [
            "mods/a.txt",
            "mods/old/a.jar",
            "plugins/a.txt",
            "plugins/old/a.jar",
        ] {
            let found = server_pack_with(own, &[(name, core.as_slice())]);
            assert!(matches!(found, Read::Pack(_)), "{name} {own}: {found:?}");
        }
    }
}

/// A jar of Paper or of a fork of it, as it is downloaded.
fn clip(fork: &str, game: &str) -> Vec<u8> {
    let list = format!("0\tx\t{game}/{fork}-{game}.jar");
    jar(
        "io.papermc.paperclip.Main",
        &[
            ("META-INF/versions.list", list.as_str()),
            ("version.json", &format!(r#"{{"id":"{game}"}}"#)),
        ],
    )
}

/// The file of arguments that an installed Forge of this build has.
const FORGE: (&str, &[u8]) = (
    "libraries/net/minecraftforge/forge/1.20.1-47.2.0/win_args.txt",
    b"--launchTarget forgeserver",
);

#[test]
fn every_server_that_is_found_in_a_pack_has_to_agree() {
    let (old, new) = (clip("paper", "1.20.1"), clip("paper", "1.21.1"));
    let purpur = clip("purpur", "1.21.1");
    let server = vanilla("1.21.1");
    // Two versions, two builds, two kinds.
    not_told(
        &[
            ("paper-1.20.1-100.jar", &old),
            ("paper-1.21.1-50.jar", &new),
        ],
        ServerKind::Paper,
        "1.21.1",
    );
    not_told(
        &[
            ("paper-1.21.1-100.jar", &new),
            ("paper-1.21.1-101.jar", &new),
        ],
        ServerKind::Paper,
        "1.21.1",
    );
    not_told(
        &[
            ("paper-1.21.1-100.jar", &new),
            ("purpur-1.21.1-100.jar", &purpur),
        ],
        ServerKind::Paper,
        "1.21.1",
    );
    // The server of Mojang is beside a mod loader, and Paper is none.
    not_told(
        &[("paper-1.21.1-100.jar", &new), ("server.jar", &server)],
        ServerKind::Paper,
        "1.21.1",
    );
    // Two builds that are installed.
    let other = "libraries/net/minecraftforge/forge/1.20.1-47.3.0/win_args.txt";
    not_told(
        &[FORGE, (other, b"--launchTarget forgeserver")],
        ServerKind::Forge,
        "1.20.1",
    );
}

#[test]
fn the_script_and_the_settings_of_a_server_pack_have_to_agree() {
    let run = |build: &str| {
        format!(
            "java @user_jvm_args.txt \
             @libraries/net/minecraftforge/forge/{build}/win_args.txt %*\r\n"
        )
        .into_bytes()
    };
    told(
        &[FORGE, ("run.bat", &run("1.20.1-47.2.0"))],
        ServerKind::Forge,
        "1.20.1",
        Some("47.2.0"),
    );
    not_told(
        &[FORGE, ("run.bat", &run("1.20.1-47.3.0"))],
        ServerKind::Forge,
        "1.20.1",
    );
    // Its libraries are not there: the script alone tells no server, and the
    // server of Mojang beside it is not what it starts.
    let server = vanilla("1.20.1");
    not_told(
        &[("run.bat", &run("1.20.1-47.2.0")), ("server.jar", &server)],
        ServerKind::Forge,
        "1.20.1",
    );

    // What a server of a kind has written.
    let (paper, purpur) = (clip("paper", "1.21.1"), clip("purpur", "1.21.1"));
    let spigot = jar(
        "org.bukkit.craftbukkit.bootstrap.Main",
        &[
            ("META-INF/versions.list", "0\tx\tspigot-1.21.1-R0.1.jar"),
            ("version.json", r#"{"id":"1.21.1"}"#),
        ],
    );
    let mojang = vanilla("1.21.1");
    for wrote in ["paper.yml", "config/paper-global.yml"] {
        for (name, core, kind) in [
            ("paper-1.21.1-1.jar", &paper, ServerKind::Paper),
            ("purpur-1.21.1-1.jar", &purpur, ServerKind::Purpur),
        ] {
            let files: [(&str, &[u8]); 2] = [(name, core.as_slice()), (wrote, b"a: 1")];
            told(&files, kind, "1.21.1", Some("1"));
        }
        not_told(
            &[("spigot.jar", &spigot), (wrote, b"a: 1")],
            ServerKind::Spigot,
            "1.21.1",
        );
        not_told(
            &[("server.jar", &mojang), (wrote, b"a: 1")],
            ServerKind::Vanilla,
            "1.21.1",
        );
    }
    not_told(
        &[("paper-1.21.1-1.jar", &paper), ("purpur.yml", b"a: 1")],
        ServerKind::Paper,
        "1.21.1",
    );
}

#[test]
fn every_field_of_the_variables_counts() {
    let server = vanilla("1.20.1");
    for text in [
        "MODLOADER=Forge\nMINECRAFT_VERSION=1.19.2\nMODLOADER_VERSION=\n",
        "MODLOADER=Forge\nMINECRAFT_VERSION=1.19.2\nMODLOADER_VERSION=latest\n",
        "MINECRAFT_VERSION=1.19.2\n",
        "MODLOADER=Fabric\n",
        "MODLOADER_VERSION=47.3.0\n",
        "MODLOADER=LegacyFabric\n",
        "MODLOADER=LegacyFabric\nMINECRAFT_VERSION=1.20.1\nMODLOADER_VERSION=47.2.0\n",
    ] {
        not_told(
            &[FORGE, ("variables.txt", text.as_bytes())],
            ServerKind::Forge,
            "1.20.1",
        );
    }
    not_told(
        &[
            ("server.jar", &server),
            ("variables.txt", b"MINECRAFT_VERSION=1.19.2\n"),
        ],
        ServerKind::Vanilla,
        "1.20.1",
    );
    // What says nothing does not differ.
    for text in [
        "MINECRAFT_VERSION=1.20.1\nMODLOADER=\nMODLOADER_VERSION=\n",
        "MODLOADER=forge\nMINECRAFT_VERSION=\n",
    ] {
        told(
            &[FORGE, ("variables.txt", text.as_bytes())],
            ServerKind::Forge,
            "1.20.1",
            Some("47.2.0"),
        );
    }
}

#[test]
fn a_neoforge_build_has_to_be_of_the_game_that_is_declared() {
    let variables = |game: &str, build: &str| {
        format!("MODLOADER=NeoForge\nMINECRAFT_VERSION={game}\nMODLOADER_VERSION={build}\n")
            .into_bytes()
    };
    told(
        &[("variables.txt", &variables("1.21.4", "21.4.0-beta"))],
        ServerKind::NeoForge,
        "1.21.4",
        Some("21.4.0-beta"),
    );
    for (game, build) in [
        ("1.21.1", "21.4.0"),
        ("1.20.1", "47.1.106"),
        ("1.21.1", "1"),
    ] {
        not_told(
            &[("variables.txt", &variables(game, build))],
            ServerKind::NeoForge,
            game,
        );
    }
    let made = installer();
    not_told(
        &[
            ("neoforge-21.4.0-installer.jar", &made),
            ("variables.txt", b"MINECRAFT_VERSION=1.21.1\n"),
        ],
        ServerKind::NeoForge,
        "1.21.4",
    );
}

#[test]
fn a_pack_with_plugins_for_a_server_that_takes_none_is_asked_about() {
    let server = vanilla("1.20.1");
    let launcher = jar(
        "net.fabricmc.installer.ServerLauncher",
        &[(
            "install.properties",
            "game-version=1.20.1\nfabric-loader-version=0.15.0",
        )],
    );
    for (files, kind) in [
        (vec![("server.jar", server.as_slice())], ServerKind::Vanilla),
        (
            vec![("fabric-server-launch.jar", launcher.as_slice())],
            ServerKind::Fabric,
        ),
        (vec![FORGE], ServerKind::Forge),
    ] {
        let found = server_pack_with("plugins/a.jar", &files);
        let Read::AskKind(pack) = found else {
            panic!("{kind:?}: {found:?}");
        };
        assert_eq!((pack.kind, pack.game.as_str()), (kind, "1.20.1"));
        assert_eq!(pack.build, None);
    }
}

#[test]
fn a_neoforge_build_that_would_be_used_has_to_be_of_the_game() {
    let args: &[u8] = b"--launchTarget neoforgeserver";
    let server = vanilla("1.21.1");
    // The provider cannot read which game these are for, or reads another one.
    for build in ["0.25w14craftmine.3-beta", "21.4.0"] {
        let installed = format!("libraries/net/neoforged/neoforge/{build}/win_args.txt");
        let files: [(&str, &[u8]); 2] = [(&installed, args), ("server.jar", &server)];
        let Read::AskKind(pack) = server_pack(&files) else {
            panic!("{build} is not asked about: {:?}", server_pack(&files));
        };
        assert_eq!(
            (pack.kind, pack.build),
            (ServerKind::NeoForge, None),
            "{build}"
        );
    }
    // NeoForge for 1.20.1 has versions the provider goes by no more.
    let old = "libraries/net/neoforged/forge/1.20.1-47.1.106/win_args.txt";
    not_told(&[(old, args)], ServerKind::NeoForge, "1.20.1");
}

/// The list that a pack of CurseForge's has of itself.
fn manifest(game: &str, loaders: &str) -> Vec<u8> {
    format!(
        r#"{{"manifestType":"minecraftModpack",
            "minecraft":{{"version":"{game}","modLoaders":[{loaders}]}}}}"#
    )
    .into_bytes()
}

#[test]
fn the_list_of_curseforge_beside_the_mods_has_to_agree() {
    let loader = |id: &str| format!(r#"{{"id":"{id}","primary":true}}"#);
    let forge = manifest("1.20.1", &loader("forge-47.2.0"));
    let with_mark = [&b"\xEF\xBB\xBF"[..], &forge].concat();
    let second = manifest(
        "1.20.1",
        r#"{"id":"fabric-0.15.0","primary":false},{"id":"forge-47.2.0","primary":true}"#,
    );
    let alone = manifest("1.20.1", r#"{"id":"forge-47.2.0"}"#);
    for listed in [&forge, &with_mark, &second, &alone] {
        told(
            &[FORGE, ("manifest.json", listed)],
            ServerKind::Forge,
            "1.20.1",
            Some("47.2.0"),
        );
    }
    for listed in [
        manifest("1.21.1", &loader("forge-47.2.0")),
        // The game alone.
        manifest("1.21.1", ""),
        manifest("1.20.1", &loader("forge-47.3.0")),
        manifest("1.20.1", &loader("fabric-0.15.0")),
        manifest("1.20.1", &loader("liteloader-1.0")),
    ] {
        not_told(
            &[FORGE, ("manifest.json", &listed)],
            ServerKind::Forge,
            "1.20.1",
        );
    }
    // It only has to agree: by itself it makes no server.
    let server = vanilla("1.20.1");
    not_told(&[("manifest.json", &forge)], ServerKind::Forge, "1.20.1");
    not_told(
        &[("manifest.json", &forge), ("server.jar", &server)],
        ServerKind::Forge,
        "1.20.1",
    );
    // What cannot be read, or says nothing of this, does not differ.
    let long = [&forge[..], &vec![b' '; 16 << 20]].concat();
    for listed in [
        &b"not json"[..],
        br#"{"name":"a"}"#,
        br#"{"manifestType":"minecraftModpack","minecraft":{"version":7,"modLoaders":"forge"}}"#,
        &long,
    ] {
        told(
            &[FORGE, ("manifest.json", listed)],
            ServerKind::Forge,
            "1.20.1",
            Some("47.2.0"),
        );
    }
    // The game of a version of NeoForge holds for what it says too.
    let neoforge = manifest("1.21.1", &loader("neoforge-21.4.0"));
    not_told(
        &[("manifest.json", &neoforge)],
        ServerKind::NeoForge,
        "1.21.1",
    );
}

#[test]
fn the_files_of_arguments_are_known_in_any_case() {
    let run = b"java @libraries/net/minecraftforge/forge/1.20.1-47.3.0/WIN_ARGS.TXT %*\r\n";
    not_told(&[FORGE, ("run.bat", run)], ServerKind::Forge, "1.20.1");
}

#[test]
fn the_libraries_are_looked_into_in_any_case() {
    let args: &[u8] = b"--launchTarget forgeserver";
    let other = "libraries/net/minecraftforge/forge/1.20.1-47.3.0/Win_Args.txt";
    not_told(&[FORGE, (other, args)], ServerKind::Forge, "1.20.1");
    // And so are its folders.
    let spelled = "Libraries/Net/minecraftforge/Forge/1.20.1-47.2.0/WIN_ARGS.TXT";
    told(
        &[(spelled, args)],
        ServerKind::Forge,
        "1.20.1",
        Some("47.2.0"),
    );
}

/// Lists of something else than a modpack of CurseForge's.
const OTHER_LISTS: [&str; 2] = [
    r#"{"manifestType":"other","minecraft":{"version":"1.21.1"}}"#,
    r#"{"minecraft":{"version":"1.21.1","modLoaders":[{"id":"fabric-0.15.0"}]}}"#,
];

#[test]
fn only_the_list_of_a_modpack_of_curseforge_has_to_agree() {
    for other in OTHER_LISTS {
        told(
            &[FORGE, ("manifest.json", other.as_bytes())],
            ServerKind::Forge,
            "1.20.1",
            Some("47.2.0"),
        );
    }
}

#[test]
fn only_the_list_of_a_modpack_of_curseforge_says_the_game_left_unsaid() {
    // A launcher of Quilt need not name the game.
    let quilt = jar(
        "org.quiltmc.loader.impl.launch.server.QuiltServerLauncher",
        &[],
    );
    let listed = manifest("1.21.1", "");
    told(
        &[
            ("quilt-server-launch.jar", &quilt),
            ("manifest.json", &listed),
        ],
        ServerKind::Quilt,
        "1.21.1",
        None,
    );
    for other in OTHER_LISTS {
        not_told(
            &[
                ("quilt-server-launch.jar", &quilt),
                ("manifest.json", other.as_bytes()),
            ],
            ServerKind::Quilt,
            "",
        );
    }
}

#[test]
fn every_loader_that_the_list_marks_counts() {
    let marked = |ids: &[&str]| {
        let loaders: Vec<String> = ids
            .iter()
            .map(|id| format!(r#"{{"id":"{id}","primary":true}}"#))
            .collect();
        manifest("1.20.1", &loaders.join(","))
    };
    told(
        &[
            FORGE,
            ("manifest.json", &marked(&["forge-47.2.0", "forge-47.2.0"])),
        ],
        ServerKind::Forge,
        "1.20.1",
        Some("47.2.0"),
    );
    for ids in [
        ["forge-47.2.0", "fabric-0.15.0"],
        ["forge-47.2.0", "forge-47.3.0"],
        ["forge-47.2.0", "liteloader-1.0"],
        ["fabric-0.15.0", "forge-47.2.0"],
    ] {
        not_told(
            &[FORGE, ("manifest.json", &marked(&ids))],
            ServerKind::Forge,
            "1.20.1",
        );
    }
}

// Making a server of a pack. In place of Java runs `examples/fake_tool.rs`, and a
// server made up here stands in for the publishers and for the hosts of a pack.

mod making {
    use std::io::ErrorKind;
    use std::path::Path;
    use std::process::Command;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, SystemTime};

    use async_trait::async_trait;
    use mcsm_core::catalog::Catalog;
    use mcsm_core::config;
    use mcsm_core::content::modrinth::{Channel as Stage, Modrinth, Version, VersionFile};
    use mcsm_core::content::{Contents, Kind};
    use mcsm_core::cores::Cores;
    use mcsm_core::http::{Artifact, Fetch, Http};
    use mcsm_core::install::Step;
    use mcsm_core::java::JavaStore;
    use mcsm_core::jobs::{JobState, JobView, Jobs};
    use mcsm_core::model::{ArclightLoader, JavaChoice, LaunchSpec, Server};
    use mcsm_core::packs::{PackRequest, Source, memory_for};
    use mcsm_core::paths::Paths;
    use mcsm_core::plans::{PlanStore, Plans};
    use mcsm_core::provider::{Build, Channel, GameVersion, InstallPlan, Method, Provider};
    use mcsm_core::store::{Listed, Store};
    use mcsm_core::{CoreCtx, Result};
    use sha2::Digest;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    pub(super) const PATIENCE: Duration = Duration::from_secs(60);
    /// What the server lists as its settings when it is asked to: enough of them
    /// to be taken for its own.
    pub(super) const LISTED: &str = "write=server.properties:server-port=25565|motd=A Minecraft Server|\
        difficulty=easy|gamemode=survival|max-players=20|pvp=true|online-mode=true|\
        enable-rcon=false|white-list=false|view-distance=10|level-name=world|hardcore=false";

    /// The built `fake_tool`, under a name of its own: the tests of installing
    /// build theirs.
    pub(super) fn fake_tool() -> &'static Path {
        static BUILT: OnceLock<PathBuf> = OnceLock::new();
        BUILT.get_or_init(|| {
            let exe = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fake_tool_of_packs.exe");
            let made = Command::new(Path::new(env!("CARGO")).with_file_name("rustc.exe"))
                .args(["--edition", "2024", "-o"])
                .arg(&exe)
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fake_tool.rs"))
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
            exe
        })
    }

    pub(super) fn sha512(bytes: &[u8]) -> Sha512 {
        Sha512(sha2::Sha512::digest(bytes).into())
    }

    /// Offers the builds `7` and `8` of every kind and version, and any other but
    /// `gone` when it is asked for by its name. Notes what it was asked to plan.
    #[derive(Clone)]
    pub(super) struct Publisher {
        pub(super) kind: ServerKind,
        pub(super) loader: Option<ArclightLoader>,
        pub(super) plan: InstallPlan,
        pub(super) asked: Arc<Mutex<Vec<(ServerKind, String, String)>>>,
    }

    #[async_trait]
    impl Provider for Publisher {
        async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
            unreachable!("making a server asks for no versions")
        }

        async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
            let build = |id: &str, channel, recommended| Build {
                id: id.to_string(),
                channel,
                recommended,
            };
            Ok(vec![
                build("8", Channel::Stable, false),
                build("7", Channel::Stable, true),
            ])
        }

        async fn plan(&self, _: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
            if build == "gone" {
                return Err(Error::UnknownBuild {
                    game: game.to_string(),
                    build: build.to_string(),
                });
            }
            // Arclight says so with the loader it is asked for.
            let build = match self.loader {
                Some(loader) => format!("{build} {loader:?}"),
                None => build.to_string(),
            };
            let asked = (self.kind, game.to_string(), build);
            self.asked.lock().unwrap().push(asked);
            Ok(self.plan.clone())
        }
    }

    struct World {
        server: MockServer,
        ctx: CoreCtx,
        paths: Paths,
        asked: Arc<Mutex<Vec<(ServerKind, String, String)>>>,
        dir: TempDir,
    }

    impl World {
        async fn new() -> World {
            World::with(None, Duration::ZERO).await
        }

        /// With this much room on every drive, if it is told.
        async fn with_room(free: Option<u64>) -> World {
            World::with(free, Duration::ZERO).await
        }

        /// With a publisher that takes this long to give the server.
        async fn with(free: Option<u64>, slow: Duration) -> World {
            World::with_server(free, slow, "").await
        }

        /// With a server that does these orders too when it lists its settings.
        async fn with_server(free: Option<u64>, slow: Duration, orders: &str) -> World {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
            let server = MockServer::start().await;
            let http = Arc::new(
                Http::new(&paths)
                    .unwrap()
                    .with_retry_delays([Duration::ZERO; 3]),
            );
            let java = JavaStore::new(&paths).with_sources(
                &format!("{}/all.json", server.uri()),
                &format!("{}/adoptium", server.uri()),
            );
            let store = Arc::new(Store::open(&paths).unwrap());
            // The server that is installed, which lists its settings when asked.
            let core = format!("a server\n{LISTED}\nwrite=cache/kept.txt:of the core{orders}");
            Mock::given(method("GET"))
                .and(path("/core/server.jar"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(core.clone())
                        .set_delay(slow),
                )
                .mount(&server)
                .await;
            let plan = InstallPlan {
                java_major: 25,
                artifact: Artifact {
                    url: format!("{}/core/server.jar", server.uri()),
                    file_name: "server.jar".to_string(),
                    hash: None,
                    size: Some(core.len() as u64),
                },
                method: Method::RunJar,
            };
            let asked = Arc::new(Mutex::new(Vec::new()));
            let publisher = {
                let asked = asked.clone();
                move |kind, loader| -> Box<dyn Provider> {
                    Box::new(Publisher {
                        kind,
                        loader,
                        plan: plan.clone(),
                        asked: asked.clone(),
                    })
                }
            };
            let mut jobs = Jobs::new().with_providers(publisher);
            if let Some(free) = free {
                jobs = jobs.with_free_disk(move |_| Some(free));
            }
            // The hosts of a pack are asked at this server, as is Modrinth.
            let modrinth = Modrinth::at(http.clone(), format!("{}/v2", server.uri()));
            let ctx = CoreCtx {
                paths: paths.clone(),
                contents: Contents::new(&paths, store.clone(), http.clone(), modrinth),
                store,
                java: Arc::new(java),
                catalog: Catalog::open(&paths, http.clone()),
                jobs: Arc::new(jobs),
                layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
                plans: Arc::new(PlanStore::open(&paths)),
                cores: Cores::open(&paths),
                reach: mcsm_core::reach::Reach::open(&paths),
                http,
            };
            let exe = paths.java.join("mojang-25-jre/bin/java.exe");
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::copy(fake_tool(), exe).unwrap();
            World {
                server,
                ctx,
                paths,
                asked,
                dir,
            }
        }

        async fn serve(&self, at: &str, response: ResponseTemplate) {
            Mock::given(method("GET"))
                .and(path(at))
                .respond_with(response)
                .mount(&self.server)
                .await;
        }

        /// A file of the list of a pack that Modrinth's host has, with these bytes.
        async fn hosted(&self, at: &str, bytes: &[u8]) -> Value {
            let name = at.rsplit('/').next().unwrap();
            let served = format!("/cdn.modrinth.com/data/a/versions/b/{name}");
            let response = ResponseTemplate::new(200).set_body_bytes(bytes.to_vec());
            self.serve(&served, response).await;
            listed(at, bytes)
        }

        /// The pack in a file of the user's.
        fn file(&self, name: &str, bytes: &[u8]) -> Source {
            let path = self.dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            Source::File(path)
        }

        /// Makes a server of the pack and waits until that is over.
        async fn make(&self, req: PackRequest) -> JobView {
            let id = self.ctx.jobs.start_pack(self.ctx.clone(), req);
            self.ended(id).await
        }

        async fn ended(&self, id: u64) -> JobView {
            let mut watch = self.ctx.jobs.watch();
            loop {
                let jobs = watch.borrow_and_update().clone();
                let job = jobs.into_iter().find(|job| job.id == id).unwrap();
                if !matches!(job.state, JobState::Active) {
                    return job;
                }
                tokio::time::timeout(PATIENCE, watch.changed())
                    .await
                    .unwrap()
                    .unwrap();
            }
        }

        /// The server a job made.
        fn server(&self, job: &JobView) -> Server {
            assert!(matches!(job.state, JobState::Done), "{:?}", job.state);
            let id = job.server_id.as_ref().unwrap();
            self.ctx
                .store
                .with_server(id, |server| Ok(server.clone()))
                .unwrap()
        }

        /// What the app noted of the contents of a server.
        fn record(&self, id: &str) -> Value {
            let file = self.paths.state.join("content").join(format!("{id}.json"));
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
        }

        /// Fails unless a pack that made no server left nothing.
        fn assert_nothing(&self, job: &JobView) {
            assert_eq!(job.server_id, None);
            assert_eq!(names(&self.paths.servers), [""; 0]);
            assert_eq!(self.ctx.store.servers(), []);
            let installing = self.paths.state.join("installing.json");
            let left: Vec<Value> = match std::fs::read(installing) {
                Ok(body) => serde_json::from_slice(&body).unwrap(),
                Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
                Err(error) => panic!("{error}"),
            };
            assert_eq!(left, [] as [Value; 0]);
            for noted in ["content", "cores", "plans"] {
                assert_eq!(names(&self.paths.state.join(noted)), [""; 0], "{noted}");
            }
        }
    }

    /// A file of the list of a pack with these bytes, at Modrinth's host.
    pub(super) fn listed(at: &str, bytes: &[u8]) -> Value {
        let name = at.rsplit('/').next().unwrap();
        json!({
            "path": at,
            "hashes": { "sha1": "0", "sha512": sha512(bytes).hex() },
            "downloads": [format!("{CDN}{name}")],
            "fileSize": bytes.len(),
        })
    }

    /// The list of a pack for Fabric 1.21.1 with this loader.
    pub(super) fn index_for(loader: &str, files: Vec<Value>) -> Value {
        let mut index = index(files);
        index["dependencies"]["fabric-loader"] = json!(loader);
        index
    }

    pub(super) fn request(source: Source) -> PackRequest {
        PackRequest {
            source,
            kind: None,
            loader: None,
            name: "Cobble".to_string(),
            memory_mb: 4096,
            java: JavaChoice::Auto,
            parent_dir: None,
            eula_accepted: true,
        }
    }

    /// What lies in a folder, sorted. Nothing if there is no such folder.
    pub(super) fn names(dir: &Path) -> Vec<String> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
            Err(error) => panic!("{error}"),
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Whether an error is the one that is expected.
    type Told = fn(&Error) -> bool;

    fn failure(job: &JobView) -> &Error {
        match &job.state {
            JobState::Failed(error) => error,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_pack_becomes_a_server_of_the_very_version_it_names() {
        let world = World::new().await;
        let a_mod = world.hosted("mods/a.jar", b"a mod").await;
        let pack = mrpack(
            &index_for("0.16.9", vec![a_mod]),
            &[("overrides/config/a.toml", b"of the pack")],
        );

        let job = world
            .make(request(world.file("Cobble.mrpack", &pack)))
            .await;

        let server = world.server(&job);
        let config = &server.config;
        assert_eq!(config.kind, ServerKind::Fabric);
        assert_eq!((&*config.game, &*config.build), ("1.21.1", "0.16.9"));
        assert_eq!((&*config.name, config.memory_mb), ("Cobble", 4096));
        let launch = LaunchSpec::Jar {
            file: "server.jar".into(),
        };
        assert_eq!(config.launch, launch);
        let asked = (ServerKind::Fabric, "1.21.1".into(), "0.16.9".into());
        assert_eq!(*world.asked.lock().unwrap(), [asked]);
        assert_eq!(server.dir, world.paths.servers.join("Cobble"));
        assert_eq!(
            names(&server.dir),
            [
                "cache",
                "config",
                "eula.txt",
                "mods",
                "server.jar",
                "server.json",
                "server.properties"
            ]
        );
        let read = |at: &str| std::fs::read_to_string(server.dir.join(at)).unwrap();
        assert_eq!(read("mods/a.jar"), "a mod");
        assert_eq!(read("config/a.toml"), "of the pack");
        assert_eq!(read("eula.txt"), "eula=true\n");
        assert_eq!(world.ctx.store.servers(), [Listed::Ok(server.clone())]);
        assert_eq!(names(&world.paths.servers), ["Cobble"]);
        // It is backed up and its core is known, as with a server made by hand.
        let id = &config.id;
        assert_eq!(world.ctx.plans.get(id).unwrap(), Plans::for_new_server());
        assert!(world.paths.state.join(format!("cores/{id}.json")).is_file());
        // What was downloaded is kept for the next server that takes it.
        let kept = world
            .paths
            .cache
            .join("content")
            .join(sha512(b"a mod").hex());
        assert_eq!(std::fs::read(kept).unwrap(), b"a mod");
        assert_eq!(job.step, Step::Finish);
        assert_eq!(job.total, None);
    }

    #[tokio::test]
    async fn a_build_that_is_gone_is_not_replaced_by_another() {
        let world = World::new().await;
        let pack = mrpack(&index_for("gone", vec![]), &[]);

        let job = world.make(request(world.file("a.mrpack", &pack))).await;

        assert!(matches!(failure(&job), Error::BuildGone), "{:?}", job.state);
        assert_eq!(*world.asked.lock().unwrap(), []);
        world.assert_nothing(&job);
    }

    #[tokio::test]
    async fn a_pack_that_was_asked_about_is_made_of_the_answer() {
        let world = World::new().await;
        // Mods and nothing that says what loads them.
        let pack = zip_of(&[("mods/a.jar", "a mod"), ("config/a.toml", "x")]);
        let source = world.file("Server pack.zip", &pack);
        assert!(matches!(
            packs::read(match &source {
                Source::File(path) => path,
                Source::Modrinth { .. } | Source::Looked { .. } => unreachable!(),
            }),
            Ok(Read::AskKind(_))
        ));

        // Without an answer no server is made.
        let job = world.make(request(source.clone())).await;
        assert!(
            matches!(failure(&job), Error::PackKindUnknown),
            "{:?}",
            job.state
        );
        world.assert_nothing(&job);

        let answered = PackRequest {
            kind: Some((ServerKind::NeoForge, "1.21.1".to_string())),
            ..request(source)
        };
        let job = world.make(answered).await;

        let server = world.server(&job);
        let config = &server.config;
        assert_eq!(config.kind, ServerKind::NeoForge);
        // The build that is recommended, as for a server that is made by hand.
        assert_eq!((&*config.game, &*config.build), ("1.21.1", "7"));
        assert!(server.dir.join("mods/a.jar").is_file());
    }

    #[tokio::test]
    async fn what_is_no_pack_for_a_server_makes_none() {
        let world = World::new().await;
        let list = r#"{"manifestType":"minecraftModpack","files":[{"projectID":1}]}"#;
        let of_curseforge = zip_of(&[("manifest.json", list), ("overrides/config/a", "x")]);
        let empty = mrpack(&index_for("0.16.9", vec![]), &[]);
        // One name that leads out of the folder refuses all of a pack.
        let leaving = mrpack(
            &index_for("0.16.9", vec![]),
            &[
                ("overrides/config/a.toml", b"x"),
                ("overrides/../../out.txt", b"x"),
            ],
        );
        let cases: [(&str, &[u8], bool, Told); 5] = [
            ("cf.zip", &of_curseforge, true, |error| {
                matches!(error, Error::PackWithoutMods)
            }),
            ("leaving.mrpack", &leaving, true, |error| {
                matches!(error, Error::BadPack)
            }),
            ("damaged.mrpack", b"no zip", true, |error| {
                matches!(error, Error::BadPack)
            }),
            // Only the user's own yes is ever written.
            ("a.mrpack", &empty, false, |error| {
                matches!(error, Error::EulaNotAccepted)
            }),
            ("gone.mrpack", &empty, true, |error| {
                matches!(error, Error::Io { .. })
            }),
        ];
        for (name, bytes, eula_accepted, expected) in cases {
            let source = world.file(name, bytes);
            if name == "gone.mrpack" {
                std::fs::remove_file(world.dir.path().join(name)).unwrap();
            }
            let job = world
                .make(PackRequest {
                    eula_accepted,
                    ..request(source)
                })
                .await;
            assert!(expected(failure(&job)), "{name}: {:?}", job.state);
            world.assert_nothing(&job);
        }
        assert_eq!(*world.asked.lock().unwrap(), []);
    }

    #[tokio::test]
    async fn a_pack_of_modrinth_is_downloaded_and_noted_as_its_version() {
        let world = World::new().await;
        let a_mod = world.hosted("mods/a.jar", b"a mod").await;
        let pack = mrpack(&index_for("0.16.9", vec![a_mod]), &[]);
        let response = ResponseTemplate::new(200).set_body_bytes(pack.clone());
        world.serve("/files/pack.mrpack", response).await;
        let version = |url: String| Version {
            id: "VERSION".to_string(),
            project: "PROJECT".to_string(),
            number: "1.2.3".to_string(),
            channel: Stage::Release,
            published: SystemTime::UNIX_EPOCH,
            games: Vec::new(),
            loaders: Vec::new(),
            environment: None,
            needs: Vec::new(),
            files: vec![VersionFile {
                name: "Cobble 1.2.3.mrpack".to_string(),
                url,
                sha512: sha512(&pack),
                size: pack.len() as u64,
            }],
        };
        let source = |url: String| Source::Modrinth {
            project: "PROJECT".to_string(),
            version: version(url),
        };

        // Only from where Modrinth has its files.
        let elsewhere = source("https://example.com/pack.mrpack".to_string());
        let job = world.make(request(elsewhere)).await;
        assert!(matches!(failure(&job), Error::BadPack), "{:?}", job.state);
        world.assert_nothing(&job);

        let url = format!("{}/files/pack.mrpack", world.server.uri());
        let job = world.make(request(source(url))).await;

        let server = world.server(&job);
        assert_eq!(server.config.kind, ServerKind::Fabric);
        assert!(server.dir.join("mods/a.jar").is_file());
        let noted = &world.record(&server.config.id)["pack"];
        assert_eq!(
            (&noted["project"], &noted["version"], &noted["number"]),
            (&json!("PROJECT"), &json!("VERSION"), &json!("1.2.3"))
        );
        assert_eq!(noted["name"], "Cobble");
    }

    /// A file of the list with where it has to be, for a server and a player.
    fn for_sides(mut file: Value, server: &str, client: &str) -> Value {
        file["env"] = json!({ "server": server, "client": client });
        file
    }

    #[tokio::test]
    async fn what_a_pack_has_for_players_goes_to_friends_with_the_pack_itself() {
        let world = World::new().await;
        let server = [
            ("mods/both.jar", "required", "required"),
            ("mods/admin.jar", "required", "unsupported"),
            ("mods/maybe.jar", "required", "optional"),
        ];
        let mut files = Vec::new();
        for (at, on_server, on_client) in server {
            let file = world.hosted(at, at.as_bytes()).await;
            files.push(for_sides(file, on_server, on_client));
        }
        // No server downloads these, so nothing serves them.
        for (at, on_client) in [
            ("mods/sodium.jar", "required"),
            ("mods/map.jar", "optional"),
            ("resourcepacks/pretty.zip", "required"),
            ("shaderpacks/shine.zip", "optional"),
        ] {
            let file = listed(at, at.as_bytes());
            files.push(for_sides(file, "unsupported", on_client));
        }
        let of_server = zip_of(&[(
            "fabric.mod.json",
            r#"{ "schemaVersion": 1, "id": "guard", "environment": "server" }"#,
        )]);
        let pack = mrpack(
            &index_for("0.16.9", files),
            &[
                ("client-overrides/options.txt", b"lang:ko_kr"),
                ("overrides/config/a.toml", b"of both"),
                ("overrides/mods/guard.jar", &of_server),
                ("overrides/plugins/a.jar", b"a plugin"),
                ("overrides/server.properties", b"motd=of the pack"),
                ("overrides/ops.json", b"[]"),
                ("overrides/world/datapacks/a.zip", b"a data pack"),
                ("overrides/mods/admin.jar", b"the pack's own admin"),
                ("client-overrides/server.properties", b"motd=of the pack"),
                ("client-overrides/ops.json", b"[]"),
                ("client-overrides/plugins/b.jar", b"a plugin"),
                ("client-overrides/mods/guard2.jar", &of_server),
                ("client-overrides/mods/ADMIN.jar", b"the admin once more"),
                ("server-overrides/config/secret.toml", b"a secret"),
                ("notes.txt", b"the maker's own"),
            ],
        );
        let source = world.file("Cobble.mrpack", &pack);
        let Source::File(chosen) = &source else {
            unreachable!()
        };
        let chosen = chosen.clone();

        let job = world.make(request(source)).await;

        let id = world.server(&job).config.id;
        std::fs::remove_file(chosen).unwrap();
        let contents = &world.ctx.contents;
        let told = contents.for_friends(&id).await.unwrap();
        let listed: Vec<(&str, bool)> = told
            .files
            .iter()
            .map(|file| (file.name.as_str(), file.must))
            .collect();
        assert_eq!(
            listed,
            [
                ("both.jar", true),
                ("map.jar", false),
                ("maybe.jar", false),
                ("sodium.jar", true),
                ("pretty.zip", true),
                ("shine.zip", false),
            ]
        );
        let sodium = told.files.iter().find(|file| file.name == "sodium.jar");
        assert_eq!(
            sodium.unwrap().from,
            mcsm_link::Source::Modrinth {
                url: format!("{CDN}sodium.jar"),
                project: "a".to_string(),
                version: "b".to_string(),
            }
        );
        // The pack's own file, from which a friend takes its settings.
        let modpack = told.modpack.clone().unwrap();
        assert_eq!(
            (modpack.title.as_str(), modpack.number.as_deref()),
            ("Cobble", Some("1.2.3"))
        );
        assert_eq!(modpack.from, mcsm_link::Source::Host);
        let mut sent = Vec::new();
        let file = contents.friends_bytes(modpack.sha512);
        std::io::Read::read_to_end(&mut file.unwrap().0, &mut sent).unwrap();
        // A copy with only what a player takes of it.
        assert_eq!(modpack.size, sent.len() as u64);
        assert_eq!(modpack.sha512, sha512(&sent).0);
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(sent)).unwrap();
        let mut held: Vec<String> = zip
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        held.sort();
        assert_eq!(
            held,
            [
                "client-overrides/options.txt",
                "modrinth.index.json",
                "overrides/config/a.toml",
            ]
        );
        let index = zip.by_name("modrinth.index.json").unwrap();
        let index: Value = serde_json::from_reader(index).unwrap();
        let listed: Vec<&str> = index["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            listed,
            [
                "mods/both.jar",
                "mods/maybe.jar",
                "mods/sodium.jar",
                "mods/map.jar",
                "resourcepacks/pretty.zip",
                "shaderpacks/shine.zip",
            ]
        );
        assert_eq!(index["dependencies"]["fabric-loader"], "0.16.9");
        assert!(told.frame().is_ok());
    }

    #[tokio::test]
    async fn a_pack_for_another_core_than_the_servers_waits_for_that_core() {
        use mcsm_core::model::ArclightLoader;
        let world = World::new().await;
        let both = world.hosted("mods/both.jar", b"both").await;
        let files = vec![
            for_sides(both, "required", "required"),
            for_sides(
                listed("mods/sodium.jar", b"sodium"),
                "unsupported",
                "required",
            ),
            for_sides(
                listed("resourcepacks/pretty.zip", b"pretty"),
                "unsupported",
                "required",
            ),
        ];
        let laid: &[(&str, &[u8])] = &[("client-overrides/mods/hud.jar", b"a mod of a player")];
        let pack = mrpack(&index_for("0.16.9", files), laid);
        let source = world.file("Cobble.mrpack", &pack);
        let job = world.make(request(source)).await;
        let config = world.server(&job).config;
        let id = config.id.clone();
        let own = world.paths.state.with_file_name("mine.zip");
        std::fs::write(&own, zip_of(&[("pack.mcmeta", "{}")])).unwrap();
        mcsm_core::friends::Friends::open(&world.paths)
            .put(
                &id,
                mcsm_link::Place::ResourcePack,
                mcsm_core::friends::Own::File(own),
            )
            .unwrap();
        let contents = &world.ctx.contents;
        let names = |pack: &mcsm_link::Pack| -> Vec<String> {
            pack.files.iter().map(|file| file.name.clone()).collect()
        };
        let whole = contents.for_friends(&id).await.unwrap();
        assert_eq!(
            names(&whole),
            ["both.jar", "sodium.jar", "mine.zip", "pretty.zip"]
        );
        let archive = whole.modpack.clone().unwrap().sha512;

        for (kind, game) in [
            (config.kind, "1.20.1"),
            (ServerKind::Quilt, config.game.as_str()),
            (ServerKind::Paper, config.game.as_str()),
        ] {
            let change = |config: &mut mcsm_core::model::ServerConfig| {
                config.kind = kind;
                config.game = game.to_string();
            };
            world.ctx.store.change(&id, change).unwrap();
            let told = contents.for_friends(&id).await.unwrap();
            assert_eq!(told.modpack, None, "{kind:?} {game}");
            let of_pack = |name: &String| name == "sodium.jar" || name == "pretty.zip";
            assert!(!names(&told).iter().any(of_pack), "{kind:?} {game}");
            assert!(names(&told).contains(&"mine.zip".to_string()));
            assert_eq!((told.left_out, told.left_out_needed), (0, false));
            assert!(contents.friends_bytes(archive).is_none());
        }

        // The same loader in another server is what the pack is for.
        let change = |to: &mut mcsm_core::model::ServerConfig| {
            to.kind = ServerKind::Arclight;
            to.loader = Some(ArclightLoader::Fabric);
            to.game = config.game.clone();
        };
        world.ctx.store.change(&id, change).unwrap();
        let told = contents.for_friends(&id).await.unwrap();
        assert_eq!(told.modpack, whole.modpack);

        // The core it is for is back.
        let back = |to: &mut mcsm_core::model::ServerConfig| *to = config.clone();
        world.ctx.store.change(&id, back).unwrap();
        let told = contents.for_friends(&id).await.unwrap();
        assert_eq!(names(&told), names(&whole));
        assert_eq!(told.modpack, whole.modpack);
        assert!(contents.friends_bytes(archive).is_some());
    }

    #[tokio::test]
    async fn what_both_sides_need_is_told_as_needed_where_the_pack_cannot_be_sent() {
        let world = World::new().await;
        let need = zip_of(&[("pack.mcmeta", "{}")]);
        let mut files = Vec::new();
        for (at, bytes, on_client) in [
            ("mods/both.jar", &b"a mod"[..], "required"),
            ("resourcepacks/need.zip", &need, "required"),
            ("config/need.toml", b"a setting", "required"),
            ("resourcepacks/maybe.zip", b"may be without", "optional"),
            ("datapacks/data.zip", b"of the server", "required"),
        ] {
            let file = world.hosted(at, bytes).await;
            files.push(for_sides(file, "required", on_client));
        }
        let pack = mrpack(&index_for("0.16.9", files), &[]);
        let job = world
            .make(request(world.file("Cobble.mrpack", &pack)))
            .await;
        let id = world.server(&job).config.id;
        let contents = &world.ctx.contents;
        let told = contents.for_friends(&id).await.unwrap();
        assert!(told.modpack.is_some());
        assert_eq!((told.left_out, told.left_out_needed), (0, false));

        // The copy of the pack is gone.
        let copies = world.paths.state.join("friends").join(&id).join("pack");
        std::fs::remove_dir_all(copies).unwrap();
        let told = contents.for_friends(&id).await.unwrap();
        // It, and the two that both need and only it would bring.
        assert_eq!(told.modpack, None);
        assert_eq!((told.left_out, told.left_out_needed), (3, true));
        assert_eq!(told.needed_out, 2);

        // One that is sent by itself is not missing.
        let friends = mcsm_core::friends::Friends::open(&world.paths);
        let own = world.paths.state.with_file_name("need.zip");
        std::fs::write(&own, &need).unwrap();
        let own = mcsm_core::friends::Own::File(own);
        friends
            .put(&id, mcsm_link::Place::ResourcePack, own)
            .unwrap();
        let told = contents.for_friends(&id).await.unwrap();
        assert_eq!((told.left_out, told.left_out_needed), (2, true));
        assert_eq!(told.needed_out, 1);
    }

    #[tokio::test]
    async fn a_pack_of_modrinth_is_taken_by_friends_from_there() {
        let world = World::new().await;
        let a_mod = world.hosted("mods/a.jar", b"a mod").await;
        let pack = mrpack(&index_for("0.16.9", vec![a_mod]), &[]);
        let url = "https://cdn.modrinth.com/data/PROJECT/versions/VERSION/Cobble.mrpack";
        // It is in the cache already, so nothing asks that host for it.
        let cache = world.paths.cache.join("content");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join(sha512(&pack).hex()), &pack).unwrap();
        let version = Version {
            id: "VERSION".to_string(),
            project: "PROJECT".to_string(),
            number: "1.2.3".to_string(),
            channel: Stage::Release,
            published: SystemTime::UNIX_EPOCH,
            games: Vec::new(),
            loaders: Vec::new(),
            environment: None,
            needs: Vec::new(),
            files: vec![VersionFile {
                name: "Cobble.mrpack".to_string(),
                url: url.to_string(),
                sha512: sha512(&pack),
                size: pack.len() as u64,
            }],
        };
        let project = "PROJECT".to_string();

        let job = world
            .make(request(Source::Modrinth { project, version }))
            .await;

        let id = world.server(&job).config.id;
        let told = world.ctx.contents.for_friends(&id).await.unwrap();
        assert_eq!(
            told.modpack.unwrap().from,
            mcsm_link::Source::Modrinth {
                url: url.to_string(),
                project: "PROJECT".to_string(),
                version: "VERSION".to_string(),
            }
        );
        assert!(world.ctx.contents.friends_bytes(sha512(&pack).0).is_none());
    }

    #[tokio::test]
    async fn a_mod_of_a_modrinth_pack_goes_with_the_address_of_its_index() {
        let world = World::new().await;
        let a_mod = world.hosted("mods/a.jar", b"a mod").await;
        // One that the server is given from another host.
        let response = ResponseTemplate::new(200).set_body_bytes(b"b mod".to_vec());
        world.serve("/github.com/a/b.jar", response).await;
        let mut other = listed("mods/b.jar", b"b mod");
        other["downloads"] = json!(["https://github.com/a/b.jar", format!("{CDN}b.jar")]);
        let pack = mrpack(&index_for("0.16.9", vec![a_mod, other]), &[]);

        let job = world
            .make(request(world.file("Cobble.mrpack", &pack)))
            .await;

        // Modrinth cannot be asked here what the files are.
        let id = world.server(&job).config.id;
        let told = world.ctx.contents.for_friends(&id).await.unwrap();
        for (file, name) in told.files.iter().zip(["a.jar", "b.jar"]) {
            let from = mcsm_link::Source::Modrinth {
                url: format!("{CDN}{name}"),
                project: "a".to_string(),
                version: "b".to_string(),
            };
            assert_eq!((file.name.as_str(), &file.from), (name, &from));
        }
        assert_eq!(told.files.len(), 2);
    }

    /// What Windows notes beside a file that was downloaded from CurseForge.
    pub(super) fn from_curseforge(source: &Source) {
        let Source::File(file) = source else {
            unreachable!()
        };
        let noted = "[ZoneTransfer]\r\nZoneId=3\r\n\
            ReferrerUrl=https://www.curseforge.com/minecraft/modpacks/a\r\n\
            HostUrl=https://edge.forgecdn.net/files/a.zip\r\n";
        std::fs::write(format!("{}:Zone.Identifier", file.display()), noted).unwrap();
    }

    #[tokio::test]
    async fn mods_of_a_pack_from_curseforge_go_as_an_address_of_curseforge() {
        let manifest = br#"{ "manifestType": "minecraftModpack", "files": [],
            "minecraft": { "version": "1.21.1",
                "modLoaders": [{ "id": "fabric-0.16.9", "primary": true }] } }"#;
        let held: (&str, &[u8]) = ("mods/a.jar", b"a mod");
        let listed_in = mrpack(
            &index_for("0.16.9", Vec::new()),
            &[("overrides/mods/a.jar", b"a mod")],
        );
        let cases = [
            // By its list, by the mark of the download, and by neither.
            (
                "kind.zip",
                zip_of(&[("manifest.json", &manifest[..]), held]),
                false,
                true,
            ),
            ("marked.zip", zip_of(&[held]), true, true),
            ("marked.mrpack", listed_in, true, true),
            ("plain.zip", zip_of(&[held]), false, false),
        ];
        for (name, pack, marked, of_curseforge) in cases {
            let world = World::new().await;
            let source = world.file(name, &pack);
            if marked {
                from_curseforge(&source);
            }
            let mut wish = request(source);
            wish.kind = Some((ServerKind::Fabric, "1.21.1".to_string()));

            let job = world.make(wish).await;

            let id = world.server(&job).config.id;
            let told = world.ctx.contents.for_friends(&id).await.unwrap();
            let from = &told.files[0].from;
            let as_wished = match of_curseforge {
                true => matches!(from, mcsm_link::Source::Web { .. }),
                false => *from == mcsm_link::Source::Host,
            };
            assert!(as_wished, "{name}: {from:?}");
            let sent = world.ctx.contents.friends_bytes(sha512(b"a mod").0);
            assert_eq!(sent.is_none(), of_curseforge, "{name}");
        }
    }

    #[tokio::test]
    async fn a_pack_that_fails_or_is_cancelled_leaves_nothing() {
        let world = World::new().await;
        let good = world.hosted("mods/good.jar", b"a mod").await;

        // While it is downloaded: a file that is not there, and one that is
        // another than the pack says.
        let missing = listed("mods/missing.jar", b"never served");
        let other = world.hosted("mods/other.jar", b"another one").await;
        let mut other_listed = listed("mods/other.jar", b"what the pack says");
        other_listed["fileSize"] = other["fileSize"].clone();
        let cases: [(Value, Told); 2] = [
            (missing, |error| matches!(error, Error::HttpStatus(404))),
            (other_listed, |error| {
                matches!(error, Error::HashMismatch { .. })
            }),
        ];
        for (number, (bad, expected)) in cases.into_iter().enumerate() {
            let pack = mrpack(
                &index_for("0.16.9", vec![good.clone(), bad]),
                &[("overrides/config/a.toml", b"x")],
            );
            let job = world
                .make(request(world.file(&format!("{number}.mrpack"), &pack)))
                .await;
            assert!(expected(failure(&job)), "{number}: {:?}", job.state);
            world.assert_nothing(&job);
        }

        // Cancelled while a file is on its way.
        let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(120));
        world
            .serve("/cdn.modrinth.com/data/a/versions/b/slow.jar", slow)
            .await;
        let pack = mrpack(
            &index_for(
                "0.16.9",
                vec![good.clone(), listed("mods/slow.jar", b"slow")],
            ),
            &[],
        );
        let id = world
            .ctx
            .jobs
            .start_pack(world.ctx.clone(), request(world.file("slow.mrpack", &pack)));
        let asked_for = async || {
            let requests = world.server.received_requests().await.unwrap();
            requests
                .iter()
                .any(|request| request.url.path().ends_with("/slow.jar"))
        };
        let waiting = async {
            while !asked_for().await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(PATIENCE, waiting).await.unwrap();
        world.ctx.jobs.cancel(id);
        let job = world.ended(id).await;
        assert!(matches!(job.state, JobState::Cancelled), "{:?}", job.state);
        world.assert_nothing(&job);

        // While it is unpacked: a file that is longer than the pack says.
        let mut lying = mrpack(
            &index_for("0.16.9", vec![good.clone()]),
            &[("overrides/config/a.toml", &[7; 4096])],
        );
        claim(&mut lying, "overrides/config/a.toml", 5000);
        let job = world
            .make(request(world.file("lying.mrpack", &lying)))
            .await;
        assert!(matches!(failure(&job), Error::BadPack), "{:?}", job.state);
        world.assert_nothing(&job);

        // Right before it appears: a folder in its place keeps the list of the
        // servers from being written.
        let pack = mrpack(
            &index_for("0.16.9", vec![good]),
            &[("overrides/config/a.toml", b"x")],
        );
        std::fs::create_dir(world.paths.state.join("servers.json")).unwrap();
        let job = world.make(request(world.file("last.mrpack", &pack))).await;
        assert!(matches!(failure(&job), Error::Io { .. }), "{:?}", job.state);
        world.assert_nothing(&job);
    }

    #[tokio::test]
    async fn a_pack_that_there_is_no_room_for_is_not_begun() {
        let world = World::with_room(Some(600 << 20)).await;
        let large = json!({
            "path": "mods/large.jar",
            "hashes": { "sha512": Sha512([1; 64]).hex() },
            "downloads": [format!("{CDN}large.jar")],
            "fileSize": 1u64 << 30,
        });
        let pack = mrpack(&index_for("0.16.9", vec![large]), &[]);

        let job = world.make(request(world.file("a.mrpack", &pack))).await;

        let Error::DiskFull { need: Some(need) } = failure(&job) else {
            panic!("{:?}", job.state);
        };
        // Once to the cache and once from there into the server.
        assert!(*need > 2 << 30, "{need}");
        assert_eq!(*world.asked.lock().unwrap(), []);
        assert_eq!(world.server.received_requests().await.unwrap().len(), 0);
        world.assert_nothing(&job);
    }

    #[tokio::test]
    async fn the_copy_for_friends_is_counted_before_a_pack_is_laid() {
        // Enough for the core, for what stays free and for a server without the
        // files of players.
        let world = World::with_room(Some((768 + 3) << 20)).await;
        let pack = mrpack(
            &index_for("0.16.9", vec![]),
            &[("client-overrides/config/a.bin", &noise(2 << 20))],
        );

        let job = world.make(request(world.file("a.mrpack", &pack))).await;

        let Error::DiskFull { need: Some(need) } = failure(&job) else {
            panic!("{:?}", job.state);
        };
        assert!(*need > (768 + 4) << 20, "{need}");
        assert_eq!(*world.asked.lock().unwrap(), []);
        assert!(!world.paths.state.join("friends").exists());
        world.assert_nothing(&job);
    }

    #[tokio::test]
    async fn the_ports_and_operators_are_not_those_of_the_pack() {
        let world = World::new().await;
        let settings = concat!(
            "motd=Of the pack\n",
            "max-players=5\n",
            "server-port=1\n",
            "query.port=1\n",
            "enable-rcon=true\n",
            "rcon.password=theirs\n",
            "rcon.port=2\n",
            "online-mode=false\n",
            "white-list=true\n",
            "op-permission-level=4\n",
        );
        let entries: [(&str, &[u8]); 7] = [
            ("overrides/server.properties", settings.as_bytes()),
            ("overrides/ops.json", br#"[{"name":"theirs","level":4}]"#),
            ("overrides/whitelist.json", b"[]"),
            ("overrides/banned-players.json", b"[]"),
            ("overrides/eula.txt", b"eula=false"),
            ("overrides/server.json", b"{}"),
            ("overrides/start.bat", b"calc"),
        ];
        let pack = mrpack(&index_for("0.16.9", vec![]), &entries);
        let mut ports = Vec::new();
        for name in ["first", "second"] {
            let req = PackRequest {
                name: name.to_string(),
                ..request(world.file(&format!("{name}.mrpack"), &pack))
            };
            let job = world.make(req).await;

            let server = world.server(&job);
            // Beside the core there is what the app writes, and nothing of the
            // pack's but the settings.
            let own = ["eula.txt", "server.json", "server.properties"];
            let others = names(&server.dir);
            let others = others.iter().filter(|name| !own.contains(&name.as_str()));
            let others: Vec<&String> = others.filter(|name| !name.ends_with(".bak")).collect();
            assert_eq!(others, ["cache", "server.jar"]);
            let settings = config::load(&server.dir).unwrap();
            let get = |key: &str| settings.get(key).map(str::to_string);
            // What the pack may say lies over what the server listed.
            assert_eq!(get("motd").as_deref(), Some("Of the pack"));
            assert_eq!(get("max-players").as_deref(), Some("5"));
            assert_eq!(get("difficulty").as_deref(), Some("easy"));
            // And what it may not say is as the server listed it, or not there.
            assert_eq!(get("enable-rcon").as_deref(), Some("false"));
            assert_eq!(get("online-mode").as_deref(), Some("true"));
            assert_eq!(get("white-list").as_deref(), Some("false"));
            for absent in [
                "rcon.password",
                "rcon.port",
                "query.port",
                "op-permission-level",
            ] {
                assert_eq!(get(absent), None, "{absent}");
            }
            let read = std::fs::read_to_string(server.dir.join("eula.txt")).unwrap();
            assert_eq!(read, "eula=true\n");
            ports.push(get("server-port").unwrap());
        }
        // Each has the port the app gave it.
        assert!(
            ports[0] != ports[1] && !ports.contains(&"1".to_string()),
            "{ports:?}"
        );
    }

    /// The second server takes another port than the first. Listed without it, it
    /// could not be started beside the first.
    #[tokio::test]
    async fn a_pack_whose_port_cannot_be_written_makes_no_server() {
        let orders = "\nunchangeable=server.properties";
        let world = World::with_server(None, Duration::ZERO, orders).await;
        let pack = mrpack(&index_for("0.16.9", vec![]), &[]);
        let of = |name: &str| PackRequest {
            name: name.to_string(),
            ..request(world.file(&format!("{name}.mrpack"), &pack))
        };
        let first = world.server(&world.make(of("first")).await);

        let job = world.make(of("second")).await;

        assert!(!matches!(job.state, JobState::Done), "{:?}", job.state);
        assert_eq!(job.server_id, None);
        assert_eq!(names(&world.paths.servers), ["first"]);
        assert_eq!(world.ctx.store.servers(), [Listed::Ok(first)]);
        assert_eq!(names(&world.paths.state.join("content")).len(), 1);
    }

    #[tokio::test]
    async fn every_file_that_came_is_noted_with_its_hash() {
        let world = World::new().await;
        let a_mod = world.hosted("mods/a.jar", b"a mod").await;
        let entries: [(&str, &[u8]); 4] = [
            ("overrides/config/a.toml", b"of the pack"),
            ("overrides/server.properties", b"motd=Of the pack\n"),
            // Where the core has a file of its own, and where it has its files.
            ("overrides/cache/kept.txt", b"of the pack"),
            ("overrides/bundler/new.txt", b"of the pack"),
        ];
        let pack = mrpack(&index_for("0.16.9", vec![a_mod]), &entries);

        let job = world.make(request(world.file("a.mrpack", &pack))).await;

        let server = world.server(&job);
        let noted = &world.record(&server.config.id)["pack"];
        let settings = std::fs::read(server.dir.join("server.properties")).unwrap();
        assert_eq!(
            noted["files"],
            json!({
                "config/a.toml": sha512(b"of the pack").hex(),
                "mods/a.jar": sha512(b"a mod").hex(),
                // As it is in the server, not as the pack has it.
                "server.properties": sha512(&settings).hex(),
            })
        );
        assert_eq!(
            (&noted["name"], &noted["number"], &noted["project"]),
            (&json!("Cobble"), &json!("1.2.3"), &Value::Null)
        );
        // The core keeps its places, and that is noted.
        assert_eq!(
            noted["of_core"],
            json!(["bundler/new.txt", "cache/kept.txt"])
        );
        let kept = std::fs::read_to_string(server.dir.join("cache/kept.txt")).unwrap();
        assert_eq!(kept, "of the core");
        assert!(!server.dir.join("bundler").exists());
    }

    #[test]
    fn a_pack_with_many_mods_gets_more_memory() {
        assert_eq!(memory_for(0, 4096), 4096);
        assert_eq!(memory_for(100, 4096), 4096);
        assert_eq!(memory_for(101, 4096), 6144);
        assert_eq!(memory_for(101, 2048), 6144);
        // Never less than a server gets anyway.
        assert_eq!(memory_for(300, 8192), 8192);
    }

    #[tokio::test]
    async fn the_mods_of_the_pack_are_listed_as_of_the_pack() {
        let world = World::new().await;
        let a_mod = world.hosted("mods/a.jar", b"a mod").await;
        let other = world.hosted("mods/b.jar", b"another mod").await;
        let pack = mrpack(&index_for("0.16.9", vec![a_mod, other]), &[]);
        let job = world.make(request(world.file("a.mrpack", &pack))).await;
        let server = world.server(&job);
        let id = &server.config.id;
        let listed = async || {
            let items = world.ctx.contents.list(id, Kind::Mod).await.unwrap();
            let told = |item: &mcsm_core::content::Item| (item.file.clone(), item.in_pack);
            items.iter().map(told).collect::<Vec<_>>()
        };

        // At once, before any file is looked into.
        assert_eq!(
            listed().await,
            [("a.jar".to_string(), true), ("b.jar".to_string(), true)]
        );

        // One that the user adds is not of the pack, nor is one that the user
        // puts in the place of a mod of the pack. One that is off stays of it.
        std::fs::write(server.dir.join("mods/own.jar"), b"my own").unwrap();
        std::fs::write(server.dir.join("mods/b.jar"), b"my own, longer").unwrap();
        let (on, off) = ("mods/a.jar", "mods/a.jar.disabled");
        std::fs::rename(server.dir.join(on), server.dir.join(off)).unwrap();
        assert_eq!(
            listed().await,
            [
                ("a.jar.disabled".to_string(), true),
                ("b.jar".to_string(), false),
                ("own.jar".to_string(), false)
            ]
        );
    }

    /// The SHA-512 of the file at `at` in a server, as hex digits.
    fn hash_in(server: &Server, at: &str) -> String {
        sha512(&std::fs::read(server.dir.join(at)).unwrap()).hex()
    }

    #[tokio::test]
    async fn the_pack_cannot_be_changed_while_its_server_is_made() {
        for of_modrinth in [false, true] {
            // The publisher takes a while, and is asked once the pack is read.
            let world = World::with(None, Duration::from_millis(1500)).await;
            let a_mod = world.hosted("mods/a.jar", b"a mod").await;
            let pack = mrpack(
                &index_for("0.16.9", vec![a_mod]),
                &[("overrides/config/a.toml", b"of the pack")],
            );
            // Another pack of the same names.
            let other = mrpack(
                &index_for("0.16.9", vec![listed("mods/a.jar", b"b mod")]),
                &[("overrides/config/a.toml", b"of another")],
            );
            let (source, file) = match of_modrinth {
                false => {
                    let source = world.file("own.mrpack", &pack);
                    (source, world.dir.path().join("own.mrpack"))
                }
                true => {
                    let response = ResponseTemplate::new(200).set_body_bytes(pack.clone());
                    world.serve("/files/pack.mrpack", response).await;
                    let file = VersionFile {
                        name: "Cobble.mrpack".to_string(),
                        url: format!("{}/files/pack.mrpack", world.server.uri()),
                        sha512: sha512(&pack),
                        size: pack.len() as u64,
                    };
                    let version = Version {
                        id: "VERSION".to_string(),
                        project: "PROJECT".to_string(),
                        number: "1.2.3".to_string(),
                        channel: Stage::Release,
                        published: SystemTime::UNIX_EPOCH,
                        games: Vec::new(),
                        loaders: Vec::new(),
                        environment: None,
                        needs: Vec::new(),
                        files: vec![file],
                    };
                    let source = Source::Modrinth {
                        project: "PROJECT".to_string(),
                        version,
                    };
                    let kept = world.paths.cache.join("content");
                    (source, kept.join(sha512(&pack).hex()))
                }
            };
            let id = world
                .ctx
                .jobs
                .start_pack(world.ctx.clone(), request(source));
            let asked_for_core = async {
                loop {
                    let requests = world.server.received_requests().await.unwrap();
                    let core =
                        |request: &wiremock::Request| request.url.path() == "/core/server.jar";
                    if requests.iter().any(core) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(PATIENCE, asked_for_core)
                .await
                .unwrap();

            let written = std::fs::write(&file, &other);
            let moved = std::fs::rename(&file, file.with_extension("away"));
            let removed = std::fs::remove_file(&file);

            assert!(written.is_err(), "{of_modrinth}: written over");
            assert!(moved.is_err(), "{of_modrinth}: moved away");
            assert!(removed.is_err(), "{of_modrinth}: removed");
            let job = world.ended(id).await;
            let server = world.server(&job);
            let read = |at: &str| std::fs::read_to_string(server.dir.join(at)).unwrap();
            assert_eq!(read("mods/a.jar"), "a mod", "{of_modrinth}");
            assert_eq!(read("config/a.toml"), "of the pack", "{of_modrinth}");
            // And it is let go once the server is made.
            std::fs::remove_file(&file).unwrap();
        }
    }

    #[tokio::test]
    async fn every_noted_hash_is_of_the_file_that_is_there() {
        let world = World::new().await;
        let entries: [(&str, &[u8]); 4] = [
            ("overrides/server.properties", b"motd=Of the pack\n"),
            // Where the app keeps what its settings were.
            ("overrides/server.properties.bak", b"motd=A backup\n"),
            ("overrides/config/a.toml", b"of the pack"),
            ("overrides/config/a.toml.bak", b"a backup"),
        ];
        let pack = mrpack(&index_for("0.16.9", vec![]), &entries);
        // The second one gets a port that is written into its settings.
        for name in ["first", "second"] {
            let req = PackRequest {
                name: name.to_string(),
                ..request(world.file(&format!("{name}.mrpack"), &pack))
            };
            let job = world.make(req).await;

            let server = world.server(&job);
            let noted = world.record(&server.config.id)["pack"]["files"].clone();
            let noted = noted.as_object().unwrap();
            let places: Vec<&String> = noted.keys().collect();
            assert_eq!(places, ["config/a.toml", "server.properties"], "{name}");
            for (at, hash) in noted {
                assert_eq!(hash, &json!(hash_in(&server, at)), "{name}: {at}");
            }
            assert!(!server.dir.join("config/a.toml.bak").exists(), "{name}");
        }
    }

    #[tokio::test]
    async fn a_mod_that_comes_off_is_of_the_pack() {
        let world = World::new().await;
        let on = world.hosted("mods/a.jar", b"a mod").await;
        let twin = world.hosted("mods/a.jar.disabled", b"its twin").await;
        let off = world
            .hosted("mods/c.jar.disabled", b"one that is off")
            .await;
        let pack = mrpack(&index_for("0.16.9", vec![on, twin, off]), &[]);
        let job = world.make(request(world.file("a.mrpack", &pack))).await;
        let server = world.server(&job);
        let id = &server.config.id;
        let listed = async || {
            let items = world.ctx.contents.list(id, Kind::Mod).await.unwrap();
            let told = |item: &mcsm_core::content::Item| (item.file.clone(), item.on, item.in_pack);
            let mut told: Vec<_> = items.iter().map(told).collect();
            told.sort();
            told
        };
        let is = |file: &str, on: bool| (file.to_string(), on, true);

        // At once, before any file is looked into.
        assert_eq!(
            listed().await,
            [
                is("a.jar", true),
                is("a.jar.disabled", false),
                is("c.jar.disabled", false)
            ]
        );

        // Turned on, and off again.
        let (on, off) = ("mods/c.jar", "mods/c.jar.disabled");
        std::fs::rename(server.dir.join(off), server.dir.join(on)).unwrap();
        assert_eq!(listed().await[2], is("c.jar", true));
        std::fs::rename(server.dir.join(on), server.dir.join(off)).unwrap();
        assert_eq!(listed().await[2], is("c.jar.disabled", false));
    }

    #[tokio::test]
    async fn arclight_is_made_with_the_mod_loader_that_was_chosen() {
        let world = World::new().await;
        let pack = zip_of(&[("mods/a.jar", "a mod"), ("plugins/b.jar", "a plugin")]);
        let answered = |loader| PackRequest {
            kind: Some((ServerKind::Arclight, "1.21.1".to_string())),
            loader,
            ..request(world.file("Server pack.zip", &pack))
        };

        // Without one it cannot be made.
        let job = world.make(answered(None)).await;
        assert!(
            matches!(failure(&job), Error::MissingLoader),
            "{:?}",
            job.state
        );
        world.assert_nothing(&job);
        assert_eq!(*world.asked.lock().unwrap(), []);

        let job = world.make(answered(Some(ArclightLoader::NeoForge))).await;

        let server = world.server(&job);
        assert_eq!(server.config.kind, ServerKind::Arclight);
        assert_eq!(server.config.loader, Some(ArclightLoader::NeoForge));
        let asked = (ServerKind::Arclight, "1.21.1".into(), "7 NeoForge".into());
        assert_eq!(*world.asked.lock().unwrap(), [asked]);
        assert!(server.dir.join("plugins/b.jar").is_file());
    }

    #[tokio::test]
    async fn a_file_where_the_core_has_a_folder_is_not_put() {
        let world = World::new().await;
        let entries: [(&str, &[u8]); 2] = [
            ("overrides/cache", b"a file of the pack"),
            ("overrides/config/a.toml", b"of the pack"),
        ];
        let pack = mrpack(&index_for("0.16.9", vec![]), &entries);

        let job = world.make(request(world.file("a.mrpack", &pack))).await;

        let server = world.server(&job);
        let noted = &world.record(&server.config.id)["pack"];
        assert_eq!(noted["of_core"], json!(["cache"]));
        assert_eq!(
            noted["files"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["config/a.toml"]
        );
        let kept = std::fs::read_to_string(server.dir.join("cache/kept.txt")).unwrap();
        assert_eq!(kept, "of the core");
    }
}

mod updating {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime};

    use mcsm_core::backup::moment::{self, Moment};
    use mcsm_core::backup::service::{Options, Step};
    use mcsm_core::backup::{Backups, Cause, MayStop, Stage, Tab, What, Work};
    use mcsm_core::catalog::Catalog;
    use mcsm_core::config;
    use mcsm_core::content::modrinth::{Channel, Modrinth, Version, VersionFile};
    use mcsm_core::content::{ChangeId, Contents, Done, Kind};
    use mcsm_core::core_change::Concern;
    use mcsm_core::cores::Cores;
    use mcsm_core::http::{Artifact, Http};
    use mcsm_core::java::JavaStore;
    use mcsm_core::jobs::{JobState, Jobs};
    use mcsm_core::model::ArclightLoader;
    use mcsm_core::model::JavaChoice;
    use mcsm_core::model::ServerConfig;
    use mcsm_core::packs::{
        CanUpdate, Leave, PackChanged, PackRequest, Source, forget_kept_settings, kept_settings,
        pack_about, read_kept,
    };
    use mcsm_core::paths::Paths;
    use mcsm_core::plans::PlanStore;
    use mcsm_core::provider::{InstallPlan, Method, Provider};
    use mcsm_core::run::{self, RunState, Supervisor};
    use mcsm_core::store::Store;
    use mcsm_core::{CoreCtx, Result};
    use tokio::runtime::Runtime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::making::{
        LISTED, PATIENCE, Publisher, fake_tool, from_curseforge, index_for, listed, request, sha512,
    };
    use super::*;

    /// Where the child of the crash test finds its app, at which moment it
    /// ends, and whether it takes the update back instead of making it.
    const WHERE: &str = "MCSM_TEST_PACK_DIR";
    const WHEN: &str = "MCSM_TEST_PACK_AT";
    const UNDO: &str = "MCSM_TEST_PACK_UNDO";
    /// Set where the child does not end at its moment, but the user stops the
    /// job then.
    const STOP: &str = "MCSM_TEST_PACK_STOP";
    /// Set to a file where the child does not end at its moment, but nothing can
    /// be written over that file from then on, until it is refused.
    const HOLD: &str = "MCSM_TEST_PACK_HOLD";
    /// How the child ends, unlike a test that passes or fails.
    const ENDED: u32 = 77;

    type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

    /// Keeps an answer of the server of a test back until the test opens it,
    /// and tells that it was asked for.
    #[derive(Clone, Default)]
    struct Gate(Arc<(Mutex<(bool, bool)>, std::sync::Condvar)>);

    impl Gate {
        fn open(&self) {
            self.0.0.lock().unwrap().0 = true;
            self.0.1.notify_all();
        }

        /// Waits until the answer was asked for.
        async fn asked(&self) {
            let start = Instant::now();
            while !self.0.0.lock().unwrap().1 {
                assert!(start.elapsed() < PATIENCE, "it is not asked for");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    struct Gated(Gate, Vec<u8>);

    impl wiremock::Respond for Gated {
        fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
            let (state, told) = &*self.0.0;
            let mut now = state.lock().unwrap();
            now.1 = true;
            let _open = told
                .wait_timeout_while(now, PATIENCE, |now| !now.0)
                .unwrap();
            ResponseTemplate::new(200).set_body_bytes(self.1.clone())
        }
    }

    /// The app in a folder, with a server that stands in for the publishers,
    /// the hosts of files and Modrinth.
    struct World {
        server: MockServer,
        ctx: CoreCtx,
        paths: Paths,
        supervisor: Arc<Supervisor>,
        backups: Arc<Backups>,
        /// What the drives have left, if the test says.
        free: Arc<Mutex<Option<u64>>>,
        /// The Java the publishers say their cores run with.
        java_major: Arc<AtomicU32>,
        /// What is done once, when the first thing of an exchange is moved.
        hook: Hook,
        root: PathBuf,
        /// Whether Java was replaced by a server that runs.
        runs: AtomicBool,
        _dir: Option<TempDir>,
    }

    impl World {
        async fn new() -> World {
            let dir = tempfile::tempdir().unwrap();
            let mut world = World::open(dir.path()).await;
            world._dir = Some(dir);
            world
        }

        /// The app in `root`, with what an earlier one left there.
        async fn open(root: &Path) -> World {
            let paths = Paths::with_roots(&root.join("home"), &root.join("local"));
            let server = MockServer::start().await;
            let http = Arc::new(
                Http::new(&paths)
                    .unwrap()
                    .with_retry_delays([Duration::ZERO; 3]),
            );
            let java = JavaStore::new(&paths).with_sources(
                &format!("{}/all.json", server.uri()),
                &format!("{}/adoptium", server.uri()),
            );
            let store = Arc::new(Store::open(&paths).unwrap());
            let core = format!("a server\n{LISTED}\nwrite=cache/kept.txt:of the core");
            Mock::given(method("GET"))
                .and(path("/core/server.jar"))
                .respond_with(ResponseTemplate::new(200).set_body_string(core.clone()))
                .mount(&server)
                .await;
            let plan = InstallPlan {
                java_major: 25,
                artifact: Artifact {
                    url: format!("{}/core/server.jar", server.uri()),
                    file_name: "server.jar".to_string(),
                    hash: None,
                    size: Some(core.len() as u64),
                },
                method: Method::RunJar,
            };
            let java_major = Arc::new(AtomicU32::new(25));
            let major = java_major.clone();
            let publisher = move |kind, loader| -> Box<dyn Provider> {
                Box::new(Publisher {
                    kind,
                    loader,
                    plan: InstallPlan {
                        java_major: major.load(Ordering::SeqCst),
                        ..plan.clone()
                    },
                    asked: Arc::default(),
                })
            };
            let modrinth = Modrinth::at(http.clone(), format!("{}/v2", server.uri()));
            let ctx = CoreCtx {
                paths: paths.clone(),
                contents: Contents::new(&paths, store.clone(), http.clone(), modrinth),
                store,
                java: Arc::new(java),
                catalog: Catalog::open(&paths, http.clone()),
                jobs: Arc::new(Jobs::new().with_providers(publisher)),
                layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
                plans: Arc::new(PlanStore::open(&paths)),
                cores: Cores::open(&paths),
                reach: mcsm_core::reach::Reach::open(&paths),
                http,
            };
            let exe = fake::java_exe(&paths);
            if !exe.exists() {
                std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
                std::fs::copy(fake_tool(), exe).unwrap();
            }
            let options = run::Options {
                stop_limit: PATIENCE,
                free_memory_mb: Arc::new(|| Some(64_000)),
                look_interval: Duration::from_millis(20),
                count_interval: 20 * PATIENCE,
                program_data: None,
                ..run::Options::default()
            };
            let supervisor = Supervisor::with_options(ctx.clone(), options);
            let free = Arc::new(Mutex::new(None));
            let told = free.clone();
            let hook = Hook::default();
            let hooked = hook.clone();
            let options = Options {
                saved_limit: PATIENCE,
                resume_limit: PATIENCE,
                held_limit: Duration::from_millis(200),
                free_disk: Arc::new(move |_| Some(told.lock().unwrap().unwrap_or(1 << 40))),
                on_step: Arc::new(move |step| {
                    if matches!(step, Step::Moving) {
                        // Not kept locked: it can take a while.
                        let hook = hooked.lock().unwrap().take();
                        if let Some(hook) = hook {
                            hook();
                        }
                    }
                }),
                ..Options::default()
            };
            World {
                backups: Backups::with_options(ctx.clone(), supervisor.clone(), options),
                supervisor,
                server,
                ctx,
                paths,
                free,
                java_major,
                hook,
                root: root.to_path_buf(),
                runs: AtomicBool::new(false),
                _dir: None,
            }
        }

        async fn serve(&self, at: &str, response: ResponseTemplate) {
            Mock::given(method("GET"))
                .and(path(at))
                .respond_with(response)
                .mount(&self.server)
                .await;
        }

        /// A file of the list of a pack that Modrinth's host has, with these
        /// bytes. Its project is the name up to the first `-` or `.`, and each
        /// file has a version of its own there.
        async fn hosted(&self, at: &str, bytes: &[u8]) -> Value {
            let served = served_at(at, bytes);
            let response = ResponseTemplate::new(200).set_body_bytes(bytes.to_vec());
            self.serve(&format!("/{served}"), response).await;
            said_of(at, bytes)
        }

        /// The pack in a file of the user's.
        fn file(&self, name: &str, bytes: &[u8]) -> Source {
            let file = self.root.join("packs").join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, bytes).unwrap();
            Source::File(file)
        }

        /// Makes a server of the pack, and gives its id and its folder.
        async fn make(&self, pack: &[u8]) -> (String, PathBuf) {
            self.make_of(self.file("Cobble.mrpack", pack)).await
        }

        async fn make_of(&self, source: Source) -> (String, PathBuf) {
            self.make_as(request(source)).await
        }

        async fn make_as(&self, request: PackRequest) -> (String, PathBuf) {
            let job = self.ctx.jobs.start_pack(self.ctx.clone(), request);
            let mut watch = self.ctx.jobs.watch();
            let of = |jobs: &[mcsm_core::jobs::JobView]| {
                jobs.iter().find(|one| one.id == job).cloned().unwrap()
            };
            let over = watch.wait_for(|jobs| !matches!(of(jobs).state, JobState::Active));
            let ended = of(&tokio::time::timeout(PATIENCE, over).await.unwrap().unwrap());
            assert!(matches!(ended.state, JobState::Done), "{:?}", ended.state);
            let id = ended.server_id.unwrap();
            (id.clone(), self.dir(&id))
        }

        fn dir(&self, id: &str) -> PathBuf {
            let dir = self
                .ctx
                .store
                .with_server(id, |server| Ok(server.dir.clone()));
            dir.unwrap()
        }

        fn config(&self, id: &str) -> ServerConfig {
            let config = self
                .ctx
                .store
                .with_server(id, |server| Ok(server.config.clone()));
            config.unwrap()
        }

        /// Updates the pack of the server to the one in these bytes, stopping
        /// the server for it.
        async fn update(&self, id: &str, pack: &[u8]) -> Result<PackChanged> {
            self.update_as(id, pack, &[]).await
        }

        /// The same, with what the user was told of it and agreed to.
        async fn update_as(
            &self,
            id: &str,
            pack: &[u8],
            agreed: &[Concern],
        ) -> Result<PackChanged> {
            let to = self.file("Cobble 2.mrpack", pack);
            self.backups.update_pack(id, to, agreed, true).await
        }

        /// Serves `bytes` at `at` once the gate is opened.
        async fn serve_gated(&self, at: &str, bytes: &[u8], gate: &Gate) {
            Mock::given(method("GET"))
                .and(path(at))
                .respond_with(Gated(gate.clone(), bytes.to_vec()))
                .mount(&self.server)
                .await;
        }

        /// What the app noted of the modpack of a server.
        fn noted(&self, id: &str) -> Value {
            let file = self.paths.state.join("content").join(format!("{id}.json"));
            let record: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            record["pack"].clone()
        }

        /// Starts the server, with a program in the place of Java that runs
        /// as a server does.
        async fn run(&self, id: &str) {
            let exe = fake::java_exe(&self.paths);
            fake::stand_in(&exe, fake::fake_server());
            self.runs.store(true, Ordering::SeqCst);
            // On a port of its own: the tests run beside each other.
            let dir = self.dir(id);
            let mut settings = config::load(&dir).unwrap();
            settings.set("server-ip", "127.0.0.1");
            settings.set("server-port", &fake::free_port().to_string());
            std::fs::write(dir.join("server.properties"), settings.to_bytes()).unwrap();
            self.supervisor.start(id, false).await.unwrap();
            let mut state = self.supervisor.state(id);
            let reached = state.wait_for(|now| matches!(now.state, RunState::Running { .. }));
            tokio::time::timeout(PATIENCE, reached)
                .await
                .expect("it does not come to run")
                .unwrap();
        }

        /// Ends the server that [`Self::run`] started, and puts the program
        /// back that stands in for Java where a core is made.
        async fn ends(&self, id: &str) {
            let dir = self.dir(id);
            std::fs::write(dir.join("end-of-test"), "").unwrap();
            let mut state = self.supervisor.state(id);
            let off = state.wait_for(|now| now.state.is_off());
            tokio::time::timeout(PATIENCE, off)
                .await
                .expect("it does not end")
                .unwrap();
            std::fs::remove_file(dir.join("end-of-test")).unwrap();
            let (start, exe) = (Instant::now(), fake::java_exe(&self.paths));
            // The file of a program that still ends cannot be written.
            while std::fs::copy(fake_tool(), &exe).is_err() {
                assert!(
                    start.elapsed() < PATIENCE,
                    "the fake server is still running"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            self.runs.store(false, Ordering::SeqCst);
        }

        fn state(&self, id: &str) -> RunState {
            self.supervisor.state(id).borrow().state.clone()
        }
    }

    impl Drop for World {
        /// Ends the servers of this test, also when it failed.
        fn drop(&mut self) {
            if !self.runs.load(Ordering::SeqCst) {
                return;
            }
            for id in self.ctx.store.ids() {
                let _ = std::fs::write(self.dir(&id).join("end-of-test"), "");
            }
            let (start, exe) = (Instant::now(), fake::java_exe(&self.paths));
            // The file of a running program cannot be removed.
            while exe.exists() && std::fs::remove_file(&exe).is_err() {
                if start.elapsed() > PATIENCE {
                    assert!(std::thread::panicking(), "a fake server is still running");
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Where Modrinth's host has the file of a pack, without `https://`.
    fn served_at(at: &str, bytes: &[u8]) -> String {
        let name = at.rsplit('/').next().unwrap();
        let project = name.split(['-', '.']).next().unwrap();
        let version = &sha512(bytes).hex()[..8];
        format!("cdn.modrinth.com/data/{project}/versions/{version}/{name}")
    }

    /// What the list of a pack says of a file that Modrinth's host has.
    fn said_of(at: &str, bytes: &[u8]) -> Value {
        let mut said = listed(at, bytes);
        said["downloads"] = json!([format!("https://{}", served_at(at, bytes))]);
        said
    }

    /// The list of a pack of this version for Fabric 1.21.1.
    fn index_of(number: &str, files: Vec<Value>) -> Value {
        let mut index = index_for("0.16.9", files);
        index["versionId"] = json!(number);
        index
    }

    /// A mod of Fabric that calls itself `id`.
    fn fabric_mod(id: &str, version: &str) -> Vec<u8> {
        let said = json!({ "schemaVersion": 1, "id": id, "version": version }).to_string();
        zip_of(&[("fabric.mod.json", said.as_bytes())])
    }

    /// A mod of NeoForge that calls itself `id`.
    fn neoforge_mod(id: &str) -> Vec<u8> {
        let said = format!("[[mods]]\nmodId = \"{id}\"\nversion = \"1\"\n");
        zip_of(&[("META-INF/neoforge.mods.toml", said.as_bytes())])
    }

    fn write(dir: &Path, at: &str, bytes: &[u8]) {
        let file = dir.join(at);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }

    fn read(dir: &Path, at: &str) -> String {
        String::from_utf8_lossy(&std::fs::read(dir.join(at)).unwrap()).into_owned()
    }

    /// The files below these folders of a server, by their places, with what
    /// is in them.
    fn files_in(dir: &Path, folders: &[&str]) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        let mut left: Vec<String> = folders.iter().map(|folder| folder.to_string()).collect();
        while let Some(at) = left.pop() {
            for entry in std::fs::read_dir(dir.join(&at)).into_iter().flatten() {
                let entry = entry.unwrap();
                let place = format!("{at}/{}", entry.file_name().to_str().unwrap());
                match entry.file_type().unwrap().is_dir() {
                    true => left.push(place),
                    false => {
                        let text = read(dir, &place);
                        found.insert(place, text);
                    }
                }
            }
        }
        found
    }

    fn places(files: &BTreeMap<String, String>) -> Vec<&str> {
        files.keys().map(String::as_str).collect()
    }

    /// The whole backups of a server that were made before its pack was
    /// updated.
    async fn before_pack(world: &World, id: &str) -> usize {
        let all = world.backups.overview(id).await.unwrap().manual.backups;
        all.iter()
            .filter(|one| one.cause == Cause::BeforePack)
            .count()
    }

    #[tokio::test]
    async fn friends_get_the_players_files_of_the_pack_the_server_has_now() {
        let world = World::new().await;
        let of = |number: &str, client: &str| {
            let mut file = said_of(client, client.as_bytes());
            file["env"] = json!({ "server": "unsupported", "client": "required" });
            mrpack(&index_of(number, vec![file]), &[])
        };
        let (id, _) = world.make(&of("1.0.0", "mods/sodium-1.jar")).await;
        let contents = &world.ctx.contents;
        let before = contents.for_friends(&id).await.unwrap();
        assert_eq!(before.files[0].name, "sodium-1.jar");

        world
            .update(&id, &of("2.0.0", "mods/sodium-2.jar"))
            .await
            .unwrap();

        let after = contents.for_friends(&id).await.unwrap();
        let names: Vec<&str> = after.files.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(names, ["sodium-2.jar"]);
        assert!(after.list > before.list);
        let modpack = after.modpack.unwrap();
        assert_eq!(modpack.number.as_deref(), Some("2.0.0"));
        assert!(contents.friends_bytes(modpack.sha512).is_some());
    }

    #[tokio::test]
    async fn an_update_counts_the_copy_for_friends_before_it_has_anything() {
        let world = World::new().await;
        let (id, _) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let large = noise(2 << 20);
        let more = [("client-overrides/config/a.bin", &large[..])];
        let two = simple(&world, "2.0.0", &more).await;
        *world.free.lock().unwrap() = Some((256 + 3) << 20);

        let refused = world.update(&id, &two).await;

        let Err(Error::DiskFull { need: Some(need) }) = refused else {
            panic!("{refused:?}");
        };
        assert!(need > (256 + 4) << 20, "{need}");
        assert_eq!(archives(&world, &id).len(), 1);
    }

    /// The names of the copies of packs that are kept for friends of a server.
    fn archives(world: &World, id: &str) -> Vec<String> {
        let folder = world.paths.state.join("friends").join(id).join("pack");
        super::making::names(&folder)
    }

    fn archive_now(world: &World, id: &str) -> String {
        let noted = world.noted(id)["players"]["sha512"].clone();
        noted.as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn a_copy_for_friends_goes_once_nothing_can_come_back_to_it() {
        let world = World::new().await;
        let contents = &world.ctx.contents;
        let (id, _) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let one = archive_now(&world, &id);
        let sent = contents.for_friends(&id).await.unwrap().modpack.unwrap();
        let (sent, _) = contents.friends_bytes(sent.sha512).unwrap();
        let two = simple(&world, "2.0.0", &[]).await;
        world.update(&id, &two).await.unwrap();
        let first = world.backups.undo_of_pack(&id).unwrap().backup;
        let two = archive_now(&world, &id);
        let three = simple(&world, "3.0.0", &[]).await;
        world.update(&id, &three).await.unwrap();
        let three = archive_now(&world, &id);
        let expect = |names: &[&String]| {
            let mut names: Vec<_> = names.iter().map(|name| name.to_string()).collect();
            names.sort();
            let mut kept = archives(&world, &id);
            kept.sort();
            assert_eq!(kept, names);
        };

        // The first is in a backup, the second is what taking back leads to.
        contents.expire_packs(&world.backups);
        expect(&[&one, &two, &three]);

        world
            .backups
            .delete(&id, Tab::Manual, &first)
            .await
            .unwrap();
        // The backups are on a drive that is away: nobody knows what is in them.
        let backups = world.ctx.plans.get(&id).unwrap().backup.dir.unwrap();
        let away = backups.with_file_name("away");
        std::fs::rename(&backups, &away).unwrap();
        contents.expire_packs(&world.backups);
        expect(&[&one, &two, &three]);
        std::fs::rename(&away, &backups).unwrap();

        // A friend is being sent it.
        contents.expire_packs(&world.backups);
        expect(&[&one, &two, &three]);
        drop(sent);

        // What is noted of the way back cannot be read.
        let undo = world.paths.state.join("undo").join(format!("{id}.json"));
        let whole = std::fs::read(&undo).unwrap();
        std::fs::write(&undo, &whole[..whole.len() / 2]).unwrap();
        contents.expire_packs(&world.backups);
        expect(&[&one, &two, &three]);
        std::fs::write(&undo, whole).unwrap();

        contents.expire_packs(&world.backups);
        expect(&[&two, &three]);
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.backups.undo_pack(&id, &undo, true).await.unwrap();
        contents.expire_packs(&world.backups);
        assert_eq!(archive_now(&world, &id), two);
        let told = contents.for_friends(&id).await.unwrap().modpack.unwrap();
        assert!(contents.friends_bytes(told.sha512).is_some());
    }

    #[tokio::test]
    async fn a_copy_for_friends_stays_for_backups_that_were_left_in_another_folder() {
        let world = World::new().await;
        let (id, _) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let one = archive_now(&world, &id);
        for number in ["2.0.0", "3.0.0"] {
            let next = simple(&world, number, &[]).await;
            world.update(&id, &next).await.unwrap();
        }
        let all = world.backups.overview(&id).await.unwrap().manual.backups;
        let first = &all.last().unwrap().id;
        let before = world.ctx.plans.get(&id).unwrap().backup;
        let mut other = before.clone();
        other.dir = Some(world.root.join("other backups"));
        world.backups.set_plan(&id, other, false).await.unwrap();

        world.ctx.contents.expire_packs(&world.backups);

        assert!(archives(&world, &id).contains(&one));
        world.backups.set_plan(&id, before, false).await.unwrap();
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, first, What::Whole, true);
        put_back.await.unwrap();
        let contents = &world.ctx.contents;
        let told = contents.for_friends(&id).await.unwrap().modpack.unwrap();
        assert!(contents.friends_bytes(told.sha512).is_some());
    }

    #[tokio::test]
    async fn the_copy_of_a_pack_that_is_coming_is_left() {
        let world = World::new().await;
        let (id, _) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let gate = Gate::default();
        let slow = said_of("mods/slow.jar", b"slow");
        let served = served_at("mods/slow.jar", b"slow");
        world
            .serve_gated(&format!("/{served}"), b"slow", &gate)
            .await;
        let two = world.file("two.mrpack", &mrpack(&index_of("2.0.0", vec![slow]), &[]));
        let updating = {
            let (backups, id) = (world.backups.clone(), id.clone());
            tokio::spawn(async move { backups.update_pack(&id, two, &[], true).await })
        };
        gate.asked().await;
        // From here the update stands still once its copy is written, where it
        // asks for the room to exchange the pack.
        let (let_go, held) = std::sync::mpsc::channel::<()>();
        let (is_held, waits) = std::sync::mpsc::channel();
        let free = world.free.clone();
        let holding = std::thread::spawn(move || {
            let _free = free.lock().unwrap();
            is_held.send(()).unwrap();
            held.recv().ok();
        });
        waits.recv().unwrap();
        gate.open();
        let start = Instant::now();
        while archives(&world, &id)
            .iter()
            .filter(|name| name.len() == 128)
            .count()
            < 2
        {
            assert!(start.elapsed() < PATIENCE, "it is not written");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        world.ctx.contents.expire_packs(&world.backups);

        let_go.send(()).unwrap();
        holding.join().unwrap();
        updating.await.unwrap().unwrap();
        assert!(archives(&world, &id).contains(&archive_now(&world, &id)));
    }

    #[tokio::test]
    async fn the_origin_of_a_curseforge_pack_stays_through_an_update() {
        let world = World::new().await;
        let one = world.file("Cobble.zip", &zip_of(&[("mods/a.jar", b"a mod")]));
        from_curseforge(&one);
        let mut wish = request(one);
        wish.kind = Some((ServerKind::Fabric, "1.21.1".to_string()));
        let (id, _) = world.make_as(wish).await;
        // The next one says nothing of where it is from.
        let two = zip_of(&[("mods/a.jar", &b"a mod"[..]), ("mods/new.jar", b"new")]);
        let two = world.file("Cobble 2.zip", &two);

        world
            .backups
            .update_pack(&id, two, &[], true)
            .await
            .unwrap();

        let told = world.ctx.contents.for_friends(&id).await.unwrap();
        let named = |name: &str| told.files.iter().find(|file| file.name == name).unwrap();
        let from = &named("a.jar").from;
        assert!(matches!(from, mcsm_link::Source::Web { .. }), "{from:?}");
        assert_eq!(named("new.jar").from, mcsm_link::Source::Host);
    }

    #[tokio::test]
    async fn an_update_takes_the_new_mods_and_leaves_mine_and_the_world() {
        let world = World::new().await;
        let one = mrpack(
            &index_of(
                "1.0.0",
                vec![
                    world.hosted("mods/a-1.jar", b"a one").await,
                    world.hosted("mods/b.jar", b"b").await,
                    world.hosted("mods/gone.jar", b"gone").await,
                ],
            ),
            &[
                ("overrides/config/a.toml", b"of one"),
                ("overrides/config/old.toml", b"old"),
                ("overrides/config/same.toml", b"same"),
            ],
        );
        let (id, dir) = world.make(&one).await;
        // What the user does with it.
        write(&dir, "mods/mine.jar", b"my own");
        write(&dir, "config/mine.toml", b"my own");
        write(&dir, "world/level.dat", b"level");
        write(&dir, "world/region/r.0.0.mca", b"played");
        std::fs::remove_file(dir.join("config/same.toml")).unwrap();

        let two = mrpack(
            &index_of(
                "2.0.0",
                vec![
                    world.hosted("mods/a-2.jar", b"a two").await,
                    world.hosted("mods/b.jar", b"b").await,
                    world.hosted("mods/new.jar", b"new").await,
                ],
            ),
            &[
                ("overrides/config/a.toml", b"of two"),
                ("overrides/config/same.toml", b"same"),
                ("overrides/config/sub/new.toml", b"new"),
                ("overrides/world/datapacks/of-the-pack.zip", b"a data pack"),
            ],
        );
        let changed = world.update(&id, &two).await.unwrap();

        assert_eq!(changed, PackChanged::default());
        let now = files_in(&dir, &["mods", "config", "world"]);
        assert_eq!(
            places(&now),
            [
                "config/a.toml",
                "config/mine.toml",
                "config/sub/new.toml",
                "mods/a-2.jar",
                "mods/b.jar",
                "mods/mine.jar",
                "mods/new.jar",
                "world/level.dat",
                "world/region/r.0.0.mca",
            ]
        );
        assert_eq!(now["config/a.toml"], "of two");
        assert_eq!(now["mods/a-2.jar"], "a two");
        assert_eq!(now["mods/mine.jar"], "my own");
        assert_eq!(now["world/region/r.0.0.mca"], "played");
        assert!(!dir.join(".mcsm-restore").exists());
        // It is noted as the new pack, with every file as the pack has it.
        let noted = world.noted(&id);
        assert_eq!(
            (&noted["name"], &noted["number"]),
            (&json!("Cobble"), &json!("2.0.0"))
        );
        assert_eq!(noted["files"]["mods/a-2.jar"], sha512(b"a two").hex());
        assert_eq!(noted["files"]["config/same.toml"], sha512(b"same").hex());
        assert_eq!(noted["files"]["mods/a-1.jar"], Value::Null);
        let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        let of_pack: Vec<(&str, bool)> = listed
            .iter()
            .map(|item| (&*item.file, item.in_pack))
            .collect();
        assert_eq!(
            of_pack,
            [
                ("a-2.jar", true),
                ("b.jar", true),
                ("mine.jar", false),
                ("new.jar", true)
            ]
        );
        // It was backed up first, is off, and can go back.
        assert_eq!(before_pack(&world, &id).await, 1);
        assert!(world.state(&id).is_off());
        let undo = world
            .backups
            .undo_of_pack(&id)
            .expect("it can be taken back");
        assert_eq!(
            (&*undo.name, undo.number.as_deref()),
            ("Cobble", Some("1.0.0"))
        );
        assert!(undo.reachable);
        assert_eq!(kept_settings(&world.ctx, &id), [""; 0]);
    }

    #[tokio::test]
    async fn a_mod_that_was_off_stays_off() {
        let world = World::new().await;
        let one = mrpack(
            &index_of(
                "1.0.0",
                vec![
                    world
                        .hosted("mods/named-1.jar", &fabric_mod("named", "1"))
                        .await,
                    world.hosted("mods/plain.jar", b"plain one").await,
                    world.hosted("mods/same.jar", b"same").await,
                    world.hosted("mods/on.jar", b"on one").await,
                    world.hosted("mods/project-old.jar", b"project one").await,
                ],
            ),
            &[],
        );
        let (id, dir) = world.make(&one).await;
        for name in ["named-1.jar", "plain.jar", "same.jar", "project-old.jar"] {
            let file = dir.join("mods").join(name);
            std::fs::rename(&file, file.with_file_name(format!("{name}.disabled"))).unwrap();
        }

        // The same mod under another name, one under its name, one that is as
        // it was, and one that only its project tells.
        let two = mrpack(
            &index_of(
                "2.0.0",
                vec![
                    world
                        .hosted("mods/named-2.jar", &fabric_mod("named", "2"))
                        .await,
                    world.hosted("mods/plain.jar", b"plain two").await,
                    world.hosted("mods/same.jar", b"same").await,
                    world.hosted("mods/on.jar", b"on two").await,
                    world.hosted("mods/project-new.jar", b"project two").await,
                ],
            ),
            &[],
        );
        let changed = world.update(&id, &two).await.unwrap();

        assert_eq!(changed, PackChanged::default());
        let now = files_in(&dir, &["mods"]);
        assert_eq!(
            places(&now),
            [
                "mods/named-2.jar.disabled",
                "mods/on.jar",
                "mods/plain.jar.disabled",
                "mods/project-new.jar.disabled",
                "mods/same.jar.disabled",
            ]
        );
        assert_eq!(now["mods/plain.jar.disabled"], "plain two");
        assert_eq!(now["mods/on.jar"], "on two");
        let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        assert!(listed.iter().all(|item| item.in_pack), "{listed:?}");
    }

    #[tokio::test]
    async fn my_settings_are_kept_beside_and_named() {
        let world = World::new().await;
        let pack = |number: &str, a: &'static [u8], c: &'static [u8], settings: &'static [u8]| {
            let files = vec![said_of("mods/extra-2.jar", &fabric_mod("extra", "2"))];
            let files = if number == "1.0.0" { Vec::new() } else { files };
            mrpack(
                &index_of(number, files),
                &[
                    ("overrides/config/a.toml", a),
                    ("overrides/config/b.toml", b"b of the pack"),
                    ("overrides/config/c.toml", c),
                    ("overrides/server.properties", settings),
                ],
            )
        };
        world
            .hosted("mods/extra-2.jar", &fabric_mod("extra", "2"))
            .await;
        let one = pack(
            "1.0.0",
            b"a one",
            b"c one",
            b"motd=Pack one\ndifficulty=hard\nmax-players=10\n",
        );
        let (id, dir) = world.make(&one).await;
        // What the user changes of it, and puts in.
        write(&dir, "config/a.toml", b"my a");
        write(&dir, "config/b.toml", b"my b");
        write(&dir, "mods/extra.jar", &fabric_mod("extra", "1"));
        let settings = read(&dir, "server.properties");
        let port = config::load(&dir)
            .unwrap()
            .get("server-port")
            .unwrap()
            .to_string();
        assert!(settings.contains("motd=Pack one"), "{settings}");
        write(
            &dir,
            "server.properties",
            settings.replace("motd=Pack one", "motd=Mine").as_bytes(),
        );

        let two = pack(
            "2.0.0",
            b"a two",
            b"c two",
            b"motd=Pack two\ndifficulty=normal\nmax-players=10\nview-distance=12\n\
              spawn-protection=0\nserver-port=1\nlevel-name=other\n",
        );
        let changed = world.update(&id, &two).await.unwrap();

        // Where both changed a file the pack's is there, and the user's is
        // kept and named.
        assert_eq!(changed.settings_kept, ["config/a.toml"]);
        assert_eq!(changed.mods_kept, ["mods/extra.jar"]);
        assert_eq!(changed.mods_off, [""; 0]);
        assert_eq!(read(&dir, "config/a.toml"), "a two");
        assert_eq!(read(&dir, "config/b.toml"), "my b");
        assert_eq!(read(&dir, "config/c.toml"), "c two");
        assert_eq!(places(&files_in(&dir, &["mods"])), ["mods/extra-2.jar"]);
        let kept = kept_settings(&world.ctx, &id);
        assert_eq!(kept, ["1.0.0/config/a.toml", "1.0.0/mods/extra.jar"]);
        // In the folder of the server, under the pack that was left.
        let mine = dir.join("kept-files");
        assert_eq!(read(&mine, "1.0.0/config/a.toml"), "my a");
        assert_eq!(
            std::fs::read(mine.join("1.0.0/mods/extra.jar")).unwrap(),
            fabric_mod("extra", "1")
        );
        // Nothing of it is kept among the records of the app.
        assert!(!world.paths.state.join("content").join(&id).exists());
        // And none of it is a mod of the server.
        let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        let listed: Vec<&str> = listed.iter().map(|item| &*item.file).collect();
        assert_eq!(listed, ["extra-2.jar"]);
        // Of the settings only what the pack changed and the user did not.
        let now = config::load(&dir).unwrap();
        let said = |key: &str| now.get(key).map(String::from);
        assert_eq!(said("motd").as_deref(), Some("Mine"));
        assert_eq!(said("difficulty").as_deref(), Some("normal"));
        assert_eq!(said("max-players").as_deref(), Some("10"));
        assert_eq!(said("view-distance").as_deref(), Some("10"));
        assert_eq!(said("spawn-protection").as_deref(), Some("0"));
        assert_eq!(said("server-port"), Some(port));
        assert_eq!(said("level-name").as_deref(), Some("world"));

        // Once more: what is kept stays, and the next is under its own pack.
        // A name that is there already is left as it is.
        write(&dir, "config/a.toml", b"my a again");
        write(&mine, "2.0.0/config/a.toml", b"put there by hand");
        let three = pack("3.0.0", b"a three", b"c two", b"motd=Pack three\n");
        let changed = world.update(&id, &three).await.unwrap();
        assert_eq!(changed.settings_kept, ["config/a.toml"]);
        assert_eq!(changed.mods_kept, [""; 0]);
        let kept = kept_settings(&world.ctx, &id);
        assert_eq!(
            kept,
            [
                "1.0.0/config/a.toml",
                "1.0.0/mods/extra.jar",
                "2.0.0/config/a (2).toml",
                "2.0.0/config/a.toml"
            ]
        );
        assert_eq!(read(&mine, "1.0.0/config/a.toml"), "my a");
        assert_eq!(read(&mine, "2.0.0/config/a.toml"), "put there by hand");
        assert_eq!(read(&mine, "2.0.0/config/a (2).toml"), "my a again");
        // The way back of the pack puts the folder of before the update
        // back: what this update kept is where it was, and what earlier
        // ones kept is still in its place.
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.backups.undo_pack(&id, &undo, true).await.unwrap();
        assert_eq!(read(&dir, "config/a.toml"), "my a again");
        assert_eq!(
            kept_settings(&world.ctx, &id),
            [
                "1.0.0/config/a.toml",
                "1.0.0/mods/extra.jar",
                "2.0.0/config/a.toml"
            ]
        );
        assert_eq!(read(&mine, "1.0.0/config/a.toml"), "my a");
        assert_eq!(read(&mine, "2.0.0/config/a.toml"), "put there by hand");
        assert_eq!(config::load(&dir).unwrap().get("motd"), Some("Mine"));

        // What the screens ask of it.
        let about = pack_about(&world.ctx, &id).unwrap();
        assert_eq!(about.number.as_deref(), Some("2.0.0"));
        assert_eq!(about.project, None, "it was made of a file");
        let read_of = |name| read_kept(&world.ctx, &id, name);
        assert_eq!(read_of("1.0.0/config/a.toml").unwrap().text, "my a");
        // Only text, and only what is listed as kept.
        for other in [
            "1.0.0/mods/extra.jar",
            "config/a.toml",
            "1.0.0/config/b.toml",
            "server.properties",
            "../config/a.toml",
            "../kept-files/1.0.0/config/a.toml",
            "1.0.0/Config/A.toml",
        ] {
            assert!(read_of(other).is_err(), "{other}");
        }
    }

    #[tokio::test]
    async fn a_server_made_before_the_settings_were_noted_keeps_its_own() {
        let world = World::new().await;
        let pack = |number: &str, settings: &'static [u8]| {
            let inside = [("overrides/server.properties", settings)];
            mrpack(&index_of(number, Vec::new()), &inside)
        };
        let (id, dir) = world.make(&pack("1.0.0", b"motd=Pack one\n")).await;
        // As a version of the app from before noted it.
        let file = world.paths.state.join("content").join(format!("{id}.json"));
        let mut record: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(record["pack"]["settings"]["motd"], "Pack one");
        record["pack"].as_object_mut().unwrap().remove("settings");
        std::fs::write(&file, record.to_string()).unwrap();
        let world = World::open(&world.root).await;

        world
            .update(&id, &pack("2.0.0", b"motd=Pack two\n"))
            .await
            .unwrap();
        assert_eq!(config::load(&dir).unwrap().get("motd"), Some("Pack one"));
        // From now on it is.
        assert_eq!(world.noted(&id)["settings"]["motd"], "Pack two");
        world
            .update(&id, &pack("3.0.0", b"motd=Pack three\n"))
            .await
            .unwrap();
        assert_eq!(config::load(&dir).unwrap().get("motd"), Some("Pack one"));
    }

    #[tokio::test]
    async fn an_update_to_another_loader_or_version_changes_the_core_with_it() {
        let world = World::new().await;
        let a_mod = world.hosted("mods/a.jar", &fabric_mod("a", "1")).await;
        let one = mrpack(&index_of("1.0.0", vec![a_mod]), &[]);
        let (id, dir) = world.make(&one).await;
        let before = world.config(&id);
        assert_eq!(
            (before.kind, &*before.game, &*before.build),
            (ServerKind::Fabric, "1.21.1", "0.16.9")
        );
        write(&dir, "mods/own-fabric.jar", &fabric_mod("own", "1"));
        write(&dir, "mods/own-plain.jar", b"says nothing of itself");
        write(&dir, "plugins/own-plugin.jar", b"a plugin");
        write(&dir, "world/level.dat", b"level");

        let a_mod = world.hosted("mods/a-neo.jar", &neoforge_mod("a")).await;
        let mut index = index_of("2.0.0", vec![a_mod]);
        index["dependencies"] = json!({ "minecraft": "1.21.4", "neoforge": "21.4.1" });
        let three = mrpack(&index, &[]);
        // Not unless the user was told that it is for another mod loader.
        let refused = world.update(&id, &three).await;
        assert!(matches!(refused, Err(Error::PackOfAnother)), "{refused:?}");
        assert_eq!(world.config(&id).kind, ServerKind::Fabric);
        assert_eq!(before_pack(&world, &id).await, 0);
        let agreed = [Concern::ContentStops];
        let changed = world.update_as(&id, &three, &agreed).await.unwrap();

        // The core is the one the pack names, with all else of the server.
        let now = world.config(&id);
        assert_eq!(
            (now.kind, &*now.game, &*now.build),
            (ServerKind::NeoForge, "1.21.4", "21.4.1")
        );
        assert_eq!((&now.name, now.memory_mb), (&before.name, before.memory_mb));
        let core: Value = serde_json::from_slice(
            &std::fs::read(world.paths.state.join(format!("cores/{id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(core["key"]["game"], "1.21.4");
        // What is the user's own is not taken away: a mod that the new
        // loader would not start with is off, and named.
        assert_eq!(changed.mods_off, ["mods/own-fabric.jar"]);
        assert_eq!(
            places(&files_in(&dir, &["mods", "plugins", "world"])),
            [
                "mods/a-neo.jar",
                "mods/own-fabric.jar.disabled",
                "mods/own-plain.jar",
                "plugins/own-plugin.jar",
                "world/level.dat",
            ]
        );
        // There is one way back, the one of the pack.
        assert!(world.backups.undo_of_core(&id).is_none());
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.backups.undo_pack(&id, &undo, true).await.unwrap();
        let back = world.config(&id);
        assert_eq!(
            (back.kind, &*back.game, &*back.build),
            (ServerKind::Fabric, "1.21.1", "0.16.9")
        );
        assert_eq!(
            places(&files_in(&dir, &["mods", "plugins"])),
            [
                "mods/a.jar",
                "mods/own-fabric.jar",
                "mods/own-plain.jar",
                "plugins/own-plugin.jar",
            ]
        );
        assert_eq!(world.noted(&id)["number"], "1.0.0");
    }

    #[tokio::test]
    async fn the_way_back_brings_back_the_pack_and_the_world() {
        let world = World::new().await;
        let pack = |number: &str, a_mod: Value, config: &'static [u8]| {
            let inside = [("overrides/config/a.toml", config)];
            mrpack(&index_of(number, vec![a_mod]), &inside)
        };
        let one = pack(
            "1.0.0",
            world.hosted("mods/a-1.jar", b"a one").await,
            b"of one",
        );
        let two = pack(
            "2.0.0",
            world.hosted("mods/a-2.jar", b"a two").await,
            b"of two",
        );
        let (id, dir) = world.make(&one).await;
        write(&dir, "mods/mine.jar", b"my own");
        write(&dir, "world/level.dat", b"level");
        write(&dir, "world/region/r.0.0.mca", b"before");
        let before = files_in(&dir, &["mods", "config", "world"]);

        world.update(&id, &two).await.unwrap();
        // It is played on with the new pack.
        write(&dir, "world/region/r.0.0.mca", b"since");
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.backups.undo_pack(&id, &undo, true).await.unwrap();

        assert_eq!(files_in(&dir, &["mods", "config", "world"]), before);
        assert_eq!(world.noted(&id)["number"], "1.0.0");
        assert_eq!(
            world.noted(&id)["files"]["mods/a-1.jar"],
            sha512(b"a one").hex()
        );
        assert!(world.backups.undo_of_pack(&id).is_none());
        assert!(world.state(&id).is_off());
        let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        let of_pack: Vec<(&str, bool)> = listed
            .iter()
            .map(|item| (&*item.file, item.in_pack))
            .collect();
        assert_eq!(of_pack, [("a-1.jar", true), ("mine.jar", false)]);
        // What it was when it was taken back is backed up too.
        let all = world.backups.overview(&id).await.unwrap().manual.backups;
        assert!(all.iter().any(|one| one.cause == Cause::BeforeRestore));

        // Putting the backup of before the update back by hand is the same.
        world.update(&id, &two).await.unwrap();
        let undo = world.backups.undo_of_pack(&id).unwrap();
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &undo.backup, What::Whole, true);
        put_back.await.unwrap();
        assert_eq!(files_in(&dir, &["mods", "config", "world"]), before);
        assert_eq!(world.noted(&id)["number"], "1.0.0");
        assert!(world.backups.undo_of_pack(&id).is_none());
    }

    #[tokio::test]
    async fn nothing_is_stopped_before_all_is_fetched() {
        let world = World::new().await;
        let one = mrpack(
            &index_of("1.0.0", vec![world.hosted("mods/a-1.jar", b"a one").await]),
            &[],
        );
        let (id, dir) = world.make(&one).await;
        world.run(&id).await;
        let is_on = || matches!(world.state(&id), RunState::Running { .. });
        let as_it_was = || {
            assert_eq!(places(&files_in(&dir, &["mods"])), ["mods/a-1.jar"]);
            assert_eq!(world.noted(&id)["number"], "1.0.0");
            assert!(world.backups.undo_of_pack(&id).is_none());
        };

        // A file of the pack cannot be had, or is another than the pack says.
        let missing = mrpack(
            &index_of("2.0.0", vec![listed("mods/nowhere.jar", b"x")]),
            &[],
        );
        let refused = world.update(&id, &missing).await;
        assert!(
            matches!(refused, Err(Error::HttpStatus(404))),
            "{refused:?}"
        );
        let mut wrong = world.hosted("mods/other.jar", b"another").await;
        wrong["hashes"]["sha512"] = json!(sha512(b"as said").hex());
        let other = mrpack(&index_of("2.0.0", vec![wrong]), &[]);
        let refused = world.update(&id, &other).await;
        assert!(
            matches!(refused, Err(Error::HashMismatch { .. })),
            "{refused:?}"
        );
        assert!(is_on());
        as_it_was();

        // All of it is had, and the server may not be stopped.
        let slow = ResponseTemplate::new(200)
            .set_body_bytes(b"a two".to_vec())
            .set_delay(Duration::from_millis(600));
        let at = format!("/{}", served_at("mods/a-2.jar", b"a two"));
        world.serve(&at, slow).await;
        let two = mrpack(
            &index_of("2.0.0", vec![said_of("mods/a-2.jar", b"a two")]),
            &[],
        );
        let to = world.file("Cobble 2.mrpack", &two);
        let refused = world.backups.update_pack(&id, to.clone(), &[], false).await;
        assert!(
            matches!(refused, Err(Error::AlreadyRunning(_))),
            "{refused:?}"
        );
        assert!(is_on());
        as_it_was();
        assert_eq!(before_pack(&world, &id).await, 0);

        // Nor another run than the user was shown.
        let run_now = || world.supervisor.state(&id).borrow().run.unwrap();
        let other = MayStop::Run(run_now() + 1);
        let refused = world.backups.update_pack(&id, to.clone(), &[], other).await;
        assert!(matches!(refused, Err(Error::RunSince(_))), "{refused:?}");
        assert!(is_on());
        as_it_was();

        // While it is fetched the server runs on. Then it is stopped.
        std::fs::remove_dir_all(world.paths.cache.join("content")).unwrap();
        let (backups, server) = (world.backups.clone(), id.clone());
        let updating =
            tokio::spawn(async move { backups.update_pack(&server, to, &[], true).await });
        let mut jobs = world.backups.jobs();
        let fetching = jobs.wait_for(|jobs| {
            let is_it = |job: &&mcsm_core::backup::BackupJob| {
                job.work == Work::Pack && job.stage == Stage::Fetching
            };
            jobs.iter().any(|job| is_it(&job))
        });
        tokio::time::timeout(PATIENCE, fetching)
            .await
            .unwrap()
            .unwrap();
        assert!(is_on());
        updating.await.unwrap().unwrap();
        assert!(world.state(&id).is_off());
        assert_eq!(places(&files_in(&dir, &["mods"])), ["mods/a-2.jar"]);
        assert_eq!(world.noted(&id)["number"], "2.0.0");

        // The same of the way back.
        world.run(&id).await;
        let undo = world.backups.undo_of_pack(&id).unwrap();
        let now = run_now();
        let other = MayStop::Run(now + 1);
        let refused = world.backups.undo_pack(&id, &undo, other).await;
        assert!(matches!(refused, Err(Error::RunSince(_))), "{refused:?}");
        assert!(is_on());
        assert_eq!(world.noted(&id)["number"], "2.0.0");
        let own = MayStop::Run(now);
        world.backups.undo_pack(&id, &undo, own).await.unwrap();
        assert!(world.state(&id).is_off());
        as_it_was();
    }

    /// Without a folder for its backups yet, and with none that could be made.
    #[tokio::test]
    async fn nothing_is_fetched_or_stopped_for_a_pack_without_a_folder_for_its_backup() {
        let world = World::new().await;
        let one = mrpack(
            &index_of("1.0.0", vec![world.hosted("mods/a-1.jar", b"a one").await]),
            &[],
        );
        let (id, dir) = world.make(&one).await;
        let two = mrpack(
            &index_of("2.0.0", vec![world.hosted("mods/a-2.jar", b"a two").await]),
            &[],
        );
        let to = version_of(&world, "2.0.0", &two).await;
        world.run(&id).await;
        // Where the backups go unless the user chooses.
        let servers = world.root.join("locked");
        let _locked = fake::Unwritable::new(&servers);
        let mut app = world.ctx.store.settings();
        app.servers_dir = servers;
        world.ctx.store.save_settings(&app).unwrap();
        let asked = async || world.server.received_requests().await.unwrap().len();
        let before = asked().await;

        // The question before it has the file of the pack too.
        let told = world.backups.can_update_pack(&id, &to, None).await;
        assert!(
            matches!(told, CanUpdate::No(Error::NoRights(_))),
            "{told:?}"
        );
        let refused = world.backups.update_pack(&id, to, &[], true).await;
        assert!(matches!(refused, Err(Error::NoRights(_))), "{refused:?}");

        assert_eq!(asked().await, before);
        assert!(matches!(world.state(&id), RunState::Running { .. }));
        assert_eq!(places(&files_in(&dir, &["mods"])), ["mods/a-1.jar"]);
        assert!(world.backups.jobs().borrow().is_empty());
        world.ends(&id).await;
    }

    #[tokio::test]
    async fn what_waits_for_the_next_start_or_lacks_the_room_keeps_the_pack_as_it_is() {
        let world = World::new().await;
        let one = mrpack(
            &index_of("1.0.0", vec![world.hosted("mods/a-1.jar", b"a one").await]),
            &[],
        );
        let two = mrpack(
            &index_of("2.0.0", vec![world.hosted("mods/a-2.jar", b"a two").await]),
            &[],
        );
        let (id, dir) = world.make(&one).await;

        // Something waits to be done with the contents: that is the user's
        // to give up first.
        let waits = world
            .paths
            .state
            .join("content")
            .join(format!("{id}.next.json"));
        let step = json!({
            "kind": "mod",
            "title": "a-1.jar",
            "was": { "path": "mods/a-1.jar", "sha512": sha512(b"a one").hex() },
            "then": null,
        });
        let next = json!({ "schema": 1, "change": "c", "steps": [step] });
        std::fs::write(&waits, next.to_string()).unwrap();
        let refused = world.update(&id, &two).await;
        assert!(
            matches!(&refused, Err(Error::ContentWaits(of)) if *of == id),
            "{refused:?}"
        );
        world
            .ctx
            .contents
            .drop_waiting(&world.backups, &id)
            .await
            .unwrap();

        // No room: nothing is downloaded, backed up or changed.
        *world.free.lock().unwrap() = Some(1 << 20);
        let refused = world.update(&id, &two).await;
        assert!(
            matches!(refused, Err(Error::DiskFull { .. })),
            "{refused:?}"
        );
        let kept = world
            .paths
            .cache
            .join("content")
            .join(sha512(b"a two").hex());
        assert!(!kept.exists());
        assert_eq!(before_pack(&world, &id).await, 0);
        assert_eq!(places(&files_in(&dir, &["mods"])), ["mods/a-1.jar"]);
        assert_eq!(names_beside(&dir), [""; 0]);

        // A server that was not made of a pack has none to update.
        *world.free.lock().unwrap() = None;
        world.update(&id, &two).await.unwrap();
        assert_eq!(world.noted(&id)["number"], "2.0.0");
    }

    /// What is left beside a server of what was put together for it.
    fn names_beside(dir: &Path) -> Vec<String> {
        let beside = dir.parent().unwrap().join(".installing");
        super::making::names(&beside)
    }

    /// The version of a pack that Modrinth has, with its file where the test
    /// serves it.
    async fn version_of(world: &World, id: &str, pack: &[u8]) -> Source {
        let response = ResponseTemplate::new(200).set_body_bytes(pack.to_vec());
        world.serve(&format!("/files/{id}.mrpack"), response).await;
        let file = VersionFile {
            name: format!("Cobble {id}.mrpack"),
            url: format!("{}/files/{id}.mrpack", world.server.uri()),
            sha512: sha512(pack),
            size: pack.len() as u64,
        };
        let version = Version {
            id: id.to_string(),
            project: "PROJECT".to_string(),
            number: id.to_lowercase(),
            channel: Channel::Release,
            published: SystemTime::UNIX_EPOCH,
            games: vec!["1.21.1".to_string()],
            loaders: vec!["fabric".to_string()],
            environment: None,
            needs: Vec::new(),
            files: vec![file],
        };
        Source::Modrinth {
            project: "PROJECT".to_string(),
            version,
        }
    }

    #[tokio::test]
    async fn the_pack_cannot_be_changed_while_it_is_unpacked() {
        for of_modrinth in [false, true] {
            let world = World::new().await;
            let pack = |number: &str, a_mod: Value, config: &'static [u8]| {
                let inside = [("overrides/config/a.toml", config)];
                mrpack(&index_of(number, vec![a_mod]), &inside)
            };
            let one = pack(
                "1.0.0",
                world.hosted("mods/a-1.jar", b"a one").await,
                b"of one",
            );
            // A file of the new pack takes a while: the pack is read by then.
            let slow = format!("/{}", served_at("mods/a-2.jar", b"a two"));
            let response = ResponseTemplate::new(200)
                .set_body_bytes(b"a two".to_vec())
                .set_delay(Duration::from_millis(1500));
            world.serve(&slow, response).await;
            let two = pack("2.0.0", said_of("mods/a-2.jar", b"a two"), b"of two");
            // Another pack of the same names.
            let other = pack("2.0.0", said_of("mods/a-2.jar", b"b two"), b"of another");
            let (id, dir, to, file) = match of_modrinth {
                false => {
                    let (id, dir) = world.make(&one).await;
                    let to = world.file("Cobble 2.mrpack", &two);
                    (id, dir, to, world.root.join("packs/Cobble 2.mrpack"))
                }
                true => {
                    let (id, dir) = world.make_of(version_of(&world, "ONE", &one).await).await;
                    let to = version_of(&world, "TWO", &two).await;
                    let kept = world.paths.cache.join("content");
                    (id, dir, to, kept.join(sha512(&two).hex()))
                }
            };

            let (backups, server) = (world.backups.clone(), id.clone());
            let updating =
                tokio::spawn(async move { backups.update_pack(&server, to, &[], true).await });
            let asked_for_the_mod = async {
                loop {
                    let requests = world.server.received_requests().await.unwrap();
                    if requests.iter().any(|request| request.url.path() == slow) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(PATIENCE, asked_for_the_mod)
                .await
                .unwrap();
            let written = std::fs::write(&file, &other);
            let moved = std::fs::rename(&file, file.with_extension("away"));
            let removed = std::fs::remove_file(&file);

            assert!(written.is_err(), "{of_modrinth}: written over");
            assert!(moved.is_err(), "{of_modrinth}: moved away");
            assert!(removed.is_err(), "{of_modrinth}: removed");
            updating.await.unwrap().unwrap();
            assert_eq!(read(&dir, "mods/a-2.jar"), "a two", "{of_modrinth}");
            assert_eq!(read(&dir, "config/a.toml"), "of two", "{of_modrinth}");
            // And it is let go once the pack is there.
            std::fs::remove_file(&file).unwrap();
        }
    }

    #[tokio::test]
    async fn what_the_app_writes_beside_its_files_is_not_taken_at_an_update() {
        let world = World::new().await;
        let one = mrpack(
            &index_of("1.0.0", Vec::new()),
            &[("overrides/config/a.toml", b"of one")],
        );
        let (id, dir) = world.make(&one).await;
        write(&dir, "config/a.toml.bak", b"my backup");
        write(&dir, "config/.mcsm-part", b"mine");
        // As a version of the app from before noted a pack that had such a
        // file.
        let file = world.paths.state.join("content").join(format!("{id}.json"));
        let mut record: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        record["pack"]["files"]["config/a.toml.bak"] = json!(sha512(b"my backup").hex());
        std::fs::write(&file, record.to_string()).unwrap();
        let world = World::open(&world.root).await;

        let entries: [(&str, &[u8]); 4] = [
            ("overrides/config/a.toml", b"of two"),
            ("overrides/config/a.toml.bak", b"a backup"),
            ("overrides/config/.mcsm-part", b"a part"),
            ("overrides/server.properties.bak", b"motd=A backup\n"),
        ];
        let two = mrpack(&index_of("2.0.0", Vec::new()), &entries);
        let changed = world.update(&id, &two).await.unwrap();

        assert_eq!(changed, PackChanged::default());
        assert_eq!(read(&dir, "config/a.toml"), "of two");
        assert_eq!(read(&dir, "config/a.toml.bak"), "my backup");
        assert_eq!(read(&dir, "config/.mcsm-part"), "mine");
        assert!(!dir.join("server.properties.bak").exists());
        let noted = world.noted(&id)["files"].clone();
        let places: Vec<&String> = noted.as_object().unwrap().keys().collect();
        assert_eq!(places, ["config/a.toml"]);
    }

    #[tokio::test]
    async fn a_mod_that_the_pack_brings_off_is_the_packs_and_twins_stay_two() {
        let world = World::new().await;
        let one = mrpack(
            &index_of(
                "1.0.0",
                vec![
                    world.hosted("mods/off.jar.disabled", b"off one").await,
                    world.hosted("mods/twin.jar", b"twin on one").await,
                    world.hosted("mods/twin.jar.disabled", b"twin off").await,
                    world
                        .hosted("mods/turned.jar.disabled", b"turned one")
                        .await,
                    world.hosted("mods/wakes.jar.disabled", b"wakes one").await,
                ],
            ),
            &[],
        );
        let (id, dir) = world.make(&one).await;
        // The user turns one of them on.
        let turned = dir.join("mods/turned.jar.disabled");
        std::fs::rename(&turned, dir.join("mods/turned.jar")).unwrap();
        let listed = async || {
            let items = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
            let told = |item: &mcsm_core::content::Item| (item.file.clone(), item.on, item.in_pack);
            let mut told: Vec<_> = items.iter().map(told).collect();
            told.sort();
            told
        };
        let is = |file: &str, on: bool| (file.to_string(), on, true);

        // Each in a new version, but the twin that is off; and one is on by
        // now.
        let two = mrpack(
            &index_of(
                "2.0.0",
                vec![
                    world.hosted("mods/off.jar.disabled", b"off two").await,
                    world.hosted("mods/twin.jar", b"twin on two").await,
                    world.hosted("mods/twin.jar.disabled", b"twin off").await,
                    world
                        .hosted("mods/turned.jar.disabled", b"turned two")
                        .await,
                    world.hosted("mods/wakes.jar", b"wakes two").await,
                ],
            ),
            &[],
        );
        let changed = world.update(&id, &two).await.unwrap();

        assert_eq!(changed, PackChanged::default());
        assert_eq!(kept_settings(&world.ctx, &id), [""; 0]);
        let now = files_in(&dir, &["mods"]);
        let expected = state_of(&[
            ("mods/off.jar.disabled", "off two"),
            // What the user turned on stays on.
            ("mods/turned.jar", "turned two"),
            ("mods/twin.jar", "twin on two"),
            ("mods/twin.jar.disabled", "twin off"),
            ("mods/wakes.jar", "wakes two"),
        ]);
        assert_eq!(now, expected);
        assert_eq!(
            listed().await,
            [
                is("off.jar.disabled", false),
                is("turned.jar", true),
                is("twin.jar", true),
                is("twin.jar.disabled", false),
                is("wakes.jar", true),
            ]
        );
        assert_eq!(
            world.noted(&id)["files"]["mods/off.jar.disabled"],
            sha512(b"off two").hex()
        );

        // Both twins in a new version: each comes for its own.
        let three = mrpack(
            &index_of(
                "3.0.0",
                vec![
                    world.hosted("mods/twin.jar", b"twin on three").await,
                    world
                        .hosted("mods/twin.jar.disabled", b"twin off three")
                        .await,
                ],
            ),
            &[],
        );
        let changed = world.update(&id, &three).await.unwrap();
        assert_eq!(changed, PackChanged::default());
        let expected = state_of(&[
            ("mods/twin.jar", "twin on three"),
            ("mods/twin.jar.disabled", "twin off three"),
        ]);
        assert_eq!(files_in(&dir, &["mods"]), expected);
        assert_eq!(
            listed().await,
            [is("twin.jar", true), is("twin.jar.disabled", false)]
        );
    }

    #[tokio::test]
    async fn arclight_is_updated_with_the_mod_loader_it_has_and_not_without_one() {
        let world = World::new().await;
        let pack = |a_mod: &str| zip_of(&[("mods/a.jar", a_mod), ("plugins/b.jar", "a plugin")]);
        let made = PackRequest {
            kind: Some((ServerKind::Arclight, "1.21.1".to_string())),
            loader: Some(ArclightLoader::NeoForge),
            ..request(world.file("Server pack.zip", &pack("a one")))
        };
        let (id, dir) = world.make_as(made).await;
        assert_eq!(world.config(&id).loader, Some(ArclightLoader::NeoForge));

        let to = world.file("Server pack 2.zip", &pack("a two"));
        world.backups.update_pack(&id, to, &[], true).await.unwrap();
        assert_eq!(read(&dir, "mods/a.jar"), "a two");
        let now = world.config(&id);
        assert_eq!(
            (now.kind, now.loader),
            (ServerKind::Arclight, Some(ArclightLoader::NeoForge))
        );

        // A server whose loader is not known gets no pack: nothing is asked
        // for, backed up or changed.
        let file = dir.join("server.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(config.as_object_mut().unwrap().remove("loader").is_some());
        std::fs::write(&file, config.to_string()).unwrap();
        let world = World::open(&world.root).await;
        assert_eq!(world.config(&id).loader, None);
        let backed_up = before_pack(&world, &id).await;

        let to = world.file("Server pack 3.zip", &pack("a three"));
        let refused = world.backups.update_pack(&id, to, &[], true).await;

        assert!(matches!(refused, Err(Error::MissingLoader)), "{refused:?}");
        assert_eq!(read(&dir, "mods/a.jar"), "a two");
        assert_eq!(before_pack(&world, &id).await, backed_up);
    }

    #[tokio::test]
    async fn a_newer_version_of_the_pack_is_the_newest_release_for_the_loader() {
        let world = World::new().await;
        let pack = |number: &str| mrpack(&index_of(number, Vec::new()), &[]);
        let version = |id: &str, pack: &[u8], days: u64, channel: Channel| Version {
            id: id.to_string(),
            project: "PROJECT".to_string(),
            number: id.to_lowercase(),
            channel,
            published: SystemTime::UNIX_EPOCH + Duration::from_secs(days * 86_400),
            games: vec!["1.21.1".to_string()],
            loaders: vec!["fabric".to_string()],
            environment: None,
            needs: Vec::new(),
            files: vec![VersionFile {
                name: format!("Cobble {id}.mrpack"),
                url: format!("{}/files/{id}.mrpack", world.server.uri()),
                sha512: sha512(pack),
                size: pack.len() as u64,
            }],
        };
        let (one, two, three) = (pack("1.0.0"), pack("2.0.0"), pack("3.0.0"));
        let versions = [
            version("ONE", &one, 1, Channel::Release),
            version("TWO", &two, 2, Channel::Release),
            version("THREE", &three, 3, Channel::Beta),
        ];
        for (version, pack) in versions.iter().zip([&one, &two, &three]) {
            let response = ResponseTemplate::new(200).set_body_bytes(pack.clone());
            world
                .serve(&format!("/files/{}.mrpack", version.id), response)
                .await;
        }
        let as_json = |version: &Version| {
            let file = &version.files[0];
            let published = version
                .published
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap();
            let day = published.as_secs() / 86_400;
            json!({
                "id": version.id,
                "project_id": version.project,
                "version_number": version.number,
                "version_type": if version.channel == Channel::Beta { "beta" } else { "release" },
                "date_published": format!("1970-01-0{}T00:00:00Z", day + 1),
                "game_versions": version.games,
                "loaders": version.loaders,
                "dependencies": [],
                "files": [{
                    "url": file.url,
                    "filename": file.name,
                    "hashes": { "sha512": file.sha512.hex(), "sha1": "0" },
                    "size": file.size,
                    "primary": true,
                }],
            })
        };
        let all: Vec<Value> = versions.iter().rev().map(as_json).collect();
        let response = ResponseTemplate::new(200).set_body_json(all);
        world.serve("/v2/project/PROJECT/version", response).await;
        let source = |version: &Version| Source::Modrinth {
            project: "PROJECT".to_string(),
            version: version.clone(),
        };

        let (id, _) = world.make_of(source(&versions[0])).await;
        let newer = world
            .backups
            .newer_pack(&id)
            .await
            .unwrap()
            .expect("there is one");
        assert_eq!(newer.id, "TWO");
        world
            .backups
            .update_pack(&id, source(&newer), &[], true)
            .await
            .unwrap();
        let noted = world.noted(&id);
        assert_eq!(
            (&noted["project"], &noted["version"], &noted["number"]),
            (&json!("PROJECT"), &json!("TWO"), &json!("two"))
        );
        // No beta in the place of a release.
        assert_eq!(world.backups.newer_pack(&id).await.unwrap(), None);
        // The kept files can be let go of when there are none.
        forget_kept_settings(&world.ctx, &id, &[]).unwrap();
    }

    /// A pack of this version with one mod and two files of settings, and
    /// what else the test names.
    async fn simple(world: &World, number: &str, more: &[(&str, &[u8])]) -> Vec<u8> {
        let n = number.split('.').next().unwrap();
        let a_mod = format!("mods/a-{n}.jar");
        let a_mod = world.hosted(&a_mod, format!("a {n}").as_bytes()).await;
        let config = format!("of {n}");
        let mut inside: Vec<(&str, &[u8])> = vec![
            ("overrides/config/a.toml", config.as_bytes()),
            ("overrides/config/same.toml", b"same"),
        ];
        inside.extend_from_slice(more);
        mrpack(&index_of(number, vec![a_mod]), &inside)
    }

    /// Where the files of the user's own are kept that a pack took the place
    /// of: in the folder of the server.
    fn kept_of(dir: &Path) -> PathBuf {
        dir.join("kept-files")
    }

    /// Opens a file so that nobody else reads, writes or replaces it.
    fn held(file: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.read(true).share_mode(0).open(file).unwrap()
    }

    /// It can be read as before, and neither moved nor taken away.
    fn kept_in_place(file: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let mut options = std::fs::OpenOptions::new();
        let options = options.read(true).share_mode(FILE_SHARE_READ);
        options.open(file).unwrap()
    }

    fn record_file(world: &World, id: &str) -> PathBuf {
        world.paths.state.join("content").join(format!("{id}.json"))
    }

    #[tokio::test]
    async fn a_file_of_mine_that_is_as_the_pack_brings_it_stays_mine() {
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        // What the user puts in before the pack has it.
        write(&dir, "config/own.toml", b"own");
        write(&dir, "mods/own.jar", b"own mod");
        let with_own = async |number: &str, config: &'static [u8], a_mod: &'static [u8]| {
            let n = number.split('.').next().unwrap();
            let first = format!("mods/a-{n}.jar");
            let files = vec![
                world.hosted(&first, format!("a {n}").as_bytes()).await,
                world.hosted("mods/own.jar", a_mod).await,
            ];
            let index = index_of(number, files);
            mrpack(&index, &[("overrides/config/own.toml", config)])
        };

        // The very bytes: nothing is put, and nothing of it is the pack's.
        let two = with_own("2.0.0", b"own", b"own mod").await;
        let changed = world.update(&id, &two).await.unwrap();
        assert_eq!(changed, PackChanged::default());
        let noted = world.noted(&id)["files"].clone();
        assert_eq!(noted["config/own.toml"], Value::Null);
        assert_eq!(noted["mods/own.jar"], Value::Null);
        assert_eq!(noted["mods/a-2.jar"], sha512(b"a 2").hex());
        let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        let own = listed.iter().find(|item| item.file == "own.jar").unwrap();
        assert!(!own.in_pack);

        // A pack that has them no more leaves them.
        let three = simple(&world, "3.0.0", &[]).await;
        let changed = world.update(&id, &three).await.unwrap();
        assert_eq!(changed, PackChanged::default());
        assert_eq!(read(&dir, "config/own.toml"), "own");
        assert_eq!(read(&dir, "mods/own.jar"), "own mod");

        // One that brings others in their places keeps the user's, and names
        // them.
        let four = with_own("4.0.0", b"of the pack", b"the pack's mod").await;
        let changed = world.update(&id, &four).await.unwrap();
        assert_eq!(changed.settings_kept, ["config/own.toml"]);
        assert_eq!(changed.mods_kept, ["mods/own.jar"]);
        assert_eq!(read(&dir, "mods/own.jar"), "the pack's mod");
        let mine = kept_of(&dir);
        assert_eq!(read(&mine, "3.0.0/config/own.toml"), "own");
        assert_eq!(read(&mine, "3.0.0/mods/own.jar"), "own mod");
    }

    #[tokio::test]
    async fn a_jar_of_mine_that_the_pack_brings_stays_on_beside_its_twin() {
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let (mine, other) = (fabric_mod("own", "1"), fabric_mod("own", "2"));
        write(&dir, "mods/own.jar", &mine);

        // A pack that brings the very jar, and another of that name off.
        let more: [(&str, &[u8]); 2] = [
            ("overrides/mods/own.jar", &mine),
            ("overrides/mods/own.jar.disabled", &other),
        ];
        let two = simple(&world, "2.0.0", &more).await;
        let changed = world.update(&id, &two).await.unwrap();

        assert_eq!(changed, PackChanged::default());
        assert_eq!(std::fs::read(dir.join("mods/own.jar")).unwrap(), mine);
        assert_eq!(
            std::fs::read(dir.join("mods/own.jar.disabled")).unwrap(),
            other
        );
        assert_eq!(kept_settings(&world.ctx, &id), [""; 0]);
    }

    #[tokio::test]
    async fn a_change_that_is_done_and_not_noted_is_told_and_settled_before_anything_else() {
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        write(&dir, "config/a.toml", b"my a");
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        let hold_the_record = |handle: &Arc<Mutex<Option<std::fs::File>>>| {
            let (handle, file) = (handle.clone(), record_file(&world, &id));
            let hook: Box<dyn FnOnce() + Send> =
                Box::new(move || *handle.lock().unwrap() = Some(held(&file)));
            *world.hook.lock().unwrap() = Some(hook);
        };
        let handle = Arc::new(Mutex::new(None));

        // Something has the record open when it is to be written.
        hold_the_record(&handle);
        let two = simple(&world, "2.0.0", &[]).await;
        let done = world.update(&id, &two).await;

        assert!(
            matches!(&done, Err(Error::PackUnsettled(of)) if *of == id),
            "{done:?}"
        );
        assert_eq!(read(&dir, "mods/a-2.jar"), "a 2");
        assert!(world.backups.undo_of_pack(&id).is_none());
        // Nothing else is done with the server until it is noted.
        let three = simple(&world, "3.0.0", &[]).await;
        let refused = world.update(&id, &three).await;
        assert!(
            matches!(refused, Err(Error::PackUnsettled(_))),
            "{refused:?}"
        );
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &earlier, What::Whole, true);
        let refused = put_back.await;
        assert!(
            matches!(refused, Err(Error::PackUnsettled(_))),
            "{refused:?}"
        );
        let refused = world.ctx.contents.apply(&world.backups, &id).await;
        assert!(
            matches!(refused, Err(Error::PackUnsettled(_))),
            "{refused:?}"
        );
        assert_eq!(read(&dir, "mods/a-2.jar"), "a 2");

        // Once it can be written, the next start notes it: nothing was lost.
        *handle.lock().unwrap() = None;
        assert_eq!(world.noted(&id)["number"], "1.0.0");
        world.ctx.contents.apply(&world.backups, &id).await.unwrap();
        assert_eq!(world.noted(&id)["number"], "2.0.0");
        assert_eq!(kept_settings(&world.ctx, &id), ["1.0.0/config/a.toml"]);
        assert_eq!(read(&kept_of(&dir), "1.0.0/config/a.toml"), "my a");
        let undo = world
            .backups
            .undo_of_pack(&id)
            .expect("it can be taken back");

        // The same of the way back.
        hold_the_record(&handle);
        let done = world.backups.undo_pack(&id, &undo, true).await;
        assert!(matches!(done, Err(Error::PackUnsettled(_))), "{done:?}");
        assert_eq!(read(&dir, "mods/a-1.jar"), "a 1");
        let refused = world.update(&id, &three).await;
        assert!(
            matches!(refused, Err(Error::PackUnsettled(_))),
            "{refused:?}"
        );
        *handle.lock().unwrap() = None;
        assert_eq!(world.noted(&id)["number"], "2.0.0");
        world.update(&id, &three).await.unwrap();
        assert_eq!(world.noted(&id)["number"], "3.0.0");
        assert_eq!(read(&dir, "mods/a-3.jar"), "a 3");
    }

    #[tokio::test]
    async fn what_waits_goes_only_with_the_change_of_the_pack_it_was_given_up_for() {
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let to = world.file("Cobble 2.mrpack", &two);
        let file = world.paths.state.join("content");
        let file = file.join(format!("{id}.next.json"));
        // What the next start is to take out, as the app writes it down.
        let waits = |change: &str, jar: &str, bytes: &[u8]| {
            let at = format!("mods/{jar}");
            let step = json!({
                "kind": "mod",
                "title": jar,
                "was": { "path": at, "sha512": sha512(bytes).hex() },
                "then": null,
            });
            let next = json!({ "schema": 1, "change": change, "steps": [step] });
            std::fs::write(&file, next.to_string()).unwrap();
        };
        let known = || world.ctx.contents.waiting_as(&id).1;
        let one = Some(ChangeId::stand_in("one"));
        let run_now = || world.supervisor.state(&id).borrow().run.unwrap();
        let is_on = || matches!(world.state(&id), RunState::Running { .. });
        let leave = |may_stop, gives_up: &str| Leave {
            may_stop,
            gives_up: Some(ChangeId::stand_in(gives_up)),
        };
        world.run(&id).await;
        waits("one", "a-1.jar", b"a 1");

        // Looked at with it, and told of without.
        let told = world.backups.can_update_pack(&id, &to, None).await;
        assert!(matches!(told, CanUpdate::No(Error::ContentWaits(_))));
        let told = world.backups.can_update_pack(&id, &to, one.as_ref());
        assert!(matches!(told.await, CanUpdate::Yes { .. }));
        assert_eq!(known(), one);

        // Refused for another run, or since something else waits: all of it
        // waits on.
        let other = leave(MayStop::Run(run_now() + 1), "one");
        let refused = world.backups.update_pack(&id, to.clone(), &[], other).await;
        assert!(matches!(refused, Err(Error::RunSince(_))), "{refused:?}");
        assert!(is_on());
        assert_eq!(known(), one);
        let other = leave(MayStop::Any, "before");
        let refused = world.backups.update_pack(&id, to.clone(), &[], other).await;
        assert!(
            matches!(refused, Err(Error::ContentWaits(_))),
            "{refused:?}"
        );
        assert!(is_on());
        assert_eq!(known(), one);

        // So it does if one of the files was written late and says nothing of it.
        let jar = dir.join("mods/a-1.jar");
        let late: Box<dyn FnOnce() + Send> = Box::new(move || {
            let time = std::fs::metadata(&jar).unwrap().modified().unwrap();
            std::fs::write(&jar, "b 1").unwrap();
            let jar = std::fs::File::options().write(true).open(&jar).unwrap();
            jar.set_modified(time).unwrap();
        });
        *world.hook.lock().unwrap() = Some(late);
        let own = leave(MayStop::Run(run_now()), "one");
        let failed = world.backups.update_pack(&id, to.clone(), &[], own).await;
        assert!(matches!(failed, Err(Error::ChangedOnDisk(_))), "{failed:?}");
        assert_eq!(read(&dir, "mods/a-1.jar"), "b 1");
        assert_eq!(known(), one);
        std::fs::write(dir.join("mods/a-1.jar"), "a 1").unwrap();
        world.run(&id).await;

        // And if the files cannot be exchanged.
        let own = || leave(MayStop::Run(run_now()), "one");
        let open = kept_in_place(&dir.join("mods/a-1.jar"));
        let failed = world.backups.update_pack(&id, to.clone(), &[], own()).await;
        assert!(failed.is_err());
        assert_eq!(read(&dir, "mods/a-1.jar"), "a 1");
        assert_eq!(known(), one);
        drop(open);

        world.run(&id).await;
        let done = world.backups.update_pack(&id, to, &[], own()).await;
        done.unwrap();
        assert_eq!(read(&dir, "mods/a-2.jar"), "a 2");
        assert!(!file.exists());
        assert_eq!(known(), None);

        // The same of the way back.
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.run(&id).await;
        waits("two", "a-2.jar", b"a 2");
        let two = Some(ChangeId::stand_in("two"));
        let other = leave(MayStop::Run(run_now() + 1), "two");
        let refused = world.backups.undo_pack(&id, &undo, other).await;
        assert!(matches!(refused, Err(Error::RunSince(_))), "{refused:?}");
        let other = leave(MayStop::Any, "one");
        let refused = world.backups.undo_pack(&id, &undo, other).await;
        assert!(
            matches!(refused, Err(Error::ContentWaits(_))),
            "{refused:?}"
        );
        assert!(is_on());
        assert_eq!(known(), two);
        let own = || leave(MayStop::Run(run_now()), "two");
        let open = kept_in_place(&dir.join("mods/a-2.jar"));
        assert!(world.backups.undo_pack(&id, &undo, own()).await.is_err());
        assert_eq!(read(&dir, "mods/a-2.jar"), "a 2");
        assert_eq!(known(), two);
        drop(open);
        world.run(&id).await;
        world.backups.undo_pack(&id, &undo, own()).await.unwrap();
        assert_eq!(read(&dir, "mods/a-1.jar"), "a 1");
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn what_waits_is_not_lost_where_nothing_can_be_written_of_it() {
        let world = World::new().await;
        let (id, dir) = world.make(&first_pack()).await;
        write(&dir, "mods/mine.jar", b"mine");
        let to = world.file("second.mrpack", &second_pack());
        let leave = || Leave {
            may_stop: MayStop::Any,
            gives_up: Some(ChangeId::stand_in("one")),
        };
        let waits = || world.ctx.contents.waiting_as(&id);
        let one = (1, Some(ChangeId::stand_in("one")));
        for undo in [false, true] {
            let file = mine_waits(&world, &id);
            let change = async || match world.backups.undo_of_pack(&id) {
                Some(back) => world.backups.undo_pack(&id, &back, leave()).await,
                None => {
                    let done = world.backups.update_pack(&id, to.clone(), &[], leave());
                    done.await.map(drop)
                }
            };
            let a = if undo { "a two" } else { "a one" };

            // It cannot be noted that it goes: nothing is exchanged.
            let held = kept_in_place(&file);
            let failed = change().await;
            assert!(failed.is_err());
            assert_eq!(read(&dir, "mods/a.jar"), a);
            assert_eq!(waits(), one);
            drop(held);

            // A file is held, and once the exchange is begun nothing can be
            // written where it is kept what waits.
            let open = kept_in_place(&dir.join("mods/a.jar"));
            let held = Arc::new(Mutex::new(None));
            let (at, holds) = (file.clone(), held.clone());
            *world.hook.lock().unwrap() = Some(Box::new(move || match at.exists() {
                true => *holds.lock().unwrap() = Some(kept_in_place(&at)),
                false => std::fs::write(&at, "in the way").unwrap(),
            }));
            let failed = change().await;
            assert!(failed.is_err());
            assert!(world.hook.lock().unwrap().is_none(), "it was begun");
            assert_eq!(read(&dir, "mods/a.jar"), a);
            assert_eq!(waits(), one);
            drop(open);
            *held.lock().unwrap() = None;

            // And stopping it once it is begun stops nothing.
            let backups = world.backups.clone();
            *world.hook.lock().unwrap() = Some(Box::new(move || {
                let jobs = backups.jobs().borrow().clone();
                jobs.iter().for_each(|job| backups.cancel(job.id));
            }));
            change().await.unwrap();
            assert_ne!(read(&dir, "mods/a.jar"), a);
            assert_eq!(waits(), (0, None));
            assert!(!file.exists());
            assert_eq!(read(&dir, "mods/mine.jar"), "mine");
        }
    }

    /// The app ended while it did what waited: what was done of it is noted, and
    /// the rest is lost to no exchange that fails.
    #[tokio::test]
    async fn what_was_begun_before_a_change_of_the_pack_waits_on_if_that_fails() {
        for is_one_done in [false, true] {
            let world = World::new().await;
            let (id, dir) = world.make(&first_pack()).await;
            for name in ["mine", "yours"] {
                write(&dir, &format!("mods/{name}.jar"), name.as_bytes());
            }
            let step = |name: &str| {
                json!({
                    "kind": "mod",
                    "title": name,
                    "was": {
                        "path": format!("mods/{name}.jar"),
                        "sha512": sha512(name.as_bytes()).hex(),
                    },
                    "then": null,
                    "begun": true,
                })
            };
            let steps = [step("mine"), step("yours")];
            let next = json!({ "schema": 1, "change": "one", "steps": steps });
            let file = world.paths.state.join("content");
            let file = file.join(format!("{id}.next.json"));
            std::fs::write(&file, next.to_string()).unwrap();
            if is_one_done {
                std::fs::remove_file(dir.join("mods/mine.jar")).unwrap();
            }
            let to = world.file("second.mrpack", &second_pack());
            let update = async || {
                let leave = Leave {
                    may_stop: MayStop::Any,
                    gives_up: world.ctx.contents.waiting_as(&id).1,
                };
                world.backups.update_pack(&id, to.clone(), &[], leave).await
            };

            let open = kept_in_place(&dir.join("mods/a.jar"));
            assert!(update().await.is_err());
            assert_eq!(read(&dir, "mods/a.jar"), "a one");
            let waits = world.ctx.contents.waiting(&id);
            assert_eq!(waits, if is_one_done { 1 } else { 2 });
            assert!(dir.join("mods/yours.jar").exists());
            drop(open);

            // And it goes with the one that comes.
            update().await.unwrap();
            assert_eq!(world.ctx.contents.waiting(&id), 0);
            assert!(!file.exists());
            assert_eq!(read(&dir, "mods/yours.jar"), "yours");
        }
    }

    #[tokio::test]
    async fn what_went_with_a_pack_is_over_though_it_cannot_be_removed_yet() {
        let world = World::new().await;
        let (id, dir) = world.make(&first_pack()).await;
        write(&dir, "mods/mine.jar", b"mine");
        let file = mine_waits(&world, &id);
        let content = file.parent().unwrap().to_path_buf();
        let aside = move || {
            let names = std::fs::read_dir(&content).unwrap();
            let mut paths = names.map(|name| name.unwrap().path());
            paths.find(|path| path.extension().is_some_and(|of| of == "aside"))
        };
        let held = Arc::new(Mutex::new(None));
        let (at, holds) = (aside.clone(), held.clone());
        let (contents, of) = (world.ctx.contents.clone(), id.clone());
        *world.hook.lock().unwrap() = Some(Box::new(move || {
            *holds.lock().unwrap() = Some(kept_in_place(&at().unwrap()));
            // Someone looks at it in the midst of that.
            assert_eq!(contents.waiting(&of), 1);
        }));
        let to = world.file("second.mrpack", &second_pack());
        let leave = Leave {
            may_stop: MayStop::Any,
            gives_up: Some(ChangeId::stand_in("one")),
        };
        let done = world.backups.update_pack(&id, to, &[], leave).await;
        done.unwrap();
        assert_eq!(read(&dir, "mods/a.jar"), "a two");
        // It is there and says nothing any more, to nobody.
        assert!(aside().is_some() && !file.exists());
        assert_eq!(world.ctx.contents.waiting_as(&id), (0, None));
        world.ctx.contents.apply(&world.backups, &id).await.unwrap();
        assert_eq!(read(&dir, "mods/mine.jar"), "mine");
        assert_eq!(world.noted(&id)["number"], "2.0.0");
        // Nor is it there again with the old pack, which it was asked of.
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.backups.undo_pack(&id, &undo, true).await.unwrap();
        assert_eq!(read(&dir, "mods/a.jar"), "a one");
        assert_eq!(world.ctx.contents.waiting_as(&id), (0, None));
        *held.lock().unwrap() = None;
        world.backups.recover();
        assert!(aside().is_none());
        assert_eq!(world.ctx.contents.waiting_as(&id), (0, None));
    }

    #[tokio::test]
    async fn the_way_back_is_not_taken_over_what_waits_for_the_next_start() {
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let two = simple(&world, "2.0.0", &[]).await;
        world.update(&id, &two).await.unwrap();
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.run(&id).await;
        // Something waits to be done with the contents of the new pack.
        let waits = world.paths.state.join("content");
        let waits = waits.join(format!("{id}.next.json"));
        let step = json!({
            "kind": "mod",
            "title": "a-2.jar",
            "was": { "path": "mods/a-2.jar", "sha512": sha512(b"a 2").hex() },
            "then": null,
        });
        let next = json!({ "schema": 1, "change": "c", "steps": [step] });
        std::fs::write(&waits, next.to_string()).unwrap();

        let refused = world.backups.undo_pack(&id, &undo, true).await;
        assert!(
            matches!(&refused, Err(Error::ContentWaits(of)) if *of == id),
            "{refused:?}"
        );
        // Nor by putting its backup back by hand.
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &undo.backup, What::Whole, true);
        let refused = put_back.await;
        assert!(
            matches!(refused, Err(Error::ContentWaits(_))),
            "{refused:?}"
        );

        // Nothing was stopped for it.
        assert!(matches!(world.state(&id), RunState::Running { .. }));
        assert_eq!(read(&dir, "mods/a-2.jar"), "a 2");
        assert!(waits.exists());
    }

    /// Asks for a mod of Modrinth's to be put into the server, whose file
    /// comes once the gate is opened. What came of it, and whether it is over.
    async fn puts_later(
        world: &World,
        id: &str,
        gate: &Gate,
    ) -> (tokio::task::JoinHandle<Result<Done>>, Arc<AtomicBool>) {
        use mcsm_core::content::Edit;
        use mcsm_core::content::choose::Put;
        world.serve_gated("/files/later.jar", b"later", gate).await;
        let version = Version {
            id: "LATER".to_string(),
            project: "later".to_string(),
            number: "1".to_string(),
            channel: Channel::Release,
            published: SystemTime::UNIX_EPOCH,
            games: vec!["1.21.1".to_string()],
            loaders: vec!["fabric".to_string()],
            environment: None,
            needs: Vec::new(),
            files: vec![VersionFile {
                name: "later.jar".to_string(),
                url: format!("{}/files/later.jar", world.server.uri()),
                sha512: sha512(b"later"),
                size: 5,
            }],
        };
        let edit = Edit::Put(Put {
            kind: Kind::Mod,
            title: "Later".to_string(),
            slug: "later".to_string(),
            version,
            icon: None,
            terrain: None,
            over: None,
        });
        let contents = world.ctx.contents.clone();
        let (backups, server) = (world.backups.clone(), id.to_string());
        let over = Arc::new(AtomicBool::new(false));
        let ended = over.clone();
        let changing = tokio::spawn(async move {
            let cancel = tokio_util::sync::CancellationToken::new();
            let on: mcsm_core::content::OnBytes = Arc::new(|_, _| {});
            let done = contents
                .change(&backups, &server, vec![edit], on, cancel)
                .await;
            ended.store(true, Ordering::SeqCst);
            done
        });
        tokio::time::timeout(PATIENCE, gate.asked()).await.unwrap();
        (changing, over)
    }

    #[tokio::test]
    async fn a_change_that_was_begun_before_an_update_is_not_done_after_it() {
        let world = World::new().await;
        // Packs that hold all their files: nothing else is asked of the
        // server of the test while it keeps the mod back.
        let (id, dir) = world.make(&first_pack()).await;
        let gate = Gate::default();
        let (changing, _) = puts_later(&world, &id, &gate).await;

        // Meanwhile the pack is another. Only then the mod comes.
        world.update(&id, &second_pack()).await.unwrap();
        gate.open();

        let done = changing.await.unwrap();
        assert!(
            matches!(&done, Err(Error::Changing(of)) if *of == id),
            "{done:?}"
        );
        assert!(!dir.join("mods/later.jar").exists());
        let waits = world.paths.state.join("content");
        assert!(!waits.join(format!("{id}.next.json")).exists());
    }

    #[tokio::test]
    async fn a_change_that_was_begun_before_a_backup_is_put_back_is_not_done_after_it() {
        let world = World::new().await;
        let (id, dir) = world.make(&first_pack()).await;
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        let gate = Gate::default();
        let (changing, over) = puts_later(&world, &id, &gate).await;

        // The mod comes while the files of the backup are moved: what was
        // asked for is done with it, or is refused, before the next file.
        let opens = gate.clone();
        let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
            opens.open();
            let start = Instant::now();
            while !over.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        *world.hook.lock().unwrap() = Some(hook);
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &earlier, What::Whole, true);
        put_back.await.unwrap();

        let done = changing.await.unwrap();
        assert!(
            matches!(&done, Err(Error::Changing(of)) if *of == id),
            "{done:?}"
        );
        assert!(!dir.join("mods/later.jar").exists());
        let waits = world.paths.state.join("content");
        assert!(!waits.join(format!("{id}.next.json")).exists());
        assert_eq!(world.noted(&id)["number"], "1.0.0");
    }

    #[tokio::test]
    async fn a_note_that_cannot_be_read_keeps_the_server_as_it_is_until_it_can() {
        use mcsm_core::packs::PackUndo;
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        let notes = world.paths.state.join("undo");
        let pending = notes.join(format!("{id}.next"));

        // From when the files move something has the note of the update
        // open. And while the update has its turn, a start does not go by
        // what is noted: it is refused.
        let handle = Arc::new(Mutex::new(None));
        let started = Arc::new(Mutex::new(None));
        let (keeps, file, starts) = (handle.clone(), pending.clone(), started.clone());
        let (contents, backups, of) = (
            world.ctx.contents.clone(),
            world.backups.clone(),
            id.clone(),
        );
        let runtime = tokio::runtime::Handle::current();
        let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
            let start = runtime.block_on(contents.apply(&backups, &of));
            *starts.lock().unwrap() = Some(start.map(drop));
            *keeps.lock().unwrap() = Some(held(&file));
        });
        *world.hook.lock().unwrap() = Some(hook);
        let two = simple(&world, "2.0.0", &[]).await;
        let done = world.update(&id, &two).await;

        assert!(
            matches!(&done, Err(Error::PackUnsettled(of)) if *of == id),
            "{done:?}"
        );
        let started = started.lock().unwrap().take().unwrap();
        assert!(started.is_err(), "{started:?}");
        assert_eq!(read(&dir, "mods/a-2.jar"), "a 2");
        let length = std::fs::metadata(&pending).unwrap().len();
        let unsettled = |refused: &dyn std::fmt::Debug, is_it: bool| {
            assert!(is_it, "{refused:?}");
            // All notes are as they were.
            assert_eq!(std::fs::metadata(&pending).unwrap().len(), length);
            assert!(!notes.join(format!("{id}.json")).exists());
            assert_eq!(read(&dir, "mods/a-2.jar"), "a 2");
        };
        // A start, a change, an update, the way back and a backup that is
        // put back: none goes on.
        let refused = world.ctx.contents.apply(&world.backups, &id).await;
        unsettled(&refused, matches!(refused, Err(Error::PackUnsettled(_))));
        let cancel = tokio_util::sync::CancellationToken::new();
        let on: mcsm_core::content::OnBytes = Arc::new(|_, _| {});
        let contents = &world.ctx.contents;
        let refused = contents
            .change(&world.backups, &id, Vec::new(), on, cancel)
            .await;
        unsettled(&refused, matches!(refused, Err(Error::PackUnsettled(_))));
        let three = simple(&world, "3.0.0", &[]).await;
        let refused = world.update(&id, &three).await;
        unsettled(&refused, matches!(refused, Err(Error::PackUnsettled(_))));
        let all = world.backups.overview(&id).await.unwrap().manual.backups;
        let before = all.iter().find(|one| one.cause == Cause::BeforePack);
        let before = before.unwrap();
        let undo = PackUndo {
            name: "Cobble".to_string(),
            number: Some("1.0.0".to_string()),
            backup: before.id.clone(),
            at: before.at,
            reachable: true,
        };
        let refused = world.backups.undo_pack(&id, &undo, true).await;
        unsettled(&refused, matches!(refused, Err(Error::PackUnsettled(_))));
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &earlier, What::Whole, true);
        let refused = put_back.await;
        unsettled(&refused, matches!(refused, Err(Error::PackUnsettled(_))));

        // Once it can be read, the next start notes it: nothing was lost.
        *handle.lock().unwrap() = None;
        world.ctx.contents.apply(&world.backups, &id).await.unwrap();
        assert_eq!(world.noted(&id)["number"], "2.0.0");
        assert!(world.backups.undo_of_pack(&id).is_some());
    }

    /// The file of a whole backup of the app of the test.
    fn backup_file(world: &World, backup: &str) -> PathBuf {
        let mut left = vec![world.root.clone()];
        while let Some(folder) = left.pop() {
            for entry in std::fs::read_dir(&folder).unwrap().flatten() {
                match entry.file_type().unwrap().is_dir() {
                    true => left.push(entry.path()),
                    false if entry.file_name() == backup => return entry.path(),
                    false => {}
                }
            }
        }
        panic!("the backup is not there");
    }

    /// What a whole backup holds of what the app noted of the contents.
    fn said_in(world: &World, backup: &str) -> Option<Value> {
        let file = std::fs::File::open(backup_file(world, backup)).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut entry = zip.by_name(".oli-contents.json").ok()?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut bytes).unwrap();
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    /// Writes a whole backup anew, with `said` as what it holds of what was
    /// noted, or without that.
    fn says(world: &World, backup: &str, said: Option<&[u8]>) {
        let file = backup_file(world, backup);
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&file).unwrap()).unwrap();
        let mut anew = ZipWriter::new(Cursor::new(Vec::new()));
        for number in 0..zip.len() {
            let entry = zip.by_index_raw(number).unwrap();
            if entry.name().unwrap() != ".oli-contents.json" {
                anew.raw_copy_file(entry).unwrap();
            }
        }
        if let Some(said) = said {
            let options = SimpleFileOptions::default();
            anew.start_file(".oli-contents.json", options).unwrap();
            anew.write_all(said).unwrap();
        }
        anew.set_raw_comment(zip.comment().into()).unwrap();
        let bytes = anew.finish().unwrap().into_inner();
        drop(zip);
        std::fs::write(&file, bytes).unwrap();
    }

    #[tokio::test]
    async fn a_whole_backup_brings_back_what_was_noted_of_the_contents_then() {
        let world = World::new().await;
        let one = simple(&world, "1.0.0", &[]).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let (id, dir) = world.make(&one).await;
        let with_one = files_in(&dir, &["mods", "config"]);
        // Nothing of that name is ever in the folder.
        let mine = || assert!(!dir.join(".oli-contents.json").exists());
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        mine();
        // What is noted goes with the backup, inside it, and nothing is
        // kept beside.
        let said = said_in(&world, &earlier).unwrap();
        assert_eq!(said["server"], id);
        assert_eq!(said["record"]["pack"]["number"], "1.0.0");
        world.update(&id, &two).await.unwrap();
        mine();
        assert!(!world.paths.state.join("content").join(&id).exists());
        let with_two = files_in(&dir, &["mods", "config"]);

        // A backup from before the update, which is not the one of its way
        // back.
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &earlier, What::Whole, true);
        put_back.await.unwrap();
        assert_eq!(files_in(&dir, &["mods", "config"]), with_one);
        mine();
        assert_eq!(world.noted(&id)["number"], "1.0.0");
        assert_eq!(
            world.noted(&id)["files"]["mods/a-1.jar"],
            sha512(b"a 1").hex()
        );
        assert!(world.backups.undo_of_pack(&id).is_none());
        let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        assert!(listed.iter().all(|item| item.in_pack), "{listed:?}");
        // Nor does a start of the app look at it.
        world.backups.recover_naming();
        mine();
        assert_eq!(world.noted(&id)["number"], "1.0.0");
        // The update is as the first time.
        let changed = world.update(&id, &two).await.unwrap();
        assert_eq!(changed, PackChanged::default());
        assert_eq!(files_in(&dir, &["mods", "config"]), with_two);

        // The backup that is made when the update is taken back has the new
        // pack: with it what is noted is of the new one again.
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.backups.undo_pack(&id, &undo, true).await.unwrap();
        assert_eq!(world.noted(&id)["number"], "1.0.0");
        let all = world.backups.overview(&id).await.unwrap().manual.backups;
        let is_newest = |one: &&mcsm_core::backup::BackupInfo| one.cause == Cause::BeforeRestore;
        let newest = all.iter().find(is_newest).unwrap();
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &newest.id, What::Whole, true);
        put_back.await.unwrap();
        assert_eq!(files_in(&dir, &["mods", "config"]), with_two);
        assert_eq!(world.noted(&id)["number"], "2.0.0");
        assert!(world.backups.undo_of_pack(&id).is_none());
        mine();
    }

    #[tokio::test]
    async fn a_record_that_cannot_be_read_is_not_backed_up_as_an_empty_one() {
        let root = tempfile::tempdir().unwrap();
        let id = {
            let world = World::open(root.path()).await;
            world.make(&simple(&world, "1.0.0", &[]).await).await.0
        };
        // Started anew, nothing of it is in memory.
        let world = World::open(root.path()).await;
        let other = held(&record_file(&world, &id));
        let made = world.backups.manual(&id, "").await.unwrap().info.id;
        drop(other);
        assert_eq!(said_in(&world, &made), None);
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &made, What::Whole, true);
        put_back.await.unwrap();
        assert_eq!(world.noted(&id)["number"], "1.0.0");
    }

    /// The backup that is the way back of the pack, chosen in the list of the backups.
    #[tokio::test]
    async fn a_way_back_that_was_chosen_as_a_backup_has_to_be_that_backup_still() {
        let world = World::new().await;
        let one = simple(&world, "1.0.0", &[]).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let (id, _) = world.make(&one).await;
        world.update(&id, &two).await.unwrap();
        let undo = world.backups.undo_of_pack(&id).unwrap();
        let listed = world.backups.overview(&id).await.unwrap().manual.backups;
        let shown = listed.iter().find(|one| one.id == undo.backup).unwrap();
        let file = backup_file(&world, &undo.backup);
        let written = std::fs::metadata(&file).unwrap().modified().unwrap();
        let writes = |at| {
            let open = std::fs::OpenOptions::new().write(true).open(&file);
            open.unwrap().set_modified(at).unwrap();
        };
        let put_back = || {
            let backups = &world.backups;
            backups.restore(&id, Tab::Manual, shown, What::Whole, true)
        };

        writes(written + Duration::from_secs(1));
        let refused = put_back().await;
        assert!(
            matches!(&refused, Err(Error::UnknownBackup(of)) if *of == undo.backup),
            "{refused:?}"
        );
        assert_eq!(world.noted(&id)["number"], "2.0.0");

        writes(written);
        put_back().await.unwrap();
        assert_eq!(world.noted(&id)["number"], "1.0.0");
    }

    #[tokio::test]
    async fn what_the_user_has_under_that_name_is_backed_up_and_put_back_as_any_other() {
        let world = World::new().await;
        let one = simple(&world, "1.0.0", &[]).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let (id, dir) = world.make(&one).await;
        write(&dir, ".oli-contents.json", b"mine");
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        // Theirs is in the backup, and nothing of what is noted.
        let file = std::fs::File::open(backup_file(&world, &earlier)).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut held = String::new();
        let mut entry = zip.by_name(".oli-contents.json").unwrap();
        std::io::Read::read_to_string(&mut entry, &mut held).unwrap();
        assert_eq!(held, "mine");
        drop(entry);
        drop(zip);

        write(&dir, ".oli-contents.json", b"changed since");
        world.update(&id, &two).await.unwrap();
        assert_eq!(read(&dir, ".oli-contents.json"), "changed since");
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &earlier, What::Whole, true);
        put_back.await.unwrap();
        // It comes back as any file does, and the backup said nothing of
        // the contents: the pack is still told as the newer one.
        assert_eq!(read(&dir, ".oli-contents.json"), "mine");
        assert_eq!(world.noted(&id)["number"], "2.0.0");
        assert!(world.backups.undo_of_pack(&id).is_none());
    }

    #[tokio::test]
    async fn what_came_of_a_backup_is_not_guessed_while_it_cannot_be_read() {
        for came in [true, false] {
            let world = World::new().await;
            let one = simple(&world, "1.0.0", &[]).await;
            let two = simple(&world, "2.0.0", &[]).await;
            let (id, _) = world.make(&one).await;
            let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
            world.update(&id, &two).await.unwrap();
            // The backup comes, and what it said cannot be noted yet.
            let handle = Arc::new(Mutex::new(None));
            let (keeps, file) = (handle.clone(), record_file(&world, &id));
            let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
                *keeps.lock().unwrap() = Some(held(&file));
            });
            *world.hook.lock().unwrap() = Some(hook);
            let put_back = world
                .backups
                .restore(&id, Tab::Manual, &earlier, What::Whole, true);
            let done = put_back.await;
            assert!(matches!(done, Err(Error::PackUnsettled(_))), "{done:?}");
            // What came of it is written down: as it was, or as of one that
            // was taken back. Something has that open.
            let outcome = world
                .paths
                .state
                .join("restoring")
                .join(format!("{id}.core"));
            let said = std::fs::read_to_string(&outcome).unwrap();
            assert!(said.ends_with(" came"), "{said}");
            if !came {
                std::fs::write(&outcome, said.replace(" came", " back")).unwrap();
            }
            let note = world.paths.state.join("content");
            let note = note.join(format!("{id}.restored.json"));
            let busy = held(&outcome);
            *handle.lock().unwrap() = None;

            let start = || world.ctx.contents.apply(&world.backups, &id);
            let refused = start().await;
            assert!(
                matches!(refused, Err(Error::PackUnsettled(_))),
                "{came}: {refused:?}"
            );
            assert!(note.exists(), "{came}");
            assert_eq!(world.noted(&id)["number"], "2.0.0", "{came}");
            // Once it can be read, it is as it says.
            drop(busy);
            start().await.unwrap();
            assert!(!note.exists(), "{came}");
            let number = if came { "1.0.0" } else { "2.0.0" };
            assert_eq!(world.noted(&id)["number"], number, "{came}");
            assert_eq!(world.backups.undo_of_pack(&id).is_some(), !came, "{came}");
        }
    }

    #[tokio::test]
    async fn a_record_that_cannot_be_read_just_now_is_not_taken_for_an_empty_one() {
        let world = World::new().await;
        let one = simple(&world, "1.0.0", &[]).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let (id, _) = world.make(&one).await;
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        says(&world, &earlier, None);
        world.update(&id, &two).await.unwrap();
        let handle = Arc::new(Mutex::new(None));
        let (keeps, file) = (handle.clone(), record_file(&world, &id));
        let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
            *keeps.lock().unwrap() = Some(held(&file));
        });
        *world.hook.lock().unwrap() = Some(hook);
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &earlier, What::Whole, true);
        let done = put_back.await;
        assert!(matches!(done, Err(Error::PackUnsettled(_))), "{done:?}");

        // The app is started anew while the record is still held: it knows
        // nothing of it, and does not take that for nothing.
        let anew = World::open(&world.root).await;
        let start = || anew.ctx.contents.apply(&anew.backups, &id);
        let refused = start().await;
        assert!(
            matches!(refused, Err(Error::PackUnsettled(_))),
            "{refused:?}"
        );
        // Nor does a look at the kept files meanwhile make it nothing.
        assert_eq!(kept_settings(&anew.ctx, &id), [""; 0]);
        let refused = start().await;
        assert!(
            matches!(refused, Err(Error::PackUnsettled(_))),
            "{refused:?}"
        );
        *handle.lock().unwrap() = None;
        start().await.unwrap();
        assert_eq!(anew.noted(&id)["number"], "2.0.0");
    }

    #[tokio::test]
    async fn a_backup_of_the_pack_that_is_there_takes_the_way_back_of_its_update_too() {
        let world = World::new().await;
        let one = simple(&world, "1.0.0", &[]).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let (id, _) = world.make(&one).await;
        world.update(&id, &two).await.unwrap();
        assert!(world.backups.undo_of_pack(&id).is_some());
        let later = world.backups.manual(&id, "").await.unwrap().info.id;

        // What it says is what is noted already. The folder is of another
        // moment all the same, and the way back of the update is not its.
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &later, What::Whole, true);
        put_back.await.unwrap();
        assert_eq!(world.noted(&id)["number"], "2.0.0");
        assert!(world.backups.undo_of_pack(&id).is_none());
    }

    #[tokio::test]
    async fn what_a_backup_said_of_the_contents_is_noted_however_often_it_takes() {
        let world = World::new().await;
        let one = simple(&world, "1.0.0", &[]).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let (id, dir) = world.make(&one).await;
        let with_one = files_in(&dir, &["mods", "config"]);
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        world.update(&id, &two).await.unwrap();
        let undo = world.backups.undo_of_pack(&id).unwrap();

        // From when the files of the backup move, the record cannot be
        // written.
        let handle = Arc::new(Mutex::new(None));
        let (keeps, file) = (handle.clone(), record_file(&world, &id));
        let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
            *keeps.lock().unwrap() = Some(held(&file));
        });
        *world.hook.lock().unwrap() = Some(hook);
        let put_back = async |backup: &str| {
            let put_back = world
                .backups
                .restore(&id, Tab::Manual, backup, What::Whole, true);
            put_back.await
        };
        // The backup is back, and that it is not noted is told.
        let done = put_back(&earlier).await;
        let is_unsettled =
            |done: &Result<()>| matches!(done, Err(Error::PackUnsettled(of)) if *of == id);
        assert!(is_unsettled(&done), "{done:?}");
        assert_eq!(files_in(&dir, &["mods", "config"]), with_one);

        // Until it is: no start, no change, no update, no way back and no
        // other backup. A look takes nothing away.
        let refused = world.ctx.contents.apply(&world.backups, &id).await;
        assert!(is_unsettled(&refused.map(drop)));
        let cancel = tokio_util::sync::CancellationToken::new();
        let on: mcsm_core::content::OnBytes = Arc::new(|_, _| {});
        let contents = &world.ctx.contents;
        let refused = contents
            .change(&world.backups, &id, Vec::new(), on, cancel)
            .await;
        assert!(is_unsettled(&refused.map(drop)));
        let three = simple(&world, "3.0.0", &[]).await;
        assert!(is_unsettled(&world.update(&id, &three).await.map(drop)));
        let refused = world.backups.undo_pack(&id, &undo, true).await;
        assert!(is_unsettled(&refused), "{refused:?}");
        assert!(is_unsettled(&put_back(&earlier).await));
        // Nor is a way back offered meanwhile.
        assert!(world.backups.undo_of_pack(&id).is_none());
        contents.list(&id, Kind::Mod).await.unwrap();
        // A backup by hand holds nothing of what is noted, which is of
        // other files.
        let by_hand = world.backups.manual(&id, "").await.unwrap().info.id;
        assert_eq!(said_in(&world, &by_hand), None);

        // Once it can be written, it is noted before a way back is chosen:
        // the one of the update is none of this folder's.
        *handle.lock().unwrap() = None;
        let refused = world.backups.undo_pack(&id, &undo, true).await;
        assert!(
            matches!(&refused, Err(Error::Changing(of)) if *of == id),
            "{refused:?}"
        );
        assert_eq!(files_in(&dir, &["mods", "config"]), with_one);
        assert_eq!(world.noted(&id)["number"], "1.0.0");
        assert!(world.backups.undo_of_pack(&id).is_none());
        world.ctx.contents.apply(&world.backups, &id).await.unwrap();
    }

    #[tokio::test]
    async fn what_a_backup_says_of_the_contents_is_checked_before_it_is_noted() {
        let world = World::new().await;
        let one = simple(&world, "1.0.0", &[]).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let (id, _) = world.make(&one).await;
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        world.update(&id, &two).await.unwrap();
        let said = said_in(&world, &earlier).unwrap();
        let put_back = async || {
            let put_back = world
                .backups
                .restore(&id, Tab::Manual, &earlier, What::Whole, true);
            put_back.await.unwrap();
        };

        // Of another server, of another version of the app, with files that
        // are in no server folder or are the app's own, or nothing that can
        // be read: it says nothing, and what is there counts as the pack's
        // only as far as the pack that is noted has it so.
        let mut bad = vec![said.clone(); 5];
        bad[0]["server"] = json!("another");
        bad[1]["record"]["schema"] = json!(2);
        bad[2]["record"]["pack"]["files"]["../out.jar"] = json!(sha512(b"out").hex());
        bad[3]["record"]["pack"]["files"]["server.json"] = json!(sha512(b"own").hex());
        bad[4]["record"]["pack"]["projects"]["mods/none.jar"] = json!("none");
        let mut bad: Vec<String> = bad
            .into_iter()
            .map(|mut bad| {
                bad["record"]["pack"]["number"] = json!("9.9.9");
                bad.to_string()
            })
            .collect();
        // One that does not say which record it is, is none.
        bad.push(json!({ "schema": 1, "server": id, "record": {} }).to_string());
        bad.push("{".to_string());
        for bad in bad {
            says(&world, &earlier, Some(bad.as_bytes()));
            put_back().await;
            assert_eq!(world.noted(&id)["number"], "2.0.0", "{bad}");
            assert!(world.backups.undo_of_pack(&id).is_none());
        }

        // As the app wrote it, it is what is noted from then on.
        says(&world, &earlier, Some(said.to_string().as_bytes()));
        put_back().await;
        assert_eq!(world.noted(&id)["number"], "1.0.0");
    }

    #[tokio::test]
    async fn after_a_backup_without_what_was_noted_what_is_there_is_the_users() {
        let world = World::new().await;
        // A mod that says which one it is, as mods do.
        let pack = async |number: &str| {
            let n = number.split('.').next().unwrap();
            let a_mod = fabric_mod("a", n);
            let a_mod = world.hosted(&format!("mods/a-{n}.jar"), &a_mod).await;
            let config = format!("of {n}");
            let inside: [(&str, &[u8]); 2] = [
                ("overrides/config/a.toml", config.as_bytes()),
                ("overrides/config/same.toml", b"same"),
            ];
            mrpack(&index_of(number, vec![a_mod]), &inside)
        };
        let (one, two) = (pack("1.0.0").await, pack("2.0.0").await);
        let (id, dir) = world.make(&one).await;
        // As a backup that holds nothing of what was noted.
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        says(&world, &earlier, None);
        world.update(&id, &two).await.unwrap();

        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &earlier, What::Whole, true);
        put_back.await.unwrap();

        // The pack is still told as the newer one, but only what is there as
        // that pack has it is the pack's.
        let noted = world.noted(&id);
        assert_eq!(noted["number"], "2.0.0");
        let claimed: Vec<&String> = noted["files"].as_object().unwrap().keys().collect();
        assert_eq!(claimed, ["config/same.toml"]);
        assert!(world.backups.undo_of_pack(&id).is_none());
        let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        assert!(listed.iter().all(|item| !item.in_pack), "{listed:?}");

        // The update again loses nothing: what differs is kept and named.
        let changed = world.update(&id, &two).await.unwrap();
        assert_eq!(changed.settings_kept, ["config/a.toml"]);
        assert_eq!(changed.mods_kept, ["mods/a-1.jar"]);
        assert_eq!(read(&dir, "config/a.toml"), "of 2");
        assert_eq!(places(&files_in(&dir, &["mods"])), ["mods/a-2.jar"]);
        let mine = kept_of(&dir);
        assert_eq!(read(&mine, "2.0.0/config/a.toml"), "of 1");
        let kept = std::fs::read(mine.join("2.0.0/mods/a-1.jar")).unwrap();
        assert_eq!(kept, fabric_mod("a", "1"));
    }

    #[tokio::test]
    async fn only_the_folder_that_is_noted_is_where_files_are_kept() {
        let world = World::new().await;
        let pack = |number: &str, a: &'static [u8]| {
            mrpack(
                &index_of(number, Vec::new()),
                &[("overrides/config/a.toml", a)],
            )
        };
        let (id, dir) = world.make(&pack("1.0.0", b"of 1")).await;
        // Folders of the user's of those names, one of them a world:
        // nothing of them is listed as kept, and what an update keeps goes
        // into one that is free.
        write(&dir, "kept-files/level.dat", b"level");
        write(&dir, "kept-files-2/notes.txt", b"my notes");
        assert_eq!(kept_settings(&world.ctx, &id), [""; 0]);
        write(&dir, "config/a.toml", b"mine");
        let changed = world.update(&id, &pack("2.0.0", b"of 2")).await.unwrap();
        assert_eq!(changed.settings_kept, ["config/a.toml"]);
        assert_eq!(read(&dir, "kept-files-3/1.0.0/config/a.toml"), "mine");
        assert_eq!(kept_settings(&world.ctx, &id), ["1.0.0/config/a.toml"]);
        let kept = read_kept(&world.ctx, &id, "1.0.0/config/a.toml").unwrap();
        assert_eq!(kept.text, "mine");
        let theirs = files_in(&dir, &["kept-files", "kept-files-2"]);
        assert_eq!(
            places(&theirs),
            ["kept-files-2/notes.txt", "kept-files/level.dat"]
        );

        // It stays that folder when the others are gone, and the next
        // update keeps there again.
        std::fs::remove_dir_all(dir.join("kept-files")).unwrap();
        assert_eq!(kept_settings(&world.ctx, &id), ["1.0.0/config/a.toml"]);
        write(&dir, "config/a.toml", b"mine again");
        let changed = world.update(&id, &pack("3.0.0", b"of 3")).await.unwrap();
        assert_eq!(changed.settings_kept, ["config/a.toml"]);
        assert_eq!(read(&dir, "kept-files-3/2.0.0/config/a.toml"), "mine again");
        assert!(!dir.join("kept-files").exists());

        // Of a folder that is another server's by now nothing is listed,
        // and nothing is sent away.
        let config = std::fs::read(dir.join("server.json")).unwrap();
        let mut config: Value = serde_json::from_slice(&config).unwrap();
        config["id"] = json!("another");
        std::fs::write(dir.join("server.json"), config.to_string()).unwrap();
        assert_eq!(kept_settings(&world.ctx, &id), [""; 0]);
        let refused = forget_kept_settings(&world.ctx, &id, &[]);
        assert!(matches!(refused, Err(Error::OtherServer(_))), "{refused:?}");
        assert_eq!(read(&dir, "kept-files-3/1.0.0/config/a.toml"), "mine");
    }

    /// A pack whose one file of settings says `a`.
    fn pack_with(number: &str, a: &'static [u8]) -> Vec<u8> {
        mrpack(
            &index_of(number, Vec::new()),
            &[("overrides/config/a.toml", a)],
        )
    }

    /// What the record of the contents notes as the folder of kept files.
    fn noted_folder(world: &World, id: &str) -> Value {
        let record = std::fs::read(record_file(world, id)).unwrap();
        let record: Value = serde_json::from_slice(&record).unwrap();
        record["kept_dir"].clone()
    }

    #[tokio::test]
    async fn kept_files_that_were_let_go_of_are_noted_no_longer() {
        let world = World::new().await;
        let (id, dir) = world.make(&pack_with("1.0.0", b"of 1")).await;
        write(&dir, "config/a.toml", b"mine");
        world
            .update(&id, &pack_with("2.0.0", b"of 2"))
            .await
            .unwrap();
        assert_eq!(kept_settings(&world.ctx, &id), ["1.0.0/config/a.toml"]);
        assert_eq!(noted_folder(&world, &id), "kept-files");

        // The folder is gone by the time it is let go of, and that it is
        // noted no longer cannot be written: that is told, and the next
        // try takes the note away.
        std::fs::remove_dir_all(dir.join("kept-files")).unwrap();
        let busy = held(&record_file(&world, &id));
        let refused = forget_kept_settings(&world.ctx, &id, &[]);
        assert!(refused.is_err(), "{refused:?}");
        drop(busy);
        assert_eq!(noted_folder(&world, &id), "kept-files");
        forget_kept_settings(&world.ctx, &id, &[]).unwrap();
        assert_eq!(noted_folder(&world, &id), Value::Null);

        // A folder that the user makes under that name later is theirs:
        // not listed, not sent away, and an update keeps beside it.
        write(&dir, "kept-files/theirs.txt", b"theirs");
        assert_eq!(kept_settings(&world.ctx, &id), [""; 0]);
        forget_kept_settings(&world.ctx, &id, &[]).unwrap();
        write(&dir, "config/a.toml", b"mine again");
        world
            .update(&id, &pack_with("3.0.0", b"of 3"))
            .await
            .unwrap();
        assert_eq!(read(&dir, "kept-files-2/2.0.0/config/a.toml"), "mine again");
        assert_eq!(
            places(&files_in(&dir, &["kept-files"])),
            ["kept-files/theirs.txt"]
        );
    }

    #[tokio::test]
    async fn a_backup_that_says_nothing_of_the_contents_brings_no_folder_of_kept_files() {
        let world = World::new().await;
        let (id, dir) = world.make(&pack_with("1.0.0", b"of 1")).await;
        // A folder of the user's of that name is in the backup, which holds
        // nothing of what was noted.
        write(&dir, "kept-files/theirs.txt", b"theirs");
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        says(&world, &earlier, None);
        std::fs::remove_dir_all(dir.join("kept-files")).unwrap();
        write(&dir, "config/a.toml", b"mine");
        world
            .update(&id, &pack_with("2.0.0", b"of 2"))
            .await
            .unwrap();
        assert_eq!(noted_folder(&world, &id), "kept-files");

        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &earlier, What::Whole, true);
        put_back.await.unwrap();
        // The folder that came is not the one that was noted of another
        // moment.
        assert_eq!(read(&dir, "kept-files/theirs.txt"), "theirs");
        assert_eq!(noted_folder(&world, &id), Value::Null);
        assert_eq!(kept_settings(&world.ctx, &id), [""; 0]);
    }

    #[tokio::test]
    async fn what_is_kept_is_listed_again_once_the_record_can_be_read() {
        let world = World::new().await;
        let (id, dir) = world.make(&pack_with("1.0.0", b"of 1")).await;
        write(&dir, "config/a.toml", b"mine");
        world
            .update(&id, &pack_with("2.0.0", b"of 2"))
            .await
            .unwrap();

        // An app that is started while something has the record open.
        let busy = held(&record_file(&world, &id));
        let anew = World::open(&world.root).await;
        assert_eq!(kept_settings(&anew.ctx, &id), [""; 0]);
        assert!(pack_about(&anew.ctx, &id).is_none());
        drop(busy);
        assert_eq!(kept_settings(&anew.ctx, &id), ["1.0.0/config/a.toml"]);
        assert_eq!(pack_about(&anew.ctx, &id).unwrap().number.unwrap(), "2.0.0");
        anew.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        assert_eq!(anew.noted(&id)["number"], "2.0.0");
        assert_eq!(noted_folder(&anew, &id), "kept-files");
    }

    #[tokio::test]
    async fn a_link_under_the_name_of_what_is_noted_is_the_users() {
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let elsewhere = world.root.join("elsewhere");
        write(&elsewhere, "inside.txt", b"theirs");
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join(".oli-contents.json"))
            .arg(&elsewhere)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");

        let backup = world.backups.manual(&id, "").await.unwrap().info.id;
        // Nothing goes in under that name: not ours, and not what the link
        // leads to.
        let file = std::fs::File::open(backup_file(&world, &backup)).unwrap();
        let zip = zip::ZipArchive::new(file).unwrap();
        let names: Vec<String> = zip
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        let of_it = |name: &String| name.to_lowercase().starts_with(".oli-contents.json");
        assert_eq!(names.into_iter().filter(of_it).count(), 0);
        std::fs::remove_dir(dir.join(".oli-contents.json")).unwrap();
    }

    /// Nothing of this reaches the Recycle Bin: each time it is asked, the
    /// list it is asked with is not that of the folder.
    #[tokio::test]
    async fn kept_files_are_not_let_go_unasked_nor_while_an_update_is_laid() {
        let world = World::new().await;
        let (id, dir) = world.make(&pack_with("1.0.0", b"of 1")).await;
        write(&dir, "config/a.toml", b"mine");
        world
            .update(&id, &pack_with("2.0.0", b"of 2"))
            .await
            .unwrap();
        let asked = kept_settings(&world.ctx, &id);

        // Another came since the question.
        write(&dir, "kept-files/0.9/config/b.toml", b"mine too");
        let refused = forget_kept_settings(&world.ctx, &id, &asked);
        assert!(matches!(refused, Err(Error::Changed { .. })), "{refused:?}");
        let both = ["0.9/config/b.toml", "1.0.0/config/a.toml"];
        assert_eq!(kept_settings(&world.ctx, &id), both);

        // While an update is laid, whatever was asked.
        let during = Arc::new(Mutex::new(None));
        {
            let (ctx, id, during) = (world.ctx.clone(), id.clone(), during.clone());
            let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
                *during.lock().unwrap() = Some(forget_kept_settings(&ctx, &id, &[]));
            });
            *world.hook.lock().unwrap() = Some(hook);
        }
        let newer = pack_with("3.0.0", b"of 3");
        world.update(&id, &newer).await.unwrap();
        let during = during.lock().unwrap().take().expect("it was laid");
        assert!(
            matches!(
                during,
                Err(Error::Changing(_) | Error::RestoreUnfinished(_))
            ),
            "{during:?}"
        );
        assert_eq!(kept_settings(&world.ctx, &id), both);
    }

    #[tokio::test]
    async fn a_server_that_is_forgotten_leaves_what_is_not_the_apps_beside_what_it_kept() {
        let world = World::new().await;
        let (id, _) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let folder = world.paths.state.join("content").join(&id);
        // What the app keeps there is named by its hash.
        let kept = format!("old/{}", sha512(b"kept by the app").hex());
        write(&folder, &kept, b"kept by the app");
        write(&folder, "old/mine.txt", b"mine");
        write(&folder, "old/more/mine.txt", b"mine");
        write(&folder, "mine.txt", b"mine");

        world.ctx.contents.forget(&id);
        assert!(!folder.join(&kept).exists());
        assert_eq!(read(&folder, "old/mine.txt"), "mine");
        assert_eq!(read(&folder, "old/more/mine.txt"), "mine");
        assert_eq!(read(&folder, "mine.txt"), "mine");

        // Without those the folders go too.
        std::fs::remove_dir_all(folder.join("old/more")).unwrap();
        std::fs::remove_file(folder.join("old/mine.txt")).unwrap();
        std::fs::remove_file(folder.join("mine.txt")).unwrap();
        write(&folder, &kept, b"kept by the app");
        world.ctx.contents.forget(&id);
        assert!(!folder.exists());
    }

    #[tokio::test]
    async fn a_note_that_nobody_will_read_is_not_dropped_and_holds_all_up() {
        let world = World::new().await;
        let one = simple(&world, "1.0.0", &[]).await;
        let two = simple(&world, "2.0.0", &[]).await;
        let (id, _) = world.make(&one).await;
        world.update(&id, &two).await.unwrap();
        let later = world.backups.manual(&id, "").await.unwrap().info.id;
        let notes = world.paths.state.join("undo");
        let (pending, undo) = (
            notes.join(format!("{id}.next")),
            notes.join(format!("{id}.json")),
        );
        let start = || world.ctx.contents.apply(&world.backups, &id);

        // Nobody will know what it was of: it may be of the modpack, and
        // then it says whose the files are.
        std::fs::write(&pending, "{\"half\":").unwrap();
        for _ in 0..2 {
            let refused = start().await;
            assert!(
                matches!(refused, Err(Error::PackUnsettled(_))),
                "{refused:?}"
            );
            assert!(pending.exists() && undo.exists());
        }
        // Nor do the worlds of a backup go back over it. All of one does:
        // with it comes what is noted.
        let worlds = world
            .backups
            .restore(&id, Tab::Manual, &later, What::World, true);
        let refused = worlds.await;
        assert!(
            matches!(refused, Err(Error::PackUnsettled(_))),
            "{refused:?}"
        );
        assert!(pending.exists() && undo.exists());
        let put_back = world
            .backups
            .restore(&id, Tab::Manual, &later, What::Whole, true);
        put_back.await.unwrap();
        assert!(!pending.exists() && !undo.exists());
        start().await.unwrap();

        // A note that can be read, while the folder is between two: no
        // start goes by what is noted.
        world
            .update(&id, &simple(&world, "3.0.0", &[]).await)
            .await
            .unwrap();
        std::fs::copy(&undo, &pending).unwrap();
        let record = world
            .paths
            .state
            .join("restoring")
            .join(format!("{id}.json"));
        std::fs::write(&record, "{").unwrap();
        let refused = start().await;
        assert!(
            matches!(refused, Err(Error::RestoreUnfinished(_))),
            "{refused:?}"
        );
        assert!(pending.exists());
        std::fs::remove_file(&record).unwrap();
        start().await.unwrap();
        assert!(!pending.exists() && undo.exists());
    }

    /// Holds whoever takes a change of contents back, once it is looked at
    /// what is asked for: armed, reached, open.
    static ASKED: Mutex<(bool, bool, bool)> = Mutex::new((false, false, false));

    fn hold_asked(reached: Moment) {
        if reached != Moment::ContentAsked || !ASKED.lock().unwrap().0 {
            return;
        }
        ASKED.lock().unwrap().1 = true;
        let start = Instant::now();
        while !ASKED.lock().unwrap().2 && start.elapsed() < PATIENCE {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn what_waits_is_not_given_up_for_a_folder_that_was_exchanged_meanwhile() {
        use mcsm_core::content::Edit;
        let world = World::new().await;
        let (id, _) = world.make(&first_pack()).await;
        let earlier = world.backups.manual(&id, "").await.unwrap().info.id;
        world.run(&id).await;
        let mods = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        let change = async |edit: Edit| {
            let cancel = tokio_util::sync::CancellationToken::new();
            let on: mcsm_core::content::OnBytes = Arc::new(|_, _| {});
            let contents = &world.ctx.contents;
            let done = contents.change(&world.backups, &id, vec![edit], on, cancel);
            done.await.unwrap().change
        };
        change(Edit::Off(mods[0].at.clone())).await;
        let second = change(Edit::Off(mods[1].at.clone())).await;
        assert_eq!(world.ctx.contents.waiting(&id), 2);
        let waits = world
            .paths
            .state
            .join("content")
            .join(format!("{id}.next.json"));
        assert!(waits.is_file());

        // It is asked to take the second back, and before that has the
        // contents to itself, a backup is put back.
        moment::watch(hold_asked);
        *ASKED.lock().unwrap() = (true, false, false);
        let (contents, backups, of) = (
            world.ctx.contents.clone(),
            world.backups.clone(),
            id.clone(),
        );
        let taking = tokio::spawn(async move { contents.take_back(&backups, &of, second).await });
        let start = Instant::now();
        while !ASKED.lock().unwrap().1 {
            assert!(start.elapsed() < PATIENCE, "it is not asked");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let leave = Leave {
            may_stop: MayStop::Any,
            gives_up: world.ctx.contents.waiting_as(&id).1,
        };
        let backups = &world.backups;
        let put_back = backups.restore(&id, Tab::Manual, &earlier, What::Whole, leave);
        let put_back = put_back.await;
        let after = std::fs::read(&waits).ok();
        *ASKED.lock().unwrap() = (false, true, true);
        put_back.unwrap();

        // What waited was of other files: nothing is written down as
        // waiting again by what was asked before.
        let told = taking.await.unwrap();
        assert!(
            matches!(&told, Err(Error::Changing(of)) if *of == id),
            "{told:?}"
        );
        assert_eq!((std::fs::read(&waits).ok(), after), (None, None));
    }

    #[tokio::test]
    async fn the_java_of_my_own_is_told_before_a_pack_changes_the_core() {
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        // A Java of the user's own, which is 25.
        let own = fake::java_exe(&world.paths);
        let chosen = JavaChoice::Custom { path: own };
        let choice = chosen.clone();
        let change = world
            .ctx
            .store
            .change(&id, move |config| config.java = choice.clone());
        change.unwrap();

        // A pack for the core there is says nothing.
        let two = world.file("two.mrpack", &simple(&world, "2.0.0", &[]).await);
        let can = world.backups.can_update_pack(&id, &two, None).await;
        let CanUpdate::Yes {
            concerns,
            may_exceed,
        } = can
        else {
            panic!("{can:?}");
        };
        assert_eq!((concerns, may_exceed), (Vec::new(), false));

        // One for another core, which runs with another Java.
        world.java_major.store(21, Ordering::SeqCst);
        let a_mod = world.hosted("mods/a-neo.jar", &neoforge_mod("a")).await;
        let mut index = index_of("3.0.0", vec![a_mod]);
        index["dependencies"] = json!({ "minecraft": "1.21.4", "neoforge": "21.4.1" });
        let three = world.file("three.mrpack", &mrpack(&index, &[]));
        let can = world.backups.can_update_pack(&id, &three, None).await;
        let CanUpdate::Yes { concerns, .. } = can else {
            panic!("{can:?}");
        };
        assert_eq!(concerns, [Concern::ContentStops, Concern::JavaDoesNotFit]);

        // Unless the user was told, nothing is stopped or changed.
        world.run(&id).await;
        let agreed = [Concern::ContentStops];
        let refused = world.backups.update_pack(&id, three.clone(), &agreed, true);
        let refused = refused.await;
        assert!(
            matches!(&refused, Err(Error::Changing(of)) if *of == id),
            "{refused:?}"
        );
        assert!(matches!(world.state(&id), RunState::Running { .. }));
        assert_eq!(before_pack(&world, &id).await, 0);
        assert_eq!(read(&dir, "mods/a-1.jar"), "a 1");

        // The server ends, and Java is the tool again that makes a core.
        world.ends(&id).await;

        let agreed = [Concern::ContentStops, Concern::JavaDoesNotFit];
        let updated = world.backups.update_pack(&id, three, &agreed, true).await;
        updated.unwrap();
        let now = world.config(&id);
        assert_eq!((now.kind, &*now.game), (ServerKind::NeoForge, "1.21.4"));
        // The Java stays the one the user chose.
        assert_eq!(now.java, chosen);
    }

    #[tokio::test]
    async fn a_java_off_the_drives_of_this_pc_is_not_run_before_a_pack_changes_the_core() {
        let world = World::new().await;
        let (id, _dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        // The same file as the Java of the app's, by a way that is not of a
        // drive of this PC.
        let own = fake::java_exe(&world.paths);
        let away = PathBuf::from(format!(r"\\.\{}", own.display()));
        let chosen = JavaChoice::Custom { path: away };
        let change = world
            .ctx
            .store
            .change(&id, move |config| config.java = chosen.clone());
        change.unwrap();
        // The pack is for a core that runs with another Java than it is.
        world.java_major.store(21, Ordering::SeqCst);
        let a_mod = world.hosted("mods/a-neo.jar", &neoforge_mod("a")).await;
        let mut index = index_of("2.0.0", vec![a_mod]);
        index["dependencies"] = json!({ "minecraft": "1.21.4", "neoforge": "21.4.1" });
        let two = world.file("two.mrpack", &mrpack(&index, &[]));

        let can = world.backups.can_update_pack(&id, &two, None).await;

        let CanUpdate::Yes { concerns, .. } = can else {
            panic!("{can:?}");
        };
        assert_eq!(concerns, [Concern::ContentStops]);
    }

    /// A version of a pack as Modrinth lists it, with its file where the test
    /// serves it, and how Modrinth tells it.
    async fn listed_version(
        world: &World,
        (id, project, loader, day): (&str, &str, &str, u32),
        pack: &[u8],
    ) -> (Version, Value) {
        let Source::Modrinth { mut version, .. } = version_of(world, id, pack).await else {
            unreachable!();
        };
        version.project = project.to_string();
        version.loaders = vec![loader.to_string()];
        version.games = vec!["1.21.1".to_string()];
        version.published = SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(day) * 86_400);
        let file = &version.files[0];
        let told = json!({
            "id": version.id,
            "project_id": version.project,
            "version_number": version.number,
            "version_type": "release",
            "date_published": format!("1970-01-0{}T00:00:00Z", day + 1),
            "game_versions": version.games,
            "loaders": version.loaders,
            "dependencies": [],
            "files": [{
                "url": file.url,
                "filename": file.name,
                "hashes": { "sha512": file.sha512.hex(), "sha1": "0" },
                "size": file.size,
                "primary": true,
            }],
        });
        (version, told)
    }

    #[tokio::test]
    async fn a_newer_pack_is_one_of_its_project_for_the_very_loader_of_the_server() {
        let world = World::new().await;
        let pack = |number: &str, loader: &str| {
            let mut index = index_of(number, Vec::new());
            index["dependencies"] = json!({ "minecraft": "1.21.1", loader: "0.26.0" });
            mrpack(&index, &[])
        };
        let quilt = pack("1.0.0", "quilt-loader");
        let (one, told_one) = listed_version(&world, ("ONE", "PROJECT", "quilt", 1), &quilt).await;
        // Newer ones: for Fabric, which Quilt loads the mods of, and of
        // another project.
        let fabric = pack("2.0.0", "fabric-loader");
        let (_, for_fabric) =
            listed_version(&world, ("TWO", "PROJECT", "fabric", 2), &fabric).await;
        let other = pack("3.0.0", "quilt-loader");
        let (_, of_another) = listed_version(&world, ("THREE", "OTHER", "quilt", 3), &other).await;
        let all = json!([of_another, for_fabric, told_one]);
        let source = Source::Modrinth {
            project: "PROJECT".to_string(),
            version: one,
        };
        let (id, _) = world.make_of(source).await;
        assert_eq!(world.config(&id).kind, ServerKind::Quilt);
        {
            let _listing = Mock::given(method("GET"))
                .and(path("/v2/project/PROJECT/version"))
                .respond_with(ResponseTemplate::new(200).set_body_json(all.clone()))
                .mount_as_scoped(&world.server)
                .await;
            assert_eq!(world.backups.newer_pack(&id).await.unwrap(), None);
        }

        // One for Quilt is offered.
        let newest = pack("4.0.0", "quilt-loader");
        let (_, for_quilt) = listed_version(&world, ("FOUR", "PROJECT", "quilt", 4), &newest).await;
        let mut all = all.as_array().unwrap().clone();
        all.insert(0, for_quilt);
        let response = ResponseTemplate::new(200).set_body_json(all);
        world.serve("/v2/project/PROJECT/version", response).await;
        let newer = world.backups.newer_pack(&id).await.unwrap();
        assert_eq!(newer.expect("there is one").id, "FOUR");
    }

    #[tokio::test]
    async fn the_room_for_what_is_kept_is_in_the_one_sum_of_its_drive() {
        let world = World::new().await;
        let (id, dir) = world.make(&simple(&world, "1.0.0", &[]).await).await;
        let two = simple(&world, "2.0.0", &[]).await;
        // What an update says it needs, on a drive that has room to have
        // the pack and none to exchange it.
        let need = async || {
            *world.free.lock().unwrap() = Some((256 << 20) + 50_000);
            let refused = world.update(&id, &two).await;
            *world.free.lock().unwrap() = None;
            assert_eq!(before_pack(&world, &id).await, 0);
            match refused {
                Err(Error::NoRoom { need, .. }) => need,
                other => panic!("{other:?}"),
            }
        };
        const SIZE: u64 = 200_000;
        let large = vec![7u8; SIZE as usize];
        write(&dir, "plugins/filler.txt", &large);
        let before = need().await;

        // A mod of the user's own may be kept: once more in the folder.
        write(&dir, "mods/mine.jar", &large);
        let with_mine = need().await;
        assert!(with_mine - before >= 2 * SIZE, "{before} {with_mine}");

        // The same of a jar of the pack that the user put another in the
        // place of: by what it holds it is not the pack's.
        std::fs::remove_file(dir.join("mods/mine.jar")).unwrap();
        write(&dir, "mods/a-1.jar", &large);
        let with_changed = need().await;
        assert!(
            with_changed - before >= 2 * SIZE - 3,
            "{before} {with_changed}"
        );
        assert_eq!(std::fs::read(dir.join("mods/a-1.jar")).unwrap(), large);
    }

    #[tokio::test]
    async fn a_pack_for_another_loader_or_project_than_was_chosen_is_refused() {
        let world = World::new().await;
        let inside: [(&str, &[u8]); 1] = [("overrides/mods/a.jar", b"a")];
        let one = mrpack(&index_of("1.0.0", Vec::new()), &inside);
        let (first, _) = listed_version(&world, ("ONE", "PROJECT", "fabric", 1), &one).await;
        let source = |version: &Version| Source::Modrinth {
            project: "PROJECT".to_string(),
            version: version.clone(),
        };
        let (id, _) = world.make_of(source(&first)).await;
        assert_eq!(world.config(&id).kind, ServerKind::Fabric);

        // A version that is listed for the mod loader of the server, and
        // whose file is for another: it is not what was chosen, whatever the
        // user agreed to.
        let mut index = index_of("2.0.0", Vec::new());
        index["dependencies"] = json!({ "minecraft": "1.21.4", "neoforge": "21.4.1" });
        let neo = mrpack(&index, &inside);
        let (listed, _) = listed_version(&world, ("TWO", "PROJECT", "fabric", 2), &neo).await;
        let all = [
            Concern::ContentStops,
            Concern::OlderVersion,
            Concern::JavaDoesNotFit,
        ];
        let update = async |version: &Version, agreed: &[Concern]| {
            let to = source(version);
            world.backups.update_pack(&id, to, agreed, true).await
        };
        let refused = update(&listed, &all).await;
        assert!(matches!(refused, Err(Error::PackOfAnother)), "{refused:?}");
        let can = world
            .backups
            .can_update_pack(&id, &source(&listed), None)
            .await;
        assert!(
            matches!(can, CanUpdate::No(Error::PackOfAnother)),
            "{can:?}"
        );

        // One that is listed for both is for another than the server has:
        // the user is told, and nothing is done unless they agreed.
        let mut both = listed.clone();
        both.loaders = vec!["fabric".to_string(), "neoforge".to_string()];
        both.games = vec!["1.21.4".to_string()];
        let can = world
            .backups
            .can_update_pack(&id, &source(&both), None)
            .await;
        let CanUpdate::Yes { concerns, .. } = can else {
            panic!("{can:?}");
        };
        assert_eq!(concerns, [Concern::ContentStops]);
        let refused = update(&both, &[]).await;
        assert!(matches!(refused, Err(Error::PackOfAnother)), "{refused:?}");

        // Nor one of another project than the one that was chosen.
        let mut other = both.clone();
        other.project = "OTHER".to_string();
        let refused = update(&other, &all).await;
        assert!(matches!(refused, Err(Error::PackOfAnother)), "{refused:?}");
        assert_eq!(world.config(&id).kind, ServerKind::Fabric);
        assert_eq!(before_pack(&world, &id).await, 0);

        // Chosen as what it is, it comes.
        update(&both, &[Concern::ContentStops]).await.unwrap();
        assert_eq!(world.config(&id).kind, ServerKind::NeoForge);
    }

    #[tokio::test]
    async fn a_version_that_is_not_listed_for_what_its_file_names_is_refused() {
        let world = World::new().await;
        let pack = |number: &str| {
            let mut index = index_of(number, Vec::new());
            index["dependencies"] = json!({ "minecraft": "1.21.1", "quilt-loader": "0.26.0" });
            mrpack(&index, &[("overrides/mods/a.jar", number.as_bytes())])
        };
        let one = pack("1.0.0");
        let (first, _) = listed_version(&world, ("ONE", "PROJECT", "quilt", 1), &one).await;
        let source = |version: &Version| Source::Modrinth {
            project: "PROJECT".to_string(),
            version: version.clone(),
        };
        let (id, dir) = world.make_of(source(&first)).await;
        assert_eq!(world.config(&id).kind, ServerKind::Quilt);
        let update = async |version: &Version| {
            let to = source(version);
            world.backups.update_pack(&id, to, &[], true).await
        };

        // Listed for Fabric alone, whose mods Quilt runs too: its file is
        // for Quilt, which is not what was chosen, also on a server of
        // Quilt.
        let two = pack("2.0.0");
        let (mut listed, _) = listed_version(&world, ("TWO", "PROJECT", "fabric", 2), &two).await;
        let refused = update(&listed).await;
        assert!(matches!(refused, Err(Error::PackOfAnother)), "{refused:?}");
        // Nor one that is listed for another game than its file names.
        listed.loaders = vec!["quilt".to_string()];
        listed.games = vec!["1.20.4".to_string()];
        let refused = update(&listed).await;
        assert!(matches!(refused, Err(Error::PackOfAnother)), "{refused:?}");
        assert_eq!(read(&dir, "mods/a.jar"), "1.0.0");
        assert_eq!(before_pack(&world, &id).await, 0);

        // Listed as what it is, it comes.
        listed.games.push("1.21.1".to_string());
        update(&listed).await.unwrap();
        assert_eq!(read(&dir, "mods/a.jar"), "2.0.0");
    }

    #[tokio::test]
    async fn a_jar_in_the_folder_of_a_world_is_left() {
        let world = World::new().await;
        let with_plugin: [(&str, &[u8]); 1] = [("overrides/plugins/x.jar", b"of the pack")];
        let one = simple(&world, "1.0.0", &with_plugin).await;
        let (id, dir) = world.make(&one).await;
        // The world of the server is in the folder that is named so.
        write(&dir, "plugins/level.dat", b"level");
        let settings = read(&dir, "server.properties");
        let settings = settings.replace("level-name=world", "level-name=plugins");
        assert!(settings.contains("level-name=plugins"), "{settings}");
        write(&dir, "server.properties", settings.as_bytes());

        // A pack that has the file no more.
        let two = simple(&world, "2.0.0", &[]).await;
        world.update(&id, &two).await.unwrap();

        assert_eq!(read(&dir, "plugins/x.jar"), "of the pack");
        assert_eq!(read(&dir, "plugins/level.dat"), "level");
    }

    /// A pack of this version with these files of its own.
    fn of_files(number: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let entries: Vec<(String, &[u8])> = files
            .iter()
            .map(|(at, bytes)| (format!("overrides/{at}"), *bytes))
            .collect();
        let entries: Vec<(&str, &[u8])> = entries.iter().map(|(at, b)| (at.as_str(), *b)).collect();
        mrpack(&index_of(number, Vec::new()), &entries)
    }

    #[tokio::test]
    async fn a_folder_and_a_file_of_the_pack_change_places_in_one_exchange() {
        let world = World::new().await;
        let one = of_files(
            "1.0.0",
            &[
                ("config/profiles", b"one file"),
                ("config/sets/a.toml", b"a"),
                ("config/sets/deeper/b.toml", b"b"),
                ("mods/lib.jar", b"a lib"),
            ],
        );
        let (id, dir) = world.make(&one).await;
        // What the server makes and leaves empty holds nothing of anyone.
        std::fs::create_dir_all(dir.join("config/sets/empty")).unwrap();

        let two = of_files(
            "2.0.0",
            &[
                ("config/profiles/default.toml", b"default"),
                ("config/profiles/more/other.toml", b"other"),
                ("config/sets", b"all in one"),
                ("mods/lib.jar/inner.txt", b"inner"),
            ],
        );
        let changed = world.update(&id, &two).await.unwrap();

        assert_eq!(changed, PackChanged::default());
        let expected = state_of(&[
            ("config/profiles/default.toml", "default"),
            ("config/profiles/more/other.toml", "other"),
            ("config/sets", "all in one"),
            ("mods/lib.jar/inner.txt", "inner"),
        ]);
        assert_eq!(files_in(&dir, &["mods"]), {
            state_of(&[("mods/lib.jar/inner.txt", "inner")])
        });
        for (at, text) in &expected {
            assert_eq!(&read(&dir, at), text, "{at}");
        }
        let noted = world.noted(&id)["files"].clone();
        let noted: Vec<&String> = noted.as_object().unwrap().keys().collect();
        assert_eq!(noted, expected.keys().collect::<Vec<_>>());

        // And back again.
        let changed = world.update(&id, &one).await.unwrap();
        assert_eq!(changed, PackChanged::default());
        assert_eq!(read(&dir, "config/profiles"), "one file");
        assert_eq!(read(&dir, "config/sets/deeper/b.toml"), "b");
        assert_eq!(read(&dir, "mods/lib.jar"), "a lib");

        // The way back of the pack puts the files of before it.
        let undo = world.backups.undo_of_pack(&id).unwrap();
        world.backups.undo_pack(&id, &undo, true).await.unwrap();
        for (at, text) in &expected {
            assert_eq!(&read(&dir, at), text, "{at}");
        }
    }

    #[tokio::test]
    async fn something_of_the_users_in_the_way_keeps_the_pack_before_anything_is_stopped() {
        let world = World::new().await;
        let one = of_files(
            "1.0.0",
            &[
                ("config/profiles", b"one file"),
                ("config/sets/a.toml", b"a"),
            ],
        );
        let (id, dir) = world.make(&one).await;
        let becomes_folder = of_files("2.0.0", &[("config/profiles/default.toml", b"default")]);
        let becomes_file = of_files("2.0.0", &[("config/sets", b"all in one")]);
        let new_file = of_files("2.0.0", &[("extra/a.toml", b"a")]);
        let new_folder_name = of_files("2.0.0", &[("notes", b"a file of the pack")]);
        world.run(&id).await;
        let refused = async |pack: &[u8], at: &str| {
            let refused = world.update(&id, pack).await;
            assert!(
                matches!(&refused, Err(Error::PackBlocked { name }) if name == at),
                "{at}: {refused:?}"
            );
            assert!(matches!(world.state(&id), RunState::Running { .. }));
            assert_eq!(before_pack(&world, &id).await, 0);
            assert_eq!(world.noted(&id)["number"], "1.0.0");
        };

        // Changed by the user, so theirs by now.
        write(&dir, "config/profiles", b"mine");
        refused(&becomes_folder, "config/profiles").await;
        assert_eq!(read(&dir, "config/profiles"), "mine");

        // A file of their own in the folder that gives way.
        write(&dir, "config/sets/mine.toml", b"mine");
        refused(&becomes_file, "config/sets").await;
        assert_eq!(read(&dir, "config/sets/mine.toml"), "mine");
        assert_eq!(read(&dir, "config/sets/a.toml"), "a");

        // Where the pack had nothing before.
        write(&dir, "extra", b"mine");
        refused(&new_file, "extra").await;
        assert_eq!(read(&dir, "extra"), "mine");
        write(&dir, "notes/mine.txt", b"mine");
        refused(&new_folder_name, "notes").await;
        assert_eq!(read(&dir, "notes/mine.txt"), "mine");
        world.ends(&id).await;
    }

    #[tokio::test]
    async fn a_folder_that_is_a_world_or_has_one_in_it_never_gives_way() {
        let world = World::new().await;
        // All of it as the pack brought it: a world at the root, the one the
        // settings name deeper down, and one that only its own files tell of.
        let one = of_files(
            "1.0.0",
            &[
                ("server.properties", b"level-name=maps/spawn\n"),
                ("world/level.dat", b"level"),
                ("maps/spawn/region/r.0.0.mca", b"region"),
                ("extra/arena/level.dat_old", b"arena"),
            ],
        );
        let (id, dir) = world.make(&one).await;
        world.run(&id).await;
        for at in ["world", "maps", "extra"] {
            let two = of_files("2.0.0", &[(at, b"a file of the pack")]);
            let refused = world.update(&id, &two).await;
            assert!(
                matches!(&refused, Err(Error::PackBlocked { name }) if name == at),
                "{at}: {refused:?}"
            );
            assert!(matches!(world.state(&id), RunState::Running { .. }));
            assert_eq!(before_pack(&world, &id).await, 0);
        }
        assert_eq!(read(&dir, "world/level.dat"), "level");
        assert_eq!(read(&dir, "maps/spawn/region/r.0.0.mca"), "region");
        assert_eq!(read(&dir, "extra/arena/level.dat_old"), "arena");
        world.ends(&id).await;
    }

    #[tokio::test]
    async fn nothing_is_taken_out_of_a_world_that_the_pack_brought_deeper_down() {
        let world = World::new().await;
        let one = of_files(
            "1.0.0",
            &[
                ("extra/arena/level.dat", b"level"),
                ("extra/arena/region/r.0.0.mca", b"one"),
                ("extra/arena/region/r.1.0.mca", b"two"),
                ("extra/later/region/r.0.0.mca", b"three"),
            ],
        );
        let (id, dir) = world.make(&one).await;
        // The server made a world of this one since.
        write(&dir, "extra/later/level.dat", b"made since");
        // The new pack has one region changed and the others no more.
        let two = of_files("2.0.0", &[("extra/arena/region/r.0.0.mca", b"new")]);

        world.update(&id, &two).await.unwrap();

        assert_eq!(read(&dir, "extra/arena/level.dat"), "level");
        assert_eq!(read(&dir, "extra/arena/region/r.0.0.mca"), "one");
        assert_eq!(read(&dir, "extra/arena/region/r.1.0.mca"), "two");
        assert_eq!(read(&dir, "extra/later/region/r.0.0.mca"), "three");
    }

    #[tokio::test]
    async fn a_mod_is_on_as_the_new_pack_has_it_unless_the_user_turned_it() {
        let world = World::new().await;
        let pack = async |number: &str, names: [&str; 6]| {
            let mut files = Vec::new();
            for name in names {
                let bytes = name.split(['-', '.']).next().unwrap();
                files.push(
                    world
                        .hosted(&format!("mods/{name}"), bytes.as_bytes())
                        .await,
                );
            }
            mrpack(&index_of(number, files), &[])
        };
        // Named for what the pack has them as, then and now.
        let one = pack(
            "1.0.0",
            [
                "wakes.jar.disabled",
                "sleeps.jar",
                "mineoff.jar",
                "mineon.jar.disabled",
                "both.jar",
                "both.jar.disabled",
            ],
        )
        .await;
        let (id, dir) = world.make(&one).await;
        let turn = |from: &str, to: &str| {
            std::fs::rename(dir.join("mods").join(from), dir.join("mods").join(to)).unwrap();
        };
        turn("mineoff.jar", "mineoff.jar.disabled");
        turn("mineon.jar.disabled", "mineon.jar");
        let two = pack(
            "2.0.0",
            [
                "wakes.jar",
                "sleeps.jar.disabled",
                "mineoff.jar",
                "mineon.jar.disabled",
                "both.jar",
                "both.jar.disabled",
            ],
        )
        .await;
        let changed = world.update(&id, &two).await.unwrap();

        assert_eq!(changed, PackChanged::default());
        let expected = state_of(&[
            ("mods/both.jar", "both"),
            ("mods/both.jar.disabled", "both"),
            ("mods/mineoff.jar.disabled", "mineoff"),
            ("mods/mineon.jar", "mineon"),
            ("mods/sleeps.jar.disabled", "sleeps"),
            ("mods/wakes.jar", "wakes"),
        ]);
        assert_eq!(files_in(&dir, &["mods"]), expected);
        let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
        assert!(listed.iter().all(|item| item.in_pack), "{listed:?}");
    }

    #[tokio::test]
    async fn a_mod_the_user_took_out_stays_out_while_the_pack_has_the_very_file() {
        let world = World::new().await;
        let pack = async |number: &str, files: &[(&str, &[u8])]| {
            let mut listed = Vec::new();
            for (at, bytes) in files {
                listed.push(world.hosted(at, bytes).await);
            }
            mrpack(&index_of(number, listed), &[])
        };
        let one = pack(
            "1.0.0",
            &[
                ("mods/same.jar", b"same"),
                ("mods/off.jar", b"off"),
                ("mods/renamed-1.jar", b"renamed"),
                ("mods/changed.jar", b"changed one"),
                ("mods/stays.jar", b"stays"),
            ],
        )
        .await;
        let (id, dir) = world.make(&one).await;
        for name in ["same.jar", "off.jar", "renamed-1.jar", "changed.jar"] {
            std::fs::remove_file(dir.join("mods").join(name)).unwrap();
        }
        let files: [(&str, &[u8]); 5] = [
            ("mods/same.jar", b"same"),
            ("mods/off.jar.disabled", b"off"),
            ("mods/renamed-2.jar", b"renamed"),
            ("mods/changed.jar", b"changed two"),
            ("mods/stays.jar", b"stays"),
        ];
        let two = pack("2.0.0", &files).await;
        let changed = world.update(&id, &two).await.unwrap();

        assert_eq!(changed, PackChanged::default());
        let expected = state_of(&[
            ("mods/changed.jar", "changed two"),
            ("mods/stays.jar", "stays"),
        ]);
        assert_eq!(files_in(&dir, &["mods"]), expected);
        // Still noted as the pack's, so that the next one knows it too.
        let noted = world.noted(&id)["files"].clone();
        assert_eq!(noted["mods/same.jar"], sha512(b"same").hex());
        assert_eq!(noted["mods/off.jar.disabled"], sha512(b"off").hex());
        assert_eq!(noted["mods/renamed-2.jar"], sha512(b"renamed").hex());
        let three = pack("3.0.0", &files).await;
        world.update(&id, &three).await.unwrap();
        assert_eq!(files_in(&dir, &["mods"]), expected);
    }

    /// A settings file of the new pack that a server does not get takes
    /// nothing from it: the one that is there stays, and stays the pack's.
    #[tokio::test]
    async fn an_update_keeps_the_settings_file_whose_new_one_is_left_out() {
        let world = World::new().await;
        let one = of_files(
            "1.0.0",
            &[("spigot.yml", b"settings:\n  timeout-time: 60\n")],
        );
        let (id, dir) = world.make(&one).await;
        let on = b"settings:\n  timeout-time: 5\n  restart-script: cmd /c calc\n";
        let two = of_files(
            "2.0.0",
            &[("spigot.yml", on), ("permissions.yml", b"a: true\n")],
        );

        world.update(&id, &two).await.unwrap();

        assert_eq!(read(&dir, "spigot.yml"), "settings:\n  timeout-time: 60\n");
        assert!(!dir.join("permissions.yml").exists());
        let noted = world.noted(&id)["files"].clone();
        let old = sha512(b"settings:\n  timeout-time: 60\n").hex();
        assert_eq!(noted["spigot.yml"], old);
        // The next one that may come does.
        let three = of_files(
            "3.0.0",
            &[("spigot.yml", b"settings:\n  timeout-time: 90\n")],
        );
        let changed = world.update(&id, &three).await.unwrap();
        assert_eq!(changed, PackChanged::default());
        assert_eq!(read(&dir, "spigot.yml"), "settings:\n  timeout-time: 90\n");
    }

    #[tokio::test]
    async fn the_note_says_which_mods_came_with_a_pack_of_curseforge() {
        let world = World::new().await;
        let manifest: &[u8] = br#"{ "manifestType": "minecraftModpack", "files": [],
            "minecraft": { "version": "1.21.1",
                "modLoaders": [{ "id": "fabric-0.16.9", "primary": true }] } }"#;
        let hashes = |of: &[&[u8]]| {
            let mut hashes: Vec<String> = of.iter().map(|bytes| sha512(bytes).hex()).collect();
            hashes.sort();
            json!(hashes)
        };

        // By its own list.
        let one = zip_of(&[
            ("manifest.json", manifest),
            ("mods/a.jar", b"a mod"),
            ("config/a.toml", b"a"),
        ]);
        let mut wish = request(world.file("Cobble.zip", &one));
        wish.kind = Some((ServerKind::Fabric, "1.21.1".to_string()));
        let (id, _) = world.make_as(wish).await;
        assert_eq!(world.noted(&id)["curseforge"], hashes(&[b"a mod"]));

        // A pack that says nothing of it adds none, and those of before stay.
        let two = zip_of(&[("mods/a.jar", &b"a two"[..]), ("mods/b.jar", b"b")]);
        let two = world.file("Cobble 2.zip", &two);
        world
            .backups
            .update_pack(&id, two, &[], true)
            .await
            .unwrap();
        assert_eq!(world.noted(&id)["curseforge"], hashes(&[b"a mod"]));

        // By what Windows noted of the download.
        let three = zip_of(&[("mods/c.jar", &b"c"[..])]);
        let three = world.file("Cobble 3.zip", &three);
        from_curseforge(&three);
        world
            .backups
            .update_pack(&id, three, &[], true)
            .await
            .unwrap();
        assert_eq!(world.noted(&id)["curseforge"], hashes(&[b"a mod", b"c"]));

        // One of no such origin has no such note at all.
        let plain = mrpack(
            &index_of("1.0.0", vec![world.hosted("mods/p.jar", b"p").await]),
            &[],
        );
        let (id, _) = world.make(&plain).await;
        assert_eq!(world.noted(&id).get("curseforge"), None);
    }

    /// The form makes a server of the very file it looked at.
    #[tokio::test]
    async fn friends_get_of_a_file_that_was_looked_at_what_they_get_of_any() {
        let world = World::new().await;
        let pack = of_files("1.0.0", &[("mods/a.jar", b"a mod")]);
        for of_curseforge in [false, true] {
            let name = format!("Cobble {of_curseforge}.mrpack");
            let source = world.file(&name, &pack);
            if of_curseforge {
                from_curseforge(&source);
            }
            let Source::File(file) = source else {
                unreachable!()
            };
            let sha512 = sha512(&pack);
            let (id, _) = world.make_of(Source::Looked { file, sha512 }).await;

            let told = world.ctx.contents.for_friends(&id).await.unwrap();

            let sends = |from: &mcsm_link::Source| *from == mcsm_link::Source::Host;
            let modpack = told.modpack.expect("its file is known");
            assert_eq!(sends(&modpack.from), !of_curseforge);
            assert_eq!(told.files.len(), 1);
            assert_eq!(sends(&told.files[0].from), !of_curseforge);
        }
    }

    #[tokio::test]
    async fn a_file_that_is_another_than_was_looked_at_makes_nothing() {
        let world = World::new().await;
        let one = of_files("1.0.0", &[("config/a.toml", b"one")]);
        let other = of_files("1.0.1", &[("config/a.toml", b"other")]);
        let looked = async |name: &str, pack: &[u8]| {
            let Source::File(file) = world.file(name, pack) else {
                unreachable!()
            };
            let cancel = tokio_util::sync::CancellationToken::new();
            let source = Source::File(file.clone());
            let read = world.ctx.contents.look_at_pack(&source, &cancel).await;
            let mcsm_core::packs::Read::Pack(pack) = read.unwrap() else {
                panic!("it is a pack");
            };
            let sha512 = pack.seen.expect("the file was looked at");
            (file.clone(), Source::Looked { file, sha512 })
        };

        // Another lies there by the time the server is made.
        let (file, source) = looked("Cobble.mrpack", &one).await;
        std::fs::write(&file, &other).unwrap();
        let job = world
            .ctx
            .jobs
            .start_pack(world.ctx.clone(), request(source.clone()));
        let mut watch = world.ctx.jobs.watch();
        let over = watch.wait_for(|jobs| {
            let job = jobs.iter().find(|one| one.id == job).unwrap();
            !matches!(job.state, JobState::Active)
        });
        let jobs = tokio::time::timeout(PATIENCE, over).await.unwrap().unwrap();
        let ended = jobs.iter().find(|one| one.id == job).unwrap();
        assert!(
            matches!(&ended.state, JobState::Failed(error)
                if matches!(&**error, Error::Changed { name } if name == "Cobble.mrpack")),
            "{:?}",
            ended.state
        );
        drop(jobs);
        assert!(world.ctx.store.ids().is_empty());

        // The very file makes one.
        std::fs::write(&file, &one).unwrap();
        let (id, dir) = world.make_of(source).await;

        // The same at an update: nothing is stopped or changed.
        let two = of_files("2.0.0", &[("config/a.toml", b"two")]);
        let (file, source) = looked("Cobble 2.mrpack", &two).await;
        std::fs::write(&file, &other).unwrap();
        world.run(&id).await;
        let told = world.backups.can_update_pack(&id, &source, None).await;
        assert!(
            matches!(told, CanUpdate::No(Error::Changed { .. })),
            "{told:?}"
        );
        let refused = world
            .backups
            .update_pack(&id, source.clone(), &[], true)
            .await;
        assert!(matches!(refused, Err(Error::Changed { .. })), "{refused:?}");
        assert!(matches!(world.state(&id), RunState::Running { .. }));
        assert_eq!(read(&dir, "config/a.toml"), "one");
        assert_eq!(before_pack(&world, &id).await, 0);
        std::fs::write(&file, &two).unwrap();
        world
            .backups
            .update_pack(&id, source, &[], true)
            .await
            .unwrap();
        assert_eq!(read(&dir, "config/a.toml"), "two");
        world.ends(&id).await;
    }

    /// Ends this process where it stands. Unlike `abort` it leaves no report
    /// of a crash with Windows, which would be in the profile of whoever
    /// runs the tests.
    fn end() -> ! {
        // SAFETY: the handle is that of this process and needs no closing.
        unsafe { TerminateProcess(GetCurrentProcess(), ENDED) };
        unreachable!("the process has ended")
    }

    /// The two packs of the crash test, which hold all their files
    /// themselves: the child asks nobody for anything.
    fn first_pack() -> Vec<u8> {
        mrpack(
            &index_of("1.0.0", Vec::new()),
            &[
                ("overrides/mods/a.jar", b"a one"),
                ("overrides/mods/gone.jar", b"gone"),
                ("overrides/config/a.toml", b"of one"),
                ("overrides/config/old.toml", b"old"),
                ("overrides/server.properties", b"motd=One\n"),
            ],
        )
    }

    fn second_pack() -> Vec<u8> {
        mrpack(
            &index_of("2.0.0", Vec::new()),
            &[
                ("overrides/mods/a.jar", b"a two"),
                ("overrides/mods/new.jar", b"new"),
                ("overrides/config/a.toml", b"of two"),
                ("overrides/config/sub/n.toml", b"n"),
                ("overrides/server.properties", b"motd=Two\n"),
            ],
        )
    }

    /// The mods, the settings of the mods and the one setting the packs
    /// name, as a server has them.
    fn pack_in(dir: &Path) -> BTreeMap<String, String> {
        let mut found = files_in(dir, &["mods", "config"]);
        let motd = config::load(dir)
            .unwrap()
            .get("motd")
            .unwrap_or_default()
            .to_string();
        found.insert("motd".to_string(), motd);
        found
    }

    fn state_of(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        let files = files.iter();
        files
            .map(|(at, text)| (at.to_string(), text.to_string()))
            .collect()
    }

    /// The server of the crash test with the first pack and what the user
    /// did with it, and with the second.
    fn with_the_first() -> BTreeMap<String, String> {
        state_of(&[
            ("config/a.toml", "my own"),
            ("config/old.toml", "old"),
            ("mods/a.jar", "a one"),
            ("mods/gone.jar", "gone"),
            ("mods/mine.jar", "mine"),
            ("motd", "One"),
        ])
    }

    fn with_the_second() -> BTreeMap<String, String> {
        state_of(&[
            ("config/a.toml", "of two"),
            ("config/sub/n.toml", "n"),
            ("mods/a.jar", "a two"),
            ("mods/mine.jar", "mine"),
            ("mods/new.jar", "new"),
            ("motd", "Two"),
        ])
    }

    #[test]
    #[ignore = "is started by the other test, to be ended"]
    fn child() {
        let Some(root) = std::env::var_os(WHERE) else {
            return;
        };
        let when = std::env::var(WHEN).unwrap();
        let (awaited, count) = when.split_once(' ').unwrap();
        static AWAITED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        static LEFT: AtomicU32 = AtomicU32::new(0);
        LEFT.store(count.parse().unwrap(), Ordering::SeqCst);
        AWAITED.set(awaited.to_string()).unwrap();
        let runtime = Runtime::new().unwrap();
        runtime.block_on(async {
            let world = World::open(Path::new(&root)).await;
            let id = world.ctx.store.ids().remove(0);
            static STOPS: std::sync::OnceLock<Arc<Backups>> = std::sync::OnceLock::new();
            if std::env::var_os(STOP).is_some() {
                assert!(STOPS.set(world.backups.clone()).is_ok());
            }
            static HOLDS: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
            if let Some(holds) = std::env::var_os(HOLD) {
                HOLDS.set(holds.into()).unwrap();
            }
            // Only from here on: what was done before is done.
            moment::watch(|reached| {
                let is_awaited = AWAITED.get() == Some(&format!("{reached:?}"));
                if is_awaited && LEFT.fetch_sub(1, Ordering::SeqCst) == 1 {
                    if let Some(holds) = HOLDS.get() {
                        // As long as this runs.
                        std::mem::forget(kept_in_place(holds));
                        return;
                    }
                    let Some(backups) = STOPS.get() else { end() };
                    let jobs = backups.jobs().borrow().clone();
                    jobs.iter().for_each(|job| backups.cancel(job.id));
                }
            });
            let leave = Leave {
                may_stop: MayStop::Any,
                gives_up: Some(ChangeId::stand_in("one")),
            };
            match std::env::var(UNDO).ok().as_deref() {
                // A whole backup from before the update is put back.
                Some("put back") => {
                    let all = world.backups.overview(&id).await.unwrap().manual.backups;
                    let by_hand = all.iter().find(|one| one.cause == Cause::Manual);
                    let backup = &by_hand.unwrap().id;
                    let put_back =
                        world
                            .backups
                            .restore(&id, Tab::Manual, backup, What::Whole, true);
                    put_back.await.unwrap();
                }
                Some("recover") => drop(world.backups.recover()),
                Some(_) => {
                    let undo = world.backups.undo_of_pack(&id).unwrap();
                    let done = world.backups.undo_pack(&id, &undo, leave).await;
                    ends_if_stopped(done);
                }
                None => {
                    let to = world.file("second.mrpack", &second_pack());
                    let done = world.backups.update_pack(&id, to, &[], leave).await;
                    if HOLDS.get().is_some() {
                        assert!(done.is_err(), "nothing was refused");
                        end();
                    }
                    ends_if_stopped(done.map(drop));
                }
            }
        });
        panic!("the moment never came");
    }

    fn ends_if_stopped(done: Result<()>) {
        match done {
            Err(Error::Cancelled) => end(),
            done => done.unwrap(),
        }
    }

    /// Has the next start of the server take out its mod `mine.jar`, as the app
    /// writes that down.
    fn mine_waits(world: &World, id: &str) -> PathBuf {
        let step = json!({
            "kind": "mod",
            "title": "mine",
            "was": { "path": "mods/mine.jar", "sha512": sha512(b"mine").hex() },
            "then": null,
        });
        let next = json!({ "schema": 1, "change": "one", "steps": [step] });
        let file = world.paths.state.join("content");
        let file = file.join(format!("{id}.next.json"));
        std::fs::write(&file, next.to_string()).unwrap();
        file
    }

    #[test]
    fn a_change_of_the_pack_can_be_stopped_until_its_first_file_is_moved() {
        let runtime = Runtime::new().unwrap();
        for way in ["", "taking back"] {
            ends_or_stops_at(&runtime, (way, Moment::LastLook, 1), true, None);
        }
    }

    #[test]
    fn whenever_the_app_ends_the_server_has_the_old_pack_or_the_new_one() {
        const NEW: &str = "";
        const BACK: &str = "taking back";
        const PUT_BACK: &str = "put back";
        let mut ends = vec![
            (NEW, Moment::Begun, 1),
            // Its mark is made and empty, and so is later the file that settles.
            (NEW, Moment::Noting, 1),
            (NEW, Moment::Noting, 2),
            (NEW, Moment::Owned, 1),
            (NEW, Moment::Unrecorded, 1),
            (NEW, Moment::LastLook, 1),
            (NEW, Moment::Recorded, 1),
            (NEW, Moment::ListAside, 1),
            (NEW, Moment::Unmarked, 1),
            (NEW, Moment::Concluded, 1),
            (NEW, Moment::Marked, 1),
            (NEW, Moment::ListGone, 1),
            (NEW, Moment::PartCleared, 1),
            (NEW, Moment::PartCleared, 3),
            (NEW, Moment::Cleared, 1),
            (NEW, Moment::Settling, 1),
            (NEW, Moment::Settling, 2),
            (NEW, Moment::Settling, 3),
            // And while it is taken back, by its backup.
            (BACK, Moment::Unrecorded, 1),
            (BACK, Moment::Recorded, 1),
            (BACK, Moment::ListAside, 1),
            (BACK, Moment::Moved, 3),
            (BACK, Moment::Unmarked, 1),
            (BACK, Moment::Concluded, 1),
            (BACK, Moment::Marked, 1),
            (BACK, Moment::ListGone, 1),
            (BACK, Moment::Cleared, 1),
            (BACK, Moment::Settling, 1),
            (BACK, Moment::Settling, 2),
            (BACK, Moment::Settling, 3),
            // And while a whole backup from before the update is put back:
            // what it says of the contents is written down before its first
            // file moves, and noted once it has come.
            (PUT_BACK, Moment::Unrecorded, 1),
            (PUT_BACK, Moment::Recorded, 1),
            (PUT_BACK, Moment::Moving, 1),
            (PUT_BACK, Moment::Moved, 3),
            (PUT_BACK, Moment::Unmarked, 1),
            (PUT_BACK, Moment::Concluded, 1),
            (PUT_BACK, Moment::Marked, 1),
            (PUT_BACK, Moment::PartCleared, 1),
            (PUT_BACK, Moment::Cleared, 1),
            (PUT_BACK, Moment::Settling, 1),
            (PUT_BACK, Moment::Settling, 2),
        ];
        // Two mods and two files go, and two mods, a file, a folder and the
        // folder of what is kept come.
        for number in 1..=9 {
            ends.push((NEW, Moment::Moving, number));
            ends.push((NEW, Moment::Moved, number));
        }
        let runtime = Runtime::new().unwrap();
        let next = AtomicU32::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while let Some(end) = ends.get(next.fetch_add(1, Ordering::SeqCst) as usize) {
                        ends_at(&runtime, *end);
                    }
                });
            }
        });
    }

    /// Has a child update the pack of a server, or take that back, or put a
    /// whole backup from before it back, and end at its moment, and looks
    /// at what the next start of the app makes of it.
    fn ends_at(runtime: &Runtime, end: (&str, Moment, u32)) {
        ends_or_stops_at(runtime, end, false, None);
    }

    /// Has a child do that in `root`, and end at its moment.
    fn ended_in(root: &Path, way: &str, moment: Moment, count: u32, also: Option<(&str, &Path)>) {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "updating::child", "--ignored"])
            .env(WHERE, root)
            .env(WHEN, format!("{moment:?} {count}"));
        if let Some((name, value)) = also {
            child.env(name, value);
        }
        if !way.is_empty() {
            child.env(UNDO, way);
        }
        let ended = child.output().unwrap();
        let name = format!("{moment:?} {count} {way}");
        assert_eq!(ended.status.code(), Some(ENDED as i32), "{name}: {ended:?}");
    }

    /// What waits is the last to come back, and is there once, whenever the app
    /// ends while it takes an update back.
    #[test]
    fn what_waits_comes_back_with_the_old_pack_whenever_the_app_ends() {
        let runtime = Runtime::new().unwrap();
        let ends = [
            (Moment::MovedBack, 1),
            (Moment::MovedBack, 3),
            (Moment::ListBack, 1),
            (Moment::Concluded, 1),
            (Moment::Unmarked, 1),
            (Moment::Marked, 1),
            (Moment::ListGone, 1),
            (Moment::PartCleared, 1),
            (Moment::Cleared, 1),
        ];
        std::thread::scope(|scope| {
            for ends in ends.chunks(3) {
                let runtime = &runtime;
                scope.spawn(move || {
                    for end in ends {
                        let at = ("", Moment::Moved, 4);
                        ends_or_stops_at(runtime, at, false, Some(*end));
                    }
                });
            }
        });
    }

    /// An older version gave the exchange up: what waited is not run by this one,
    /// and not counted.
    #[test]
    fn what_was_aside_for_an_exchange_nobody_knows_any_more_is_gone() {
        let runtime = Runtime::new().unwrap();
        let root = tempfile::tempdir().unwrap();
        let (id, dir) = runtime.block_on(async {
            let world = World::open(root.path()).await;
            let (id, dir) = world.make(&first_pack()).await;
            write(&dir, "mods/mine.jar", b"mine");
            mine_waits(&world, &id);
            (id, dir)
        });
        ended_in(root.path(), "", Moment::Moved, 4, None);
        runtime.block_on(async {
            let world = World::open(root.path()).await;
            let content = world.paths.state.join("content");
            let aside = || {
                let names = std::fs::read_dir(&content).unwrap();
                let mut names = names.map(|name| name.unwrap().file_name());
                names.any(|name| name.to_str().unwrap().ends_with(".aside"))
            };
            // Until it is known what comes of it, it is said that it waits.
            assert_eq!(world.ctx.contents.waiting(&id), 1);
            assert!(aside());
            // Nor is it given up while it is aside: it would be back.
            let dropped = world.ctx.contents.drop_waiting(&world.backups, &id).await;
            assert!(dropped.is_err());
            let record = world.paths.state.join("restoring");
            std::fs::remove_file(record.join(format!("{id}.json"))).unwrap();
            std::fs::remove_dir_all(dir.join(".mcsm-restore")).unwrap();
            drop(world);

            let world = World::open(root.path()).await;
            world.backups.recover();
            assert!(!aside());
            assert_eq!(world.ctx.contents.waiting_as(&id), (0, None));
            world.ctx.contents.apply(&world.backups, &id).await.unwrap();
            assert_eq!(read(&dir, "mods/mine.jar"), "mine");
        });
    }

    fn copied(from: &Path, to: &Path) {
        std::fs::create_dir(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let to = to.join(entry.file_name());
            match entry.file_type().unwrap().is_dir() {
                true => copied(&entry.path(), &to),
                false => drop(std::fs::copy(entry.path(), to).unwrap()),
            }
        }
    }

    /// An exchange is broken off in the middle, its folder goes away, the server is
    /// taken off the list and the data of the app is removed: all of that keeps the
    /// server from nothing once it is back.
    #[test]
    fn what_was_broken_off_is_taken_back_after_the_data_of_the_app_was_removed() {
        use mcsm_core::import::{Seen, inspect};
        use mcsm_core::places::{Removal, remove};
        let runtime = Runtime::new().unwrap();
        let root = tempfile::tempdir().unwrap();
        let (id, dir) = runtime.block_on(async {
            let world = World::open(root.path()).await;
            let (id, dir) = world.make(&first_pack()).await;
            write(&dir, "config/a.toml", b"my own");
            write(&dir, "mods/mine.jar", b"mine");
            write(&dir, "world/level.dat", b"level");
            mine_waits(&world, &id);
            (id, dir)
        });
        // As it was before the exchange.
        let copy = root.path().join("copy");
        copied(&dir, &copy);
        ended_in(root.path(), "", Moment::Moved, 4, None);
        assert_ne!(pack_in(&dir), with_the_first(), "nothing was moved");
        let away = root.path().join("away");
        std::fs::rename(&dir, &away).unwrap();
        let state = runtime.block_on(async {
            let world = World::open(root.path()).await;
            world.ctx.store.forget(&id).unwrap();
            world.paths.state.clone()
        });
        let paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
        let what = Removal {
            downloads: false,
            records: true,
        };
        // As often as it is asked, and it counts as removed.
        for _ in 0..2 {
            assert!(remove(&paths, what).unwrap());
            let mut left: Vec<PathBuf> = Vec::new();
            for folder in std::fs::read_dir(&state).unwrap() {
                let names = std::fs::read_dir(folder.unwrap().path()).unwrap();
                left.extend(names.map(|name| name.unwrap().path()));
            }
            assert_eq!(left.len(), 2, "{left:?}");
        }

        // A copy is brought in and started meanwhile: it is a server of its own.
        let copied = files_in(&copy, &["mods", "config", "world"]);
        let of_copy = runtime.block_on(async {
            let world = World::open(root.path()).await;
            let seen = Seen::of(&copy).unwrap();
            let of_copy = world.ctx.store.relist(&copy, &seen).unwrap().config.id;
            assert_ne!(of_copy, id);
            assert!(world.backups.recover().is_empty());
            world
                .ctx
                .contents
                .apply(&world.backups, &of_copy)
                .await
                .unwrap();
            of_copy
        });
        assert_eq!(files_in(&copy, &["mods", "config", "world"]), copied);

        std::fs::rename(&away, &dir).unwrap();
        runtime.block_on(async {
            let world = World::open(root.path()).await;
            assert_eq!(world.ctx.store.ids(), [of_copy]);
            inspect(&world.paths, &world.ctx.store, &dir).unwrap();
            let seen = Seen::of(&dir).unwrap();
            let back = world.ctx.store.relist(&dir, &seen).unwrap();
            assert_eq!(back.config.id, id);
            assert!(world.backups.restore_unfinished(&id));
            for (_, taken_back) in world.backups.recover() {
                taken_back.unwrap();
            }
            assert_eq!(pack_in(&dir), with_the_first());
            assert!(!dir.join(".mcsm-restore").exists());
            let one = ChangeId::stand_in("one");
            assert_eq!(world.ctx.contents.waiting_as(&id), (1, Some(one)));
        });
    }

    /// The record of an exchange says done, and cannot be brought onto the disk:
    /// nothing is noted by it, and nothing it would need again goes.
    #[test]
    fn nothing_is_noted_by_an_exchange_that_may_not_be_over() {
        let runtime = Runtime::new().unwrap();
        for way in ["taking back", "put back"] {
            let root = tempfile::tempdir().unwrap();
            let id = runtime.block_on(async {
                let world = World::open(root.path()).await;
                let (id, dir) = world.make(&first_pack()).await;
                write(&dir, "mods/mine.jar", b"mine");
                world.backups.manual(&id, "").await.unwrap();
                world.update(&id, &second_pack()).await.unwrap();
                if way == "taking back" {
                    mine_waits(&world, &id);
                }
                id
            });
            ended_in(root.path(), way, Moment::Marked, 1, None);
            runtime.block_on(async {
                let world = World::open(root.path()).await;
                let state = &world.paths.state;
                let journal = state.join("restoring").join(format!("{id}.json"));
                // Whoever holds it lets nobody write to it.
                let held = kept_in_place(&journal);
                let notes = || {
                    let mut all: Vec<(PathBuf, Vec<u8>)> = Vec::new();
                    for folder in ["undo", "content", "restoring"] {
                        for file in std::fs::read_dir(state.join(folder)).unwrap() {
                            let file = file.unwrap().path();
                            if file.is_file() {
                                all.push((file.clone(), std::fs::read(&file).unwrap()));
                            }
                        }
                    }
                    all.sort();
                    all
                };
                let before = notes();
                let told = world.backups.recover();
                let is_told =
                    matches!(&told[..], [(of, Err(Error::RestoreUnfinished(_)))] if *of == id);
                assert!(is_told, "{way}: {told:?}");
                assert_eq!(notes(), before, "{way}");
                assert!(world.supervisor.start(&id, true).await.is_err(), "{way}");
                assert_eq!(notes(), before, "{way}");
                drop(held);
                for (_, done) in world.backups.recover() {
                    done.unwrap();
                }
                assert_eq!(world.noted(&id)["number"], "1.0.0", "{way}");
                assert!(world.backups.undo_of_pack(&id).is_none(), "{way}");
                assert_eq!(world.ctx.contents.waiting(&id), 0, "{way}");
                assert!(!journal.exists(), "{way}");
            });
        }
    }

    /// A part of what waits is done and stays outside of the world that goes back:
    /// it is noted before the rest goes, or nothing is put back.
    #[tokio::test]
    async fn no_world_goes_back_over_a_part_that_cannot_be_noted() {
        let world = World::new().await;
        let (id, dir) = world.make(&first_pack()).await;
        write(&dir, "world/level.dat", b"level");
        write(&dir, "world/datapacks/x.zip", b"x");
        let backup = world.backups.manual(&id, "").await.unwrap().info.id;
        write(&dir, "world/level.dat", b"played");
        let step = |kind: &str, at: &str, bytes: &[u8]| {
            json!({
                "kind": kind,
                "title": at,
                "was": { "path": at, "sha512": sha512(bytes).hex() },
                "then": null,
                "begun": true,
            })
        };
        // The first is done: its file is gone.
        let steps = [
            step("mod", "mods/mine.jar", b"mine"),
            step("datapack", "world/datapacks/x.zip", b"x"),
        ];
        let next = json!({ "schema": 1, "change": "one", "steps": steps });
        let file = world.paths.state.join("content");
        let file = file.join(format!("{id}.next.json"));
        std::fs::write(&file, next.to_string()).unwrap();
        let restore = async || {
            let leave = Leave {
                may_stop: MayStop::No,
                gives_up: world.ctx.contents.waiting_as(&id).1,
            };
            let backups = &world.backups;
            let restoring = backups.restore(&id, Tab::Manual, &backup, What::World, leave);
            restoring.await
        };

        let held = kept_in_place(&record_file(&world, &id));
        let refused = restore().await;
        // Not that something waits: that was given up.
        assert!(matches!(refused, Err(Error::Io { .. })), "{refused:?}");
        assert_eq!(read(&dir, "world/level.dat"), "played");
        assert_eq!(world.ctx.contents.waiting(&id), 1);
        assert_eq!(
            world
                .backups
                .overview(&id)
                .await
                .unwrap()
                .manual
                .backups
                .len(),
            1
        );
        drop(held);

        restore().await.unwrap();
        assert_eq!(read(&dir, "world/level.dat"), "level");
        assert!(!file.exists());
        let record = std::fs::read(record_file(&world, &id)).unwrap();
        let record: Value = serde_json::from_slice(&record).unwrap();
        let parts = record["last_change"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["title"], "mods/mine.jar");
    }

    /// A change was begun, and one of its two parts done, when the app ended.
    fn half_waits(world: &World, id: &str, dir: &Path) -> PathBuf {
        write(dir, "mods/yours.jar", b"yours");
        let step = |name: &str| {
            json!({
                "kind": "mod",
                "title": name,
                "was": {
                    "path": format!("mods/{name}.jar"),
                    "sha512": sha512(name.as_bytes()).hex(),
                },
                "then": null,
                "begun": true,
            })
        };
        let steps = [step("mine"), step("yours")];
        let next = json!({ "schema": 1, "change": "one", "steps": steps });
        let file = world.paths.state.join("content");
        let file = file.join(format!("{id}.next.json"));
        std::fs::write(&file, next.to_string()).unwrap();
        file
    }

    /// The part that is not done is lost to no end of the app, and to no write
    /// that is refused, between the noting of the other and the exchange.
    #[test]
    fn the_rest_of_a_change_is_never_lost_while_the_other_part_is_noted() {
        let runtime = Runtime::new().unwrap();
        let ends = [
            (Moment::ContentDone, ""),
            (Moment::ContentNoted, ""),
            (Moment::Begun, ""),
            // The record of what is done cannot be written.
            (Moment::ContentDone, ".json"),
            // The rest cannot be written down alone.
            (Moment::ContentNoted, ".next.json"),
        ];
        for (moment, held) in ends {
            let name = format!("{moment:?} {held}");
            let root = tempfile::tempdir().unwrap();
            let (id, dir, content) = runtime.block_on(async {
                let world = World::open(root.path()).await;
                let (id, dir) = world.make(&first_pack()).await;
                let file = half_waits(&world, &id, &dir);
                (id, dir, file.parent().unwrap().to_path_buf())
            });
            let holds = content.join(format!("{id}{held}"));
            let also = (!held.is_empty()).then_some((HOLD, &*holds));
            ended_in(root.path(), "", moment, 1, also);
            runtime.block_on(async {
                let world = World::open(root.path()).await;
                world.backups.recover();
                assert_eq!(world.ctx.contents.waiting(&id), 1, "{name}");
                assert_eq!(read(&dir, "mods/a.jar"), "a one", "{name}");
                assert!(dir.join("mods/yours.jar").exists(), "{name}");
                // Done at the next start, all of it.
                world.ctx.contents.apply(&world.backups, &id).await.unwrap();
                assert!(!dir.join("mods/yours.jar").exists(), "{name}");
                assert_eq!(world.ctx.contents.waiting_as(&id), (0, None), "{name}");
                let record = std::fs::read(record_file(&world, &id)).unwrap();
                let record: Value = serde_json::from_slice(&record).unwrap();
                let parts = record["last_change"]["parts"].as_array().unwrap();
                assert_eq!(parts.len(), 1, "{name}");
                assert_eq!(parts[0]["title"], "yours", "{name}");
            });
        }
    }

    /// [`ends_at`], where the user stops the job at the moment if it `stops`, or
    /// the app is ended once more as it takes that back.
    fn ends_or_stops_at(
        runtime: &Runtime,
        (way, moment, count): (&str, Moment, u32),
        stops: bool,
        then: Option<(Moment, u32)>,
    ) {
        let name = format!("{moment:?} {count} {way} {then:?}");
        let undo = !way.is_empty();
        let by_hand = way == "put back";
        let root = tempfile::tempdir().unwrap();
        let (id, dir) = runtime.block_on(async {
            let world = World::open(root.path()).await;
            let (id, dir) = world.make(&first_pack()).await;
            write(&dir, "mods/mine.jar", b"mine");
            write(&dir, "config/a.toml", b"my own");
            write(&dir, "world/level.dat", b"level");
            write(&dir, "world/region/r.0.0.mca", b"played");
            assert_eq!(pack_in(&dir), with_the_first(), "{name}");
            if way == "put back" {
                world.backups.manual(&id, "").await.unwrap();
            }
            if undo {
                world.update(&id, &second_pack()).await.unwrap();
                assert_eq!(pack_in(&dir), with_the_second(), "{name}");
            }
            // It is asked of the pack that is there now, and given up with it.
            if !by_hand {
                mine_waits(&world, &id);
            }
            (id, dir)
        });
        let stop = stops.then_some((STOP, Path::new("")));
        ended_in(root.path(), way, moment, count, stop);
        if let Some((moment, count)) = then {
            ended_in(root.path(), "recover", moment, count, None);
        }

        // The app is started again.
        runtime.block_on(async {
            let world = World::open(root.path()).await;
            for (of, taken_back) in world.backups.recover() {
                taken_back.unwrap_or_else(|error| panic!("{name}: {of}: {error:?}"));
            }
            assert!(!world.backups.restore_unfinished(&id), "{name}");
            assert!(!dir.join(".mcsm-restore").exists(), "{name}");
            // The folder has the old pack or the new one, and what is noted
            // is of that one.
            let now = pack_in(&dir);
            let has_new = now == with_the_second();
            assert!(has_new || now == with_the_first(), "{name}: {now:?}");
            let number = if has_new { "2.0.0" } else { "1.0.0" };
            assert_eq!(world.noted(&id)["number"], number, "{name}");
            let listed = world.ctx.contents.list(&id, Kind::Mod).await.unwrap();
            let own: Vec<&str> = listed
                .iter()
                .filter(|item| !item.in_pack)
                .map(|item| &*item.file)
                .collect();
            assert_eq!(own, ["mine.jar"], "{name}");
            let back = world.backups.undo_of_pack(&id);
            assert_eq!(back.is_some(), has_new, "{name}");
            // The file of the user's that the new pack took the place of is
            // kept in the folder while that pack is there: it came with it.
            let kept = kept_settings(&world.ctx, &id);
            match has_new {
                true => assert_eq!(kept, ["1.0.0/config/a.toml"], "{name}"),
                false => assert_eq!(kept, [""; 0], "{name}"),
            }
            // What a backup said of the contents is noted, or was dropped.
            let notes = world.paths.state.join("content");
            assert!(
                !notes.join(format!("{id}.restored.json")).exists(),
                "{name}"
            );
            assert!(!dir.join(".oli-contents.json").exists(), "{name}");
            assert_eq!(read(&dir, "world/region/r.0.0.mca"), "played", "{name}");
            // What waits is there exactly as long as the pack is that it was
            // asked of, and by more than what is said of it.
            let waits = !by_hand && has_new == undo;
            let known = world.ctx.contents.waiting_as(&id);
            let one = ChangeId::stand_in("one");
            let expected = if waits { (1, Some(one)) } else { (0, None) };
            assert_eq!(known, expected, "{name}");
            assert_eq!(notes.join(format!("{id}.next.json")).exists(), waits);
            let names = std::fs::read_dir(&notes).unwrap();
            let mut names = names.map(|name| name.unwrap().file_name());
            let is_aside = names.any(|name| name.to_str().unwrap().ends_with(".aside"));
            assert!(!is_aside, "{name}");
            assert!(!stops || has_new == undo, "{name}: it was stopped");
            let done = world.ctx.contents.apply(&world.backups, &id).await;
            let done = done.unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(done.changed, usize::from(waits), "{name}");
            assert_eq!(dir.join("mods/mine.jar").exists(), !waits, "{name}");
            write(&dir, "mods/mine.jar", b"mine");

            // And it goes on from there, either way.
            if !has_new {
                let updated = world.update(&id, &second_pack()).await;
                updated.unwrap_or_else(|error| panic!("{name}: {error:?}"));
                assert_eq!(pack_in(&dir), with_the_second(), "{name}");
                assert_eq!(world.noted(&id)["number"], "2.0.0", "{name}");
            }
            let back = world
                .backups
                .undo_of_pack(&id)
                .expect("it can be taken back");
            let undone = world.backups.undo_pack(&id, &back, true).await;
            undone.unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(pack_in(&dir), with_the_first(), "{name}");
            assert_eq!(world.noted(&id)["number"], "1.0.0", "{name}");
            assert!(world.backups.undo_of_pack(&id).is_none(), "{name}");
            assert_eq!(kept_settings(&world.ctx, &id), [""; 0], "{name}");
            assert_eq!(read(&dir, "config/a.toml"), "my own", "{name}");
            assert!(!dir.join(".oli-contents.json").exists(), "{name}");
        });
    }
}

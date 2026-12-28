//! Reading a modpack, and what of it a server gets. The packs are made here.

use std::io::{Cursor, Write};
use std::path::PathBuf;

use mcsm_core::Error;
use mcsm_core::content::Sha512;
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
    let folders = ["libraries/a/b.jar", "libraries/c.jar", "versions/1/a.jar"];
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
    left_out.extend(["libraries", "versions"]);
    left_out.sort();
    assert_eq!(found.left_out, left_out);
    assert_eq!(found.mods, 1);
    assert_eq!(found.bytes, kept.len() as u64);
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
    // The server of Mojang alone says the game and no loader.
    let vanilla = jar(
        "net.minecraft.bundler.Main",
        &[
            (
                "META-INF/versions.list",
                "0\t1.21.1\t1.21.1/server-1.21.1.jar",
            ),
            ("version.json", r#"{"id":"1.21.1"}"#),
        ],
    );
    let alone = asked(&zip_of(&[
        ("server.jar", vanilla.as_slice()),
        ("mods/a.jar", b"x"),
    ]));
    assert_eq!(
        (alone.kind, alone.game.as_str()),
        (ServerKind::Vanilla, "1.21.1")
    );
    // A loader without a game version is asked about too.
    let quilt = jar(
        "org.quiltmc.loader.impl.launch.server.QuiltServerLauncher",
        &[],
    );
    let unsaid = asked(&zip_of(&[("quilt-server-launch.jar", quilt)]));
    assert_eq!((unsaid.kind, unsaid.game.as_str()), (ServerKind::Quilt, ""));
    // An installer is not run, and says nothing that is taken.
    let installer = jar(
        "net.minecraftforge.installer.SimpleInstaller",
        &[("install_profile.json", "{}")],
    );
    let unmade = asked(&zip_of(&[
        ("forge-1.20.1-47.2.0-installer.jar", installer.as_slice()),
        ("mods/a.jar", b"x"),
    ]));
    assert_eq!(unmade.kind, ServerKind::Vanilla);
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
    // With the mods beside it, it is a server pack.
    let whole = zip_of(&[("manifest.json", &manifest[..]), ("mods/a.jar", b"x")]);
    assert!(matches!(read(&whole).unwrap(), Read::AskKind(_)));
    // As is one whose `manifest.json` is of something else.
    let other = zip_of(&[("manifest.json", &br#"{"name":"a"}"#[..]), ("a.txt", b"x")]);
    assert!(matches!(read(&other).unwrap(), Read::AskKind(_)));
}

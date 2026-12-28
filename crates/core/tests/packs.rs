//! Reading a modpack, and what of it a server gets. The packs are made here.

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

#[test]
fn what_the_app_writes_beside_its_files_is_not_taken_from_a_pack() {
    let refused = [
        "config/.mcsm-part",
        "config/a.toml.bak",
        "config/deep/B.BAK",
        "server.properties.bak",
    ];
    let kept = ["config/a.bak.toml", "config/bak", "server.properties"];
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

    const PATIENCE: Duration = Duration::from_secs(60);
    /// What the server lists as its settings when it is asked to: enough of them
    /// to be taken for its own.
    const LISTED: &str = "write=server.properties:server-port=25565|motd=A Minecraft Server|\
        difficulty=easy|gamemode=survival|max-players=20|pvp=true|online-mode=true|\
        enable-rcon=false|white-list=false|view-distance=10|level-name=world|hardcore=false";

    /// The built `fake_tool`, under a name of its own: the tests of installing
    /// build theirs.
    fn fake_tool() -> &'static Path {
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

    fn sha512(bytes: &[u8]) -> Sha512 {
        Sha512(sha2::Sha512::digest(bytes).into())
    }

    /// Offers the builds `7` and `8` of every kind and version, and any other but
    /// `gone` when it is asked for by its name. Notes what it was asked to plan.
    #[derive(Clone)]
    struct Publisher {
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        plan: InstallPlan,
        asked: Arc<Mutex<Vec<(ServerKind, String, String)>>>,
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
            let core = format!("a server\n{LISTED}\nwrite=cache/kept.txt:of the core");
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
    fn listed(at: &str, bytes: &[u8]) -> Value {
        let name = at.rsplit('/').next().unwrap();
        json!({
            "path": at,
            "hashes": { "sha1": "0", "sha512": sha512(bytes).hex() },
            "downloads": [format!("{CDN}{name}")],
            "fileSize": bytes.len(),
        })
    }

    /// The list of a pack for Fabric 1.21.1 with this loader.
    fn index_for(loader: &str, files: Vec<Value>) -> Value {
        let mut index = index(files);
        index["dependencies"]["fabric-loader"] = json!(loader);
        index
    }

    fn request(source: Source) -> PackRequest {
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
    fn names(dir: &Path) -> Vec<String> {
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
                Source::Modrinth { .. } => unreachable!(),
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

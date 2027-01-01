//! What the friend puts in is laid into a game folder of a test's own, beside files that
//! a fit has laid. The Recycle Bin is another folder.

use std::{
    collections::BTreeSet,
    fs,
    io::{Cursor, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use mcsm_core::{
    Error as CoreError,
    content::{
        Sha512,
        modrinth::{Channel, Version, VersionFile},
    },
    http::Artifact,
};
use mcsm_launcher::{
    Result,
    fit::{Game, Job, OnBytes, Outside, fit, plan},
    own::{At, Bad, Change, Done, Doubt, Mine, New, Turn, Why, change},
    paths::Paths,
    shown::Base,
};
use mcsm_link::{File, Loader, LoaderKind, Pack, Place, Source};
use sha2::Digest as _;
use tokio::io::AsyncRead;
use tokio_util::sync::CancellationToken;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// A manager that sends what the store does not have.
struct Sends(Vec<u8>);

#[async_trait]
impl Outside for Sends {
    async fn sent_by_manager(
        &self,
        _: [u8; 64],
        _: u64,
    ) -> mcsm_core::Result<Box<dyn AsyncRead + Send + Unpin>> {
        Ok(Box::new(Cursor::new(self.0.clone())))
    }

    async fn download(
        &self,
        _: &Artifact,
        _: &Path,
        _: OnBytes<'_>,
        _: &CancellationToken,
    ) -> mcsm_core::Result<()> {
        Err(CoreError::Offline)
    }

    fn runs(&self, _: &Path) -> bool {
        false
    }

    fn free(&self, _: &Path) -> Option<u64> {
        None
    }
}

fn zipped(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in entries {
        // Not packed, so that a test can find what it damages.
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zip.start_file(*name, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// A mod of Fabric's that calls itself `id`.
fn fabric(id: &str, version: &str) -> Vec<u8> {
    let json = format!(
        r#"{{"schemaVersion":1,"id":"{id}","name":"{id} of Fabric","version":"{version}"}}"#
    );
    zipped(&[("fabric.mod.json", &json)])
}

fn forge(id: &str) -> Vec<u8> {
    let toml = format!(
        "modLoader=\"javafml\"\nloaderVersion=\"[4,)\"\nlicense=\"x\"\n[[mods]]\nmodId=\"{id}\"\nversion=\"1\"\n"
    );
    zipped(&[("META-INF/mods.toml", &toml)])
}

struct World {
    temp: tempfile::TempDir,
    paths: Paths,
    game: Game,
    base: Base,
    pack: Pack,
    /// The game runs, or somebody works in its folder.
    busy: AtomicBool,
}

fn loader(kind: LoaderKind) -> Option<Loader> {
    Some(Loader {
        kind,
        version: None,
    })
}

fn world() -> World {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    fs::create_dir(temp.path().join("bin")).unwrap();
    fs::create_dir(temp.path().join("from")).unwrap();
    let game = Game::of(&paths, &[1; 32], "lab", Arc::new(Sends(Vec::new()))).unwrap();
    World {
        temp,
        paths,
        game,
        base: ("1.21.1".into(), loader(LoaderKind::Fabric)),
        pack: Pack {
            list: 1,
            memory_mb: 2048,
            jvm: Vec::new(),
            modpack: None,
            files: Vec::new(),
            left_out: 0,
            left_out_needed: false,
            needed_out: 0,
            unread_out: 0,
        },
        busy: AtomicBool::new(false),
    }
}

impl World {
    /// A file of the friend's, wherever they keep it.
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let file = self.temp.path().join("from").join(name);
        fs::write(&file, bytes).unwrap();
        file
    }

    fn given(&self, name: &str, bytes: &[u8]) -> New {
        New {
            file: self.file(name, bytes),
            name: name.into(),
            known: None,
            along: false,
        }
    }

    fn change(&self, asked: Change) -> Done {
        self.change_as(Some(&self.base), asked).unwrap()
    }

    fn change_as(&self, base: Option<&Base>, asked: Change) -> Result<Done> {
        let bin = self.temp.path().join("bin");
        let to_bin = |file: &Path| {
            let to = bin.join(file.file_name().unwrap());
            fs::rename(file, to).map_err(|_| {
                let name = String::new();
                CoreError::NoRecycleBin { name }.into()
            })
        };
        let turn = match self.busy.load(Ordering::SeqCst) {
            true => Turn::Runs,
            false => Turn::Ours,
        };
        change(&self.game, base, Some(&self.pack), asked, turn, &to_bin)
    }

    fn put(&self, name: &str, bytes: &[u8]) -> Done {
        self.change(Change::Put(Place::Mod, vec![self.given(name, bytes)]))
    }

    /// The very file of this name that is listed now.
    fn at(&self, name: &str) -> At {
        let list = self.change(Change::Look).list;
        let mut files = list.files.into_iter();
        files.find(|one| one.name == name).expect(name).at
    }

    fn turn(&self, name: &str, on: bool) -> Done {
        self.change(Change::Turn(self.at(name), on))
    }

    fn take_out(&self, name: &str) -> Done {
        self.change(Change::TakeOut(self.at(name)))
    }

    fn all(&self, on: bool) -> Done {
        self.change(Change::All(Place::Mod, on))
    }

    /// The names in a folder.
    fn names(&self, folder: &str) -> Vec<String> {
        let folder = match folder {
            "bin" => self.temp.path().join("bin"),
            folder => self.game.folder.join(folder),
        };
        let Ok(found) = fs::read_dir(folder) else {
            return Vec::new();
        };
        let names = found.map(|one| one.unwrap().file_name().into_string().unwrap());
        names.collect::<BTreeSet<_>>().into_iter().collect()
    }

    /// Has the server give a mod, laid as the launcher lays it.
    async fn server_has(&mut self, files: &[(&str, Vec<u8>)]) {
        let file = |(name, bytes): &(&str, Vec<u8>)| File {
            place: Place::Mod,
            name: name.to_string(),
            title: name.to_string(),
            number: None,
            size: bytes.len() as u64,
            sha512: sha2::Sha512::digest(bytes).into(),
            must: true,
            from: Source::Host,
        };
        self.pack.files = files.iter().map(file).collect();
        self.pack.list += 1;
        if let Some((_, bytes)) = files.first() {
            self.game.outside = Arc::new(Sends(bytes.clone()));
        }
        let job = Job {
            on: Arc::new(|_, _| {}),
            cancel: CancellationToken::new(),
        };
        let to_do = plan(&self.game, &self.pack, &CancellationToken::new())
            .await
            .unwrap();
        fit(&self.game, &self.pack, to_do, &job).await.unwrap();
    }
}

fn version(project: &str, loaders: &[&str], games: &[&str], bytes: &[u8]) -> Version {
    Version {
        id: format!("{project}-1"),
        project: project.into(),
        number: "9.9".into(),
        channel: Channel::Release,
        published: SystemTime::UNIX_EPOCH,
        games: games.iter().map(|one| one.to_string()).collect(),
        loaders: loaders.iter().map(|one| one.to_string()).collect(),
        environment: None,
        needs: Vec::new(),
        files: vec![VersionFile {
            name: format!("{project}.jar"),
            url: String::new(),
            sha512: Sha512(sha2::Sha512::digest(bytes).into()),
            size: bytes.len() as u64,
        }],
    }
}

fn states(done: &Done) -> Vec<(&str, bool)> {
    let files = done.list.files.iter();
    files.map(|one| (one.name.as_str(), one.on)).collect()
}

#[test]
fn a_file_is_put_in_as_a_copy_and_told_by_what_it_says_of_itself() {
    let world = world();
    let done = world.put("map.jar", &fabric("map", "2.1"));
    assert_eq!(done.said().unwrap(), "map of Fabric를 넣었습니다");
    let one = &done.list.files[0];
    assert_eq!((one.number.as_deref(), one.on), (Some("2.1"), true));
    assert_eq!((&one.bad, &one.doubt), (&None, &None));
    assert_eq!(world.names("mods"), ["map.jar"]);
    assert!(world.temp.path().join("from/map.jar").exists());
    assert!(done.list.has_mods_on());
    // The same once more is no other.
    let again = world.put("map.jar", &fabric("map", "2.1"));
    assert_eq!(again.refused, [("map.jar".into(), Why::There)]);
    assert_eq!(world.names("mods"), ["map.jar"]);
}

#[test]
fn what_is_none_of_its_kind_or_damaged_is_refused_and_told() {
    let world = world();
    let plugin = zipped(&[("plugin.yml", "name: P\nmain: a.B\nversion: 1\n")]);
    let mut broken = fabric("map", "1");
    let text = broken
        .windows(8)
        .position(|one| one == b"\"schemaV")
        .unwrap();
    broken[text] ^= 0xff;
    for (name, bytes, why) in [
        ("notes.txt", b"x".to_vec(), Why::NotOne(Place::Mod)),
        ("none.jar", b"no zip".to_vec(), Why::NotOne(Place::Mod)),
        ("plugin.jar", plugin, Why::NotOne(Place::Mod)),
        (
            "pack.zip",
            zipped(&[("pack.mcmeta", "{}")]),
            Why::NotOne(Place::Mod),
        ),
        ("broken.jar", broken, Why::Damaged),
    ] {
        let done = world.put(name, &bytes);
        assert_eq!(done.refused, [(name.to_string(), why)]);
        assert!(done.said().unwrap().starts_with(name));
        assert!(done.undo.is_none());
    }
    assert!(world.names("mods").is_empty());
}

#[test]
fn packs_and_shaders_go_only_where_they_belong() {
    let world = world();
    let pack = zipped(&[("pack.mcmeta", "{}"), ("assets/a.png", "")]);
    let data = zipped(&[("pack.mcmeta", "{}"), ("data/a.json", "{}")]);
    let shader = zipped(&[("Nice/shaders/final.fsh", "")]);
    let put = |place, name: &str, bytes: &[u8]| {
        let done = world.change(Change::Put(place, vec![world.given(name, bytes)]));
        done.refused.is_empty()
    };
    assert!(put(Place::ResourcePack, "a.zip", &pack));
    assert!(!put(Place::Shader, "a.zip", &pack));
    assert!(!put(Place::ResourcePack, "d.zip", &data), "a data pack");
    assert!(put(Place::Shader, "s.zip", &shader));
    assert!(!put(Place::ResourcePack, "s.zip", &shader));
    assert_eq!(world.names("resourcepacks"), ["a.zip"]);
    assert_eq!(world.names("shaderpacks"), ["s.zip"]);
    // They are turned off by their names, too.
    world.turn("s.zip", false);
    assert_eq!(world.names("shaderpacks"), ["s.zip.disabled"]);
}

#[test]
fn what_does_not_fit_is_put_in_with_a_word_and_is_held_off_until_it_does() {
    let mut world = world();
    let done = world.put("old.jar", &forge("old"));
    assert_eq!(done.said().unwrap(), "old.jar: Forge용이라 쓸 수 없습니다");
    assert_eq!(done.list.files[0].bad, Some(Bad::Loader("Forge")));
    assert!(!done.list.has_mods_on());
    assert_eq!(world.names("mods"), ["old.jar.disabled"]);
    // A friend knows the names of these, and of no other.
    let unknown = Mine {
        bad: Some(Bad::OtherLoader),
        ..done.list.files[0].clone()
    };
    let said = "이 서버에 맞지 않아 쓸 수 없습니다";
    assert_eq!(unknown.reason().unwrap(), said);
    // The server goes over to Forge: what the friend has on is on.
    world.base.1 = loader(LoaderKind::Forge);
    let done = world.change(Change::Look);
    assert_eq!(states(&done), [("old.jar", true)]);
    assert_eq!(done.list.files[0].bad, None);
    assert_eq!(world.names("mods"), ["old.jar"]);

    // One of which Modrinth says that it is for another game may still run.
    let bytes = forge("mouse");
    let mut new = world.given("mouse.jar", &bytes);
    let known = version("AAAA", &["forge"], &["1.20.1", "1.20.4"], &bytes);
    new.known = Some(("Mouse Tweaks".into(), "mouse-tweaks".into(), known));
    let done = world.change(Change::Put(Place::Mod, vec![new]));
    let said = done.said().unwrap();
    assert_eq!(said, "Mouse Tweaks: 1.20.4용이라 켜지지 않을 수 있습니다");
    let one = &done.put[0];
    assert_eq!(one.doubt, Some(Doubt::Game("1.20.4".into())));
    assert_eq!(one.number.as_deref(), Some("9.9"));
    assert_eq!(one.project.as_ref().unwrap().slug, "mouse-tweaks");
    assert!(
        world.names("mods").contains(&"mouse.jar".to_string()),
        "it is on"
    );

    // And of one that says nothing nobody knows.
    let done = world.put("odd.jar", &zipped(&[("a.class", "")]));
    assert_eq!(done.put[0].doubt, Some(Doubt::Untold));
}

#[test]
fn a_mod_for_servers_alone_is_of_no_use_to_a_player() {
    let world = world();
    let json = r#"{"schemaVersion":1,"id":"guard","version":"1","environment":"server"}"#;
    let done = world.put("guard.jar", &zipped(&[("fabric.mod.json", json)]));
    assert_eq!(done.list.files[0].bad, Some(Bad::ServerOnly));
    assert_eq!(world.names("mods"), ["guard.jar.disabled"]);
}

#[test]
fn all_are_off_at_once_and_each_is_as_it_was_after_that() {
    let world = world();
    world.put("a.jar", &fabric("a", "1"));
    world.put("b.jar", &fabric("b", "1"));
    world.turn("b.jar", false);
    assert_eq!(world.names("mods"), ["a.jar", "b.jar.disabled"]);

    let done = world.all(false);
    assert_eq!(world.names("mods"), ["a.jar.disabled", "b.jar.disabled"]);
    assert_eq!(states(&done), [("a.jar", true), ("b.jar", false)]);
    assert!(!done.list.has_mods_on());
    // One that comes meanwhile is off as well.
    world.put("c.jar", &fabric("c", "1"));
    assert!(world.names("mods").contains(&"c.jar.disabled".to_string()));

    world.all(true);
    assert_eq!(world.names("mods"), ["a.jar", "b.jar.disabled", "c.jar"]);
}

#[test]
fn what_is_taken_out_goes_to_the_bin_and_comes_back_once() {
    let world = world();
    let bytes = fabric("a", "1");
    world.put("a.jar", &bytes);
    world.turn("a.jar", false);
    let done = world.take_out("a.jar");
    assert_eq!(done.said().unwrap(), "a of Fabric를 뺐습니다");
    assert!(done.list.files.is_empty() && world.names("mods").is_empty());
    assert_eq!(world.names("bin"), ["a.jar.disabled"]);

    let done = world.change(Change::Back(done.undo.unwrap()));
    assert_eq!(states(&done), [("a.jar", false)], "as it was");
    let back = world.game.folder.join("mods/a.jar.disabled");
    assert_eq!(fs::read(back).unwrap(), bytes);
}

#[test]
fn putting_in_is_taken_back_with_what_it_took_the_place_of() {
    let world = world();
    let old = fabric("map", "1");
    world.put("map.jar", &old);
    world.put("other.jar", &fabric("other", "1"));
    let done = world.put("map-2.jar", &fabric("map", "2"));
    assert_eq!(done.said().unwrap(), "map of Fabric를 새 파일로 바꿨습니다");
    assert_eq!(
        world.names("mods"),
        ["map-2.jar", "other.jar"],
        "one of a mod"
    );
    let done = world.change(Change::Back(done.undo.unwrap()));
    assert!(done.refused.is_empty(), "{:?}", done.refused);
    assert_eq!(world.names("mods"), ["map.jar", "other.jar"]);
    let back = world.game.folder.join("mods/map.jar");
    assert_eq!(fs::read(back).unwrap(), old);
}

#[test]
fn what_was_put_in_and_changed_since_is_not_taken_back() {
    let world = world();
    let done = world.put("a.jar", &fabric("a", "1"));
    // The friend has another file there by now.
    let there = world.game.folder.join("mods/a.jar");
    fs::write(&there, fabric("a", "the friend's")).unwrap();
    let later = SystemTime::now() + Duration::from_secs(60);
    let file = fs::OpenOptions::new().write(true).open(&there).unwrap();
    file.set_modified(later).unwrap();
    drop(file);
    world.change(Change::Back(done.undo.unwrap()));
    assert_eq!(world.names("mods"), ["a.jar"]);
    assert!(world.names("bin").is_empty());
}

#[test]
fn while_a_game_runs_all_waits_for_its_end() {
    let world = world();
    world.put("a.jar", &fabric("a", "1"));
    world.put("b.jar", &fabric("b", "1"));
    world.busy.store(true, Ordering::SeqCst);

    let done = world.turn("a.jar", false);
    assert!(done.waits);
    assert_eq!(states(&done), [("a.jar", false), ("b.jar", true)]);
    let done = world.take_out("b.jar");
    assert!(done.waits);
    assert_eq!(states(&done), [("a.jar", false)]);
    // A new file changes nothing that the game has open.
    let done = world.put("c.jar", &fabric("c", "1"));
    assert!(done.refused.is_empty());
    assert_eq!(world.names("mods"), ["a.jar", "b.jar", "c.jar"]);
    assert!(world.names("bin").is_empty());

    // The launcher may have ended meanwhile: all of it is noted.
    world.busy.store(false, Ordering::SeqCst);
    let done = world.change(Change::Look);
    assert!(!done.waits);
    assert_eq!(world.names("mods"), ["a.jar.disabled", "c.jar"]);
    assert_eq!(world.names("bin"), ["b.jar"]);
}

#[test]
fn what_was_to_go_and_is_taken_back_in_the_game_never_goes() {
    let world = world();
    world.put("a.jar", &fabric("a", "1"));
    world.busy.store(true, Ordering::SeqCst);
    let out = world.take_out("a.jar");
    let done = world.change(Change::Back(out.undo.unwrap()));
    assert_eq!(states(&done), [("a.jar", true)]);
    world.busy.store(false, Ordering::SeqCst);
    world.change(Change::Look);
    assert_eq!(world.names("mods"), ["a.jar"]);
    assert!(world.names("bin").is_empty());
}

#[test]
fn what_the_bin_does_not_take_stays_and_is_told() {
    let world = world();
    world.put("a.jar", &fabric("a", "1"));
    fs::remove_dir(world.temp.path().join("bin")).unwrap();
    let done = world.take_out("a.jar");
    assert_eq!(done.refused, [("a.jar".into(), Why::Bin)]);
    assert!(done.undo.is_none());
    assert_eq!(states(&done), [("a.jar", true)]);
    assert_eq!(world.names("mods"), ["a.jar"]);
}

#[tokio::test]
async fn a_file_of_the_servers_is_neither_listed_nor_replaced_nor_turned() {
    let mut world = world();
    let servers = fabric("map", "server");
    world.server_has(&[("map.jar", servers.clone())]).await;
    assert!(world.change(Change::Look).list.files.is_empty());

    // Under its very name, and the same mod: beside it, and off.
    let done = world.put("map.jar", &fabric("map", "mine"));
    assert_eq!(done.said().unwrap(), "map of Fabric: 서버에 이미 있습니다");
    assert_eq!(done.list.files[0].bad, Some(Bad::Server));
    let laid = world.game.folder.join("mods/map.jar");
    assert_eq!(fs::read(&laid).unwrap(), servers);
    assert_eq!(world.names("mods"), ["map (2).jar.disabled", "map.jar"]);

    // Neither by its name nor with all of the friend's.
    let theirs = At::new(Place::Mod, "map.jar");
    world.change(Change::Turn(theirs.clone(), false));
    world.all(false);
    world.change(Change::TakeOut(theirs));
    assert_eq!(fs::read(&laid).unwrap(), servers);
    assert!(world.names("bin").is_empty());

    // Once the server has it no longer, that of the friend's is on.
    world.all(true);
    world.server_has(&[]).await;
    let done = world.change(Change::Look);
    assert_eq!(done.list.files[0].bad, None);
    assert_eq!(world.names("mods"), ["map (2).jar"]);
}

#[tokio::test]
async fn the_friends_own_stays_when_the_server_changes_its_files() {
    let mut world = world();
    world.put("mine.jar", &fabric("mine", "1"));
    world.put("same.jar", &fabric("same", "1"));
    world
        .server_has(&[("theirs.jar", fabric("same", "server"))])
        .await;
    let done = world.change(Change::Look);
    let bad: Vec<_> = done.list.files.iter().map(|one| &one.bad).collect();
    assert_eq!(bad, [&None, &Some(Bad::Server)]);
    let there = world.names("mods");
    assert_eq!(there, ["mine.jar", "same.jar.disabled", "theirs.jar"]);

    // It can be taken out as any other, though the app turned it off.
    let done = world.take_out("same.jar");
    assert_eq!(states(&done), [("mine.jar", true)]);
    assert_eq!(world.names("bin"), ["same.jar.disabled"]);
    world.server_has(&[]).await;
    assert_eq!(world.names("mods"), ["mine.jar"]);
}

#[test]
fn a_name_the_server_has_is_not_taken_before_its_file_is_there() {
    let mut world = world();
    world.pack.files = vec![File {
        place: Place::Mod,
        name: "Map.jar".into(),
        title: "Map".into(),
        number: None,
        size: 1,
        sha512: [1; 64],
        must: true,
        from: Source::Host,
    }];
    world.put("map.jar", &fabric("other", "1"));
    assert_eq!(world.names("mods"), ["map (2).jar"]);
}

#[test]
fn a_server_without_a_loader_is_played_with_fabric_while_a_mod_is_on() {
    let mut world = world();
    world.base.1 = None;
    let card = mcsm_link::ServerCard {
        id: "lab".into(),
        name: "lab".into(),
        kind: mcsm_link::Kind::Paper,
        game: "1.21.1".into(),
        loader: None,
        state: mcsm_link::State::On,
        online: 0,
        address: None,
        forward: None,
        ports: Vec::new(),
        list: 1,
        let_in: None,
        max: 0,
    };
    let kind = |done: &Done| done.list.dress(&card).loader.map(|loader| loader.kind);
    let done = world.put("old.jar", &forge("old"));
    assert_eq!(kind(&done), None, "nothing that runs");
    let done = world.put("map.jar", &fabric("map", "1"));
    assert_eq!(kind(&done), Some(LoaderKind::Fabric));
    assert_eq!(kind(&world.all(false)), None);
}

#[test]
fn the_notes_of_another_game_and_a_link_change_nothing() {
    let world = world();
    world.put("a.jar", &fabric("a", "1"));
    world.all(false);
    // Another manager whose number begins alike has the same names of folders.
    let mut host = [1; 32];
    host[31] = 9;
    let mut other = Game::of(&world.paths, &host, "lab", world.game.outside.clone()).unwrap();
    other.folder = world.temp.path().join("other");
    let to_bin = |_: &Path| Ok(());
    let done = change(&other, None, None, Change::Look, Turn::Ours, &to_bin).unwrap();
    assert!(done.list.all_off.is_empty());

    // What comes is no way out of the folder.
    let mut new = world.given("b.jar", &fabric("b", "1"));
    new.name = "..\\b.jar".into();
    let done = world.change(Change::Put(Place::Mod, vec![new]));
    assert_eq!(done.refused[0].1, Why::NotOne(Place::Mod));
}

#[test]
fn while_nobody_knows_the_game_of_the_server_nothing_is_judged() {
    let world = world();
    world.put("old.jar", &forge("old"));
    let done = world.change_as(None, Change::Look).unwrap();
    assert_eq!(done.list.files[0].bad, None);
    // And what was held off is not let on for that.
    assert_eq!(world.names("mods"), ["old.jar.disabled"]);
}

#[tokio::test]
async fn ones_own_that_is_off_does_not_hold_off_what_the_server_brings() {
    let mut world = world();
    world.put("map.jar", &fabric("mine", "1"));
    world.turn("map.jar", false);
    let servers = fabric("map", "server");
    world.server_has(&[("map.jar", servers.clone())]).await;
    let laid = world.game.folder.join("mods/map.jar");
    assert_eq!(fs::read(laid).unwrap(), servers);
    let done = world.change(Change::Look);
    assert_eq!(states(&done), [("map.jar", false)]);
}

/// Of these bytes, as Modrinth has them, and what came because it is needed.
fn known(world: &World, name: &str, bytes: &[u8], along: bool) -> New {
    let version = version(name, &["fabric"], &["1.21.1"], bytes);
    New {
        known: Some((name.into(), name.into(), version)),
        along,
        ..world.given(&format!("{name}.jar"), bytes)
    }
}

#[test]
fn what_does_not_fit_or_only_comes_along_takes_the_place_of_nothing() {
    let world = world();
    world.put("map.jar", &fabric("map", "1"));
    // For servers alone: the one that works stays on.
    let json = r#"{"schemaVersion":1,"id":"map","version":"2","environment":"server"}"#;
    let done = world.put("map-s.jar", &zipped(&[("fabric.mod.json", json)]));
    assert_eq!(done.put[0].bad, Some(Bad::ServerOnly));
    assert_eq!(world.names("mods"), ["map-s.jar.disabled", "map.jar"]);
    // For another game nobody knows, so not both are on.
    let bytes = fabric("map", "3");
    let mut new = known(&world, "map-3", &bytes, false);
    new.known.as_mut().unwrap().2.games = vec!["1.20".into()];
    let done = world.change(Change::Put(Place::Mod, vec![new]));
    assert_eq!((done.put[0].on, done.over.len()), (false, 0));
    let there = ["map-3.jar.disabled", "map-s.jar.disabled", "map.jar"];
    assert_eq!(world.names("mods"), there);
    // Needed by another, which does not do with the one that is there.
    let (app, map) = (fabric("app", "1"), fabric("map", "4"));
    let files = vec![
        known(&world, "app", &app, false),
        known(&world, "map-4", &map, true),
    ];
    let done = world.change(Change::Put(Place::Mod, files));
    assert_eq!(done.said().unwrap(), "map-4.jar: 다른 버전이 있습니다");
    assert!(world.names("bin").is_empty());
    assert_eq!(world.names("mods"), there);
}

#[test]
fn what_comes_along_replaces_nothing_that_is_held_off() {
    let world = world();
    let quilt = r#"{"schema_version":1,"quilt_loader":{"group":"a","id":"lib","version":"1"}}"#;
    world.put("lib.jar", &zipped(&[("quilt.mod.json", quilt)]));
    assert_eq!(world.names("mods"), ["lib.jar.disabled"], "it is Quilt's");
    let (app, lib) = (fabric("app", "1"), fabric("lib", "2"));
    let files = vec![
        known(&world, "app", &app, false),
        known(&world, "lib-2", &lib, true),
    ];
    let done = world.change(Change::Put(Place::Mod, files));
    assert_eq!(done.along.len(), 1, "{:?}", done.refused);
    assert!(world.names("bin").is_empty());
    let there = ["app.jar", "lib-2.jar", "lib.jar.disabled"];
    assert_eq!(world.names("mods"), there);
}

#[tokio::test]
async fn another_version_of_what_is_needed_does_not_do() {
    let app = fabric("app", "1");
    let need = |world: &World, number: &str| {
        // Never the very bytes.
        let says = format!(r#"{{"schemaVersion":1,"id":"lib","version":"{number}"}}"#);
        let lib = zipped(&[("fabric.mod.json", &says), ("new", "")]);
        let files = vec![
            known(world, "app", &app, false),
            known(world, "lib-n", &lib, true),
        ];
        world.change(Change::Put(Place::Mod, files))
    };
    // Whether it is the friend's or the server's.
    for of_server in [false, true] {
        for (number, does) in [("1", true), ("2", false)] {
            let mut world = world();
            let lib = fabric("lib", "1");
            match of_server {
                true => world.server_has(&[("lib.jar", lib)]).await,
                false => _ = world.put("lib.jar", &lib),
            }
            let done = need(&world, number);
            let there: &[&str] = match does {
                true => &["app.jar", "lib.jar"],
                false => &["lib.jar"],
            };
            assert_eq!(world.names("mods"), there, "{of_server} {number}");
            assert_eq!(done.refused.is_empty(), does);
        }
    }
}

/// While the files come the folder becomes a link.
struct Swaps {
    bytes: Vec<u8>,
    folder: PathBuf,
    to: PathBuf,
}

#[async_trait]
impl Outside for Swaps {
    async fn sent_by_manager(
        &self,
        _: [u8; 64],
        _: u64,
    ) -> mcsm_core::Result<Box<dyn AsyncRead + Send + Unpin>> {
        fs::remove_dir(&self.folder).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&self.folder, &self.to])
            .output()
            .unwrap();
        assert!(made.status.success());
        Ok(Box::new(Cursor::new(self.bytes.clone())))
    }

    async fn download(
        &self,
        _: &Artifact,
        _: &Path,
        _: OnBytes<'_>,
        _: &CancellationToken,
    ) -> mcsm_core::Result<()> {
        Err(CoreError::Offline)
    }

    fn runs(&self, _: &Path) -> bool {
        false
    }

    fn free(&self, _: &Path) -> Option<u64> {
        None
    }
}

#[tokio::test]
async fn a_folder_that_becomes_minecraft_while_files_come_is_not_changed() {
    let mut world = world();
    let bytes = fabric("map", "1");
    let minecraft = world.temp.path().join("minecraft");
    fs::create_dir_all(minecraft.join("game")).unwrap();
    // Its folder is right in another, which the link takes the place of.
    let above = world.temp.path().join("above");
    fs::create_dir(&above).unwrap();
    world.game.folder = above.join("game");
    world.game.minecraft = Some(minecraft.clone());
    world.game.outside = Arc::new(Swaps {
        bytes: bytes.clone(),
        folder: above,
        to: minecraft.clone(),
    });
    world.pack.files = vec![File {
        place: Place::Mod,
        name: "map.jar".into(),
        title: "map".into(),
        number: None,
        size: bytes.len() as u64,
        sha512: sha2::Sha512::digest(&bytes).into(),
        must: true,
        from: Source::Host,
    }];
    let job = Job {
        on: Arc::new(|_, _| {}),
        cancel: CancellationToken::new(),
    };
    let to_do = plan(&world.game, &world.pack, &CancellationToken::new())
        .await
        .unwrap();
    let fitted = fit(&world.game, &world.pack, to_do, &job).await;
    let there = fs::read_dir(minecraft.join("game")).unwrap().count();
    assert_eq!(there, 0, "it is only read");
    assert!(matches!(fitted, Err(mcsm_launcher::Error::FolderTaken)));
}

#[test]
fn what_needs_one_another_goes_in_as_a_whole_or_not_at_all() {
    let world = world();
    let (app, lib) = (fabric("app", "1"), fabric("lib", "1"));
    let files = || {
        vec![
            known(&world, "app", &app, false),
            known(&world, "lib", &lib, true),
        ]
    };
    for broken in [&b"no zip"[..], &forge("lib")] {
        let files = files();
        fs::write(&files[1].file, broken).unwrap();
        let done = world.change(Change::Put(Place::Mod, files));
        assert_eq!(done.refused.len(), 1);
        assert!(done.said().unwrap().starts_with("lib.jar: "));
        assert!(done.undo.is_none() && done.list.files.is_empty());
        assert!(world.names("mods").is_empty());
    }
    let done = world.change(Change::Put(Place::Mod, files()));
    assert_eq!(world.names("mods"), ["app.jar", "lib.jar"]);
    world.change(Change::Back(done.undo.unwrap()));
    assert!(world.names("mods").is_empty());
}

#[test]
fn a_mod_that_is_needed_and_off_is_turned_on() {
    let world = world();
    let lib = fabric("lib", "1");
    world.put("lib.jar", &lib);
    world.turn("lib.jar", false);
    let app = fabric("app", "1");
    let files = vec![
        known(&world, "app", &app, false),
        known(&world, "lib", &lib, true),
    ];
    let done = world.change(Change::Put(Place::Mod, files));
    assert_eq!(world.names("mods"), ["app.jar", "lib.jar"]);
    world.change(Change::Back(done.undo.unwrap()));
    assert_eq!(world.names("mods"), ["lib.jar.disabled"]);
}

/// The file of this name goes elsewhere, and another comes in its place.
fn exchange(world: &World, name: &str) -> Vec<u8> {
    let there = world.game.folder.join("mods").join(name);
    fs::remove_file(&there).unwrap();
    let other = fabric("other", "the friend's");
    fs::write(&there, &other).unwrap();
    other
}

#[test]
fn what_waits_is_done_to_the_very_file_and_to_no_other() {
    for turns in [false, true] {
        let world = world();
        world.put("a.jar", &fabric("a", "1"));
        world.busy.store(true, Ordering::SeqCst);
        let done = match turns {
            true => world.turn("a.jar", false),
            false => world.take_out("a.jar"),
        };
        assert!(done.waits);
        let other = exchange(&world, "a.jar");
        world.busy.store(false, Ordering::SeqCst);
        let done = world.change(Change::Look);
        assert_eq!(done.refused, [("a.jar".into(), Why::Changed)]);
        let there = world.game.folder.join("mods/a.jar");
        assert_eq!(fs::read(there).unwrap(), other);
        assert!(world.names("bin").is_empty());
        assert!(world.change(Change::Look).refused.is_empty(), "told once");
    }
}

#[test]
fn what_was_seen_and_is_another_by_now_is_left_alone() {
    let world = world();
    let done = world.put("a.jar", &fabric("a", "1"));
    let at = world.at("a.jar");
    exchange(&world, "a.jar");
    for asked in [
        Change::Turn(at.clone(), false),
        Change::TakeOut(at),
        Change::Back(done.undo.unwrap()),
    ] {
        let done = world.change(asked);
        assert_eq!(done.refused, [("a.jar".into(), Why::Changed)]);
    }
    assert_eq!(world.names("mods"), ["a.jar"]);
}

#[test]
fn an_enabled_file_and_its_twin_are_two() {
    let world = world();
    world.put("a.jar", &fabric("a", "1"));
    let mods = world.game.folder.join("mods");
    // The very same but for its name.
    let twin = mods.join("a.jar.disabled");
    fs::copy(mods.join("a.jar"), &twin).unwrap();
    let done = world.change(Change::Look);
    assert_eq!(states(&done), [("a.jar", true), ("a.jar", false)]);
    let (on, off) = (done.list.files[0].at.clone(), done.list.files[1].at.clone());
    // Neither takes the name of the other.
    for asked in [Change::Turn(off.clone(), true), Change::Turn(on, false)] {
        let done = world.change(asked);
        assert_eq!(done.refused, [("a.jar".into(), Why::There)]);
        assert_eq!(world.names("mods"), ["a.jar", "a.jar.disabled"]);
    }
    world.change(Change::TakeOut(off));
    assert_eq!(world.names("mods"), ["a.jar"]);
    assert_eq!(world.names("bin"), ["a.jar.disabled"]);
}

#[test]
fn a_change_that_is_refused_leaves_the_last_to_be_taken_back() {
    let world = world();
    world.put("a.jar", &fabric("a", "1"));
    let undo = world.take_out("a.jar").undo.unwrap();
    assert!(world.put("b.jar", b"no zip").undo.is_none());
    world.change(Change::TakeOut(At::new(Place::Mod, "c.jar")));
    let done = world.change(Change::Back(undo));
    assert!(done.refused.is_empty(), "{:?}", done.refused);
    assert_eq!(world.names("mods"), ["a.jar"]);
}

#[test]
fn a_mod_that_something_holds_is_told_as_one_that_is_on() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let world = world();
    world.put("a.jar", &fabric("a", "1"));
    world.put("b.jar", &fabric("b", "1"));
    let held = world.game.folder.join("mods/a.jar");
    // Whoever has it so lets nobody rename it.
    let holds = fs::OpenOptions::new().read(true).share_mode(1).open(held);
    let done = world.all(false);
    assert_eq!(done.still_on, ["a.jar"]);
    drop(holds);
    assert!(world.change(Change::Look).still_on.is_empty());
    assert_eq!(world.names("mods"), ["a.jar.disabled", "b.jar.disabled"]);
}

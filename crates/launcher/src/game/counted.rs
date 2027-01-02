//! What a start reads of the files of the game, and what it asks for.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mcsm_core::http::{Artifact, Fetch};
use mcsm_link::{Kind, Loader, LoaderKind, Pack, ServerCard, State};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;

use super::{Home, MANIFEST};
use crate::count::Does;
use crate::count::tests::{taken, was};
use crate::loaders::{OnBytes, Outside, sha1_of};
use crate::paths::Paths;
use crate::play::{Play, Sizes, Wish};

const ID: &str = "1.20.1-forge-47.2.0";

/// The publishers, whose Java is there.
#[derive(Default)]
struct Pages {
    pages: Mutex<HashMap<String, Vec<u8>>>,
    asked: Mutex<Vec<String>>,
    /// The folder of the game files.
    root: PathBuf,
    /// What was asked about Java, and whether the files were looked at by then.
    java: Mutex<Vec<(&'static str, bool)>>,
}

impl Pages {
    fn java_is(&self, what: &'static str) {
        let looked = was(&self.root, Does::Looks);
        self.java.lock().unwrap().push((what, looked));
    }

    fn page(&self, url: &str, body: &[u8]) {
        let mut pages = self.pages.lock().unwrap();
        pages.insert(url.to_owned(), body.to_vec());
    }

    fn answer(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
        self.asked.lock().unwrap().push(url.to_owned());
        let page = self.pages.lock().unwrap().get(url).cloned();
        page.ok_or(mcsm_core::Error::HttpStatus(404))
    }

    /// Tells of a file, and what a list says of it.
    fn file(&self, url: &str, bytes: &[u8]) -> Value {
        self.page(url, bytes);
        json!({"url": url, "sha1": sha1_of(bytes), "size": bytes.len()})
    }
}

#[async_trait]
impl Fetch for Pages {
    async fn get(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
        self.answer(url)
    }

    async fn post_json(&self, _: &str, _: &Value) -> mcsm_core::Result<Vec<u8>> {
        unreachable!("nothing is posted")
    }
}

#[async_trait]
impl Outside for Pages {
    async fn download(
        &self,
        file: &Artifact,
        dest: &Path,
        _: OnBytes<'_>,
        _: &CancellationToken,
    ) -> mcsm_core::Result<()> {
        std::fs::write(dest, self.answer(&file.url)?).unwrap();
        Ok(())
    }

    async fn java(
        &self,
        _: u32,
        _: OnBytes<'_>,
        _: &CancellationToken,
    ) -> mcsm_core::Result<PathBuf> {
        self.java_is("java");
        Ok(PathBuf::from("C:/java.exe"))
    }

    async fn java_size(&self, _: u32, _: &CancellationToken) -> mcsm_core::Result<u64> {
        self.java_is("size");
        Ok(0)
    }

    async fn look_at_java(&self, _: u32, _: &CancellationToken) {
        self.java_is("look");
    }
}

fn pack() -> Pack {
    Pack {
        list: 1,
        memory_mb: 1024,
        jvm: Vec::new(),
        modpack: None,
        files: Vec::new(),
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    }
}

fn wish<'a>(server: &'a ServerCard, pack: &'a Pack, game_dir: &'a Path) -> Wish<'a> {
    Wish {
        server,
        pack,
        game_dir,
        address: "127.0.0.1:25565".parse().unwrap(),
        memory_mb: None,
        jvm: None,
    }
}

struct World {
    temp: tempfile::TempDir,
    paths: Paths,
    pages: Arc<Pages>,
    play: Play,
}

/// A game with a loader that is there. Its own files are the jar of the game, one library
/// and two assets; the loader has a library its installer made, one that is told with its
/// hash, and one whose hash lies beside it.
fn world() -> World {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    let pages = Arc::new(Pages {
        root: paths.minecraft.clone(),
        ..Pages::default()
    });
    let library = |at: &str| {
        let mut file = pages.file(
            &format!("https://libraries.minecraft.net/{at}"),
            at.as_bytes(),
        );
        file["path"] = at.into();
        file
    };
    let object = |text: &str| {
        let sha1 = sha1_of(text.as_bytes());
        let url = format!(
            "https://resources.download.minecraft.net/{}/{sha1}",
            &sha1[..2]
        );
        pages.page(&url, text.as_bytes());
        json!({"hash": sha1, "size": text.len()})
    };
    let index = json!({"objects": {"a.ogg": object("sound a"), "b.ogg": object("sound b")}});
    let mut index = pages.file(
        "https://piston-meta.mojang.com/v1/5.json",
        index.to_string().as_bytes(),
    );
    index["id"] = "5".into();
    let client = pages.file("https://piston-data.mojang.com/client.jar", b"the game");
    let version = json!({
        "id": "1.20.1",
        "type": "release",
        "mainClass": "net.minecraft.client.main.Main",
        "arguments": {"game": [], "jvm": []},
        "libraries": [
            {"name": "org.a:a:1", "downloads": {"artifact": library("org/a/a/1/a-1.jar")}},
        ],
        "assetIndex": index,
        "downloads": {"client": client},
        "javaVersion": {"majorVersion": 17},
    });
    let url = "https://piston-meta.mojang.com/v1/1.20.1.json";
    let listed = pages.file(url, version.to_string().as_bytes());
    let list = json!({"versions": [
        {"id": "1.20.1", "type": "release", "url": url, "sha1": listed["sha1"]},
    ]});
    pages.page(MANIFEST, list.to_string().as_bytes());

    let mut made = library("net/f/made/1/made-1.jar");
    made["url"] = "".into();
    let maven = "https://maven.minecraftforge.net/net/f/c/1/c-1.jar";
    pages.page(maven, b"lib c");
    pages.page(&format!("{maven}.sha1"), sha1_of(b"lib c").as_bytes());
    let loader = json!({
        "id": ID,
        "inheritsFrom": "1.20.1",
        "mainClass": "net.f.Main",
        "libraries": [
            {"name": "net.f:made:1", "downloads": {"artifact": made}},
            {"name": "net.f:b:1", "downloads": {"artifact": library("net/f/b/1/b-1.jar")}},
            {"name": "net.f:c:1", "url": "https://maven.minecraftforge.net/"},
        ],
    });
    let put = |at: &str, bytes: &[u8]| {
        let file = paths.minecraft.join(at);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    };
    put(
        &format!("versions/{ID}/{ID}.json"),
        loader.to_string().as_bytes(),
    );
    for at in ["net/f/made/1/made-1.jar", "net/f/b/1/b-1.jar"] {
        put(&format!("libraries/{at}"), at.as_bytes());
    }
    put("libraries/net/f/c/1/c-1.jar", b"lib c");
    // As noted when it was laid.
    let noted = |at: &str| json!({"path": at, "size": at.len(), "sha1": sha1_of(at.as_bytes())});
    let note = json!({
        "game": "1.20.1",
        "whole": true,
        "ours": [],
        "version": sha1_of(loader.to_string().as_bytes()),
        "files": [noted("net/f/made/1/made-1.jar"), noted("net/f/b/1/b-1.jar")],
    });
    let notes = paths.state.join("loaders");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join(format!("{ID}.json")), note.to_string()).unwrap();
    let play = Play::with(&paths, pages.clone(), Home::default());
    World {
        temp,
        paths,
        pages,
        play,
    }
}

impl World {
    fn server(&self) -> ServerCard {
        ServerCard {
            id: "lab".into(),
            name: "lab".into(),
            kind: Kind::Forge,
            game: "1.20.1".into(),
            loader: Some(Loader {
                kind: LoaderKind::Forge,
                version: Some("47.2.0".into()),
            }),
            state: State::On,
            online: 0,
            address: None,
            forward: None,
            ports: Vec::new(),
            list: 1,
            let_in: None,
            max: 0,
        }
    }

    /// What the work does with them from the press to the start.
    async fn start(&self) -> Sizes {
        let (server, pack) = (self.server(), pack());
        let dir = self.temp.path().join("game");
        let wish = wish(&server, &pack, &dir);
        let cancel = CancellationToken::new();
        let sizes = self.play.need(&wish, &cancel).await.unwrap();
        let (tx, _rx) = unbounded_channel();
        let loader = self.play.loader(&server, tx.clone(), &cancel).await;
        let game = self.play.game(&wish, loader.unwrap(), tx, &cancel);
        game.await.unwrap();
        sizes
    }

    /// What was asked for since this was called last.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.pages.asked.lock().unwrap())
    }
}

#[tokio::test]
async fn each_file_of_a_game_is_read_once_for_a_start_and_the_list_asked_for_once() {
    let world = world();
    assert!(world.start().await.game > 0);
    world.asked();
    taken(world.temp.path());

    assert_eq!(world.start().await, Sizes::default());

    assert_eq!(world.asked(), [MANIFEST]);
    // The jar of the game, two assets, the library of the game and three of the loader.
    assert_eq!(taken(world.temp.path())[2], 7);
}

#[tokio::test]
async fn what_broke_is_found_as_the_game_is_made_ready() {
    let world = world();
    world.start().await;
    world.asked();
    // As long as it was: its size tells nothing.
    let at = |at: &str| world.paths.minecraft.join(at);
    let jar = at("versions/1.20.1/1.20.1.jar");
    std::fs::remove_file(&jar).unwrap();
    std::fs::write(&jar, b"THE GAME").unwrap();
    let library = at("libraries/net/f/c/1/c-1.jar");
    std::fs::write(&library, b"LIB C").unwrap();
    let its = at(&format!("versions/{ID}/{ID}.jar"));
    std::fs::remove_file(&its).unwrap();
    std::fs::write(&its, b"the GAME").unwrap();

    assert_eq!(world.start().await, Sizes::default());

    assert_eq!(std::fs::read(jar).unwrap(), b"the game");
    assert_eq!(std::fs::read(library).unwrap(), b"lib c");
    assert_eq!(std::fs::read(its).unwrap(), b"the game");
}

#[tokio::test]
async fn java_is_asked_about_beside_the_look_at_the_files() {
    let world = world();
    world.start().await;
    world.pages.java.lock().unwrap().clear();
    taken(world.temp.path());
    world.start().await;
    // The first of the two looks was over long before the second began.
    let asked = std::mem::take(&mut *world.pages.java.lock().unwrap());
    let names: Vec<_> = asked.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, ["size", "look", "java"]);
    assert!(!asked[0].1, "the size of Java waits for the files");
    // And the second look alone.
    let server = world.server();
    let (tx, _rx) = unbounded_channel();
    let cancel = CancellationToken::new();
    taken(world.temp.path());
    let loader = world.play.loader(&server, tx.clone(), &cancel).await;
    let (pack, dir) = (pack(), world.temp.path().join("game"));
    let wish = wish(&server, &pack, &dir);
    let game = world.play.game(&wish, loader.unwrap(), tx, &cancel);
    game.await.unwrap();
    let asked = std::mem::take(&mut *world.pages.java.lock().unwrap());
    assert_eq!(asked, [("look", false), ("java", true)]);
}

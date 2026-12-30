//! What a start of a game takes of the disk where nothing changed on the server.

use std::io::{Cursor, Write as _};
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use mcsm_core::Error as CoreError;
use mcsm_core::http::Artifact;
use mcsm_link::{File, LoaderKind, Pack, Place, Source};
use sha2::Digest as _;
use tokio::io::AsyncRead;
use tokio_util::sync::CancellationToken;

use super::{Game, Job, OnBytes, Outside, before_start, fit, plan};
use crate::count::Does;
use crate::count::tests::{taken, threads};
use crate::own::{self, Change, Turn};
use crate::paths::Paths;

/// A manager that has these files.
struct Sends(Vec<Vec<u8>>);

#[async_trait]
impl Outside for Sends {
    async fn sent_by_manager(
        &self,
        sha512: [u8; 64],
        _: u64,
    ) -> mcsm_core::Result<Box<dyn AsyncRead + Send + Unpin>> {
        let its = self.0.iter().find(|bytes| sha(bytes) == sha512);
        Ok(Box::new(Cursor::new(its.unwrap().clone())))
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

fn sha(bytes: &[u8]) -> [u8; 64] {
    sha2::Sha512::digest(bytes).into()
}

fn jar(id: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("fabric.mod.json", options).unwrap();
    let says = format!(r#"{{"schemaVersion":1,"id":"{id}","version":"1"}}"#);
    zip.write_all(says.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

struct World {
    temp: tempfile::TempDir,
    game: Game,
    pack: Pack,
}

/// A server with `mods` mods, whose friend has ten of their own.
fn world(mods: usize) -> World {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    let jars: Vec<Vec<u8>> = (0..mods).map(|at| jar(&format!("mod{at}"))).collect();
    let files = jars.iter().enumerate().map(|(at, bytes)| File {
        place: Place::Mod,
        name: format!("mod{at}.jar"),
        title: format!("mod{at}"),
        number: None,
        size: bytes.len() as u64,
        sha512: sha(bytes),
        must: true,
        from: Source::Host,
    });
    let pack = Pack {
        list: 1,
        memory_mb: 2048,
        jvm: Vec::new(),
        modpack: None,
        files: files.collect(),
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    };
    let game = Game::of(&paths, &[1; 32], "lab", Arc::new(Sends(jars))).unwrap();
    let folder = game.folder.join("mods");
    std::fs::create_dir_all(&folder).unwrap();
    for at in 0..10 {
        std::fs::write(
            folder.join(format!("own{at}.jar")),
            jar(&format!("own{at}")),
        )
        .unwrap();
    }
    World { temp, game, pack }
}

impl World {
    /// What the work does with the folder of a game from the press to the start.
    async fn start(&self) {
        let (game, pack) = (&self.game, &self.pack);
        let cancel = CancellationToken::new();
        let job = Job {
            on: Arc::new(|_, _| {}),
            cancel: cancel.clone(),
        };
        let planned = plan(game, pack, &cancel).await.unwrap();
        let moved = self.follow();
        if !planned.settled || moved {
            let fitted = fit(game, pack, planned, &job).await.unwrap();
            if fitted.changed {
                self.follow();
            }
        }
        let turn = super::turn(&game.folder).await;
        before_start(game, &turn, pack, "1.21.1", Some(LoaderKind::Fabric)).await;
    }

    /// Whether anything was moved.
    fn follow(&self) -> bool {
        let base = ("1.21.1".to_string(), None);
        let to_bin = |_: &Path| -> crate::Result<()> { panic!("nothing goes") };
        let (game, pack) = (&self.game, Some(&self.pack));
        let done = own::change(game, Some(&base), pack, Change::Follow, Turn::Ours, &to_bin);
        let done = done.unwrap();
        assert_eq!(done.still_on.len(), 10);
        done.moved
    }
}

#[tokio::test]
async fn a_start_of_an_unchanged_server_looks_twice_and_writes_nothing() {
    let world = world(300);
    world.start().await;
    world.start().await;
    taken(world.temp.path());
    world.start().await;
    // Three folders for the plan and three for what is the friend's own, and once that
    // of the resource packs.
    assert_eq!(
        taken(world.temp.path()),
        [7, 0, 0, 0],
        "walks, opens, reads, writes"
    );
}

#[tokio::test]
async fn a_fit_that_finds_nothing_to_do_notes_nothing() {
    let world = world(3);
    world.start().await;
    world.start().await;
    let (game, pack) = (&world.game, &world.pack);
    let job = Job {
        on: Arc::new(|_, _| {}),
        cancel: CancellationToken::new(),
    };
    let planned = plan(game, pack, &job.cancel).await.unwrap();
    taken(world.temp.path());
    let fitted = fit(game, pack, planned, &job).await.unwrap();
    assert!(!fitted.changed);
    assert_eq!(taken(world.temp.path())[1..], [0, 0, 0]);
}

#[tokio::test]
async fn a_jar_that_was_exchanged_is_opened_again_and_no_other() {
    let world = world(3);
    world.start().await;
    taken(world.temp.path());
    let its = world.game.folder.join("mods/own4.jar");
    // Another mod that the server has, too: longer, so that it is seen at once.
    let bytes = jar("mod1");
    std::fs::write(&its, [bytes.as_slice(), &[0; 9]].concat()).unwrap();
    let cancel = CancellationToken::new();
    let planned = plan(&world.game, &world.pack, &cancel).await.unwrap();
    assert!(!planned.settled);
    assert_eq!(taken(world.temp.path())[1], 1);
}

#[tokio::test]
async fn what_a_manager_sends_is_not_written_by_a_thread_of_the_network() {
    let world = world(3);
    world.start().await;
    let puts = threads(&world.game.store, Does::Puts);
    assert_eq!(puts.len(), 3);
    // All of this test but the disk is on one thread.
    assert!(!puts.contains(&std::thread::current().id()));
}

#[tokio::test]
async fn whether_links_go_is_tried_once_for_a_store_and_a_folder() {
    let world = world(3);
    world.start().await;
    let tried = threads(world.temp.path(), Does::Links);
    assert_eq!(tried.len(), 1);
}

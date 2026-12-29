//! The folder a server is made in, `<parent>/.installing/<uuid>`: made, named
//! and listed once the server is whole, or removed.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_SHARING_VIOLATION,
};

use super::file_error;
use super::journal::{self, HOLDER, Noted, Outcome, is_folder};
use crate::config::remove_scratches;
use crate::job::Stragglers;
use crate::model::Server;
use crate::paths::{Paths, dir_name, simplified};
use crate::rights::{self, Use};
use crate::store::{NewFolders, Store, check_not_ours};
use crate::{Error, Result};

/// How long files that something holds open are waited for. Virus scanners do
/// that to new files for a while.
pub(super) const HELD_LIMIT: Duration = Duration::from_secs(5);
pub(super) const HELD_POLL: Duration = Duration::from_millis(100);
/// Longest path of a file that Java is told to start, in UTF-16 units. Its launcher
/// opens no longer one, whatever this Windows allows otherwise.
const MAX_PATH: usize = 259;
/// Room for a number behind a name that is taken by the time the server is made.
const NUMBER: usize = " (99)".len();

/// Removes a folder of ours, trying for as long as `limit` while something holds
/// it. `false` if it stays, with its entry.
pub(super) fn clear(noted: &Noted, limit: Duration) -> bool {
    let start = Instant::now();
    loop {
        match noted.remove() {
            Outcome::Gone => return true,
            Outcome::Held if start.elapsed() < limit => std::thread::sleep(HELD_POLL),
            Outcome::Held | Outcome::Elsewhere => return false,
        }
    }
}

/// One stage and the folders made above it.
#[derive(Clone)]
struct Place {
    noted: Noted,
    /// The folders that were made for this install. Whoever is the last to let
    /// go of the place removes those still empty.
    _made: Arc<NewFolders>,
}

/// The folder a server is made in. Dropping it removes the folder, if it is
/// still there, and its entry in the record; unless processes may still work in
/// it.
pub(crate) struct Stage {
    place: Place,
    parent: PathBuf,
    /// Of the programs that run in the folder or write to it.
    stragglers: Stragglers,
    /// Nothing is left to do for the folder.
    settled: AtomicBool,
}

impl Stage {
    /// Makes a folder under `parent`, which is made too if it is missing.
    pub(crate) fn new(paths: &Paths, store: &Store, parent: &Path) -> Result<Stage> {
        Stage::named(paths, store, parent, &Uuid::new_v4().to_string(), false)
    }

    /// `new` for a server that is copied into the folder. What is left of it goes
    /// whatever its files are called: a `server.json` among them is none that a
    /// server was made with.
    pub(crate) fn for_copy(paths: &Paths, store: &Store, parent: &Path) -> Result<Stage> {
        Stage::named(paths, store, parent, &Uuid::new_v4().to_string(), true)
    }

    /// `new` with the name the folder is to have, and whether a server is copied
    /// into it. Whatever has the name already is not touched.
    fn named(paths: &Paths, store: &Store, parent: &Path, name: &str, copy: bool) -> Result<Stage> {
        let unusable = |source: io::Error| match source.kind() {
            io::ErrorKind::StorageFull => Error::DiskFull { need: None },
            _ => Error::FolderNotWritable(parent.to_path_buf()),
        };
        let full = std::path::absolute(parent).map_err(unusable)?;
        // Before anything is made. The name stands for the server's.
        check_not_ours(paths, &full.join(name))?;
        // And before anything is downloaded, stopped or copied.
        rights::check(paths, &full, Use::Servers)?;
        let mut made = NewFolders::default();
        made.make_chosen(paths, &full, Use::Servers)
            .map_err(unusable)?;
        let parent = simplified(std::fs::canonicalize(&full).map_err(unusable)?);
        check_not_ours(paths, &parent.join(name))?;
        let holder = parent.join(HOLDER);
        let dir = holder.join(name);
        // Known now rather than after the download.
        store.check_folder(&dir)?;
        std::fs::create_dir_all(&paths.state).map_err(|source| file_error(&paths.state, source))?;

        let mut tries = 0;
        loop {
            // With the folders above: another install that ended may have taken
            // those it made away.
            match made.make_chosen(paths, &holder, Use::Servers) {
                Err(error) if error.kind() == io::ErrorKind::NotFound && tries < 10 => {
                    tries += 1;
                    continue;
                }
                made => made.map_err(unusable)?,
            }
            // Through a link the server could not be moved to its place, and
            // cleaning up would touch what is not ours.
            if !is_folder(&holder) {
                return Err(unusable(io::ErrorKind::NotADirectory.into()));
            }
            // With rights of its own, which it keeps under the server's name: the folder
            // above can be one of the user's that others may write to.
            match rights::make_folder(paths, &dir, Use::Servers) {
                // Another install that ended took the empty folder away.
                Err(error) if error.kind() == io::ErrorKind::NotFound && tries < 10 => tries += 1,
                folder => break folder.map_err(unusable)?,
            }
        }
        // Only what this call made is ever removed, so it is written down now.
        let noted = Noted::new(&paths.state.join(journal::RECORD), dir, copy)?;
        Ok(Stage {
            place: Place {
                noted,
                _made: Arc::new(made),
            },
            parent,
            stragglers: Stragglers::default(),
            settled: AtomicBool::new(false),
        })
    }

    pub(crate) fn dir(&self) -> &Path {
        self.place.noted.dir()
    }

    /// For the programs that run in the folder or write to it: once marked, the
    /// folder is left as it is.
    pub(super) fn stragglers(&self) -> &Stragglers {
        &self.stragglers
    }

    /// Where a server called `name` would go now.
    fn target(&self, store: &Store, name: &str) -> PathBuf {
        let taken = |name: &str| {
            let dir = self.parent.join(name);
            // A listed server's folder may be missing for now.
            !is_missing(&dir) || matches!(store.check_folder(&dir), Err(Error::AlreadyListed(_)))
        };
        self.parent.join(dir_name(name, &taken))
    }

    /// Fails if Windows could not start a program with this folder, or that of the
    /// server called `name`, as the current one. `tool` is the file to be started
    /// here, if any, and `server` the one to be started there.
    pub(crate) fn check_length(
        &self,
        store: &Store,
        name: &str,
        tool: Option<&str>,
        server: &str,
    ) -> Result<()> {
        let units = |path: &Path| path.as_os_str().encode_wide().count();
        let fits = |dir: &Path, file: &str, spare: usize| {
            units(dir) + spare + 1 + file.encode_utf16().count() <= MAX_PATH
        };
        let target = self.target(store, name);
        if tool.is_none_or(|tool| fits(self.dir(), tool, 0)) && fits(&target, server, NUMBER) {
            Ok(())
        } else {
            Err(Error::PathTooLong(self.parent.clone()))
        }
    }

    /// Gives the folder, which has its `server.json`, a name of its own beside the
    /// other servers and lists it. If that fails the folder is back, or gone.
    pub(crate) async fn publish(
        &self,
        store: &Store,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<Server> {
        self.publish_with(store, name, cancel, |_| {}).await
    }

    /// As [`Self::publish`], with `between` called on the folder once it has its
    /// name and before it is listed, so that a test can do what someone else
    /// may do in that moment.
    pub(crate) async fn publish_with(
        &self,
        store: &Store,
        name: &str,
        cancel: &CancellationToken,
        mut between: impl FnMut(&Path),
    ) -> Result<Server> {
        let start = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let target = self.target(store, name);
            let error = match self.place.noted.rename(self.dir(), &target) {
                Ok(true) => {
                    between(&target);
                    match store.adopt(&target) {
                        Ok(server) => {
                            // It is a server now, and nothing to clean up.
                            self.place.noted.leave();
                            self.settled.store(true, Ordering::Relaxed);
                            return Ok(server);
                        }
                        Err(error) => {
                            self.take_back(store, &target).await;
                            return Err(error);
                        }
                    }
                }
                Ok(false) => {
                    let name = self.dir().file_name().unwrap_or_default();
                    return Err(Error::Changed {
                        name: name.to_string_lossy().into_owned(),
                    });
                }
                Err(error) => error,
            };
            let code = error.raw_os_error().unwrap_or_default() as u32;
            let passing = [
                // Someone took the name just now.
                ERROR_ALREADY_EXISTS,
                ERROR_FILE_EXISTS,
                // Something holds a file open.
                ERROR_ACCESS_DENIED,
                ERROR_SHARING_VIOLATION,
            ];
            if !passing.contains(&code) || start.elapsed() > HELD_LIMIT {
                return Err(file_error(&target, error));
            }
            tokio::time::sleep(HELD_POLL).await;
        }
    }

    /// Undoes the move to `target`, or removes the folder there where that is
    /// not possible. Only the folder that was made is touched, and not even that if
    /// a listed server is there by now: then it is that server's for good.
    async fn take_back(&self, store: &Store, target: &Path) {
        let back = store.unless_listed(target, || self.place.noted.rename(target, self.dir()));
        match back {
            Some(Ok(true)) => return,
            None => {
                tracing::warn!("a new server was listed by another meanwhile and stays");
                self.place.noted.leave();
                self.settled.store(true, Ordering::Relaxed);
                return;
            }
            Some(_) => {}
        }
        let noted = self.place.noted.clone();
        let target = target.to_path_buf();
        let removing = tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            loop {
                match noted.erase_at(&target) {
                    // Something else is there, or in it.
                    Ok(()) | Err(Error::Changed { .. } | Error::HoldsServer(_)) => break,
                    Err(_) if start.elapsed() < HELD_LIMIT => std::thread::sleep(HELD_POLL),
                    Err(_) => {
                        tracing::warn!("the folder of a server that could not be listed stays");
                        break;
                    }
                }
            }
        });
        let _ = removing.await;
    }

    /// Removes the folder without holding up the other tasks. It goes on even if
    /// the caller does not wait for it.
    pub(crate) async fn discard(self) {
        let removing = tokio::task::spawn_blocking(move || self.settle());
        if removing.await.is_err() {
            tracing::warn!("removing the folder of an install broke off");
        }
    }

    fn settle(&self) {
        if self.settled.swap(true, Ordering::Relaxed) {
            return;
        }
        if self.stragglers.may_be_left() || !clear(&self.place.noted, HELD_LIMIT) {
            self.place.noted.give_up();
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.settled.load(Ordering::Relaxed) {
            return;
        }
        if self.stragglers.may_be_left() {
            self.place.noted.give_up();
            return;
        }
        match self.place.noted.remove() {
            Outcome::Gone => return,
            // Trying again would change nothing.
            Outcome::Elsewhere => {
                self.place.noted.give_up();
                return;
            }
            Outcome::Held => {}
        }
        // Waiting here would hold up whatever else this thread does.
        let place = self.place.clone();
        std::thread::spawn(move || {
            if !clear(&place.noted, HELD_LIMIT) {
                place.noted.give_up();
            }
        });
    }
}

/// Removes what installs that were cut off left behind: the folders the record
/// names, as far as each is still the very folder that was made. Whatever else
/// is there stays, and links are removed, never followed. Nothing is removed if
/// the record cannot be read. The folders that runs for the settings left among
/// the temporary files go too.
pub fn clean_leftovers(paths: &Paths) {
    remove_scratches(paths);
    journal::sweep(&paths.state.join(journal::RECORD));
}

/// Removes the file or folder at `path`, if there is one. Links are removed, not
/// followed, also inside a folder.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    let removed = std::fs::symlink_metadata(path).and_then(|found| {
        if found.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            // A link to a folder is removed as a folder.
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
        }
    });
    match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// `remove` that waits a while for files something holds open.
pub(crate) async fn remove_patiently(path: &Path) -> Result<()> {
    let start = Instant::now();
    loop {
        match remove(path) {
            Err(_) if start.elapsed() < HELD_LIMIT => tokio::time::sleep(HELD_POLL).await,
            result => return result.map_err(|source| file_error(path, source)),
        }
    }
}

fn is_missing(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::Value;

    use super::*;
    use crate::install::private::tests::{
        access_of, folder_for_all, is_as_new, others_only_read, took_over_reading,
    };
    use crate::rights::Never;
    use crate::rights::testing::{self, Locked};

    pub(in crate::install) struct Home {
        pub(in crate::install) root: tempfile::TempDir,
        pub(in crate::install) paths: Paths,
        store: Store,
    }

    impl Home {
        pub(in crate::install) fn new() -> Home {
            let root = tempfile::tempdir().unwrap();
            let paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
            let store = Store::open(&paths).unwrap();
            Home { root, paths, store }
        }

        fn stage(&self) -> Stage {
            Stage::new(&self.paths, &self.store, &self.paths.servers).unwrap()
        }

        fn record(&self) -> PathBuf {
            self.paths.state.join(journal::RECORD)
        }

        /// What the record holds.
        pub(in crate::install) fn entries(&self) -> Vec<Value> {
            match std::fs::read(self.record()) {
                Ok(body) => serde_json::from_slice(&body).unwrap(),
                Err(_) => Vec::new(),
            }
        }
    }

    fn fill(dir: &Path) {
        std::fs::create_dir_all(dir.join("world")).unwrap();
        std::fs::write(dir.join("world").join("level.dat"), "mine").unwrap();
    }

    fn filled(dir: &Path) -> bool {
        std::fs::read_to_string(dir.join("world").join("level.dat"))
            .is_ok_and(|text| text == "mine")
    }

    /// Ends the app in the middle of the install, as far as the record goes.
    fn crash(stage: Stage) -> PathBuf {
        let dir = stage.dir().to_path_buf();
        stage.place.noted.give_up();
        std::mem::forget(stage);
        dir
    }

    fn junction(link: &Path, to: &Path) {
        crate::install::private::tests::junction(link, to);
    }

    #[test]
    fn leftovers_removed_on_start() {
        let home = Home::new();
        let precious = home.root.path().join("precious");
        fill(&precious);
        let elsewhere = home.root.path().join("D");
        let left: Vec<PathBuf> = [&home.paths.servers, &elsewhere]
            .into_iter()
            .map(|parent| {
                let stage = Stage::new(&home.paths, &home.store, parent).unwrap();
                fill(stage.dir());
                // Neither is followed.
                junction(&stage.dir().join("link"), &precious);
                junction(&stage.dir().join("world").join("link"), &precious);
                let pack = stage.dir().join("pack");
                std::fs::write(&pack, "").unwrap();
                let mut read_only = std::fs::metadata(&pack).unwrap().permissions();
                read_only.set_readonly(true);
                std::fs::set_permissions(&pack, read_only).unwrap();
                crash(stage)
            })
            .collect();

        clean_leftovers(&home.paths);

        for dir in left {
            assert!(!dir.exists(), "{dir:?}");
            assert!(!dir.parent().unwrap().exists(), "its holder goes too");
        }
        assert!(filled(&precious));
        assert_eq!(home.entries(), [] as [Value; 0]);
        // Nothing to do is fine too.
        clean_leftovers(&home.paths);
    }

    #[test]
    fn an_entry_whose_folder_was_replaced_leaves_the_other_one() {
        let home = Home::new();
        let dir = crash(home.stage());
        let moved = home.root.path().join("moved");
        std::fs::rename(&dir, &moved).unwrap();
        fill(&dir);

        clean_leftovers(&home.paths);

        assert!(filled(&dir));
        assert!(moved.is_dir());
        assert_eq!(
            home.entries().len(),
            1,
            "the one that was made is still there"
        );

        std::fs::remove_dir(&moved).unwrap();
        clean_leftovers(&home.paths);

        assert!(filled(&dir));
        assert_eq!(home.entries(), [] as [Value; 0], "now it is surely gone");
    }

    #[test]
    fn an_entry_goes_only_when_its_folder_is_surely_gone() {
        let home = Home::new();
        let dir = crash(home.stage());
        std::fs::remove_dir(&dir).unwrap();
        // As if another drive had the letter.
        let mut entries = home.entries();
        entries[0]["volume"] = (entries[0]["volume"].as_u64().unwrap() ^ 1).into();
        std::fs::write(home.record(), serde_json::to_vec(&entries).unwrap()).unwrap();

        clean_leftovers(&home.paths);
        assert_eq!(home.entries(), entries);

        // Nor is anything known of a drive that is not there.
        let letter = ('D'..='Z')
            .find(|letter| !Path::new(&format!("{letter}:/")).exists())
            .unwrap();
        entries[0]["dir"] = format!("{letter}:/mc/.installing/a").into();
        std::fs::write(home.record(), serde_json::to_vec(&entries).unwrap()).unwrap();
        clean_leftovers(&home.paths);
        assert_eq!(home.entries(), entries);

        // On the drive it was made on, a folder that is deleted is gone.
        let dir = crash(home.stage());
        std::fs::remove_dir(&dir).unwrap();
        clean_leftovers(&home.paths);
        assert_eq!(home.entries(), entries, "only the unknown one is kept");
    }

    #[test]
    fn a_stage_that_could_not_be_made_leaves_what_has_its_name() {
        let home = Home::new();
        let holder = home.paths.servers.join(HOLDER);
        fill(&holder.join("taken"));
        std::fs::write(holder.join("file"), "mine").unwrap();

        for name in ["taken", "file"] {
            let result = Stage::named(&home.paths, &home.store, &home.paths.servers, name, false);
            assert!(matches!(result, Err(Error::FolderNotWritable(_))), "{name}");
        }
        clean_leftovers(&home.paths);

        assert!(filled(&holder.join("taken")));
        assert_eq!(
            std::fs::read_to_string(holder.join("file")).unwrap(),
            "mine"
        );
        assert_eq!(home.entries(), [] as [Value; 0]);
    }

    #[tokio::test]
    async fn a_replaced_stage_is_neither_published_nor_removed() {
        let home = Home::new();
        let stage = home.stage();
        let dir = stage.dir().to_path_buf();
        let moved = home.root.path().join("moved");
        std::fs::rename(&dir, &moved).unwrap();
        fill(&dir);

        let result = stage
            .publish(&home.store, "a", &CancellationToken::new())
            .await;

        assert!(matches!(result, Err(Error::Changed { .. })), "{result:?}");
        assert!(!home.paths.servers.join("a").exists());
        stage.discard().await;
        assert!(filled(&dir));
        assert!(moved.is_dir());
        assert_eq!(home.entries().len(), 1);

        // Nor when it is only dropped.
        let stage = home.stage();
        let dir = stage.dir().to_path_buf();
        std::fs::rename(&dir, home.root.path().join("moved too")).unwrap();
        fill(&dir);
        drop(stage);
        assert!(filled(&dir));
    }

    #[tokio::test]
    async fn taking_a_server_back_leaves_what_was_not_made() {
        let home = Home::new();
        let stage = home.stage();
        let target = home.paths.servers.join("a");
        fill(&target);

        stage.take_back(&home.store, &target).await;

        assert!(filled(&target));
        assert_eq!(std::fs::read_dir(stage.dir()).unwrap().count(), 0);

        // And brings back what was.
        std::fs::remove_dir_all(&target).unwrap();
        std::fs::write(stage.dir().join("jar"), "").unwrap();
        std::fs::rename(stage.dir(), &target).unwrap();
        stage.take_back(&home.store, &target).await;
        assert!(stage.dir().join("jar").is_file());
        assert!(!target.exists());
    }

    #[test]
    fn a_move_never_replaces_a_folder() {
        let home = Home::new();
        let stage = home.stage();
        let empty = home.paths.servers.join("empty");
        std::fs::create_dir(&empty).unwrap();
        let moved = stage.place.noted.rename(stage.dir(), &empty);
        assert_eq!(
            moved.unwrap_err().raw_os_error(),
            Some(ERROR_ALREADY_EXISTS as i32)
        );
        assert!(stage.dir().is_dir());
    }

    #[tokio::test]
    async fn a_stage_that_processes_may_work_in_stays() {
        let home = Home::new();
        let mut left = Vec::new();
        for dropped in [true, false] {
            let stage = home.stage();
            fill(stage.dir());
            left.push(stage.dir().to_path_buf());
            stage.stragglers().mark();
            if dropped {
                drop(stage);
            } else {
                stage.discard().await;
            }
        }
        assert!(left.iter().all(|dir| filled(dir)));
        assert_eq!(home.entries().len(), 2);

        // The next start removes them.
        clean_leftovers(&home.paths);
        assert!(left.iter().all(|dir| !dir.exists()));
        assert_eq!(home.entries(), [] as [Value; 0]);
    }

    /// A copy brings the files of the user, whatever they are called.
    #[tokio::test]
    async fn what_a_copy_left_goes_also_with_a_server_json_below_it() {
        let home = Home::new();
        let fill = |stage: &Stage| {
            let below = stage.dir().join("plugins").join("x");
            std::fs::create_dir_all(&below).unwrap();
            std::fs::write(below.join("server.json"), "{}").unwrap();
            std::fs::write(stage.dir().join("server.json"), "{}").unwrap();
        };
        let copy = || Stage::for_copy(&home.paths, &home.store, &home.paths.servers).unwrap();

        // Cut off by the end of the app.
        let stage = copy();
        fill(&stage);
        let left = crash(stage);
        clean_leftovers(&home.paths);
        assert!(!left.exists());

        // Dropped, and discarded.
        let stage = copy();
        fill(&stage);
        let dropped = stage.dir().to_path_buf();
        drop(stage);
        let stage = copy();
        fill(&stage);
        let discarded = stage.dir().to_path_buf();
        stage.discard().await;
        assert!(!dropped.exists() && !discarded.exists());
        assert_eq!(home.entries(), [] as [Value; 0]);
        assert!(!home.paths.servers.join(HOLDER).exists());

        // A listed server in it stays, as in any stage.
        let stage = copy();
        fill(&stage);
        let inner = stage.dir().join("deep").join("b");
        settle_in(&home, &inner, true);
        let kept = crash(stage);
        clean_leftovers(&home.paths);
        assert!(filled(&inner) && kept.join("plugins").exists());
    }

    /// How a server can have got into a folder of ours before that was refused.
    fn settle_in(home: &Home, dir: &Path, listed: bool) {
        fill(dir);
        if listed {
            let list = serde_json::json!([{ "id": "b", "dir": dir }]);
            std::fs::write(home.paths.state.join("servers.json"), list.to_string()).unwrap();
        } else {
            std::fs::write(dir.join("server.json"), "{}").unwrap();
        }
    }

    #[tokio::test]
    async fn a_server_inside_a_stage_outlives_its_cancel_and_the_next_start() {
        for listed in [true, false] {
            for dropped in [true, false] {
                let home = Home::new();
                let stage = home.stage();
                // Its own is no server yet.
                std::fs::write(stage.dir().join("server.json"), "{}").unwrap();
                let inner = stage.dir().join("deep").join("b");
                settle_in(&home, &inner, listed);

                if dropped {
                    drop(stage);
                } else {
                    stage.discard().await;
                }
                assert!(filled(&inner), "cancel, listed: {listed}");
                assert_eq!(home.entries().len(), 1);

                clean_leftovers(&home.paths);
                assert!(filled(&inner), "next start, listed: {listed}");
                assert_eq!(home.entries().len(), 1);

                // Once it is elsewhere the rest goes.
                std::fs::rename(&inner, home.root.path().join("b")).unwrap();
                let _ = std::fs::remove_file(home.paths.state.join("servers.json"));
                clean_leftovers(&home.paths);
                assert_eq!(home.entries(), [] as [Value; 0]);
                assert!(!home.paths.servers.join(HOLDER).exists());
            }
        }
    }

    /// Someone lists the new folder in the moment before the install does.
    #[tokio::test]
    async fn a_server_that_was_listed_by_another_meanwhile_is_not_taken_back() {
        for dropped in [true, false] {
            let home = Home::new();
            let stage = home.stage();
            let config = serde_json::json!({
                "schema": 1, "id": "a", "name": "a", "kind": "paper", "loader": null,
                "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
                "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
                "color": 0
            });
            std::fs::write(stage.dir().join("server.json"), config.to_string()).unwrap();
            fill(stage.dir());
            let target = home.paths.servers.join("a");

            let relist = |dir: &Path| {
                let seen = crate::import::Seen::of(dir).unwrap();
                home.store.relist(dir, &seen).unwrap();
            };
            let cancel = CancellationToken::new();
            let published = stage.publish_with(&home.store, "a", &cancel, relist).await;

            assert!(
                matches!(published, Err(Error::AlreadyListed(_))),
                "{published:?}"
            );
            assert!(filled(&target), "right after");
            if dropped {
                drop(stage);
            } else {
                stage.discard().await;
            }
            clean_leftovers(&home.paths);
            assert!(filled(&target) && target.join("server.json").is_file());
            assert_eq!(home.store.servers().len(), 1);
            assert_eq!(home.entries(), [] as [Value; 0]);
        }
    }

    #[tokio::test]
    async fn a_server_that_cannot_be_taken_back_stays_if_another_is_in_it() {
        let home = Home::new();
        let stage = home.stage();
        let target = home.paths.servers.join("a");
        std::fs::rename(stage.dir(), &target).unwrap();
        // In the way of moving it back.
        std::fs::create_dir(stage.dir()).unwrap();
        settle_in(&home, &target.join("b"), true);

        stage.take_back(&home.store, &target).await;

        assert!(filled(&target.join("b")));
    }

    #[test]
    fn a_server_among_the_temporary_files_outlives_the_next_start() {
        for listed in [true, false] {
            let home = Home::new();
            let run = home.paths.tmp.join(format!("settings-{}", Uuid::new_v4()));
            settle_in(&home, &run, listed);
            clean_leftovers(&home.paths);
            assert!(filled(&run));
        }
    }

    /// Moves `folder` away and puts a link to it in its place.
    fn linked(folder: &Path, to: &Path) {
        std::fs::rename(folder, to).unwrap();
        junction(folder, to);
    }

    #[test]
    fn nothing_is_removed_through_a_link_above_the_folder() {
        let mut home = Home::new();
        let above = home.root.path().join("above");
        home.paths.servers = above.join("servers");
        let dir = crash(home.stage());
        let stage = home.stage();
        fill(&dir);
        fill(stage.dir());
        let started = stage.dir().to_path_buf();
        let moved = home.root.path().join("moved");
        linked(&above, &moved);

        // The same folders are reached, but by another way than they were made.
        clean_leftovers(&home.paths);
        assert!(filled(&dir));
        assert_eq!(home.entries().len(), 2);

        // Nor when an install ends.
        drop(stage);
        assert!(filled(&started));

        std::fs::remove_dir(&above).unwrap();
        std::fs::rename(&moved, &above).unwrap();
        clean_leftovers(&home.paths);
        assert!(!dir.exists() && !started.exists());
        assert_eq!(home.entries(), [] as [Value; 0]);
    }

    #[test]
    fn a_server_that_is_taken_back_is_not_removed_through_a_link() {
        let home = Home::new();
        let stage = home.stage();
        let above = home.root.path().join("above");
        std::fs::create_dir(&above).unwrap();
        let target = above.join("a");
        fill(stage.dir());
        std::fs::rename(stage.dir(), &target).unwrap();
        linked(&above, &home.root.path().join("moved"));

        assert!(stage.place.noted.erase_at(&target).is_err());

        assert!(filled(&target));
    }

    /// Windows does not let a file that is open be replaced.
    #[test]
    fn the_record_is_written_also_while_something_reads_it() {
        let home = Home::new();
        let kept = home.stage();
        let read_for_a_moment = || {
            let file = std::fs::File::open(home.record()).unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                drop(file);
            })
        };

        let reader = read_for_a_moment();
        let stage = home.stage();
        reader.join().unwrap();
        assert_eq!(home.entries().len(), 2);

        let reader = read_for_a_moment();
        drop(stage);
        reader.join().unwrap();
        assert_eq!(home.entries().len(), 1);
        drop(kept);
    }

    /// The folder below the servers can be too long for the plain spelling when
    /// the one above is not.
    #[test]
    fn cleaning_knows_a_folder_in_use_however_long_its_path_is() {
        let mut home = Home::new();
        let full = simplified(std::fs::canonicalize(home.root.path()).unwrap());
        let left = 255 - full.as_os_str().len() - 2;
        home.paths.servers = full
            .join("d".repeat(left / 2))
            .join("e".repeat(left - left / 2));
        let stage = home.stage();

        clean_leftovers(&home.paths);

        assert!(stage.dir().is_dir());
        drop(stage);
        assert!(!home.paths.servers.exists());
    }

    #[test]
    fn a_new_server_says_that_rights_are_needed_before_anything_is_made() {
        let mut home = Home::new();
        let drive = testing::stand_in(home.root.path(), &mut home.paths);
        let _locked = Locked::new(&drive);
        for parent in [
            drive.join("servers"),
            drive.join(r"Program Files\oli\servers"),
            drive.join("empty"),
        ] {
            for made in [
                Stage::new(&home.paths, &home.store, &parent),
                Stage::for_copy(&home.paths, &home.store, &parent),
            ] {
                let told = made.err();
                assert!(
                    matches!(
                        &told,
                        Some(Error::NeedsRights { folder, what: Use::Servers }) if *folder == parent
                    ),
                    "{told:?}"
                );
            }
        }
        let deeper = Stage::new(&home.paths, &home.store, &drive.join(r"empty\deeper"));
        assert!(matches!(deeper.err(), Some(Error::NoRights(Never::Deeper))));
        assert!(!drive.join("servers").exists());
        assert!(!home.record().exists());
    }

    #[test]
    fn a_new_folder_right_below_a_drive_is_for_this_user_and_administrators_alone() {
        let mut home = Home::new();
        let drive = testing::stand_in(home.root.path(), &mut home.paths);
        let new = drive.join("new");
        let stage = Stage::new(&home.paths, &home.store, &new.join("servers")).unwrap();
        assert!(is_as_new(&new), "{}", access_of(&new));
        drop(stage);
        // What was made for it goes with it as before.
        assert!(!new.exists());

        // One that the user has stays as it is. What is made in it has rights of its
        // own, and nobody may read it who could not before.
        let theirs = drive.join("empty");
        let before = access_of(&theirs);
        let stage = Stage::new(&home.paths, &home.store, &theirs.join("servers")).unwrap();
        assert_eq!(access_of(&theirs), before);
        assert!(is_as_new(&theirs.join("servers")));
        drop(stage);

        // Servers right on the drive: the folder each is made in, and keeps the
        // rights of, is such a new one.
        let stage = Stage::new(&home.paths, &home.store, &drive).unwrap();
        let holder = drive.join(HOLDER);
        assert!(is_as_new(&holder), "{}", access_of(&holder));
        drop(stage);
    }

    #[test]
    fn a_new_folder_reached_through_a_link_to_a_drive_is_for_this_user_alone() {
        let mut home = Home::new();
        let drive = testing::stand_in(home.root.path(), &mut home.paths);
        let link = home.root.path().join("link");
        junction(&link, &drive);
        let stage = Stage::new(&home.paths, &home.store, &link.join("new")).unwrap();
        let new = drive.join("new");
        assert!(is_as_new(&new), "{}", access_of(&new));
        drop(stage);
    }

    #[tokio::test]
    async fn a_server_in_a_folder_all_may_change_is_only_read_by_others() {
        let home = Home::new();
        let theirs = home.root.path().join("games");
        folder_for_all(&theirs);
        let before = access_of(&theirs);
        for parent in [theirs.clone(), theirs.join("servers")] {
            for copy in [false, true] {
                let id = Uuid::new_v4().to_string();
                let stage = Stage::named(&home.paths, &home.store, &parent, &id, copy).unwrap();
                let holder = parent.join(HOLDER);
                // Also while it is being made.
                for folder in [&holder, stage.dir()] {
                    assert!(others_only_read(folder), "{}", access_of(folder));
                }
                fill(stage.dir());
                let config = serde_json::json!({
                    "schema": 1, "id": id, "name": "a", "kind": "paper", "loader": null,
                    "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
                    "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
                    "color": 0
                });
                std::fs::write(stage.dir().join("server.json"), config.to_string()).unwrap();

                let cancel = CancellationToken::new();
                let server = stage.publish(&home.store, "a", &cancel).await.unwrap();

                // It keeps them under its name, with all that is in it.
                assert!(others_only_read(&server.dir), "{}", access_of(&server.dir));
                for inside in ["world", r"world\level.dat", "server.json"] {
                    let inside = server.dir.join(inside);
                    assert!(took_over_reading(&inside), "{}", access_of(&inside));
                }
            }
        }
        assert!(others_only_read(&theirs.join("servers")));
        // The folder that was there is as it was.
        assert_eq!(access_of(&theirs), before);
    }
}

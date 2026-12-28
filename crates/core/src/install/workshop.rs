//! The folder BuildTools works in. Each build has a new one, which is removed
//! once the build is over: nothing an earlier build left is ever built on, or
//! run.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use uuid::Uuid;

use super::journal::Noted;
use super::stage::{HELD_LIMIT, clear};
use super::{file_error, private};
use crate::job::Stragglers;
use crate::{APP_ID, Result};

/// How many names are tried for a new folder. They are random, so a second one
/// is hardly ever needed.
const NAMES: usize = 8;

/// Where the builds of Spigot `rev` are made, each in a new folder of its own.
/// `own` is the app's folder for that.
/// BuildTools fails in folders with spaces or letters beyond ASCII, so a user
/// with such a name gets a folder all users share.
pub fn build_dir(own: &Path, program_data: &Path, rev: &str) -> PathBuf {
    Site::choose(own, program_data, rev).dir
}

/// The folder of a version and whether it is in a place all accounts of the PC
/// share.
pub(super) struct Site {
    dir: PathBuf,
    /// `ProgramData`, if the folder is there.
    shared: Option<PathBuf>,
}

impl Site {
    pub(super) fn choose(own: &Path, program_data: &Path, rev: &str) -> Site {
        let plain = own
            .to_str()
            .is_some_and(|path| path.is_ascii() && !path.contains(' '));
        let root = if plain {
            own.to_path_buf()
        } else {
            program_data.join(APP_ID).join("buildtools")
        };
        Site {
            dir: root.join(rev),
            shared: (!plain).then(|| program_data.to_path_buf()),
        }
    }

    /// Makes `dir`. In the shared place it and the folders of the app above it
    /// are private, and held until what is returned is dropped.
    fn make(&self) -> Result<Vec<File>> {
        match &self.shared {
            Some(root) => private::make(root, &self.dir),
            // The user's own folder, where no one else can write.
            None => {
                std::fs::create_dir_all(&self.dir)
                    .map_err(|source| file_error(&self.dir, source))?;
                Ok(Vec::new())
            }
        }
    }

    /// Makes a folder in `dir` that was not there.
    fn new_folder(&self) -> Result<PathBuf> {
        let mut tries = 0;
        loop {
            let name = Uuid::new_v4().simple().to_string();
            // Short, since what BuildTools makes below it is deep.
            let folder = self.dir.join(&name[..8]);
            let made = match &self.shared {
                Some(_) => private::make_new(&folder),
                None => std::fs::create_dir(&folder),
            };
            match made {
                Ok(()) => return Ok(folder),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && tries < NAMES => {
                    tries += 1;
                }
                Err(error) => return Err(file_error(&folder, error)),
            }
        }
    }
}

/// A work folder that is this build's alone. Dropping it removes it, unless
/// processes may still work in it.
pub(super) struct Workshop {
    noted: Noted,
    /// The app's folders above this one, and this one, held so that none of
    /// them can be swapped while the build goes on. Empty and `None` in the
    /// user's own folder.
    above: Vec<File>,
    own: Option<File>,
    stragglers: Stragglers,
    /// Nothing is left to do for the folder.
    settled: bool,
}

impl Workshop {
    /// A new folder at `site`, written down in `record`. `stragglers` are those
    /// of the programs that will run there.
    pub(super) fn open(site: &Site, record: &Path, stragglers: &Stragglers) -> Result<Workshop> {
        let above = site.make()?;
        let noted = Noted::new(record, site.new_folder()?, false)?;
        let mut shop = Workshop {
            noted,
            above,
            own: None,
            stragglers: stragglers.clone(),
            settled: false,
        };
        if site.shared.is_some() {
            shop.own = Some(private::keep(shop.dir())?);
        }
        Ok(shop)
    }

    pub(super) fn dir(&self) -> &Path {
        self.noted.dir()
    }

    /// Removes the folder without holding up the other tasks. It goes on even if
    /// the caller does not wait for it.
    pub(super) async fn discard(mut self) {
        let removing = tokio::task::spawn_blocking(move || self.settle(HELD_LIMIT));
        if removing.await.is_err() {
            tracing::warn!("removing the work folder of a build broke off");
        }
    }

    fn settle(&mut self, limit: Duration) {
        self.settled = true;
        // The folder itself has to be let go of to be removed. Those above it
        // stay held until it is.
        self.own = None;
        if self.stragglers.may_be_left() || !clear(&self.noted, limit) {
            self.noted.give_up();
        }
    }
}

impl Drop for Workshop {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        // Nothing is removed then, and that takes no time.
        if self.stragglers.may_be_left() {
            self.settle(Duration::ZERO);
            return;
        }
        // A build leaves much behind, and whatever else this thread does must
        // not wait for it.
        let mut shop = Workshop {
            noted: self.noted.clone(),
            above: std::mem::take(&mut self.above),
            own: self.own.take(),
            stragglers: self.stragglers.clone(),
            settled: false,
        };
        std::thread::spawn(move || shop.settle(HELD_LIMIT));
    }
}

#[cfg(test)]
mod tests {
    use super::super::journal;
    use super::super::stage::clean_leftovers;
    use super::super::stage::tests::Home;
    use super::private::tests::{folder_with, is_as_new, junction};
    use super::*;
    use crate::Error;

    /// Where a user whose name has a space builds, with `root` as ProgramData.
    fn shared(root: &Path) -> Site {
        Site::choose(
            Path::new("C:/Users/a b/AppData/Local/app/buildtools"),
            root,
            "1.0",
        )
    }

    fn open(home: &Home, site: &Site) -> Result<Workshop> {
        std::fs::create_dir_all(&home.paths.state).unwrap();
        let record = home.paths.state.join(journal::RECORD);
        Workshop::open(site, &record, &Stragglers::default())
    }

    #[tokio::test]
    async fn each_build_has_a_private_folder_of_its_own() {
        let home = Home::new();
        let root = home.root.path().join("pd");
        std::fs::create_dir(&root).unwrap();
        let first = open(&home, &shared(&root)).unwrap();
        let second = open(&home, &shared(&root)).unwrap();
        let dirs = [first.dir().to_path_buf(), second.dir().to_path_buf()];

        assert_ne!(dirs[0], dirs[1]);
        assert_eq!(home.entries().len(), 2);
        for dir in &dirs {
            assert_eq!(dir.parent().unwrap(), shared(&root).dir);
            assert_eq!(dir.file_name().unwrap().len(), 8);
            std::fs::create_dir(dir.join("half")).unwrap();
            for folder in dir.ancestors().take(4) {
                assert!(is_as_new(folder), "{}", folder.display());
            }
        }

        first.discard().await;
        second.discard().await;
        assert!(dirs.iter().all(|dir| !dir.exists()));
        assert!(home.entries().is_empty());
    }

    #[tokio::test]
    async fn the_folders_of_the_app_cannot_be_swapped_during_a_build() {
        let home = Home::new();
        let root = home.root.path().join("pd");
        std::fs::create_dir(&root).unwrap();
        let shop = open(&home, &shared(&root)).unwrap();
        let dir = shop.dir().to_path_buf();
        let moved = home.root.path().join("moved");

        for folder in dir.ancestors().take(4) {
            assert!(std::fs::rename(folder, &moved).is_err(), "{folder:?}");
        }

        shop.discard().await;
        std::fs::rename(root.join(APP_ID), &moved).unwrap();
    }

    #[test]
    fn a_work_folder_that_is_dropped_goes() {
        let home = Home::new();
        let root = home.root.path().join("pd");
        std::fs::create_dir(&root).unwrap();
        let shop = open(&home, &shared(&root)).unwrap();
        let dir = shop.dir().to_path_buf();
        std::fs::write(dir.join("half"), "").unwrap();

        drop(shop);

        let start = std::time::Instant::now();
        while dir.exists() || !home.entries().is_empty() {
            assert!(start.elapsed() < HELD_LIMIT, "still there");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_work_folder_that_processes_may_use_stays_for_the_next_start() {
        let home = Home::new();
        let root = home.root.path().join("pd");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir_all(&home.paths.state).unwrap();
        let stragglers = Stragglers::default();
        let record = home.paths.state.join(journal::RECORD);
        let shop = Workshop::open(&shared(&root), &record, &stragglers).unwrap();
        let dir = shop.dir().to_path_buf();
        stragglers.mark();

        drop(shop);

        assert!(dir.is_dir());
        assert_eq!(home.entries().len(), 1);
        clean_leftovers(&home.paths);
        assert!(!dir.exists());
        assert!(home.entries().is_empty());
    }

    #[test]
    fn an_unsafe_shared_folder_is_left_alone() {
        let home = Home::new();
        let root = home.root.path().join("pd");
        let elsewhere = home.root.path().join("elsewhere");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        let app = root.join(APP_ID);
        folder_with(&app, "(A;OICI;0x6;;;BU)");
        for _ in 0..2 {
            let result = open(&home, &shared(&root));
            assert!(matches!(result, Err(Error::UnsafeFolder(dir)) if dir == app));
            assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
            assert!(home.entries().is_empty());
            // The second time it is a link.
            if std::fs::symlink_metadata(&app).unwrap().is_dir() {
                std::fs::remove_dir(&app).unwrap();
                junction(&app, &elsewhere);
            }
        }
    }

    #[tokio::test]
    async fn the_users_own_work_folder_needs_no_check() {
        let home = Home::new();
        let own = home.root.path().join("own");
        std::fs::create_dir(&own).unwrap();
        folder_with(&own.join(APP_ID), "(A;OICI;0x6;;;BU)");
        let site = Site {
            dir: own.join(APP_ID).join("buildtools").join("1.0"),
            shared: None,
        };
        let shop = open(&home, &site).unwrap();
        let dir = shop.dir().to_path_buf();
        assert_eq!(dir.parent().unwrap(), site.dir);
        shop.discard().await;
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn a_work_folder_reached_through_a_link_is_still_removed() {
        let home = Home::new();
        let real = home.root.path().join("real");
        let link = home.root.path().join("link");
        std::fs::create_dir(&real).unwrap();
        junction(&link, &real);
        let site = Site {
            dir: link.join("buildtools").join("1.0"),
            shared: None,
        };
        let shop = open(&home, &site).unwrap();
        let dir = shop.dir().to_path_buf();
        std::fs::write(dir.join("half"), "").unwrap();

        shop.discard().await;

        assert!(!dir.exists());
        assert!(home.entries().is_empty());
    }
}

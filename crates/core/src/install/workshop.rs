//! The folder BuildTools works in. It is kept: with the sources of the last
//! build there, the next one is much faster.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

use super::stage::remove_patiently;
use super::{file_error, private};
use crate::{APP_ID, Result};

const TURN_POLL: Duration = Duration::from_millis(200);

/// Where Spigot `rev` is built. BuildTools fails in folders with spaces or
/// letters beyond ASCII, so a user with such a name gets a folder all users
/// share.
pub fn build_dir(local: &Path, program_data: &Path, rev: &str) -> PathBuf {
    Site::choose(local, program_data, rev).dir
}

/// A work folder and whether it is in a place all accounts of the PC share.
pub(super) struct Site {
    dir: PathBuf,
    /// `ProgramData`, if the folder is there.
    shared: Option<PathBuf>,
}

impl Site {
    pub(super) fn choose(local: &Path, program_data: &Path, rev: &str) -> Site {
        let plain = local
            .to_str()
            .is_some_and(|path| path.is_ascii() && !path.contains(' '));
        let root = if plain { local } else { program_data };
        Site {
            dir: root.join(APP_ID).join("buildtools").join(rev),
            shared: (!plain).then(|| program_data.to_path_buf()),
        }
    }

    /// Makes `dir`, which is the work folder or one above it.
    fn make(&self, dir: &Path) -> Result<()> {
        match &self.shared {
            Some(root) => private::make(root, dir),
            // The user's own folder, where no one else can write.
            None => std::fs::create_dir_all(dir).map_err(|source| file_error(dir, source)),
        }
    }
}

/// A work folder that is this build's alone until dropped.
pub(super) struct Workshop {
    dir: PathBuf,
    /// `<dir>.lock`, open for no one else. It has text in it while a build runs.
    lock: File,
}

impl Workshop {
    /// Waits for the folder to be free. What a build that did not end well left
    /// in it is removed: a source tree that is half there breaks the next build.
    pub(super) async fn open(site: Site) -> Result<Workshop> {
        // Before the lock, which is beside the work folder.
        if let Some(parent) = site.dir.parent() {
            site.make(parent)?;
        }
        let dir = site.dir.clone();
        let mut name = dir.clone().into_os_string();
        name.push(".lock");
        let name = PathBuf::from(name);
        let failed = |source| file_error(&name, source);
        let mut lock = loop {
            let opened = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&name);
            match opened {
                Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                    tokio::time::sleep(TURN_POLL).await;
                }
                opened => break opened.map_err(failed)?,
            }
        };
        let mut unfinished = Vec::new();
        lock.read_to_end(&mut unfinished).map_err(failed)?;
        if !unfinished.is_empty() {
            remove_patiently(&dir).await?;
        } else {
            lock.write_all(b"building").map_err(failed)?;
        }
        site.make(&dir)?;
        Ok(Workshop { dir, lock })
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Says that what is in the folder is fit for the next build.
    pub(super) fn finish(self) -> io::Result<()> {
        self.lock.set_len(0)
    }
}

#[cfg(test)]
mod tests {
    use super::private::tests::{folder_with, is_as_new, junction};
    use super::*;
    use crate::Error;

    /// Where a user whose name has a space builds, with `root` as ProgramData.
    fn shared(root: &Path) -> Site {
        Site::choose(Path::new("C:/Users/a b/AppData/Local"), root, "1.0")
    }

    #[tokio::test]
    async fn a_shared_work_folder_is_private() {
        let root = tempfile::tempdir().unwrap();
        let shop = Workshop::open(shared(root.path())).await.unwrap();
        let dir = shop.dir().to_path_buf();
        assert!(dir.starts_with(root.path()));
        std::fs::write(dir.join("half"), "").unwrap();
        for folder in dir.ancestors().take(3) {
            assert!(is_as_new(folder), "{}", folder.display());
        }
        // Not finished, so it is made anew.
        drop(shop);
        let shop = Workshop::open(shared(root.path())).await.unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert!(is_as_new(&dir));
        shop.finish().unwrap();
    }

    #[tokio::test]
    async fn the_lock_file_does_not_grow() {
        let root = tempfile::tempdir().unwrap();
        let lock = || {
            let dir = shared(root.path()).dir;
            std::fs::metadata(dir.with_file_name("1.0.lock"))
                .unwrap()
                .len()
        };
        for _ in 0..3 {
            drop(Workshop::open(shared(root.path())).await.unwrap());
            assert_eq!(lock(), 8);
        }
        let shop = Workshop::open(shared(root.path())).await.unwrap();
        shop.finish().unwrap();
        assert_eq!(lock(), 0);
    }

    #[tokio::test]
    async fn an_unsafe_shared_folder_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let app = root.path().join(APP_ID);
        folder_with(&app, "(A;OICI;0x6;;;BU)");
        for _ in 0..2 {
            let result = Workshop::open(shared(root.path())).await;
            assert!(matches!(result, Err(Error::UnsafeFolder(dir)) if dir == app));
            assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
            // The second time it is a link.
            if std::fs::symlink_metadata(&app).unwrap().is_dir() {
                std::fs::remove_dir(&app).unwrap();
                junction(&app, elsewhere.path());
            }
        }
    }

    #[tokio::test]
    async fn the_users_own_work_folder_needs_no_check() {
        let own = tempfile::tempdir().unwrap();
        folder_with(&own.path().join(APP_ID), "(A;OICI;0x6;;;BU)");
        let site = Site {
            dir: own.path().join(APP_ID).join("buildtools").join("1.0"),
            shared: None,
        };
        Workshop::open(site).await.unwrap().finish().unwrap();
    }
}

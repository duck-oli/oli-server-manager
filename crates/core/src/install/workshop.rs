//! The folder BuildTools works in. It is kept: with the sources of the last
//! build there, the next one is much faster.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

use super::file_error;
use super::stage::remove_patiently;
use crate::{APP_ID, Result};

const TURN_POLL: Duration = Duration::from_millis(200);

/// Where Spigot `rev` is built. BuildTools fails in folders with spaces or
/// letters beyond ASCII, so a user with such a name gets a folder all users
/// share.
pub fn build_dir(local: &Path, program_data: &Path, rev: &str) -> PathBuf {
    let plain = local
        .to_str()
        .is_some_and(|path| path.is_ascii() && !path.contains(' '));
    let root = if plain { local } else { program_data };
    root.join(APP_ID).join("buildtools").join(rev)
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
    pub(super) async fn open(dir: PathBuf) -> Result<Workshop> {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).map_err(|source| file_error(parent, source))?;
        }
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
        }
        lock.write_all(b"building").map_err(failed)?;
        std::fs::create_dir_all(&dir).map_err(|source| file_error(&dir, source))?;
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

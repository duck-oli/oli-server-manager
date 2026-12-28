//! What is kept for a change and how long: the files that were fetched, and
//! those that others took the place of.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use tokio_util::sync::CancellationToken;

use super::{Before, Fetch, KEPT_FOR, Thing, last_change};
use crate::backup::world::path_of;
use crate::content::list::{seconds, sha512_of};
use crate::content::{Contents, OnBytes, Sha512, lock};
use crate::files::handles::{failed, is_link, open_plain};
use crate::paths::is_file_name;
use crate::{Error, Result, places};

impl Contents {
    /// Removes what was kept for thirty days: the files that others took the
    /// place of, and what the cache has that nothing used. Once when the app
    /// starts.
    pub fn expire(&self) {
        let now = SystemTime::now();
        let is_old = |file: &Path| {
            let written = std::fs::metadata(file).and_then(|meta| meta.modified());
            written.is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > KEPT_FOR))
        };
        // What waits is not taken away from under it.
        let mut needed = HashSet::new();
        for id in self.store.ids() {
            let held = self.held(&id);
            let Some(next) = self.read_next(&id, &held) else {
                continue;
            };
            let earlier = next.earlier.iter().flat_map(|earlier| &earlier.steps);
            let steps = next.steps.iter().chain(earlier);
            let things = steps.filter_map(|step| step.then.as_ref());
            needed.extend(things.filter_map(|then| then.sha512).map(|sha| sha.hex()));
        }
        for id in self.store.ids() {
            let Some(old) = self.old_dir(&id) else {
                continue;
            };
            for file in files_in(&old) {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                if is_old(&file) && !needed.contains(&*name) {
                    let _ = std::fs::remove_file(&file);
                }
            }
            self.forget_gone(&id, &old, now);
        }
        // Nothing of a cache that is away.
        let cache = self.cache_dir().ok();
        for file in cache.iter().flat_map(|cache| files_in(cache)) {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            if is_old(&file) && !needed.contains(&*name) {
                let _ = std::fs::remove_file(&file);
            }
        }
    }

    /// Notes of the records that what was kept is gone, and drops a last
    /// change that is too old to be taken back.
    fn forget_gone(&self, id: &str, old: &Path, now: SystemTime) {
        let held = self.held(id);
        let mut changed = false;
        {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory);
            for known in record.files.values_mut() {
                let is_gone = |before: &Before| !old.join(before.sha512.hex()).exists();
                if known.before.as_ref().is_some_and(is_gone) {
                    known.before = None;
                    changed = true;
                }
            }
            let limit = seconds(now) - KEPT_FOR.as_secs() as i64;
            if last_change(record).is_some_and(|last| last.at < limit) {
                record.last_change = None;
                changed = true;
            }
        }
        if changed {
            self.save(id, &held);
        }
    }

    /// Has every file in the cache, under its hash, or fails.
    pub(super) async fn fetch(
        self: &Arc<Self>,
        fetches: Vec<Fetch>,
        on: &OnBytes,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if fetches.is_empty() {
            return Ok(());
        }
        let cache = self.cache_dir()?;
        let made = cache.clone();
        self.blocking(move |_| {
            std::fs::create_dir_all(&made).map_err(|error| failed(&made, error))
        })
        .await?;
        let total: u64 = fetches
            .iter()
            .map(|fetch| match fetch {
                Fetch::Download(artifact, _) => artifact.size.unwrap_or(0),
                Fetch::Copy(..) => 0,
            })
            .sum();
        let mut before = 0;
        for fetch in fetches {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let (sha, size) = match &fetch {
                Fetch::Download(artifact, sha) => (*sha, artifact.size.unwrap_or(0)),
                Fetch::Copy(_, sha) => (*sha, 0),
            };
            let dest = cache.join(sha.hex());
            let had = dest.clone();
            let has = self.blocking(move |_| {
                let is_it = sha512_of(&had).is_ok_and(|found| found == sha);
                if is_it {
                    // It is used, which is what keeps it.
                    touch(&had);
                } else {
                    // Half of one, or not what its name says.
                    let _ = std::fs::remove_file(&had);
                }
                is_it
            });
            match fetch {
                _ if has.await => {}
                Fetch::Download(artifact, _) => {
                    let (on, base) = (on.clone(), before);
                    let each = move |bytes: u64, _: Option<u64>| on(base + bytes, Some(total));
                    self.http.download(&artifact, &dest, &each, cancel).await?;
                }
                Fetch::Copy(from, _) => {
                    self.blocking(move |_| copy_checked(&from, &dest, &sha, None))
                        .await?;
                }
            }
            before += size;
        }
        on(total, Some(total));
        Ok(())
    }

    /// Where the files of a server are kept that others took the place of.
    pub(super) fn old_dir(&self, id: &str) -> Option<PathBuf> {
        is_file_name(id).then(|| self.state.join("content").join(id).join("old"))
    }

    /// Where what was fetched is kept, in the cache as it is chosen now.
    /// Fails if the folder that the user chose for the cache is not there,
    /// such as while its drive is away.
    pub(in crate::content) fn cache_dir(&self) -> Result<PathBuf> {
        places::at_present(&self.paths, |now| {
            now.kind_present(places::Kind::Cache)?;
            Ok(now.cache.join("content"))
        })
    }
}

/// Copies a file that goes to where it is kept, under its hash. A folder is
/// not kept: it is only ever moved, or sent to the Recycle Bin.
pub(super) fn keep(root: &Path, was: &Thing, old: &Path) -> Result<()> {
    let Some(sha512) = was.sha512 else {
        return Ok(());
    };
    std::fs::create_dir_all(old).map_err(|error| failed(old, error))?;
    let kept = old.join(sha512.hex());
    if sha512_of(&kept).is_ok_and(|found| found == sha512) {
        touch(&kept);
        return Ok(());
    }
    let _ = std::fs::remove_file(&kept);
    copy_checked(&path_of(root, &was.path), &kept, &sha512, None)?;
    // Kept from now on, whenever the file itself was written.
    touch(&kept);
    Ok(())
}

/// Notes that a file was used now.
fn touch(file: &Path) {
    let opened = OpenOptions::new().write(true).open(file);
    if let Ok(opened) = opened {
        let _ = opened.set_modified(SystemTime::now());
    }
}

/// Copies a file that is no link to a new one, which is on the disk and has
/// this hash when this returns, or is not there. With `written`, it was last
/// written then.
pub(super) fn copy_checked(
    from: &Path,
    to: &Path,
    sha512: &Sha512,
    written: Option<SystemTime>,
) -> Result<()> {
    let copied = (|| -> io::Result<()> {
        let mut source = open_plain(from)?;
        let meta = source.metadata()?;
        if is_link(&meta) || !meta.is_file() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut made = OpenOptions::new().write(true).create_new(true).open(to)?;
        io::copy(&mut source, &mut made)?;
        if let Some(written) = written {
            made.set_modified(written)?;
        }
        made.sync_all()
    })();
    let checked = copied
        .map_err(|error| crate::exchange::unwritten(to, error))
        .and_then(|()| match sha512_of(to) {
            Ok(found) if found == *sha512 => Ok(()),
            Ok(_) => Err(Error::HashMismatch {
                file: crate::exchange::name_of(from),
            }),
            Err(error) => Err(failed(to, error)),
        });
    if checked.is_err() {
        let _ = std::fs::remove_file(to);
    }
    checked
}

/// The files in a folder, none if it cannot be read.
pub(super) fn files_in(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .collect()
}

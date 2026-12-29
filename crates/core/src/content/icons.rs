//! The pictures of what is found on Modrinth: taken from Modrinth's host
//! alone, checked for being a picture that can be drawn, and kept in the cache.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use super::modrinth::Modrinth;
use super::{Contents, lock, picture};
use crate::http::{Http, hex};
use crate::provider::bad_answer;
use crate::{Error, Result, places};

/// The most one picture may weigh.
const MOST: usize = 1 << 20;
/// The most that is kept of them all.
const KEPT: u64 = 200 << 20;

/// The pictures that were fetched, in the folder that is told with each question.
#[derive(Default)]
pub struct Icons {
    /// Asks Modrinth's host and follows nowhere else. Made when first needed.
    http: OnceLock<Http>,
    /// What the kept ones weigh together, once they were counted.
    weight: Mutex<Option<u64>>,
}

impl Contents {
    /// The picture at this address of Modrinth's, to be drawn: from the cache,
    /// or fetched and kept there.
    pub async fn icon(&self, url: &str) -> Result<Vec<u8>> {
        let paths = self.paths.clone();
        // `None` while the folder the user chose for the cache is not there.
        let folder = move || {
            let folder = places::at_present(&paths, |now| {
                now.kind_present(places::Kind::Cache)?;
                Ok(now.cache.join("icons"))
            });
            folder.ok()
        };
        self.icons
            .icon(&self.modrinth, &self.http, folder, url)
            .await
    }
}

impl Icons {
    /// The picture at this address of Modrinth's, to be drawn: from the folder,
    /// if there is one, or fetched and kept there.
    pub async fn icon(
        self: &Arc<Self>,
        modrinth: &Modrinth,
        http: &Http,
        folder: impl Fn() -> Option<PathBuf> + Clone + Send + 'static,
        url: &str,
    ) -> Result<Vec<u8>> {
        if !modrinth.is_ours(url) {
            return Err(Error::BadAddress);
        }
        let name = hex(&Sha256::digest(url));
        let (had, of) = (name.clone(), folder.clone());
        let kept = blocking(move || kept_icon(&of()?, &had)).await;
        if let Some(kept) = kept.flatten() {
            return Ok(kept);
        }
        let bytes = self.icon_http(modrinth, http)?.small(url, MOST).await?;
        let picture = picture::still(bytes)
            .ok_or_else(|| bad_answer(url, "no picture of a sensible size"))?;
        let (icons, kept) = (self.clone(), picture.clone());
        blocking(move || {
            if let Some(folder) = folder() {
                icons.keep_icon(&folder, &name, &kept);
            }
        })
        .await;
        Ok(picture)
    }

    fn icon_http(&self, modrinth: &Modrinth, http: &Http) -> Result<&Http> {
        if let Some(http) = self.http.get() {
            return Ok(http);
        }
        let http = http.only_from(modrinth.our_hosts())?;
        Ok(self.http.get_or_init(|| http))
    }

    /// A picture that cannot be kept is fetched again another time.
    fn keep_icon(&self, folder: &Path, name: &str, bytes: &[u8]) {
        let written = fs::create_dir_all(folder).and_then(|()| {
            // Nothing is written through a link, to wherever that leads.
            if !is_plain_folder(folder) {
                return Ok(false);
            }
            // To its place when it is whole.
            let mut file = tempfile::NamedTempFile::new_in(folder)?;
            file.write_all(bytes)?;
            file.persist(folder.join(name))?;
            Ok(true)
        });
        match written {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                let why = error.kind();
                tracing::warn!("a picture was not kept: {why:?}");
                return;
            }
        }
        let mut weight = lock(&self.weight);
        let now = weight.map(|weight| weight + bytes.len() as u64);
        // Counted anew the first time, and whenever they are too much.
        *weight = match now {
            Some(now) if now <= KEPT => Some(now),
            _ => Some(trim(folder, KEPT)),
        };
    }
}

fn kept_icon(folder: &Path, name: &str) -> Option<Vec<u8>> {
    if !is_plain_folder(folder) {
        return None;
    }
    let path = folder.join(name);
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
    let mut bytes = Vec::new();
    (&file).take(MOST as u64 + 1).read_to_end(&mut bytes).ok()?;
    // Anything could have been written there since.
    let picture = picture::still(bytes).filter(|bytes| bytes.len() <= MOST)?;
    // It is used, which is what keeps it.
    let _ = file.set_modified(SystemTime::now());
    Some(picture)
}

/// Work that waits for the disk. `None` if it broke off.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

fn is_plain_folder(folder: &Path) -> bool {
    // A link is no folder here, whatever it leads to.
    fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir())
}

/// Removes the ones used longest ago from `folder`, if all of them together
/// weigh more than `most`, and tells what they weigh then. What the app did not
/// put there is left alone.
fn trim(folder: &Path, most: u64) -> u64 {
    let is_ours = |name: &str| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
    let mut kept: Vec<(SystemTime, u64, PathBuf)> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(is_ours))
        .filter_map(|entry| {
            let meta = entry.metadata().ok().filter(|meta| meta.is_file())?;
            Some((meta.modified().ok()?, meta.len(), entry.path()))
        })
        .collect();
    let mut weight: u64 = kept.iter().map(|(_, size, _)| size).sum();
    if weight <= most {
        return weight;
    }
    kept.sort();
    for (_, size, path) in kept {
        // Below the most by a tenth, so that not every next one is counted.
        if weight <= most - most / 10 {
            break;
        }
        if fs::remove_file(path).is_ok() {
            weight -= size;
        }
    }
    weight
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn kept(folder: &Path, name: &str, size: usize, age: u64) -> PathBuf {
        let file = folder.join(name);
        fs::write(&file, vec![0; size]).unwrap();
        let then = SystemTime::now() - Duration::from_secs(age);
        let opened = OpenOptions::new().write(true).open(&file).unwrap();
        opened.set_modified(then).unwrap();
        file
    }

    #[test]
    fn the_oldest_go_when_the_cache_is_over_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let name = |letter: &str| letter.repeat(64);
        let oldest = kept(dir.path(), &name("a"), 400, 300);
        let older = kept(dir.path(), &name("b"), 400, 200);
        let new = kept(dir.path(), &name("c"), 400, 100);
        // What the app did not put there stays, and weighs nothing.
        let other = kept(dir.path(), "notes.txt", 5000, 900);

        assert_eq!(trim(dir.path(), 1200), 1200);
        assert!(oldest.exists());

        // One more than it holds: room is made for some to come.
        assert_eq!(trim(dir.path(), 1000), 800);
        assert!(!oldest.exists() && older.exists() && new.exists() && other.exists());
    }
}

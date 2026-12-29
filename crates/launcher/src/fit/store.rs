//! The store: every file that was fetched, under its SHA-512, for all servers.
//! A file is there under that name only once all of it came. Before it is used
//! it is read once more: a game folder can hold the very file, by a hard link,
//! and whoever writes into that writes into this.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use mcsm_core::Error as CoreError;
use mcsm_core::content::{Sha512, sha512_of};
use mcsm_core::http::{Artifact, Hash};
use mcsm_link::Source;
use sha2::Digest;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

use super::record::{is_link, plain_folder};
use super::{Fetch, Game, blocking, failed};
use crate::Result;

/// How the name of a file ends that the manager is still sending.
const COMING: &str = ".coming";
/// And of one that is copied in from the friend's downloads.
const TAKEN: &str = ".taken";
const CHUNK: usize = 64 * 1024;

pub(super) fn path(store: &Path, sha512: &Sha512) -> PathBuf {
    store.join(sha512.hex())
}

fn coming(store: &Path, sha512: &Sha512) -> PathBuf {
    store.join(format!("{}{COMING}", sha512.hex()))
}

/// Makes the folder of the store, which is no link.
pub(super) fn make(store: &Path) -> Result<()> {
    std::fs::create_dir_all(store).map_err(failed(store))?;
    plain_folder(store).map(drop)
}

/// The length of the file at `path`, if it is one and no link.
fn length(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    (meta.is_file() && !is_link(&meta)).then_some(meta.len())
}

/// Whether the store has a file of this hash, as far as its name and length
/// tell. Who uses it reads it, see [`checked`].
pub(super) fn has(store: &Path, sha512: &Sha512, size: u64) -> bool {
    length(&path(store, sha512)) == Some(size)
}

/// How much of a file the manager has sent already.
pub(super) fn part(store: &Path, sha512: &Sha512, size: u64) -> u64 {
    let part = length(&coming(store, sha512));
    part.filter(|part| *part <= size).unwrap_or(0)
}

fn mismatch(name: &str) -> crate::Error {
    let file = name.to_string();
    CoreError::HashMismatch { file }.into()
}

/// The file of the store with this hash, read just now. One that is something
/// else is removed, so that it is fetched anew.
pub(super) fn checked(store: &Path, sha512: &Sha512, name: &str) -> Result<PathBuf> {
    let file = path(store, sha512);
    match sha512_of(&file) {
        Ok(found) if found == *sha512 => Ok(file),
        Ok(_) => {
            // A game folder that has it keeps its own name for it.
            let _ = std::fs::remove_file(&file);
            Err(mismatch(name))
        }
        Err(error) => Err(failed(&file)(error).into()),
    }
}

/// Fetches a file into the store. `on` is told how much of what was lacking
/// came. Of a file of the manager's, what came stays when it breaks off, and
/// the next time goes on from there.
pub(super) async fn fetch(
    game: &Game,
    file: &Fetch,
    on: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    let store = &game.store;
    let dest = path(store, &file.sha512);
    // One that is there and is something else gives way.
    let _ = std::fs::remove_file(&dest);
    match &file.from {
        Source::Modrinth { url, .. } => {
            let artifact = Artifact {
                url: url.clone(),
                file_name: file.name.clone(),
                hash: Some(Hash::Sha512(file.sha512.hex())),
                size: Some(file.size),
            };
            let told = |done: u64, _: Option<u64>| on(done);
            let outside = &game.outside;
            outside.download(&artifact, &dest, &told, cancel).await?;
            // Whatever answered: it is this file, or it is not kept.
            let (store, sha512, name) = (store.clone(), file.sha512, file.name.clone());
            blocking(move || checked(&store, &sha512, &name).map(drop)).await
        }
        Source::Host => from_manager(game, file, on, cancel).await,
        // The friend brings it, see `take`.
        Source::Web { .. } => Ok(()),
    }
}

/// Opens the file that what the manager sends is written to, and reads what is
/// in it: how much that is, and the digest so far.
fn open_part(path: &Path, size: u64) -> Result<(File, sha2::Sha512, u64)> {
    let mut options = OpenOptions::new();
    let options = options.read(true).write(true).create(true).truncate(false);
    // A link is opened itself, and not what it leads to.
    let options = options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let mut file = options.open(path).map_err(failed(path))?;
    let meta = file.metadata().map_err(failed(path))?;
    if !meta.is_file() || is_link(&meta) {
        let name = path.file_name().unwrap_or_default();
        let name = name.to_string_lossy().into_owned();
        return Err(CoreError::Link { name }.into());
    }
    if meta.len() > size {
        file.set_len(0).map_err(failed(path))?;
    }
    let mut digest = sha2::Sha512::new();
    let mut have = 0u64;
    let mut buffer = vec![0u8; CHUNK];
    loop {
        match file.read(&mut buffer).map_err(failed(path))? {
            0 => break,
            read => {
                digest.update(&buffer[..read]);
                have += read as u64;
            }
        }
    }
    file.seek(SeekFrom::End(0)).map_err(failed(path))?;
    Ok((file, digest, have))
}

async fn from_manager(
    game: &Game,
    file: &Fetch,
    on: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    let part = coming(&game.store, &file.sha512);
    let (path, size) = (part.clone(), file.size);
    let (mut out, mut digest, mut have) = blocking(move || open_part(&path, size)).await?;
    let began = have;
    if have < file.size {
        let mut sent = game.outside.sent_by_manager(file.sha512.0, have).await?;
        let mut buffer = vec![0u8; CHUNK];
        loop {
            let read = cancel.run_until_cancelled(sent.read(&mut buffer)).await;
            let read = match read {
                None => return Err(CoreError::Cancelled.into()),
                // What came stays for the next time.
                Some(Err(_)) => return Err(CoreError::Offline.into()),
                Some(Ok(0)) => break,
                Some(Ok(read)) => read,
            };
            // More than the list says is another file, and could fill the disk.
            if have + read as u64 > file.size {
                drop(out);
                let _ = std::fs::remove_file(&part);
                return Err(mismatch(&file.name));
            }
            // A blocking write: nothing is left running if this is dropped.
            out.write_all(&buffer[..read]).map_err(failed(&part))?;
            digest.update(&buffer[..read]);
            have += read as u64;
            on(have - began);
        }
    }
    if have < file.size {
        return Err(CoreError::Offline.into());
    }
    let whole = digest.finalize()[..] == file.sha512.0;
    let kept = out.sync_all();
    drop(out);
    if !whole {
        let _ = std::fs::remove_file(&part);
        return Err(mismatch(&file.name));
    }
    kept.map_err(failed(&part))?;
    let dest = self::path(&game.store, &file.sha512);
    Ok(std::fs::rename(&part, &dest).map_err(failed(&dest))?)
}

/// Copies the file at `from` into the store if it is one of `wanted`, by its
/// length and its hash.
pub(super) fn take(store: &Path, from: &Path, wanted: &[(u64, Sha512)]) -> Result<bool> {
    let Some(size) = length(from) else {
        return Ok(false);
    };
    if !wanted.iter().any(|(wanted, _)| *wanted == size) {
        return Ok(false);
    }
    let found = sha512_of(from).map_err(failed(from))?;
    if !wanted.contains(&(size, found)) {
        return Ok(false);
    }
    make(store)?;
    let dest = path(store, &found);
    if has(store, &found, size) && sha512_of(&dest).is_ok_and(|there| there == found) {
        return Ok(true);
    }
    let copy = store.join(format!("{}{TAKEN}", found.hex()));
    let copied = std::fs::copy(from, &copy).map_err(failed(&copy));
    // The copy is what was read, or it is not kept.
    let same = copied.is_ok() && sha512_of(&copy).is_ok_and(|there| there == found);
    if !same {
        let _ = std::fs::remove_file(&copy);
        copied?;
        return Ok(false);
    }
    match std::fs::rename(&copy, &dest) {
        Ok(()) => Ok(true),
        Err(error) => {
            let _ = std::fs::remove_file(&copy);
            Err(failed(&dest)(error).into())
        }
    }
}

/// Lays the file of the store at `to`, where nothing is: the very file under
/// another name, or a copy where the drive does not do that.
pub(super) fn lay(file: &Path, to: &Path, sha512: &Sha512, name: &str) -> Result<()> {
    if let Some(above) = to.parent() {
        std::fs::create_dir_all(above).map_err(failed(above))?;
    }
    if std::fs::hard_link(file, to).is_ok() {
        return Ok(());
    }
    match std::fs::copy(file, to) {
        Ok(_) if sha512_of(to).is_ok_and(|found| found == *sha512) => Ok(()),
        Ok(_) => Err(mismatch(name)),
        Err(error) if error.kind() == ErrorKind::StorageFull => {
            Err(CoreError::DiskFull { need: None }.into())
        }
        Err(error) => Err(failed(to)(error).into()),
    }
}

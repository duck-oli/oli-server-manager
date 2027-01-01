//! The store: every file that was fetched, under its SHA-512, for all servers.
//! A file is there under that name only once all of it came. Before it is used
//! it is read once more.
//!
//! A game folder has the very file of the store, by a hard link, only where
//! neither the game nor the app writes: the jars and zips of its mods, resource
//! packs and shaders. All else is a copy of its own.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use mcsm_core::Error as CoreError;
use mcsm_core::content::{Sha512, sha512_of};
use mcsm_core::http::{Artifact, Hash};
use mcsm_link::Source;
use sha2::Digest;
use tokio::io::AsyncReadExt;
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

use super::record::{is_link, plain_folder};
use super::{Fetch, Game, IDLE, blocking, failed, tidy};
use crate::Result;
use crate::count::{Does, count};

/// How the name of a file ends that the manager is still sending.
const COMING: &str = ".coming";
/// And of one that is copied in from the friend's downloads.
const TAKEN: &str = ".taken";
const CHUNK: usize = 64 * 1024;
/// How much is written in one piece, if so much is there.
const AT_ONCE: usize = 256 * 1024;

/// One fetches a hash at a time, whichever servers lack it.
static FETCHING: LazyLock<Mutex<HashMap<[u8; 64], Turn>>> = LazyLock::new(Default::default);

/// Held by whoever fetches one hash.
type Turn = Arc<tokio::sync::Mutex<()>>;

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
        Ok(found) if found == *sha512 => {
            tidy::mark(store, sha512);
            Ok(file)
        }
        Ok(_) => {
            // A game folder that has it keeps its own name for it.
            let _ = std::fs::remove_file(&file);
            Err(mismatch(name))
        }
        Err(error) => Err(failed(&file)(error).into()),
    }
}

/// `work`, as long as nobody stops it and it does not stay silent for too long:
/// the other side can keep a connection open and send nothing.
async fn patient<T>(cancel: &CancellationToken, work: impl Future<Output = T>) -> Result<T> {
    match cancel
        .run_until_cancelled(tokio::time::timeout(IDLE, work))
        .await
    {
        None => Err(CoreError::Cancelled.into()),
        Some(Err(_)) => Err(CoreError::Offline.into()),
        Some(Ok(done)) => Ok(done),
    }
}

/// Fetches a file into the store, unless it is there by now. `on` is told how
/// much of what was lacking came. Of a file of the manager's, what came stays
/// when it breaks off, and the next time goes on from there.
pub(super) async fn fetch(
    game: &Game,
    file: &Fetch,
    on: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    let turn = {
        let mut fetching = FETCHING.lock().unwrap_or_else(PoisonError::into_inner);
        fetching.entry(file.sha512.0).or_default().clone()
    };
    let Some(turn) = cancel.run_until_cancelled(turn.lock_owned()).await else {
        return Err(CoreError::Cancelled.into());
    };
    let turn = Arc::new(turn);
    let store = &game.store;
    let is_there = {
        let (store, sha512, size, name) =
            (store.clone(), file.sha512, file.size, file.name.clone());
        // One that is something else is removed by this.
        blocking(move || Ok(has(&store, &sha512, size) && checked(&store, &sha512, &name).is_ok()))
    };
    if is_there.await? {
        return Ok(());
    }
    let mut gone = Ok(());
    for from in std::iter::once(&file.from).chain(&file.also) {
        match fetch_from(game, file, from, &turn, on, cancel).await {
            Err(crate::Error::Gone(name)) => gone = Err(crate::Error::Gone(name)),
            done => return done,
        }
    }
    gone
}

/// [`fetch`] from one of its sources, for who has the `turn` of the file.
async fn fetch_from(
    game: &Game,
    file: &Fetch,
    from: &Source,
    turn: &Arc<OwnedMutexGuard<()>>,
    on: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    let store = &game.store;
    match from {
        Source::Modrinth { url, .. } => {
            let artifact = Artifact {
                url: url.clone(),
                file_name: file.name.clone(),
                hash: Some(Hash::Sha512(file.sha512.hex())),
                size: Some(file.size),
            };
            let dest = path(store, &file.sha512);
            // A task of its own that has the turn: who stops it does not wait, and who
            // comes next does until the disk has let go of what came.
            let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
            let (stop, turn) = (cancel.child_token(), turn.clone());
            let _gone = stop.clone().drop_guard();
            let outside = game.outside.clone();
            let work = tokio::spawn(async move {
                let _turn = turn;
                let on = move |done: u64, _: Option<u64>| {
                    let _ = tell.send(done);
                };
                outside.download(&artifact, &dest, &on, &stop).await
            });
            let download = async {
                while let Some(done) = told.recv().await {
                    on(done);
                }
                work.await
            };
            match cancel.run_until_cancelled(download).await {
                None => return Err(CoreError::Cancelled.into()),
                Some(Err(_)) => return Err(crate::Error::NotWritten),
                Some(Ok(Err(CoreError::HttpStatus(404 | 410)))) => {
                    return Err(crate::Error::Gone(file.name.clone()));
                }
                Some(Ok(done)) => done?,
            }
            // Whatever answered: it is this file, or it is not kept.
            let (store, sha512, name) = (store.clone(), file.sha512, file.name.clone());
            blocking(move || checked(&store, &sha512, &name).map(drop)).await
        }
        Source::Host => from_manager(game, file, turn, on, cancel).await,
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

/// Bytes are written, and files put in their places, off the threads of the network: the
/// voice and the game go on there. Each such work holds the `turn` of the file, as it goes
/// on where nobody waits for it any more.
async fn from_manager(
    game: &Game,
    file: &Fetch,
    turn: &Arc<OwnedMutexGuard<()>>,
    on: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    let part = coming(&game.store, &file.sha512);
    let (path, size, held) = (part.clone(), file.size, turn.clone());
    let opened = blocking(move || {
        let _held = held;
        open_part(&path, size)
    });
    let (mut out, mut digest, mut have) = opened.await?;
    let began = have;
    // One of which all came before it was looked at is only looked at.
    if have < file.size {
        let sent = game.outside.sent_by_manager(file.sha512.0, have);
        let mut sent = patient(cancel, sent).await??;
        let mut buffer = vec![0u8; AT_ONCE];
        let mut ended = None;
        while ended.is_none() {
            let mut came = 0;
            // All that is there by now goes in one piece, for which nothing is waited.
            while came < buffer.len() && ended.is_none() {
                let more = sent.read(&mut buffer[came..]);
                let read = match came {
                    0 => patient(cancel, more).await,
                    _ => tokio::select! {
                        biased;
                        read = more => Ok(read),
                        () = std::future::ready(()) => break,
                    },
                };
                match read {
                    Ok(Ok(0)) => ended = Some(Ok(())),
                    Ok(Ok(read)) => came += read,
                    Ok(Err(_)) => ended = Some(Err(CoreError::Offline.into())),
                    Err(stop) => ended = Some(Err(stop)),
                }
            }
            // More than the list says is another file, and could fill the disk.
            if have + came as u64 > file.size {
                let held = turn.clone();
                let gone = blocking(move || {
                    let _held = held;
                    drop(out);
                    let _ = std::fs::remove_file(&part);
                    Ok(())
                });
                gone.await?;
                return Err(mismatch(&file.name));
            }
            if came == 0 {
                continue;
            }
            // What came stays for the next time, however it ends.
            let (path, held) = (part.clone(), turn.clone());
            let written = blocking(move || {
                let _held = held;
                count(Does::Puts, &path);
                out.write_all(&buffer[..came]).map_err(failed(&path))?;
                digest.update(&buffer[..came]);
                Ok((out, digest, buffer))
            });
            (out, digest, buffer) = written.await?;
            have += came as u64;
            on(have - began);
        }
        ended.unwrap_or(Ok(()))?;
    }
    if have < file.size {
        return Err(CoreError::Offline.into());
    }
    let dest = self::path(&game.store, &file.sha512);
    let (wanted, name, held) = (file.sha512, file.name.clone(), turn.clone());
    let kept = blocking(move || {
        let _held = held;
        if digest.finalize()[..] != wanted.0 {
            drop(out);
            let _ = std::fs::remove_file(&part);
            return Err(mismatch(&name));
        }
        out.sync_all().map_err(failed(&part))?;
        drop(out);
        Ok(std::fs::rename(&part, &dest).map_err(failed(&dest))?)
    });
    kept.await
}

/// Takes the file at `from`, which the app made itself in the folder of the
/// store, into the store under its hash, and tells that and its length.
pub(super) fn keep(store: &Path, from: &Path) -> Result<(Sha512, u64)> {
    let sha512 = sha512_of(from).map_err(failed(from))?;
    let size = length(from).unwrap_or(0);
    let dest = path(store, &sha512);
    tidy::mark(store, &sha512);
    if has(store, &sha512, size) && sha512_of(&dest).is_ok_and(|there| there == sha512) {
        return Ok((sha512, size));
    }
    std::fs::rename(from, &dest).map_err(failed(&dest))?;
    Ok((sha512, size))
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
    // Also one that a copy keeps the old time of is new here.
    tidy::mark(store, &found);
    if has(store, &found, size) && sha512_of(&dest).is_ok_and(|there| there == found) {
        return Ok(true);
    }
    let copy = store.join(format!("{}{TAKEN}", found.hex()));
    // One that an earlier try left is the app's own.
    let _ = std::fs::remove_file(&copy);
    // The copy is what was read, or it is not kept.
    if let Err(error) = copy_new(from, &copy, &found) {
        return match error {
            crate::Error::Core(CoreError::ChangedOnDisk(_)) => Ok(false),
            error => Err(error),
        };
    }
    match std::fs::rename(&copy, &dest) {
        Ok(()) => Ok(true),
        Err(error) => {
            let _ = std::fs::remove_file(&copy);
            Err(failed(&dest)(error).into())
        }
    }
}

/// Makes at `to`, where nothing is, a copy of the file at `from`, which has
/// this hash, written when that was. It never writes into a file that is there,
/// and what it made is not left if it is not that file.
pub(crate) fn copy_new(from: &Path, to: &Path, sha512: &Sha512) -> Result<()> {
    if let Some(above) = to.parent() {
        std::fs::create_dir_all(above).map_err(failed(above))?;
    }
    let mut source = File::open(from).map_err(failed(from))?;
    let mut made = match OpenOptions::new().write(true).create_new(true).open(to) {
        Ok(made) => made,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let name = to.file_name().unwrap_or_default();
            let name = name.to_string_lossy().into_owned();
            return Err(CoreError::Exists { name }.into());
        }
        Err(error) => return Err(failed(to)(error).into()),
    };
    let copied = std::io::copy(&mut source, &mut made).and_then(|_| {
        let written = source.metadata()?.modified()?;
        made.set_modified(written)?;
        made.sync_all()
    });
    drop(made);
    let whole = copied
        .map_err(failed(to))
        .and_then(|()| match sha512_of(to) {
            Ok(found) if found == *sha512 => Ok(()),
            _ => Err(CoreError::ChangedOnDisk(from.to_path_buf())),
        });
    if whole.is_err() {
        let _ = std::fs::remove_file(to);
    }
    Ok(whole?)
}

/// Lays the file of the store at `to`, where nothing is. With `link` it is the
/// very file under another name, where the drive does that: only for what
/// nobody writes to. Else, and where it does not, a copy of its own.
pub(super) fn lay(file: &Path, to: &Path, sha512: &Sha512, link: bool) -> Result<()> {
    if let Some(above) = to.parent() {
        std::fs::create_dir_all(above).map_err(failed(above))?;
    }
    if link && std::fs::hard_link(file, to).is_ok() {
        return Ok(());
    }
    copy_new(file, to, sha512)
}

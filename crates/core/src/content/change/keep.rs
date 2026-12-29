//! What is kept for a change and how long: the files that were fetched, and
//! those that others took the place of.
//!
//! Nothing is deleted here but what the app put there itself, by the names
//! it gives. Where the files of a server are kept that is a file named by
//! its hash, and `own-<uuid>.part` for one that is being written. In the
//! cache it is a file named by its hash, and `own-<uuid>` with or without
//! `.part` for one that is fetched. A folder that is a link, or is reached
//! through one, is not looked through and not written into.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_OPEN_REPARSE_POINT};

use super::{Before, Fetch, KEPT_FOR, Thing, last_change};
use crate::backup::Backups;
use crate::backup::place::Home;
use crate::backup::world::path_of;
use crate::content::list::{seconds, sha512_of};
use crate::content::{Contents, MAX_CARRIED, OnBytes, Sha512, kind_of, lock};
use crate::files::handles::{self, failed, is_link, open_plain};
use crate::friends::Friends;
use crate::http::{Artifact, Hash};
use crate::packs::{has_left_behind, players_dir, unless_coming};
use crate::paths::is_file_name;
use crate::plans::PlanStore;
use crate::store::read_up_to;
use crate::{Error, Result, places};

impl Contents {
    /// Removes what was kept for thirty days: the files that others took the
    /// place of, and what the cache has that nothing used. Only what the app
    /// put there, by its names, in folders that are no links. Once when the app
    /// starts, as [`Self::expire_packs`].
    pub fn expire(&self) {
        let now = SystemTime::now();
        // What waits is not taken away from under it.
        let mut needed = HashSet::new();
        // What is noted of a server that was taken off the list goes after as
        // long, and waits for it until then.
        let mut off = Vec::new();
        for (id, mark) in self.unlisted() {
            let back = self.store.if_listed(&id, || std::fs::remove_file(&mark));
            if back.is_none() {
                self.forget_left(&id, &mark);
                if mark.exists() {
                    off.push(id);
                }
            }
        }
        // Looked at after the marks: one that was added again meanwhile is in
        // the list or among those.
        for id in self.store.ids().into_iter().chain(off) {
            let held = self.held(&id);
            let Some(next) = self.read_next(&id, &held) else {
                continue;
            };
            let earlier = next.earlier.iter().flat_map(|earlier| &earlier.steps);
            let steps = next.steps.iter().chain(earlier);
            let things = steps.filter_map(|step| step.then.as_ref());
            needed.extend(things.filter_map(|then| then.sha512).map(|sha| sha.hex()));
        }
        let expire = |folder: &Path, at: Place| {
            for file in own_files(folder, at) {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                if is_old(&file, now) && !needed.contains(&*name) {
                    let _ = std::fs::remove_file(&file);
                }
            }
        };
        for id in self.store.ids() {
            let Some(old) = self.old_dir(&id) else {
                continue;
            };
            if is_plain(&old, OLD_DEPTH) {
                expire(&old, Place::Kept);
            }
            self.forget_gone(&id, &old, now);
        }
        // Nothing of a cache that is away.
        if let Ok(cache) = self.cache_dir()
            && is_plain(&cache, 1)
        {
            expire(&cache, Place::Cache);
        }
    }

    /// Removes the copies of modpacks for friends that nothing can come back to,
    /// however old they are.
    pub fn expire_packs(&self, backups: &Backups) {
        for id in self.store.ids() {
            // With whoever has the folder already, and only while nothing is done
            // with the backups: it is asked for anew for each, so that nobody
            // waits for more than one.
            let open = |dir: &Path| {
                let turn = backups.turn_now(&id).ok_or_else(|| Error::InUse {
                    name: "backups".to_string(),
                })?;
                Ok((turn, backups.open(&id, dir)?))
            };
            if let Err(error) = self.drop_packs(&id, open) {
                let why = kind_of(&error);
                tracing::info!(server = id, "the copies of modpacks stay for now: {why}");
            }
        }
    }

    /// Removes the copies of modpacks for friends of a listed server that
    /// neither what is noted of it nor one of its whole backups names. Those
    /// that a friend is just being sent stay for the next time. Fails, and
    /// removes none, where something that may name one cannot be read. `open`
    /// gives the folder of the backups, and what is held while it is read.
    pub(crate) fn drop_packs<T>(
        &self,
        id: &str,
        open: impl Fn(&Path) -> Result<(T, Arc<Home>)>,
    ) -> Result<()> {
        let folder = players_dir(&self.state, id);
        if !is_file_name(id) || !is_plain(&folder, OLD_DEPTH) || has_left_behind(&folder) {
            return Ok(());
        }
        let names = own_files(&folder, Place::Kept).into_iter();
        let names = names.filter_map(|file| file.file_name()?.to_str().map(str::to_string));
        let mut spare: Vec<String> = names.filter(|name| name.len() == 128).collect();
        self.keep_noted(id, &mut spare)?;
        if spare.is_empty() {
            return Ok(());
        }
        // Before what is noted is read for the last time: a backup that is put
        // back meanwhile is noted by then.
        if let Some(dir) = PlanStore::open(&self.paths).get(id)?.backup.dir {
            let backups = open(&dir)?.1.full_listing()?;
            if backups.unreadable > 0 {
                return Ok(());
            }
            for backup in backups.backups {
                // Opened for each: who backs up waits for the folder.
                let (_held, home) = open(&dir)?;
                let said = home.full_carried(&backup.id)?;
                if let Some(said) = said {
                    keep_named(&mut spare, &said);
                }
            }
        }
        // The folder may have been changed since that was asked first, and what
        // was looked through be the new one. It is noted before that is taken.
        if has_left_behind(&folder) {
            return Ok(());
        }
        unless_coming(&folder, || {
            self.keep_noted(id, &mut spare)?;
            for name in &spare {
                let _ = remove_unused(&folder.join(name));
            }
            Ok(())
        })
    }

    /// Takes those out of `spare` that something noted of the server names. In
    /// this order: what is noted moves from each to one after it.
    fn keep_noted(&self, id: &str, spare: &mut Vec<String>) -> Result<()> {
        let (content, undo) = (self.state.join("content"), self.state.join("undo"));
        for file in [
            content.join(format!("{id}.restored.json")),
            undo.join(format!("{id}.next")),
            undo.join(format!("{id}.json")),
            content.join(format!("{id}.json")),
        ] {
            let bytes = match read_up_to(&file, 2 * MAX_CARRIED) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(failed(&file, error)),
            };
            // One that was cut short may have named any.
            if serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_err() {
                return Err(failed(&file, ErrorKind::InvalidData.into()));
            }
            keep_named(spare, &bytes);
        }
        Ok(())
    }

    /// Drops what a server that was taken off the list left, if that was
    /// long enough ago. Both are asked right at the deleting: it may have been
    /// added again since the clean-up began, and taken off again.
    fn forget_left(&self, id: &str, mark: &Path) {
        if !is_old(mark, SystemTime::now()) {
            return;
        }
        // The turns to write first: who writes a record, or numbers a list for
        // friends, asks the list of the servers in it.
        let writing = lock(&self.writing);
        let friends = Friends::at(&self.state);
        let turn = friends.turn();
        // No server gets the id until this is done.
        self.store.unless_has(id, || {
            if is_old(mark, SystemTime::now()) {
                self.warn_of_friends(id, turn.discard(id));
                self.forget_held(&writing, id);
            }
        });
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
                }
                is_it
            });
            match fetch {
                _ if has.await => {}
                Fetch::Download(artifact, _) => {
                    let (on, base) = (on.clone(), before);
                    let each = move |bytes: u64, _: Option<u64>| on(base + bytes, Some(total));
                    // Under a name of its own, and to its place when it is
                    // whole: another change may fetch the same just now.
                    let own = cache.join(format!("own-{}", Uuid::new_v4()));
                    self.http.download(&artifact, &own, &each, cancel).await?;
                    self.blocking(move |_| publish(&own, &dest, &sha)).await?;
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

    /// Has one file in the cache under its hash, and says where it is: the
    /// one that is there, or what is downloaded from `url`, which has to be
    /// `size` bytes of this hash. For the files of a modpack, several of
    /// which are fetched at once. `name` is what an error calls it.
    pub(crate) async fn cached(
        &self,
        url: &str,
        name: &str,
        sha512: Sha512,
        size: u64,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<PathBuf> {
        let cache = self.cache_dir()?;
        let dest = cache.join(sha512.hex());
        let had = dest.clone();
        let has = self.blocking(move |_| {
            std::fs::create_dir_all(&cache).map_err(|error| failed(&cache, error))?;
            let is_it = sha512_of(&had).is_ok_and(|found| found == sha512);
            if is_it {
                // It is used, which is what keeps it.
                touch(&had);
            }
            Ok(is_it)
        });
        if !has.await? {
            let artifact = Artifact {
                url: url.to_string(),
                file_name: name.to_string(),
                hash: Some(Hash::Sha512(sha512.hex())),
                size: Some(size),
            };
            // Under a name of its own, as in `fetch`.
            let own = dest.with_file_name(format!("own-{}", Uuid::new_v4()));
            self.http.download(&artifact, &own, on, cancel).await?;
            let to = dest.clone();
            self.blocking(move |_| publish(&own, &to, &sha512)).await?;
        }
        Ok(dest)
    }

    /// Where the files of a server are kept that others took the place of.
    pub(super) fn old_dir(&self, id: &str) -> Option<PathBuf> {
        is_file_name(id).then(|| self.state.join("content").join(id).join("old"))
    }

    /// Where what was fetched is kept, in the cache as it is chosen now.
    /// Fails if the folder that the user chose for the cache is not there,
    /// such as while its drive is away.
    pub(crate) fn cache_dir(&self) -> Result<PathBuf> {
        places::at_present(&self.paths, |now| {
            now.kind_present(places::Kind::Cache)?;
            Ok(now.cache.join("content"))
        })
    }
}

/// Whether a file was written longer ago than what is kept is kept for.
fn is_old(file: &Path, now: SystemTime) -> bool {
    let written = std::fs::symlink_metadata(file).and_then(|meta| meta.modified());
    written.is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > KEPT_FOR))
}

/// Copies a file that goes to where it is kept, under its hash. A folder is
/// not kept: it is only ever moved, or sent to the Recycle Bin.
pub(super) fn keep(root: &Path, was: &Thing, old: &Path) -> Result<()> {
    let Some(sha512) = was.sha512 else {
        return Ok(());
    };
    std::fs::create_dir_all(old).map_err(|error| failed(old, error))?;
    // Nothing is written through a link, to wherever that leads.
    if !is_plain(old, OLD_DEPTH) {
        return Err(Error::Link {
            name: crate::exchange::name_of(old),
        });
    }
    let kept = old.join(sha512.hex());
    if sha512_of(&kept).is_ok_and(|found| found == sha512) {
        touch(&kept);
        return Ok(());
    }
    copy_checked(&path_of(root, &was.path), &kept, &sha512, None)?;
    // Kept from now on, whenever the file itself was written.
    touch(&kept);
    Ok(())
}

/// Takes the hashes out of `spare` that are anywhere in `said`, so also where a
/// later version of the app wrote them.
fn keep_named(spare: &mut Vec<String>, said: &[u8]) {
    let said = String::from_utf8_lossy(said);
    spare.retain(|name| !said.contains(name.as_str()));
}

/// Deletes a file unless anybody has it open.
fn remove_unused(file: &Path) -> Result<()> {
    let held = OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(file);
    handles::remove(held.map_err(|error| failed(file, error))?, file)
}

/// How many folders from `old` upwards are the app's own to make: `old`,
/// that of the server, and `content`. The copies of modpacks are as deep, in
/// `friends`.
pub(super) const OLD_DEPTH: usize = 3;

/// Whether `folder` is a folder and no link, and so are the `depth - 1`
/// folders above it.
pub(super) fn is_plain(folder: &Path, depth: usize) -> bool {
    let mut folders = folder.ancestors().take(depth);
    folders.all(|folder| {
        let meta = std::fs::symlink_metadata(folder);
        meta.is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
    })
}

/// Where the app keeps files of contents. Each has its own names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    /// `old` of a server: the files that others took the place of.
    Kept,
    /// What was fetched, for all servers.
    Cache,
}

/// Whether a file of this name is one the app puts there: one named by its
/// hash, or one that is being written. Only in the cache a whole file has a
/// name of the second sort, while it is fetched from an address.
fn is_own_name(name: &str, at: Place) -> bool {
    let is_hash = name.len() == 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    let own = name.strip_prefix("own-");
    let own = own.and_then(|own| match (own.strip_suffix(".part"), at) {
        (Some(part), _) => Some(part),
        (None, Place::Cache) => Some(own),
        (None, Place::Kept) => None,
    });
    // Earlier versions fetched what is at an address under the short form.
    let length = |own: &str| own.len() == 36 || own.len() == 32 && at == Place::Cache;
    is_hash || own.is_some_and(|own| length(own) && Uuid::parse_str(own).is_ok())
}

/// Notes that a file was used now.
fn touch(file: &Path) {
    let opened = OpenOptions::new().write(true).open(file);
    if let Ok(opened) = opened {
        let _ = opened.set_modified(SystemTime::now());
    }
}

/// Copies a file that is no link to `to`, which is on the disk and has this
/// hash when this returns. With `written`, it was last written then. It is
/// written under a name of its own and moved to its place when it is whole:
/// whoever comes second takes what is there, and nothing but one's own file
/// is ever deleted.
pub(super) fn copy_checked(
    from: &Path,
    to: &Path,
    sha512: &Sha512,
    written: Option<SystemTime>,
) -> Result<()> {
    let own = to.with_file_name(format!("own-{}.part", Uuid::new_v4()));
    let copied = (|| -> io::Result<()> {
        let mut source = open_plain(from)?;
        let meta = source.metadata()?;
        if is_link(&meta) || !meta.is_file() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut made = OpenOptions::new().write(true).create_new(true).open(&own)?;
        io::copy(&mut source, &mut made)?;
        if let Some(written) = written {
            made.set_modified(written)?;
        }
        made.sync_all()
    })();
    let checked = copied
        .map_err(|error| crate::exchange::unwritten(to, error))
        .and_then(|()| match sha512_of(&own) {
            Ok(found) if found == *sha512 => Ok(()),
            Ok(_) => Err(Error::HashMismatch {
                file: crate::exchange::name_of(from),
            }),
            Err(error) => Err(failed(to, error)),
        });
    if checked.is_err() {
        let _ = std::fs::remove_file(&own);
        return checked;
    }
    publish(&own, to, sha512)
}

/// Moves the file `own`, which has this hash, to `to`. If the very file is
/// there already, that one stays and `own` goes. Something else at `to`
/// gives way.
pub(super) fn publish(own: &Path, to: &Path, sha512: &Sha512) -> Result<()> {
    let is_there = || sha512_of(to).is_ok_and(|found| found == *sha512);
    if is_there() {
        let _ = std::fs::remove_file(own);
        return Ok(());
    }
    match std::fs::rename(own, to) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(own);
            // Another one was faster.
            match is_there() {
                true => Ok(()),
                false => Err(crate::exchange::unwritten(to, error)),
            }
        }
    }
}

/// The files in a folder that the app put there, by the names it gives at
/// such a place. None if the folder cannot be read.
pub(super) fn own_files(folder: &Path, at: Place) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter(|entry| {
            let name = entry.file_name();
            name.to_str().is_some_and(|name| is_own_name(name, at))
        })
        .map(|entry| entry.path())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::modrinth::Modrinth;
    use crate::http::Http;
    use crate::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
    use crate::paths::Paths;
    use crate::store::Store;
    use sha2::Digest;
    use std::sync::Arc;
    use std::time::Duration;

    fn sha512(bytes: &[u8]) -> Sha512 {
        Sha512(sha2::Sha512::digest(bytes).into())
    }

    #[test]
    fn the_names_of_both_forms_are_the_apps_own() {
        let compact = "own-0123456789abcdef0123456789abcdef";
        let long = "own-01234567-89ab-cdef-0123-456789abcdef";
        for name in [compact, long] {
            assert!(is_own_name(name, Place::Cache), "{name}");
            assert!(is_own_name(&format!("{name}.part"), Place::Cache), "{name}");
        }
        assert!(is_own_name(&format!("{long}.part"), Place::Kept));
        // Nothing of the cache is given that name where kept files are.
        assert!(!is_own_name(&format!("{compact}.part"), Place::Kept));
        for name in [
            "own-notes",
            "own-0123456789abcdef",
            "own-{0123456789abcdef}",
        ] {
            assert!(!is_own_name(name, Place::Cache), "{name}");
        }
    }

    /// The records of the app in `dir`, with no server listed.
    fn records(dir: &Path) -> (Paths, Arc<Store>, Arc<Contents>) {
        let paths = Paths::with_roots(&dir.join("home"), &dir.join("local"));
        let store = Arc::new(Store::open(&paths).unwrap());
        let http = Arc::new(Http::new(&paths).unwrap());
        let modrinth = Modrinth::at(http.clone(), "http://127.0.0.1:1".to_string());
        let contents = Contents::new(&paths, store.clone(), http, modrinth);
        (paths, store, contents)
    }

    /// Who numbers a list for friends holds the choices while it asks whether
    /// the server is listed.
    #[test]
    fn the_clean_up_and_who_numbers_a_list_for_friends_do_not_wait_for_each_other() {
        use std::sync::mpsc::channel;

        let dir = tempfile::tempdir().unwrap();
        let (paths, store, contents) = records(dir.path());
        let mark = paths.state.join("content").join("a.unlisted");
        std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
        std::fs::write(&mark, "a").unwrap();
        let then = SystemTime::now() - KEPT_FOR - Duration::from_secs(60);
        let file = std::fs::OpenOptions::new().write(true).open(&mark);
        file.unwrap().set_modified(then).unwrap();
        let (holds, held) = channel();
        let (ended, ends) = channel();
        let (over, state) = (ended.clone(), paths.state.clone());
        std::thread::spawn(move || {
            let numbered = Friends::at(&state).number("b", "digest", || {
                holds.send(()).unwrap();
                // The clean-up is at its deleting by then.
                std::thread::sleep(Duration::from_millis(500));
                !store.ids().is_empty()
            });
            over.send(numbered.is_err()).unwrap();
        });
        held.recv().unwrap();
        std::thread::spawn(move || {
            contents.forget_left("a", &mark);
            ended.send(!mark.exists()).unwrap();
        });

        for _ in 0..2 {
            let done = ends.recv_timeout(Duration::from_secs(10));
            assert_eq!(done, Ok(true), "the two wait for each other");
        }
    }

    /// The server may be listed again, or taken off a second time, between
    /// the look at its mark and the deleting.
    #[test]
    fn what_a_server_off_the_list_left_goes_only_while_it_is_still_that() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, store, contents) = records(dir.path());
        let config = ServerConfig {
            schema: 1,
            id: "a".to_string(),
            name: "a".to_string(),
            kind: ServerKind::Paper,
            loader: None,
            game: "1.21.1".to_string(),
            build: "7".to_string(),
            java: JavaChoice::Auto,
            java_major: 21,
            memory_mb: 2048,
            jvm_args: String::new(),
            launch: LaunchSpec::Jar {
                file: "server.jar".to_string(),
            },
            color: 0,
            settings_ready: false,
        };
        store.add(&paths.servers.join("a"), &config).unwrap();
        let record = paths.state.join("content").join("a.json");
        let mark = record.with_extension("unlisted");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, "{}").unwrap();
        std::fs::write(&mark, "a").unwrap();
        let age = || {
            let then = SystemTime::now() - KEPT_FOR - Duration::from_secs(60);
            let file = std::fs::OpenOptions::new().write(true).open(&mark);
            file.unwrap().set_modified(then).unwrap();
        };

        age();
        contents.forget_left("a", &mark);
        assert!(record.is_file(), "listed again");
        store.forget("a").unwrap();
        std::fs::write(&mark, "a").unwrap();
        contents.forget_left("a", &mark);
        assert!(record.is_file(), "taken off again");
        age();
        contents.forget_left("a", &mark);
        assert!(!record.exists() && !mark.exists());
    }

    #[test]
    fn whoever_comes_second_takes_what_is_there_and_deletes_nothing_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from.jar");
        std::fs::write(&from, b"the bytes").unwrap();
        let sha = sha512(b"the bytes");
        let to = dir.path().join(sha.hex());
        copy_checked(&from, &to, &sha, None).unwrap();
        // Another one fetched the same meanwhile.
        copy_checked(&from, &to, &sha, None).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"the bytes");
        // What is there and is not it gives way.
        std::fs::write(&to, b"half").unwrap();
        copy_checked(&from, &to, &sha, None).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"the bytes");
        // And nothing else is left beside it.
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert_eq!(left.len(), 2);
    }
}

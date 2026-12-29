//! What the user puts in by hand: a file, a data pack folder or a download
//! address. Here it is only looked at, for what it is and what is to be asked
//! before it goes in.
//!
//! An address is somebody else's text. Neither it nor a name taken from it goes
//! to the log, so no error made of it carries them.

use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use reqwest::Url;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zip::ZipArchive;

use super::facts::{Facts, facts_of, facts_of_folder};
use super::list::{any_fits, facts_for, known, scan, sha512_as, sha512_of, within, written};
use super::modrinth::Version;
use super::{Contents, Fit, ItemId, Kind, OnBytes, Sha512, fit, lock, tab, tabs};
use crate::files::handles::{failed, is_link, open_plain};
use crate::http::{Artifact, may_ask};
use crate::model::Server;
use crate::paths::is_file_name;
use crate::web_files::{Origin, origin};
use crate::{Error, Result};

/// How deep and through how much a data pack folder is looked. No pack comes
/// near either.
const MAX_DEPTH: usize = 32;
const MAX_ENTRIES: usize = 100_000;
/// How much all that is in a jar may come to, as of a modpack.
const MAX_UNPACKED: u64 = 20 << 30;

/// What the user wants to put in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Own {
    File(PathBuf),
    /// A data pack that is a folder.
    Folder(PathBuf),
    /// The address a jar or zip is downloaded from.
    Url(String),
    /// What was downloaded already, to be looked at anew under the name it
    /// has.
    Downloaded {
        file: PathBuf,
        name: String,
    },
}

/// What was found out about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Looked {
    /// Where it is to be taken from: what the user chose, which stays where it
    /// is, or the download in the cache.
    pub from: PathBuf,
    /// What it is to be called in the server's folder.
    pub name: String,
    pub title: String,
    pub version: Option<String>,
    /// What it can be, those the server runs first. Empty where it does not
    /// tell, and the user is asked.
    pub kinds: Vec<Kind>,
    /// The version of Modrinth's it is.
    pub known: Option<Version>,
    /// What the server already has of the same project or mod, of a kind this
    /// one can be.
    pub has: Option<ItemId>,
    /// False where it is told that it does not run in this server, which is
    /// asked about before it is put in.
    pub fits: bool,
    /// The page of CurseForge it was downloaded from, if Windows was told.
    pub page: Option<String>,
    /// It was downloaded from CurseForge, whether or not the page is told.
    pub curseforge: bool,
    /// The hash of the file as it was looked at, none of a folder, and that
    /// of the file that `has` names: see [`super::Seen`].
    pub sha512: Option<Sha512>,
    pub has_sha512: Option<Sha512>,
    /// What it says of itself.
    pub facts: Facts,
    /// The title of one of the same mod or project that waits to be put in,
    /// which this one would take the place of. Told where `has` is nothing.
    pub coming: Option<String>,
}

impl Looked {
    /// Whether a server takes the two for one mod or plugin of this kind: by
    /// the project of Modrinth's, or by what each calls itself. Of two such
    /// only one goes in.
    pub fn is_same_as(&self, other: &Looked, kind: Kind) -> bool {
        let project = |one: &Looked| one.known.as_ref().map(|known| known.project.clone());
        let same_project = project(self).is_some_and(|mine| project(other) == Some(mine));
        let calls = id_of(kind, &self.facts).zip(id_of(kind, &other.facts));
        same_project
            || kind != Kind::DataPack && calls.is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    }
}

/// A download, which is removed again unless it is kept.
struct Fetched {
    file: PathBuf,
    kept: bool,
}

impl Drop for Fetched {
    fn drop(&mut self) {
        if !self.kept
            && let Err(error) = fs::remove_file(&self.file)
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!("a download could not be removed: {:?}", error.kind());
        }
    }
}

impl Contents {
    /// Looks at what the user wants to put into the server, downloading it first
    /// if it is an address. Nothing of the server is changed. That Modrinth
    /// cannot be asked only means that it is not known to be one of Modrinth's.
    pub async fn look_at(
        &self,
        id: &str,
        own: Own,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Result<Looked> {
        unless_cancelled(&cancel)?;
        let of = id.to_string();
        let server = self
            .blocking(move |contents| contents.store.with_server(&of, |server| Ok(server.clone())))
            .await?;

        let mut fetched = None;
        let (from, name, folder) = match own {
            Own::File(file) => {
                let name = chosen_name(&file)?;
                if !ends_as_content(name.as_bytes()) {
                    return Err(Error::NotContent);
                }
                (file, name, false)
            }
            Own::Folder(dir) => {
                let name = chosen_name(&dir)?;
                (dir, name, true)
            }
            Own::Downloaded { file, name } => {
                if !is_file_name(&name) || !ends_as_content(name.as_bytes()) {
                    return Err(Error::NotContent);
                }
                (file, name, false)
            }
            Own::Url(address) => {
                let (download, name) = self.fetch_own(&address, &on, &cancel).await?;
                let file = download.file.clone();
                fetched = Some(download);
                (file, name, false)
            }
        };

        let (at, called, stop) = (from.clone(), name.clone(), cancel.clone());
        let (facts, sha512, origin) = self
            .blocking(move |_| match folder {
                true => Ok((read_folder(&at, &stop)?, None, Origin::default())),
                false => {
                    let read = read_file(&at, &called, &stop);
                    // Read now, however the file was named, and as the browser
                    // has noted it beside the file by now.
                    read.map(|(facts, sha512)| (facts, Some(sha512), origin(&at)))
                }
            })
            .await?;

        let asked = cancel.run_until_cancelled(self.ask_about(id, sha512));
        let (known, title) = asked.await.ok_or(Error::Cancelled)?;

        let zip = !folder && ends_in(name.as_bytes(), b".zip");
        // The game reads data packs from zips and folders, and mods and plugins
        // from jars.
        let read_as: &[Kind] = match folder || zip {
            true => &[Kind::DataPack],
            false => &[Kind::Mod, Kind::Plugin],
        };
        let kinds = kinds_of(&server, read_as, &facts, known.as_ref());
        // A zip that is a mod or plugin and no data pack: no server loads it.
        if zip && kinds.is_empty() && !facts.kinds.is_empty() {
            return Err(Error::NotContent);
        }
        // Said of the version itself: for players only, it can keep a server
        // from starting.
        let players_only = known
            .as_ref()
            .is_some_and(|known| known.environment.as_deref() == Some("client_only"));
        // Where no kind is told, it is looked for as those its ending allows. What
        // Modrinth says of loaders and games counts for them too.
        let among = if kinds.is_empty() { read_as } else { &kinds };
        let fits = !players_only
            && among
                .iter()
                .any(|kind| runs(&server, *kind, &facts, known.as_ref()));
        let (of, what, is) = (id.to_string(), among.to_vec(), facts.clone());
        let project = known.as_ref().map(|known| known.project.clone());
        let (has, has_sha512, coming) = self
            .blocking(move |contents| {
                let project = project.as_deref();
                let has = contents.already(&of, &what, &is, project)?;
                let coming = match has {
                    Some(_) => None,
                    None => contents.coming_as(&of, &what, &is, project),
                };
                let (has, has_sha512) = has.map_or((None, None), |(at, sha)| (Some(at), sha));
                Ok::<_, Error>((has, has_sha512, coming))
            })
            .await?;

        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(download) = &mut fetched {
            download.kept = true;
        }
        Ok(Looked {
            from,
            title: title
                .or_else(|| facts.name.clone())
                .unwrap_or_else(|| name.clone()),
            version: known
                .as_ref()
                .map(|known| known.number.clone())
                .or_else(|| facts.version.clone()),
            name,
            kinds,
            known,
            has,
            fits,
            page: origin.page,
            curseforge: origin.curseforge,
            sha512,
            has_sha512,
            facts,
            coming,
        })
    }

    /// Whether the user is still to be told that a file of their own is a
    /// program that the server runs.
    pub fn must_warn(&self, id: &str) -> bool {
        let held = self.held(id);
        let mut memory = lock(&held.memory);
        !self.record(id, &mut memory).warned_of_own
    }

    /// Notes that the user was told.
    pub fn warned(&self, id: &str) {
        let held = self.held(id);
        self.record(id, &mut lock(&held.memory)).warned_of_own = true;
        self.save(id, &held);
    }

    /// Downloads what is at the address into the cache, under a name of the app's
    /// own. With it comes the name the address gives it.
    async fn fetch_own(
        &self,
        address: &str,
        on: &OnBytes,
        cancel: &CancellationToken,
    ) -> Result<(Fetched, String)> {
        let trusted = self.modrinth.test_host();
        let url = Url::parse(address).map_err(|_| Error::BadAddress)?;
        if !may_ask(&url, trusted) {
            return Err(Error::BadAddress);
        }
        let name = name_at(&url)?;
        let http = self.http.for_public(trusted)?;

        let dir = self.blocking(|contents| contents.cache_dir()).await?;
        let file = dir.join(format!("own-{}", Uuid::new_v4()));
        self.blocking(move |_| {
            fs::create_dir_all(&dir).map_err(|source| Error::Io { path: dir, source })
        })
        .await?;
        let download = Fetched {
            file: file.clone(),
            kept: false,
        };
        let artifact = Artifact {
            url: url.into(),
            file_name: name.clone(),
            hash: None,
            size: None,
        };
        http.download(&artifact, &file, &**on, cancel)
            .await
            .map_err(unnamed)?;
        Ok((download, name))
    }

    /// Which version of Modrinth's the file is, and the title of its project.
    /// Nothing where Modrinth does not say.
    async fn ask_about(
        &self,
        id: &str,
        sha512: Option<Sha512>,
    ) -> (Option<Version>, Option<String>) {
        let Some(sha512) = sha512 else {
            return (None, None);
        };
        let found = within(self.modrinth.by_hashes(&[sha512])).await;
        let Some(known) = found.ok().and_then(|mut found| found.remove(&sha512)) else {
            return (None, None);
        };
        let asked = [known.project.clone()];
        let projects = within(self.modrinth.projects(&asked)).await;
        let title = projects.ok().and_then(|projects| {
            let project = projects.into_iter().find(|one| one.id == known.project)?;
            Some(project.title)
        });
        // So that the projects of what is there already are noted. One that
        // cannot be asked about now is just not found to be of the same.
        let _ = self.recognise(id).await;
        (Some(known), title)
    }

    /// What the server has, of one of these kinds, of the same project or id.
    /// One that is on is named before one that is off, and else they count in
    /// the order of the kinds.
    fn already(
        &self,
        id: &str,
        kinds: &[Kind],
        facts: &Facts,
        project: Option<&str>,
    ) -> Result<Option<(ItemId, Option<Sha512>)>> {
        let held = self.held(id);
        let (server, mut found) = self.store.with_server(id, |server| {
            let mut found = Vec::new();
            for &kind in kinds {
                if !has_tab(server, kind) {
                    continue;
                }
                match scan(&server.dir, kind) {
                    Ok(entries) => found.extend(entries.into_iter().map(|entry| (kind, entry))),
                    // What a link leads to is left alone.
                    Err(Error::Link { .. }) => {}
                    Err(error) => return Err(error),
                }
            }
            Ok((server.clone(), found))
        })?;
        let record = self.record(id, &mut lock(&held.memory)).clone();
        // Keeps the order of the kinds among those that are on, and off.
        found.sort_by_key(|(_, entry)| !entry.on);
        let same = found.iter().find(|(kind, entry)| {
            let noted = known(&record, entry).and_then(|known| known.project.as_deref());
            if project.is_some() && noted == project {
                return true;
            }
            let there = facts_for(&held, &server.dir, entry);
            id_of(*kind, facts)
                .zip(id_of(*kind, &there))
                .is_some_and(|(new, old)| new.eq_ignore_ascii_case(old))
        });
        let Some((_, entry)) = same else {
            return Ok(None);
        };
        // By this the change knows whether it is still the file that was told.
        let sha512 = match entry.folder {
            true => None,
            false => {
                let file = server.dir.join(&entry.path);
                Some(sha512_of(&file).map_err(|error| failed(&file, error))?)
            }
        };
        Ok(Some((ItemId(entry.at.clone()), sha512)))
    }
}

/// What the server tells apart by: the id of a mod, and the name of a plugin,
/// which has no other.
pub(super) fn id_of(kind: Kind, facts: &Facts) -> Option<&str> {
    match kind {
        Kind::Plugin => facts.name.as_deref(),
        Kind::Mod | Kind::DataPack => facts.id.as_deref(),
    }
}

/// The name of the file or folder the user chose.
fn chosen_name(path: &Path) -> Result<String> {
    let name = path.file_name().unwrap_or_default();
    match name.to_str().filter(|name| is_file_name(name)) {
        Some(name) => Ok(name.to_string()),
        None => Err(Error::BadName(name.to_string_lossy().into_owned())),
    }
}

/// The name the last part of an address gives a file: a jar or a zip that can be
/// a file in the server's folder.
fn name_at(url: &Url) -> Result<String> {
    let last = url.path_segments().and_then(|mut parts| parts.next_back());
    let name = decoded(last.unwrap_or_default());
    if !ends_as_content(&name) {
        return Err(Error::NotContent);
    }
    let name = String::from_utf8(name).ok();
    let name = name.filter(|name| is_file_name(name));
    name.ok_or_else(|| Error::BadName(String::new()))
}

/// The bytes a part of an address stands for.
fn decoded(part: &str) -> Vec<u8> {
    let digit = |byte: u8| (byte as char).to_digit(16);
    let mut bytes = Vec::with_capacity(part.len());
    let mut rest = part.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let escaped = match after {
            [high, low, ..] if first == b'%' => digit(*high).zip(digit(*low)),
            _ => None,
        };
        match escaped {
            Some((high, low)) => {
                bytes.push((high * 16 + low) as u8);
                rest = &after[2..];
            }
            None => {
                bytes.push(first);
                rest = after;
            }
        }
    }
    bytes
}

/// The error of a download, without the address it may name.
fn unnamed(error: Error) -> Error {
    match error {
        // An address that cannot be asked, or that sent on to one that is not.
        Error::Request(_) => Error::BadAddress,
        Error::BadAnswer { reason, .. } => Error::BadAnswer {
            url: String::new(),
            reason,
        },
        error => error,
    }
}

fn ends_as_content(name: &[u8]) -> bool {
    ends_in(name, b".jar") || ends_in(name, b".zip")
}

fn ends_in(name: &[u8], ending: &[u8]) -> bool {
    let start = name.len().checked_sub(ending.len());
    start.is_some_and(|start| name[start..].eq_ignore_ascii_case(ending))
}

/// Reads on until it is cancelled.
struct UntilCancelled<'a, R>(R, &'a CancellationToken);

impl<R: Read> Read for UntilCancelled<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self.1.is_cancelled() {
            // Not `Interrupted`, which is read again.
            true => Err(io::Error::other("cancelled")),
            false => self.0.read(buffer),
        }
    }
}

fn unless_cancelled(cancel: &CancellationToken) -> Result<()> {
    match cancel.is_cancelled() {
        true => Err(Error::Cancelled),
        false => Ok(()),
    }
}

/// What a jar or zip says of itself, and its hash. One that is no zip is refused:
/// a server does not start with such a jar.
pub fn read_file(file: &Path, name: &str, cancel: &CancellationToken) -> Result<(Facts, Sha512)> {
    let failed = |source: io::Error| Error::Io {
        path: file.to_path_buf(),
        source,
    };
    let meta = fs::symlink_metadata(file).map_err(failed)?;
    if is_link(&meta) {
        return Err(Error::Link {
            name: name.to_string(),
        });
    }
    if !meta.is_file() {
        return Err(Error::NotContent);
    }
    unless_cancelled(cancel)?;
    let opened = open_plain(file).map_err(failed)?;
    if ZipArchive::new(opened).is_err() {
        return Err(Error::NotContent);
    }
    if ends_in(name.as_bytes(), b".jar") {
        read_through(file, cancel)?;
    }
    let opened = open_plain(file).map_err(failed)?;
    let read = UntilCancelled(&opened, cancel);
    let sha512 = sha512_as(&opened, read, meta.len(), written(&meta));
    unless_cancelled(cancel)?;
    facts_and_hash(file, sha512)
}

/// Reads every entry of a jar to its end, at which the zip reader holds it
/// against its checksum: a jar that is broken inside can keep a server from
/// starting. One with more in it than can be read through counts as broken.
fn read_through(file: &Path, cancel: &CancellationToken) -> Result<()> {
    let failed = |source: io::Error| Error::Io {
        path: file.to_path_buf(),
        source,
    };
    let broken = || failed(ErrorKind::InvalidData.into());
    let opened = open_plain(file).map_err(failed)?;
    let mut archive = ZipArchive::new(opened).map_err(|_| broken())?;
    if archive.len() > MAX_ENTRIES {
        return Err(broken());
    }
    let mut left = MAX_UNPACKED;
    for at in 0..archive.len() {
        unless_cancelled(cancel)?;
        let read = archive.by_index(at).map_err(io::Error::other);
        let read = read.and_then(|entry| {
            let entry = UntilCancelled(entry, cancel);
            io::copy(&mut entry.take(left.saturating_add(1)), &mut io::sink())
        });
        // Not for broken what was only given up.
        unless_cancelled(cancel)?;
        let read = read.map_err(|_| broken())?;
        left = left.checked_sub(read).ok_or_else(broken)?;
    }
    Ok(())
}

/// What the file says of itself, with its hash as it was taken.
fn facts_and_hash(file: &Path, sha512: io::Result<Sha512>) -> Result<(Facts, Sha512)> {
    // Why there is no hash is told before anything a later look finds.
    let sha512 = sha512.map_err(|source| Error::Io {
        path: file.to_path_buf(),
        source,
    })?;
    Ok((facts_of(file)?, sha512))
}

/// What a folder says of itself, which has to be that it is a data pack. One
/// with a link anywhere in it is refused: a copy of it would take what the link
/// leads to.
fn read_folder(dir: &Path, cancel: &CancellationToken) -> Result<Facts> {
    let meta = fs::symlink_metadata(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    if is_link(&meta) {
        let name = dir.file_name().unwrap_or_default();
        return Err(Error::Link {
            name: name.to_string_lossy().into_owned(),
        });
    }
    if !meta.is_dir() {
        return Err(Error::NotContent);
    }
    // Asked first: a folder that is no pack can hold anything, and much of it.
    let facts = facts_of_folder(dir)?;
    if !facts.kinds.contains(&Kind::DataPack) {
        return Err(Error::NotContent);
    }
    check_tree(dir, cancel)?;
    Ok(facts)
}

/// Looks through all of a folder for what cannot be taken along.
fn check_tree(root: &Path, cancel: &CancellationToken) -> Result<()> {
    let mut folders = vec![(root.to_path_buf(), 0)];
    let mut seen = 0;
    while let Some((dir, depth)) = folders.pop() {
        let failed = |source| Error::Io {
            path: dir.clone(),
            source,
        };
        for entry in fs::read_dir(&dir).map_err(failed)? {
            unless_cancelled(cancel)?;
            let entry = entry.map_err(failed)?;
            seen += 1;
            if seen > MAX_ENTRIES {
                return Err(Error::NotContent);
            }
            // Of the entry itself, not of what a link leads to.
            let meta = entry.metadata().map_err(failed)?;
            let name = entry.file_name();
            if is_link(&meta) {
                return Err(Error::Link {
                    name: name.to_string_lossy().into_owned(),
                });
            }
            if !name.to_str().is_some_and(is_file_name) {
                return Err(Error::BadName(name.to_string_lossy().into_owned()));
            }
            if meta.is_dir() {
                if depth == MAX_DEPTH {
                    return Err(Error::NotContent);
                }
                folders.push((entry.path(), depth + 1));
            }
        }
    }
    Ok(())
}

/// What the file can be of what the game would read it as: what it says itself,
/// and what the loaders of its Modrinth version add.
fn kinds_of(
    server: &Server,
    read_as: &[Kind],
    facts: &Facts,
    known: Option<&Version>,
) -> Vec<Kind> {
    let loaders = known.map_or(&[][..], |known| &known.loaders);
    let added = loaders.iter().filter_map(|loader| kind_of_loader(loader));
    let mut kinds = Vec::new();
    for kind in facts.kinds.iter().copied().chain(added) {
        if read_as.contains(&kind) && !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    // The one the server runs first, then one it has a tab for.
    kinds.sort_by_key(|kind| (!runs(server, *kind, facts, known), !has_tab(server, *kind)));
    kinds
}

/// What a file for this loader of Modrinth's is.
pub(crate) fn kind_of_loader(loader: &str) -> Option<Kind> {
    match loader {
        "datapack" => Some(Kind::DataPack),
        "bukkit" | "spigot" | "paper" | "purpur" | "folia" => Some(Kind::Plugin),
        "fabric" | "quilt" | "forge" | "neoforge" => Some(Kind::Mod),
        _ => None,
    }
}

fn has_tab(server: &Server, kind: Kind) -> bool {
    tabs(server.config.kind).contains(&tab(kind))
}

/// Whether, as far as is told, the server runs it as this kind: the same rule by
/// which the list marks what does not fit.
fn runs(server: &Server, kind: Kind, facts: &Facts, known: Option<&Version>) -> bool {
    let config = &server.config;
    if !has_tab(server, kind) {
        return false;
    }
    let Some(fit) = fit(config.kind, config.loader, &config.game, kind) else {
        return true;
    };
    made_for(&fit, facts, known)
}

/// Whether, as far as is told, the file is made for this loader and version of
/// the game: by what Modrinth says of its version, and where Modrinth has none,
/// by what it says of itself, which names no version of the game.
pub(crate) fn made_for(fit: &Fit, facts: &Facts, known: Option<&Version>) -> bool {
    match known {
        Some(known) => {
            let game = known.games.is_empty() || known.games.contains(&fit.game);
            game && any_fits(&known.loaders, fit)
        }
        None => any_fits(&facts.loaders, fit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_could_not_be_hashed_fails_for_that() {
        let dir = tempfile::tempdir().unwrap();
        // It is gone by now as well, which is not the thing to tell.
        let gone = dir.path().join("a.jar");
        let failed = facts_and_hash(&gone, Err(ErrorKind::InvalidData.into()));
        assert!(
            matches!(&failed, Err(Error::Io { source, .. }) if source.kind() == ErrorKind::InvalidData),
            "{failed:?}"
        );
    }

    #[test]
    fn a_folder_is_looked_through_no_further_once_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.json"), "{}").unwrap();
        let cancel = CancellationToken::new();
        assert!(check_tree(dir.path(), &cancel).is_ok());
        cancel.cancel();
        let stopped = check_tree(dir.path(), &cancel);
        assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
    }

    #[test]
    fn a_reading_ends_once_it_is_cancelled() {
        let cancel = CancellationToken::new();
        let mut file = UntilCancelled(&[1u8, 2, 3, 4][..], &cancel);
        let mut buffer = [0; 2];
        assert_eq!(file.read(&mut buffer).unwrap(), 2);
        cancel.cancel();
        assert!(file.read(&mut buffer).is_err());
    }
}

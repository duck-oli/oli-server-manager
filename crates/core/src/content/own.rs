//! What the user puts in by hand: a file, a data pack folder or a download
//! address. Here it is only looked at, for what it is and what is to be asked
//! before it goes in.
//!
//! An address is somebody else's text. Neither it nor a name taken from it goes
//! to the log, so no error made of it carries them.

use std::collections::HashSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use reqwest::Url;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zip::ZipArchive;

use super::facts::{Facts, facts_of, facts_of_folder};
use super::list::{any_fits, facts_for, known, scan, sha512_of, within, written};
use super::modrinth::Version;
use super::{Contents, ItemId, Kind, OnBytes, Sha512, fit, lock, tab, tabs};
use crate::files::handles::{is_link, open_plain};
use crate::http::{Artifact, may_ask};
use crate::model::Server;
use crate::paths::{is_file_name, is_stored_name};
use crate::{Error, Result};

/// How deep and through how much a data pack folder is looked. No pack comes
/// near either.
const MAX_DEPTH: usize = 32;
const MAX_ENTRIES: usize = 100_000;

/// What the user wants to put in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Own {
    File(PathBuf),
    /// A data pack that is a folder.
    Folder(PathBuf),
    /// The address a jar or zip is downloaded from.
    Url(String),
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
    /// What the server already has of the same project or mod.
    pub has: Option<ItemId>,
    /// False where it is told that it does not run in this server, which is
    /// asked about before it is put in.
    pub fits: bool,
    /// The web page it came from, for whoever knows it: `look_at` does not.
    pub page: Option<String>,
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
            Own::Url(address) => {
                let (download, name) = self.fetch(&address, &on, &cancel).await?;
                let file = download.file.clone();
                fetched = Some(download);
                (file, name, false)
            }
        };

        let (at, ending) = (from.clone(), name.clone());
        let (facts, sha512) = self
            .blocking(move |_| match folder {
                true => Ok((read_folder(&at)?, None)),
                false => read_file(&at, &ending).map(|(facts, sha512)| (facts, Some(sha512))),
            })
            .await?;

        let asked = cancel.run_until_cancelled(self.ask_about(id, sha512));
        let (known, title) = asked.await.ok_or(Error::Cancelled)?;

        let kinds = kinds_of(&server, &name, folder, &facts, known.as_ref());
        // Said of the version itself: for players only, it can keep a server
        // from starting.
        let players_only = known
            .as_ref()
            .is_some_and(|known| known.environment.as_deref() == Some("client_only"));
        let fits = kinds.is_empty()
            || (!players_only
                && kinds
                    .iter()
                    .any(|kind| runs(&server, *kind, &facts, known.as_ref())));

        let (of, what, is) = (id.to_string(), kinds.clone(), facts.clone());
        let project = known.as_ref().map(|known| known.project.clone());
        let has = self
            .blocking(move |contents| contents.already(&of, &what, &is, project.as_deref()))
            .await?;

        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(download) = &mut fetched {
            download.kept = true;
        }
        Ok(Looked {
            from,
            title: title.or(facts.name).unwrap_or_else(|| name.clone()),
            version: known
                .as_ref()
                .map(|known| known.number.clone())
                .or(facts.version),
            name,
            kinds,
            known,
            has,
            fits,
            page: None,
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
    async fn fetch(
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

        let dir = self.cache.join("content");
        let file = dir.join(format!("own-{}", Uuid::new_v4().simple()));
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

    /// What the server has of the same project, or of the same kind and the same
    /// id. One that is on is named before one that is off.
    fn already(
        &self,
        id: &str,
        kinds: &[Kind],
        facts: &Facts,
        project: Option<&str>,
    ) -> Result<Option<ItemId>> {
        let held = self.held(id);
        let (server, found) = self.store.with_server(id, |server| {
            let mut found = Vec::new();
            for kind in [Kind::Mod, Kind::Plugin, Kind::DataPack] {
                if !tabs(server.config.kind).contains(&tab(kind)) {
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
        let same = found.iter().find(|(kind, entry)| {
            let noted = known(&record, entry).and_then(|known| known.project.as_deref());
            if project.is_some() && noted == project {
                return true;
            }
            if !kinds.contains(kind) {
                return false;
            }
            let there = facts_for(&held, &server.dir, entry);
            id_of(*kind, facts)
                .zip(id_of(*kind, &there))
                .is_some_and(|(new, old)| new.eq_ignore_ascii_case(old))
        });
        Ok(same.map(|(_, entry)| ItemId(entry.at.clone())))
    }
}

/// What the server tells apart by: the id of a mod, and the name of a plugin,
/// which has no other.
fn id_of(kind: Kind, facts: &Facts) -> Option<&str> {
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

/// What a jar or zip says of itself, and its hash. One that is no zip is refused:
/// a server does not start with such a jar.
fn read_file(file: &Path, name: &str) -> Result<(Facts, Sha512)> {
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
    let opened = open_plain(file).map_err(failed)?;
    if ZipArchive::new(opened).is_err() {
        return Err(Error::NotContent);
    }
    let sha512 = sha512_of(file, meta.len(), written(&meta)).map_err(failed)?;
    Ok((facts_of(file)?, sha512))
}

/// What a folder says of itself, which has to be that it is a data pack. One
/// with a link anywhere in it is refused: a copy of it would take what the link
/// leads to.
fn read_folder(dir: &Path) -> Result<Facts> {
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
    check_tree(dir)?;
    let facts = facts_of_folder(dir)?;
    match facts.kinds.contains(&Kind::DataPack) {
        true => Ok(facts),
        false => Err(Error::NotContent),
    }
}

/// Looks through all of a folder for what cannot be taken along.
fn check_tree(root: &Path) -> Result<()> {
    let mut folders = vec![(root.to_path_buf(), 0)];
    let mut seen = 0;
    while let Some((dir, depth)) = folders.pop() {
        let failed = |source| Error::Io {
            path: dir.clone(),
            source,
        };
        for entry in fs::read_dir(&dir).map_err(failed)? {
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
            if !name.to_str().is_some_and(is_stored_name) {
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

/// What the file can be. What it says itself counts, then what Modrinth says of
/// it, and the game reads data packs from zips and mods and plugins from jars.
fn kinds_of(
    server: &Server,
    name: &str,
    folder: bool,
    facts: &Facts,
    known: Option<&Version>,
) -> Vec<Kind> {
    if folder {
        return vec![Kind::DataPack];
    }
    let mut kinds = facts.kinds.clone();
    if kinds.is_empty() {
        let loaders = known.map_or(&[][..], |known| &known.loaders);
        let mut seen = HashSet::new();
        kinds = loaders
            .iter()
            .filter_map(|loader| kind_of_loader(loader))
            .filter(|kind| seen.insert(*kind))
            .collect();
    }
    let zip = ends_in(name.as_bytes(), b".zip");
    kinds.retain(|kind| (*kind == Kind::DataPack) == zip);
    // The one the server runs first, then one it has a tab for.
    kinds.sort_by_key(|kind| {
        let tab = tabs(server.config.kind).contains(&tab(*kind));
        (!runs(server, *kind, facts, known), !tab)
    });
    kinds
}

fn kind_of_loader(loader: &str) -> Option<Kind> {
    match loader {
        "datapack" => Some(Kind::DataPack),
        "bukkit" | "spigot" | "paper" | "purpur" | "folia" => Some(Kind::Plugin),
        "fabric" | "quilt" | "forge" | "neoforge" => Some(Kind::Mod),
        _ => None,
    }
}

/// Whether, as far as is told, the server runs it as this kind: the same rule by
/// which the list marks what does not fit.
fn runs(server: &Server, kind: Kind, facts: &Facts, known: Option<&Version>) -> bool {
    let config = &server.config;
    if !tabs(config.kind).contains(&tab(kind)) {
        return false;
    }
    let Some(fit) = fit(config.kind, config.loader, &config.game, kind) else {
        return true;
    };
    match known {
        Some(known) => {
            let game = known.games.is_empty() || known.games.contains(&fit.game);
            game && any_fits(&known.loaders, &fit)
        }
        None => any_fits(&facts.loaders, &fit),
    }
}

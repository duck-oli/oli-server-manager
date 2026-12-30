//! Asking Modrinth. It gets the words searched for, loaders, versions, ids and
//! the SHA-512 of files, never a file.
//!
//! Anyone can publish there, so an answer is checked before anything of it is
//! used: ids go into addresses, a file name into a folder, and files and images
//! are taken from Modrinth's own host only.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcsm_link::Place;
use reqwest::Url;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Fit, Kind, Sha512};
use crate::http::Fetch;
use crate::paths::is_file_name;
use crate::provider::{bad_answer, is_url_segment};
use crate::schedule::Local;
use crate::{Error, Result};

pub(crate) const API: &str = "https://api.modrinth.com/v2";
/// The host files and images are downloaded from.
const CDN: &str = mcsm_link::MODRINTH_FILES;
/// What `/tag/loader` listed on 2026-12-28. A search names the loaders of a
/// project among its categories.
const LOADERS: [&str; 29] = [
    "babric",
    "bta-babric",
    "bukkit",
    "bungeecord",
    "canvas",
    "datapack",
    "fabric",
    "folia",
    "forge",
    "geyser",
    "iris",
    "java-agent",
    "legacy-fabric",
    "liteloader",
    "minecraft",
    "modloader",
    "neoforge",
    "nilloader",
    "optifine",
    "ornithe",
    "paper",
    "purpur",
    "quilt",
    "rift",
    "spigot",
    "sponge",
    "vanilla",
    "velocity",
    "waterfall",
];
/// How many results one page of a search holds.
const PAGE: u32 = 20;
/// How many hashes are asked about at once. 900 were taken on 2026-12-28.
pub(crate) const HASHES: usize = 500;
/// How many ids are asked for at once: they go into the address.
pub(super) const IDS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Relevance,
    Downloads,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    /// Narrows a search for content. A search for modpacks does not read it.
    pub fit: Option<Fit>,
    pub what: What,
    /// Categories a result has all of.
    pub with: Vec<String>,
    /// Categories a result has none of.
    pub without: Vec<String>,
    pub sort: Sort,
    /// How many results are passed over, 20 to a page.
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Content(Kind),
    /// What the friends of a server can be given: of this place, for these
    /// loaders, none for what needs none, and this game.
    Friends {
        place: Place,
        loaders: Vec<&'static str>,
        game: String,
    },
    /// Modpacks, of any of these loaders.
    Pack {
        game: Option<String>,
        loaders: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub hits: Vec<Found>,
    /// How many results there are on all pages.
    pub total: u32,
}

/// One result of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub project: String,
    pub slug: String,
    pub title: String,
    pub author: String,
    pub description: String,
    pub categories: Vec<String>,
    pub loaders: Vec<String>,
    /// The versions of the game it has been made for, as Modrinth lists them,
    /// the oldest first.
    pub games: Vec<String>,
    pub downloads: u64,
    pub modified: SystemTime,
    pub icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub icon: Option<String>,
    pub categories: Vec<String>,
}

impl Project {
    /// Whether Modrinth sorts it among what makes terrain.
    pub(super) fn makes_terrain(&self) -> bool {
        self.categories.iter().any(|name| name == "worldgen")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Release,
    Beta,
    Alpha,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub id: String,
    pub project: String,
    pub number: String,
    pub channel: Channel,
    pub published: SystemTime,
    pub games: Vec<String>,
    pub loaders: Vec<String>,
    /// Where it has to be, in Modrinth's word, such as `client_only` or
    /// `unknown`.
    pub environment: Option<String>,
    pub needs: Vec<Need>,
    /// The primary one first.
    pub files: Vec<VersionFile>,
}

impl Version {
    /// The file that is the content itself: the primary one, else the first.
    pub fn main_file(&self) -> Option<&VersionFile> {
        self.files.first()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionFile {
    pub name: String,
    pub url: String,
    pub sha512: Sha512,
    pub size: u64,
}

/// Something a version says about another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Need {
    pub project: Option<String>,
    pub version: Option<String>,
    pub how: How,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum How {
    Required,
    Optional,
    Incompatible,
    Embedded,
}

pub struct Modrinth {
    fetch: Arc<dyn Fetch>,
    base: String,
    /// Beside `CDN`, where files and images may be: the server of a test.
    also: Option<String>,
}

impl Modrinth {
    pub fn new(fetch: Arc<dyn Fetch>) -> Modrinth {
        Modrinth {
            fetch,
            base: API.to_string(),
            also: None,
        }
    }

    /// For tests: asks the service at `base`, and takes files and images from
    /// its host as well.
    pub fn at(fetch: Arc<dyn Fetch>, base: String) -> Modrinth {
        let also = Url::parse(&base)
            .ok()
            .map(|url| format!("{}/", url.origin().ascii_serialization()));
        Modrinth { fetch, base, also }
    }

    /// How the addresses begin that files and images may be taken from.
    pub(super) fn our_hosts(&self) -> impl Iterator<Item = &str> {
        [CDN].into_iter().chain(self.also.as_deref())
    }

    /// The server of a test, as `http://host:port/`. `None` in the app.
    pub(super) fn test_host(&self) -> Option<&str> {
        self.also.as_deref()
    }

    pub async fn search(&self, query: &Query) -> Result<Page> {
        let index = match query.sort {
            Sort::Relevance => "relevance",
            Sort::Downloads => "downloads",
            Sort::Updated => "updated",
        };
        let mut pairs = vec![
            ("facets", facets(query).to_string()),
            ("index", index.to_string()),
            ("offset", query.offset.to_string()),
            ("limit", PAGE.to_string()),
        ];
        if !query.text.is_empty() {
            pairs.push(("query", query.text.clone()));
        }
        let url = self.address(&["search"], &pairs)?;
        let answer: SearchAnswer = self.get(&url).await?;
        Ok(Page {
            hits: usable(&url, answer.hits, |hit| self.found(shaped(hit)?).map(Some))?,
            total: answer.total_hits,
        })
    }

    /// The versions of a project that fit, newest first.
    pub async fn versions(&self, project: &str, fit: &Fit) -> Result<Vec<Version>> {
        self.versions_of(project, fit, Some(&fit.game)).await
    }

    /// The versions of a project for the loaders of `fit`, whatever game they
    /// are for.
    pub(super) async fn versions_of_any_game(
        &self,
        project: &str,
        fit: &Fit,
    ) -> Result<Vec<Version>> {
        self.versions_of(project, fit, None).await
    }

    async fn versions_of(
        &self,
        project: &str,
        fit: &Fit,
        game: Option<&str>,
    ) -> Result<Vec<Version>> {
        // Anything else could name another address than that of a project.
        if !is_slug(project) {
            return Err(Error::BadName(project.to_string()));
        }
        let mut pairs = vec![
            ("loaders", json!(fit.loaders).to_string()),
            ("include_changelog", "false".to_string()),
        ];
        pairs.extend(game.map(|game| ("game_versions", json!([game]).to_string())));
        let url = self.address(&["project", project, "version"], &pairs)?;
        let mut versions = self.version_list(&url).await?;
        versions.sort_by_key(|version| Reverse(version.published));
        Ok(versions)
    }

    /// These versions, as far as Modrinth has them, in no particular order.
    pub async fn by_ids(&self, versions: &[String]) -> Result<Vec<Version>> {
        let mut all = Vec::new();
        for ids in versions.chunks(IDS) {
            let pairs = [
                ("ids", json!(ids).to_string()),
                ("include_changelog", "false".to_string()),
            ];
            let url = self.address(&["versions"], &pairs)?;
            all.extend(self.version_list(&url).await?);
        }
        Ok(all)
    }

    /// The version each file is of. A file Modrinth does not know is left out.
    pub async fn by_hashes(&self, files: &[Sha512]) -> Result<HashMap<Sha512, Version>> {
        self.of_files(&["version_files"], files, json!({})).await
    }

    /// The newest version of the project of each file that fits: a release, or a
    /// beta as well if `betas`.
    pub async fn newest(
        &self,
        files: &[Sha512],
        fit: &Fit,
        betas: bool,
    ) -> Result<HashMap<Sha512, Version>> {
        let types: &[&str] = match betas {
            false => &["release"],
            true => &["release", "beta"],
        };
        let narrowed = json!({
            "loaders": fit.loaders,
            "game_versions": [fit.game],
            "version_types": types,
        });
        self.of_files(&["version_files", "update"], files, narrowed)
            .await
    }

    pub async fn projects(&self, ids: &[String]) -> Result<Vec<Project>> {
        let mut all = Vec::new();
        for ids in ids.chunks(IDS) {
            let url = self.address(&["projects"], &[("ids", json!(ids).to_string())])?;
            let listed: Vec<Value> = self.get(&url).await?;
            all.extend(usable(&url, listed, |row| {
                self.project(shaped(row)?).map(Some)
            })?);
        }
        Ok(all)
    }

    /// The address of `path` under the base, with `pairs` as its query.
    fn address(&self, path: &[&str], pairs: &[(&str, String)]) -> Result<String> {
        let unusable = || Error::Request("unusable address of Modrinth".to_string());
        let mut url = Url::parse(&self.base).map_err(|_| unusable())?;
        url.path_segments_mut()
            .map_err(|()| unusable())?
            .pop_if_empty()
            .extend(path);
        if !pairs.is_empty() {
            url.query_pairs_mut().extend_pairs(pairs);
        }
        Ok(url.into())
    }

    async fn get<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        let body = self.fetch.get(url).await.map_err(busy)?;
        serde_json::from_slice(&body).map_err(|error| bad_answer(url, error))
    }

    /// The versions of the list that is the whole answer at `url`.
    async fn version_list(&self, url: &str) -> Result<Vec<Version>> {
        let listed: Vec<Value> = self.get(url).await?;
        usable(url, listed, |row| self.version(shaped(row)?))
    }

    /// Asks `path` about the files, so many at a time. `narrowed` holds what else
    /// is to be sent.
    async fn of_files(
        &self,
        path: &[&str],
        files: &[Sha512],
        narrowed: Value,
    ) -> Result<HashMap<Sha512, Version>> {
        let url = self.address(path, &[])?;
        let mut all = HashMap::new();
        for files in files.chunks(HASHES) {
            let mut body = narrowed.clone();
            body["hashes"] = files.iter().map(Sha512::hex).collect();
            body["algorithm"] = "sha512".into();
            let answer = self.fetch.post_json(&url, &body).await.map_err(busy)?;
            let found: HashMap<String, Value> =
                serde_json::from_slice(&answer).map_err(|error| bad_answer(&url, error))?;
            all.extend(usable(&url, found, |(hash, row)| {
                let hash = Sha512::from_hex(&hash).filter(|hash| files.contains(hash))?;
                let version = self.version(shaped(row)?)?;
                Some(version.map(|version| (hash, version)))
            })?);
        }
        Ok(all)
    }

    fn found(&self, hit: RawHit) -> Option<Found> {
        let (loaders, categories) = hit
            .categories
            .into_iter()
            .partition(|name| LOADERS.contains(&name.as_str()));
        Some(Found {
            slug: slug(hit.slug, &hit.project_id),
            modified: moment(&hit.date_modified)?,
            project: Some(hit.project_id).filter(|id| is_id(id))?,
            title: hit.title,
            author: hit.author,
            description: hit.description,
            categories,
            loaders,
            games: hit.versions,
            downloads: hit.downloads,
            icon: hit.icon_url.filter(|url| self.is_ours(url)),
        })
    }

    fn project(&self, raw: RawProject) -> Option<Project> {
        let mut categories = raw.categories;
        categories.extend(raw.additional_categories.unwrap_or_default());
        Some(Project {
            slug: slug(raw.slug, &raw.id),
            id: Some(raw.id).filter(|id| is_id(id))?,
            title: raw.title,
            icon: raw.icon_url.filter(|url| self.is_ours(url)),
            categories,
        })
    }

    /// `None` for a version that is not what Modrinth says its versions are.
    /// `Some(None)` for one that is in order but not for the app to take: of a
    /// kind it does not know, or with a file whose name cannot be kept here.
    fn version(&self, raw: RawVersion) -> Option<Option<Version>> {
        if !(is_id(&raw.id) && is_id(&raw.project_id)) {
            return None;
        }
        let published = moment(&raw.date_published)?;
        let mut listed = raw.files;
        // Stable: without a primary one the order stays.
        listed.sort_by_key(|file| !file.primary);
        let files: Vec<VersionFile> = listed
            .into_iter()
            .map(|file| self.file(file))
            .collect::<Option<_>>()?;
        // Only now: what fails the checks above is at fault whatever else it is.
        let kept = files.iter().all(|file| is_file_name(&file.name));
        let Some(channel) = channel(&raw.version_type).filter(|_| kept) else {
            return Some(None);
        };
        Some(Some(Version {
            id: raw.id,
            project: raw.project_id,
            number: raw.version_number,
            channel,
            published,
            games: raw.game_versions,
            loaders: raw.loaders,
            environment: raw.environment,
            needs: raw
                .dependencies
                .unwrap_or_default()
                .into_iter()
                .filter_map(need)
                .collect(),
            files,
        }))
    }

    /// Its name is for `version` to check.
    fn file(&self, raw: RawFile) -> Option<VersionFile> {
        Some(VersionFile {
            sha512: Sha512::from_hex(&raw.hashes.sha512)?,
            url: Some(raw.url).filter(|url| self.is_ours(url))?,
            name: raw.filename,
            size: raw.size,
        })
    }

    /// Whether a file or an image may be taken from this address.
    pub(crate) fn is_ours(&self, url: &str) -> bool {
        url.starts_with(CDN) || self.also.as_ref().is_some_and(|also| url.starts_with(also))
    }
}

/// Modrinth's limit of questions in a minute is its own error.
fn busy(error: Error) -> Error {
    match error {
        Error::HttpStatus(429) => Error::TooManyRequests,
        other => other,
    }
}

/// What `read` takes from a list in the answer at `url`. It gives `None` for an
/// entry that is not what Modrinth says it is, and `Some(None)` for one that is
/// in order but not to be taken. Both are left out, but a list from which nothing
/// is taken and in which something was at fault is a `BadAnswer`, as with the
/// providers: it must not pass for an empty one.
fn usable<E, T>(
    url: &str,
    list: impl IntoIterator<Item = E>,
    read: impl FnMut(E) -> Option<Option<T>>,
) -> Result<Vec<T>> {
    let mut at_fault = false;
    let taken: Vec<T> = list
        .into_iter()
        .map(read)
        .inspect(|entry| at_fault |= entry.is_none())
        .flatten()
        .flatten()
        .collect();
    if at_fault && taken.is_empty() {
        return Err(bad_answer(url, "no usable entries"));
    }
    Ok(taken)
}

/// An entry that has the shape of `T`.
fn shaped<T: DeserializeOwned>(entry: Value) -> Option<T> {
    serde_json::from_value(entry).ok()
}

/// `None` for a kind of version the app does not know.
fn channel(version_type: &str) -> Option<Channel> {
    match version_type {
        "release" => Some(Channel::Release),
        "beta" => Some(Channel::Beta),
        "alpha" => Some(Channel::Alpha),
        _ => None,
    }
}

/// Every facet has to hold, one of the values in it.
fn facets(query: &Query) -> Value {
    let (kind, loaders, game) = match &query.what {
        What::Content(kind) => {
            let name = match kind {
                Kind::Mod => "mod",
                Kind::Plugin => "plugin",
                Kind::DataPack => "datapack",
            };
            // Data packs are searched for by their kind alone.
            let loaders: Vec<&str> = match (kind, &query.fit) {
                (Kind::Mod | Kind::Plugin, Some(fit)) => fit.loaders.clone(),
                _ => Vec::new(),
            };
            (name, loaders, query.fit.as_ref().map(|fit| &fit.game))
        }
        What::Friends {
            place,
            loaders,
            game,
        } => {
            let name = match place {
                Place::Mod => "mod",
                Place::ResourcePack => "resourcepack",
                Place::Shader => "shader",
            };
            (name, loaders.clone(), Some(game))
        }
        What::Pack { game, loaders } => (
            "modpack",
            loaders.iter().map(String::as_str).collect(),
            game.as_ref(),
        ),
    };
    let mut all = vec![vec![format!("project_type:{kind}")]];
    if !loaders.is_empty() {
        all.push(
            loaders
                .iter()
                .map(|loader| format!("categories:{loader}"))
                .collect(),
        );
    }
    all.extend(game.map(|game| vec![format!("versions:{game}")]));
    all.extend(query.with.iter().map(|c| vec![format!("categories:{c}")]));
    all.extend(
        query
            .without
            .iter()
            .map(|c| vec![format!("categories!={c}")]),
    );
    // What runs in a friend's game is not what a server takes.
    let not_for: &[&str] = match query.what {
        What::Friends { .. } => &["server_only", "dedicated_server_only"],
        What::Content(_) | What::Pack { .. } => &["client_only"],
    };
    all.extend(
        not_for
            .iter()
            .map(|environment| vec![format!("environment!={environment}")]),
    );
    json!(all)
}

/// Whether `id` can go into an address and a record as it is.
fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Whether `name` can stand for a project in an address, as an id or a slug.
fn is_slug(name: &str) -> bool {
    name.len() <= 64 && is_url_segment(name)
}

/// The name in a project's address. Where it is not fit for one, the id does.
fn slug(slug: String, id: &str) -> String {
    if is_slug(&slug) { slug } else { id.to_string() }
}

/// The moment a date of Modrinth's says, such as `2026-12-04T14:24:17.891673Z`
/// or `2024-04-16T06:56:50+09:00`, to the second.
fn moment(text: &str) -> Option<SystemTime> {
    let (date, rest) = text.split_once('T')?;
    let clock = rest.get(..8)?;
    let zone = rest.get(8..)?;
    let zone = match zone.strip_prefix('.') {
        Some(fraction) => {
            let after = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
            // A dot with no digits is no fraction.
            (after.len() < fraction.len()).then_some(after)?
        }
        None => zone,
    };
    let number = |part: &str, digits: usize| {
        (part.len() == digits && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<u16>().ok())
            .flatten()
    };
    // How far the clock of the date is ahead of UTC, in seconds.
    let ahead = match zone {
        "Z" => 0,
        _ => {
            let (sign, offset) = zone.split_at_checked(1)?;
            let (hours, minutes) = offset.split_once(':')?;
            let hours = number(hours, 2).filter(|hours| *hours <= 23)?;
            let minutes = number(minutes, 2).filter(|minutes| *minutes <= 59)?;
            let seconds = i64::from(hours) * 3600 + i64::from(minutes) * 60;
            match sign {
                "+" => seconds,
                "-" => -seconds,
                _ => return None,
            }
        }
    };
    let mut date = date.split('-');
    let mut clock = clock.split(':');
    let next = |parts: &mut std::str::Split<char>, digits| number(parts.next()?, digits);
    let local = Local {
        year: i32::from(next(&mut date, 4)?),
        month: u8::try_from(next(&mut date, 2)?).ok()?,
        day: u8::try_from(next(&mut date, 2)?).ok()?,
        weekday: 0,
        hour: u8::try_from(next(&mut clock, 2)?).ok()?,
        minute: u8::try_from(next(&mut clock, 2)?).ok()?,
        second: u8::try_from(next(&mut clock, 2)?).ok()?,
    };
    // A date has three parts.
    if date.next().is_some() {
        return None;
    }
    let seconds = u64::try_from(local.since_epoch()? - ahead).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(seconds))
}

/// `None` for a way of needing that the app does not know, or one that names
/// something by what is no id.
fn need(entry: Value) -> Option<Need> {
    let raw: RawNeed = shaped(entry)?;
    let how = match raw.dependency_type.as_str() {
        "required" => How::Required,
        "optional" => How::Optional,
        "incompatible" => How::Incompatible,
        "embedded" => How::Embedded,
        _ => return None,
    };
    // Without it the need would say more than it did: any version of the project,
    // or nothing at all.
    let broken = |id: &Option<String>| id.as_deref().is_some_and(|id| !is_id(id));
    if broken(&raw.project_id) || broken(&raw.version_id) {
        return None;
    }
    Some(Need {
        project: raw.project_id,
        version: raw.version_id,
        how,
    })
}

// What is read of the answers. Lists are read entry by entry.

#[derive(Deserialize)]
struct SearchAnswer {
    hits: Vec<Value>,
    total_hits: u32,
}

#[derive(Deserialize)]
struct RawHit {
    project_id: String,
    slug: String,
    title: String,
    author: String,
    description: String,
    categories: Vec<String>,
    #[serde(default)]
    versions: Vec<String>,
    downloads: u64,
    date_modified: String,
    icon_url: Option<String>,
}

#[derive(Deserialize)]
struct RawProject {
    id: String,
    slug: String,
    title: String,
    icon_url: Option<String>,
    categories: Vec<String>,
    additional_categories: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct RawVersion {
    id: String,
    project_id: String,
    version_number: String,
    version_type: String,
    date_published: String,
    game_versions: Vec<String>,
    loaders: Vec<String>,
    environment: Option<String>,
    dependencies: Option<Vec<Value>>,
    files: Vec<RawFile>,
}

#[derive(Deserialize)]
struct RawFile {
    filename: String,
    url: String,
    hashes: RawHashes,
    size: u64,
    primary: bool,
}

#[derive(Deserialize)]
struct RawHashes {
    sha512: String,
}

#[derive(Deserialize)]
struct RawNeed {
    project_id: Option<String>,
    version_id: Option<String>,
    dependency_type: String,
}

//! What is put into a server from outside: mods, plugins, data packs and worlds.

mod archives;
mod change;
pub mod choose;
pub mod facts;
pub mod icons;
mod list;
pub mod modrinth;
mod own;
mod picture;
mod player;
pub mod worlds;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::Error;
use crate::friends::{Friends, Listing};
use crate::http::{Http, hex};
use crate::model::{ArclightLoader, ServerKind};
use crate::paths::{Paths, is_file_name};
use crate::store::{Store, read_json, write_json, write_json_through};

pub use archives::{Archive, Fetching};
#[doc(hidden)]
pub use change::folder_id;
pub use change::{Applied, Bin, ChangeId, Done, Edit, Left, Seen, Told, Why};
pub(crate) use change::{Copied, copy_notes, drop_notes};
pub use list::sha512_of;
pub(crate) use list::{Mods, NEWEST_FOR, Running, written};
pub(crate) use modrinth::HASHES;

use change::{Before, Next};
pub use list::{any_fits, within};
pub use own::{Looked, Own, read_file};
pub(crate) use own::{kind_of_loader, made_for};
pub use player::{Chosen, There, choose_for_player};

use crate::packs::PackNote;

use facts::Facts;
use modrinth::{Channel, Modrinth, Need, Version};

/// What a file that is put into a server is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mod,
    Plugin,
    DataPack,
}

/// A tab of the content screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    Mods,
    Plugins,
    DataPacks,
    Worlds,
}

/// The tabs a server of this kind has, in the order they are shown.
pub fn tabs(kind: ServerKind) -> &'static [Tab] {
    use Tab::{DataPacks, Mods, Plugins, Worlds};
    match kind {
        ServerKind::Paper | ServerKind::Purpur | ServerKind::Spigot => {
            &[Plugins, DataPacks, Worlds]
        }
        ServerKind::Fabric | ServerKind::Quilt | ServerKind::Forge | ServerKind::NeoForge => {
            &[Mods, DataPacks, Worlds]
        }
        ServerKind::Arclight => &[Mods, Plugins, DataPacks, Worlds],
        ServerKind::Vanilla => &[DataPacks, Worlds],
    }
}

/// The tab that shows what is of this kind.
fn tab(kind: Kind) -> Tab {
    match kind {
        Kind::Mod => Tab::Mods,
        Kind::Plugin => Tab::Plugins,
        Kind::DataPack => Tab::DataPacks,
    }
}

/// What a version has to be made for, to run in one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fit {
    pub kind: Kind,
    /// Modrinth's names. A version that names any of them will do.
    pub loaders: Vec<&'static str>,
    pub game: String,
}

/// What fits a server. `None` if it takes nothing of this kind, or, for the mods
/// of Arclight, if its mod loader is not known.
pub fn fit(
    server: ServerKind,
    loader: Option<ArclightLoader>,
    game: &str,
    kind: Kind,
) -> Option<Fit> {
    if !tabs(server).contains(&tab(kind)) {
        return None;
    }
    let loaders = match kind {
        Kind::DataPack => vec!["datapack"],
        Kind::Plugin => match server {
            ServerKind::Paper => vec!["paper", "spigot", "bukkit"],
            ServerKind::Purpur => vec!["purpur", "paper", "spigot", "bukkit"],
            // Spigot, and Arclight, which runs the plugins of it.
            _ => vec!["spigot", "bukkit"],
        },
        Kind::Mod => {
            let base = match (server, loader) {
                (ServerKind::Arclight, Some(ArclightLoader::Forge)) => ServerKind::Forge,
                (ServerKind::Arclight, Some(ArclightLoader::NeoForge)) => ServerKind::NeoForge,
                (ServerKind::Arclight, Some(ArclightLoader::Fabric)) => ServerKind::Fabric,
                _ => server,
            };
            match base {
                ServerKind::Fabric => vec!["fabric"],
                ServerKind::Quilt => vec!["quilt", "fabric"],
                ServerKind::Forge => vec!["forge"],
                // The first NeoForge ran the mods of Forge as they were.
                ServerKind::NeoForge if game == "1.20.1" => vec!["neoforge", "forge"],
                ServerKind::NeoForge => vec!["neoforge"],
                _ => return None,
            }
        }
    };
    Some(Fit {
        kind,
        loaders,
        game: game.to_string(),
    })
}

/// The SHA-512 of a file, by which Modrinth knows it. Records keep it as hex
/// digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha512(pub [u8; 64]);

impl Sha512 {
    pub fn hex(&self) -> String {
        hex(&self.0)
    }

    /// `None` unless `text` is 128 hex digits.
    pub fn from_hex(text: &str) -> Option<Sha512> {
        let digits = text.as_bytes();
        if digits.len() != 128 || !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let mut bytes = [0; 64];
        for (byte, pair) in bytes.iter_mut().zip(digits.chunks(2)) {
            let pair = std::str::from_utf8(pair).ok()?;
            *byte = u8::from_str_radix(pair, 16).ok()?;
        }
        Some(Sha512(bytes))
    }
}

impl fmt::Debug for Sha512 {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Sha512({})", self.hex())
    }
}

impl Serialize for Sha512 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for Sha512 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Sha512, D::Error> {
        let text = String::deserialize(deserializer)?;
        Sha512::from_hex(&text).ok_or_else(|| de::Error::custom("not a SHA-512"))
    }
}

/// Told how far a transfer is: the bytes done, and all of them if known.
pub type OnBytes = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;

/// The name under which a whole backup holds what the app notes of the
/// contents of its server. It is a name in the zip only: nothing of that name
/// is written into the folder of a server, nor read or removed there.
pub const CARRIED: &str = ".oli-contents.json";

/// More than what is noted of the largest pack takes.
pub(crate) const MAX_CARRIED: u64 = 128 << 20;

/// What a whole backup holds under [`CARRIED`].
#[derive(Serialize, Deserialize)]
struct Carried<R = Record> {
    schema: u32,
    server: String,
    record: R,
}

/// What a whole backup that is put back says of the contents, written down
/// before its first file is moved: once the exchange `exchange` has come,
/// `record` is what is noted. Without one the backup said nothing that can
/// be taken.
#[derive(Serialize, Deserialize)]
struct Restored {
    schema: u32,
    exchange: String,
    record: Option<Record>,
}

/// Names one mod, plugin or data pack of a server: where its file is below the
/// server's folder while it is on, such as `mods/a.jar`, so that it keeps the
/// name while it is off. An off one whose place another file has is named by
/// where it is, such as `mods/a.jar.disabled` beside an `a.jar`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId(String);

impl ItemId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// For a backend that only shows what the app looks like.
    #[doc(hidden)]
    pub fn stand_in(path: &str) -> ItemId {
        ItemId(path.to_string())
    }
}

/// A mod, plugin or data pack that is in a server's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub at: ItemId,
    /// The name of the file or folder as it is now.
    pub file: String,
    pub name: String,
    pub version: Option<String>,
    pub on: bool,
    /// It is a folder, as a data pack can be, and not a file.
    pub folder: bool,
    pub from: From,
    pub newer: Option<Newer>,
    /// False only when it is told that it does not run in this server.
    pub fits: bool,
    /// The names of those that are on and do not work without it.
    pub needed_by: Vec<String>,
    /// What is to become of it at the next start.
    pub waiting: Option<Waiting>,
    /// The version it can go back to.
    pub before: Option<String>,
    pub in_pack: bool,
    pub makes_terrain: bool,
    /// The address of its image.
    pub icon: Option<String>,
    /// The version that is there is no release.
    pub beta: bool,
    /// The game version it is made for, if that is told and the server's is
    /// not among it.
    pub made_for: Option<String>,
    /// The page of CurseForge it was downloaded from, if that is told.
    pub page: Option<String>,
    /// It was downloaded from CurseForge, whether or not the page is told.
    pub curseforge: bool,
}

/// Where a file is from, as far as it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum From {
    Modrinth {
        project: String,
        slug: String,
        version: String,
    },
    /// Put in by hand, or not yet asked about.
    Own,
}

/// A version that can take the place of the one that is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Newer {
    pub version: String,
    pub number: String,
    pub beta: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Waiting {
    On,
    Off,
    Out,
    /// The number of the version it becomes, and whether it will be on.
    Becomes {
        number: String,
        on: bool,
    },
}

/// What the app noted of one server's content, in `state/content/<id>.json`. It
/// only helps: what there is, the folders say. What a later version of the app
/// noted beside this is kept as it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Record {
    pub(crate) schema: u32,
    /// By the id of each file.
    pub(crate) files: BTreeMap<String, Known>,
    /// The user was told once that a file of their own is a program.
    pub(crate) warned_of_own: bool,
    /// What was changed last, for taking it back: a `LastChange`, as this
    /// version of the app writes it. What a later one wrote stays as it is.
    pub(crate) last_change: Option<Value>,
    pub(crate) pack: Option<Value>,
    #[serde(flatten)]
    pub(crate) later: Map<String, Value>,
}

impl Default for Record {
    fn default() -> Record {
        Record {
            schema: 1,
            files: BTreeMap::new(),
            warned_of_own: false,
            last_change: None,
            pack: None,
            later: Map::new(),
        }
    }
}

impl Record {
    /// What is noted of a server that was made of a modpack just now, in `dir`:
    /// the pack, and its mods, plugins and data packs as the files they are,
    /// by the ids the list gives them, so that they are known before any of
    /// them is read again.
    pub(crate) fn of_pack(dir: &Path, pack: &PackNote) -> Record {
        let mut record = Record::default();
        let known = list::known_in(dir, &list::by_place(pack));
        record.files.extend(known);
        // Names and hashes: nothing of it fails to be written.
        record.pack = serde_json::to_value(pack).ok();
        record
    }

    /// Notes the mod or plugin that the list names `at`, which is its place
    /// while it is on or, beside one of that name that is on, its own, as
    /// the file at `file`, which has this hash. Nothing of what is no such
    /// jar.
    pub(crate) fn know_jar(&mut self, at: &str, file: &Path, sha512: Sha512) {
        let id = at.split_once('/').and_then(|(folder, name)| {
            let folder = ["mods", "plugins"]
                .into_iter()
                .find(|known| folder.eq_ignore_ascii_case(known))?;
            let on = name.strip_suffix(list::OFF).unwrap_or(name);
            let is_jar = !name.contains('/') && list::ends_in(on, ".jar");
            is_jar.then(|| format!("{folder}/{name}"))
        });
        let meta = std::fs::symlink_metadata(file).ok();
        let meta = meta.filter(|meta| meta.is_file() && !crate::files::handles::is_link(meta));
        if let (Some(id), Some(meta)) = (id, meta) {
            let known = Known::new(meta.len(), list::written(&meta), sha512);
            self.files.insert(id, known);
        }
    }

    /// Drops what is noted of the file with this hash whose place is `at`
    /// while it is on: it is in the folder no more.
    pub(crate) fn forget_jar(&mut self, at: &str, sha512: &Sha512) {
        let off = format!("{at}{}", list::OFF);
        self.files.retain(|id, known| {
            let is_it = id.eq_ignore_ascii_case(at) || id.eq_ignore_ascii_case(&off);
            !(is_it && known.sha512 == *sha512)
        });
    }

    /// The project of Modrinth's that the file with this hash at `at` is
    /// known as.
    pub(crate) fn project_of(&self, at: &str, sha512: &Sha512) -> Option<&str> {
        let off = format!("{at}{}", list::OFF);
        let mut found = self.files.iter().filter(|(id, known)| {
            let is_it = id.eq_ignore_ascii_case(at) || id.eq_ignore_ascii_case(&off);
            is_it && known.sha512 == *sha512
        });
        found.find_map(|(_, known)| known.project.as_deref())
    }
}

/// What is known of one file, while it has this size and was written then.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Known {
    pub(crate) size: u64,
    /// When it was last written, as Windows counts it.
    pub(crate) modified: i64,
    pub(crate) sha512: Sha512,
    pub(crate) project: Option<String>,
    pub(crate) slug: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) number: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) icon: Option<String>,
    #[serde(default, deserialize_with = "if_understood")]
    pub(crate) channel: Option<Channel>,
    pub(crate) environment: Option<String>,
    /// The page it was downloaded from, where that is not Modrinth.
    pub(crate) page: Option<String>,
    /// Where Modrinth has the file itself.
    #[serde(default, deserialize_with = "if_understood")]
    pub(crate) url: Option<String>,
    /// It was downloaded from CurseForge.
    #[serde(default, deserialize_with = "if_understood")]
    pub(crate) curseforge: bool,
    #[serde(default, deserialize_with = "if_understood")]
    pub(crate) needs: Vec<Need>,
    /// When Modrinth was last asked what file this is, in seconds since 1970.
    pub(crate) asked: Option<i64>,
    /// The game versions and loaders of the version, and when it was published.
    #[serde(default)]
    pub(crate) games: Vec<String>,
    #[serde(default)]
    pub(crate) loaders: Vec<String>,
    pub(crate) published: Option<i64>,
    /// Modrinth says that its project makes terrain.
    #[serde(default)]
    pub(crate) terrain: bool,
    /// Modrinth's categories of its project were noted, so that `terrain` says
    /// something. Not of what an earlier version of the app put in.
    #[serde(default, deserialize_with = "if_understood")]
    pub(crate) terrain_told: bool,
    /// The file that was in its place before, which is kept for a while.
    #[serde(default, deserialize_with = "if_understood")]
    pub(crate) before: Option<Before>,
    #[serde(flatten)]
    pub(crate) later: Map<String, Value>,
}

/// What a later version wrote that this one cannot read is taken for not noted,
/// so that the record is not lost over it.
fn if_understood<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// The content of the listed servers. One for the whole app: it keeps in memory
/// what it read and was told.
pub struct Contents {
    /// For the methods that move work to another thread.
    me: Weak<Contents>,
    /// Where the records of the app are.
    state: PathBuf,
    /// For where the cache is, which the user can move.
    paths: Paths,
    store: Arc<Store>,
    http: Arc<Http>,
    /// In place of the Recycle Bin, for tests.
    bin: Mutex<Option<Bin>>,
    modrinth: Modrinth,
    icons: Arc<icons::Icons>,
    servers: Mutex<HashMap<String, Arc<Held>>>,
    /// Held while a record is written or removed, so that a late write does not
    /// put an older one in the place of a newer.
    writing: Mutex<()>,
    /// What is known of the files of old modpacks.
    archives: archives::Archives,
    changed: watch::Sender<u64>,
}

/// What is kept of one server while the app runs.
#[derive(Default)]
struct Held {
    /// Held by whoever asks Modrinth about it, so that nothing is asked twice.
    asking: tokio::sync::Mutex<()>,
    /// Held by whoever writes down what waits, or does it, or exchanges the
    /// folder of the server as a whole.
    changing: Arc<tokio::sync::Mutex<()>>,
    /// What waits for the next start, once it was read: `Some(None)` is
    /// nothing.
    next: Mutex<Option<Option<Next>>>,
    memory: Mutex<Memory>,
    /// How many updates the last look found, apart so that it is told at once.
    updates: Mutex<HashMap<Kind, usize>>,
    /// How often the folder of the server was exchanged as a whole, or was
    /// about to be: what was looked at before is of other files.
    exchanged: std::sync::atomic::AtomicU64,
    /// What the lists for friends of this server keep.
    friends: Arc<Listing>,
}

#[derive(Default)]
struct Memory {
    /// Read when first needed. It counts even where it cannot be written.
    record: Option<Record>,
    /// In the place of a record that cannot be read just now: nothing of
    /// it is kept or written.
    blank: Record,
    /// What the files say of themselves, by id, size and time of writing.
    facts: HashMap<String, (u64, i64, Facts)>,
    newer: HashMap<(Kind, Sha512), Offer>,
    /// What gave nothing usable when Modrinth was asked, and until when it is
    /// not asked about again.
    waits: HashMap<Wait, Instant>,
    /// The version of the modpack, where only the pack's own file says what it is
    /// for.
    unclear_pack: Option<Version>,
}

/// Something that is asked of Modrinth about one file or project.
#[derive(PartialEq, Eq, Hash)]
enum Wait {
    /// Which version a file is.
    Version(Sha512),
    Project(String),
    Newest(Kind, Sha512),
    /// Where a file of a version that is known already is.
    Address(Sha512),
    /// Where the file of the server's modpack is.
    Pack,
}

impl Memory {
    fn waits(&self, on: &Wait) -> bool {
        self.waits
            .get(on)
            .is_some_and(|until| Instant::now() < *until)
    }

    fn hold_off(&mut self, on: impl IntoIterator<Item = Wait>, so_long: Duration) {
        let until = Instant::now() + so_long;
        self.waits.extend(on.into_iter().map(|on| (on, until)));
    }
}

/// What Modrinth answered about the newest version of one file.
struct Offer {
    at: Instant,
    fit: Fit,
    version: Option<Version>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Contents {
    pub fn new(
        paths: &Paths,
        store: Arc<Store>,
        http: Arc<Http>,
        modrinth: Modrinth,
    ) -> Arc<Contents> {
        Arc::new_cyclic(|me| Contents {
            me: me.clone(),
            state: paths.state.clone(),
            paths: paths.clone(),
            store,
            http,
            bin: Mutex::default(),
            modrinth,
            icons: Arc::default(),
            servers: Mutex::default(),
            writing: Mutex::default(),
            archives: Default::default(),
            changed: watch::Sender::new(0),
        })
    }

    /// How many updates the last look at this server found. Reads nothing.
    pub fn updates(&self, id: &str) -> usize {
        let held = lock(&self.servers).get(id).cloned();
        held.map_or(0, |held| lock(&held.updates).values().sum())
    }

    /// Changes when what `list` or `updates` tells may have changed, other than
    /// by what is done in the folders.
    pub fn changed(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Notes that a server is taken off the list. Its folder stays, and so
    /// does what the app noted of its contents, what waits, the files that
    /// were kept and what the host chose of it for friends, for as long as kept
    /// files are: the folder that is added again has them. [`Self::expire`]
    /// drops them then. Only who came to it and waits is forgotten at once.
    pub fn unlist(&self, id: &str) {
        let _writing = lock(&self.writing);
        lock(&self.servers).remove(id);
        if let Some(mark) = self.unlisted_mark(id) {
            let made = mark.parent().map_or(Ok(()), std::fs::create_dir_all);
            // Not empty: writing nothing over nothing keeps the time it had.
            if let Err(error) = made.and_then(|()| std::fs::write(mark, id)) {
                // Then what is noted stays, which loses nothing.
                tracing::warn!(server = id, "cannot mark what is kept: {:?}", error.kind());
            }
        }
        let forgotten = Friends::at(&self.state).forget_asked(id);
        self.warn_of_friends(id, forgotten);
        self.tell();
    }

    /// The file whose time says since when a server is off the list.
    fn unlisted_mark(&self, id: &str) -> Option<PathBuf> {
        let name = format!("{id}.unlisted");
        is_file_name(&name).then(|| self.state.join("content").join(name))
    }

    /// The servers that are marked as taken off the list, each with its mark.
    fn unlisted(&self) -> Vec<(String, PathBuf)> {
        let entries = std::fs::read_dir(self.state.join("content"));
        let entries = entries.into_iter().flatten().flatten();
        entries
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let id = name.strip_suffix(".unlisted")?.to_string();
                Some((id, entry.path()))
            })
            .collect()
    }

    /// Drops what is noted of a server that is no longer listed, as of one
    /// that was moved to the Recycle Bin.
    pub fn forget(&self, id: &str) {
        let writing = lock(&self.writing);
        self.forget_held(&writing, id);
        // And what the host chose of it for friends.
        let forgotten = Friends::at(&self.state).forget(id);
        self.warn_of_friends(id, forgotten);
    }

    fn warn_of_friends(&self, id: &str, forgotten: crate::Result<()>) {
        if let Err(error) = forgotten {
            let why = kind_of(&error);
            tracing::warn!(server = id, "what friends get is not forgotten: {why}");
        }
    }

    /// [`Self::forget`] for whoever holds the turn to write, but for what the
    /// host chose for friends: that has locks of its own.
    fn forget_held(&self, _writing: &MutexGuard<'_, ()>, id: &str) {
        lock(&self.servers).remove(id);
        if let Some(file) = self.record_file(id)
            && let Err(error) = std::fs::remove_file(file)
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!(
                server = id,
                "the record of content could not be removed: {:?}",
                error.kind()
            );
        }
        if let Some(file) = self.restored_file(id) {
            let _ = std::fs::remove_file(file);
        }
        self.forget_changes(id);
        if let Some(mark) = self.unlisted_mark(id) {
            let _ = std::fs::remove_file(mark);
        }
        self.tell();
    }

    /// The store of the records, for the parts of the app beside this module.
    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    /// Where the records of the app are.
    pub(crate) fn state(&self) -> &Path {
        &self.state
    }

    /// What the lists for friends of this server keep.
    pub(crate) fn listing(&self, id: &str) -> Arc<Listing> {
        self.held(id).friends.clone()
    }

    /// Those of every server that something is kept of.
    pub(crate) fn listings(&self) -> Vec<(String, Arc<Listing>)> {
        let servers = lock(&self.servers);
        let listings = servers.iter();
        listings
            .map(|(id, held)| (id.clone(), held.friends.clone()))
            .collect()
    }

    pub(crate) fn tell(&self) {
        self.changed
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Writes down what a server that is not listed yet begins with, so that
    /// its record is there whenever it can be seen. `drop_notes` removes it
    /// again if the server does not come to be.
    pub(crate) fn note_new(&self, id: &str, record: &Record) -> crate::Result<()> {
        let _writing = lock(&self.writing);
        let file = self
            .record_file(id)
            .ok_or_else(|| Error::BadName(id.to_string()))?;
        let made = file.parent().map_or(Ok(()), std::fs::create_dir_all);
        made.map_err(|source| Error::Io {
            path: file.clone(),
            source,
        })?;
        write_json(&file, record)
    }

    /// What is noted of the contents of a server, as it is now.
    pub(crate) fn record_now(&self, id: &str) -> Record {
        let held = self.held(id);
        let mut memory = lock(&held.memory);
        self.record(id, &mut memory).clone()
    }

    /// Puts `record` in the place of what is noted of a server whose folder
    /// was exchanged as a whole: what was noted before is of other files.
    /// Fails if it cannot be written. It counts in memory all the same, and
    /// can be put there again.
    pub(crate) fn replace_record(&self, id: &str, record: Record) -> crate::Result<()> {
        let held = self.held(id);
        held.exchanged
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        lock(&held.memory).record = Some(record);
        lock(&held.updates).clear();
        let written = self.try_save(id, &held).map(drop);
        self.tell();
        written
    }

    /// Whether a modpack is noted of a server. `None` if what is noted
    /// cannot be read now, and nothing that was read says that one is.
    pub(crate) fn has_pack(&self, id: &str) -> Option<bool> {
        let held = self.held(id);
        let known = lock(&held.memory)
            .record
            .as_ref()
            .map(|record| record.pack.is_some());
        let written = self.record_file(id).map(|file| read_json::<Record>(&file));
        match written {
            _ if known == Some(true) => Some(true),
            Some(Ok(Some(record))) => Some(record.pack.is_some()),
            Some(Ok(None)) | None => Some(false),
            Some(Err(_)) => None,
        }
    }

    /// What is noted of the contents of a server, as a whole backup that is
    /// made now holds it. `None` while that cannot be read: the empty record
    /// that stands in for it would be put back over it.
    pub(crate) fn carried(&self, id: &str) -> Option<Vec<u8>> {
        let record = self.record_read(id).inspect_err(|error| {
            let why = kind_of(error);
            tracing::warn!(server = id, "the record of content is not read: {why}");
        });
        let said = Carried {
            schema: 1,
            server: id.to_string(),
            record: record.ok()?,
        };
        serde_json::to_vec(&said).ok()
    }

    fn restored_file(&self, id: &str) -> Option<PathBuf> {
        let name = format!("{id}.restored.json");
        is_file_name(&name).then(|| self.state.join("content").join(name))
    }

    /// Whether something may be written down for [`Self::settle_restored`].
    pub(crate) fn has_restored(&self, id: &str) -> bool {
        let file = self.restored_file(id);
        let gone = |file| matches!(std::fs::symlink_metadata(file), Err(error) if error.kind() == ErrorKind::NotFound);
        file.is_some_and(|file: PathBuf| !gone(file))
    }

    /// Writes down what the whole backup that is about to be put back by
    /// the exchange `exchange` says of the contents of the server, as
    /// `carried` has it, for [`Self::settle_restored`]. Anybody could have
    /// written that: what is not of this server, or not as this app writes
    /// it, says nothing.
    pub(crate) fn note_restored(
        &self,
        id: &str,
        exchange: &str,
        carried: Option<&[u8]>,
    ) -> crate::Result<()> {
        // The record as it says itself what it is: one that leaves its
        // schema out is none of this app's.
        let said = carried.and_then(|bytes| serde_json::from_slice::<Carried<Value>>(bytes).ok());
        let said = said.filter(|said| {
            let schema = said.record.get("schema").and_then(Value::as_u64);
            said.schema == 1 && said.server == id && schema == Some(1)
        });
        let record = said.and_then(|said| serde_json::from_value::<Record>(said.record).ok());
        let mut note = Restored {
            schema: 1,
            exchange: exchange.to_string(),
            record: record.filter(crate::packs::claims_soundly),
        };
        let file = self.restored_file(id);
        let file = file.ok_or_else(|| Error::BadName(id.to_string()))?;
        let json = |source| Error::Json {
            path: file.clone(),
            source,
        };
        let mut bytes = serde_json::to_vec(&note).map_err(json)?;
        // As long as it is read: one that would not be says nothing.
        if bytes.len() as u64 > 2 * MAX_CARRIED {
            note.record = None;
            bytes = serde_json::to_vec(&note).map_err(json)?;
        }
        let made = file.parent().map_or(Ok(()), std::fs::create_dir_all);
        made.map_err(|error| crate::files::handles::failed(&file, error))?;
        crate::store::write_atomic(&file, &bytes)
    }

    /// Brings what is noted of the contents of a server up to the whole
    /// backup that was put back last, by what [`Self::note_restored`] wrote
    /// down and by what came of the exchange: the record is the one of the
    /// backup, without a last change, and the way back of the last update
    /// of the modpack is gone, as both are of other files. If the backup
    /// said nothing, what is there is the pack's only as far as the pack has
    /// it so, see [`crate::packs::claiming_what_is_there`]. If the backup
    /// did not come, nothing is noted.
    ///
    /// Each step is done again, whatever was done of it before, and what
    /// was written down goes last. Fails while the folder is between two,
    /// or a note cannot be read or a step cannot be done: nothing else is
    /// done with the server until it can. Only for whoever has its turn.
    pub(crate) fn settle_restored(&self, id: &str) -> crate::Result<()> {
        use crate::backup::moment::{Moment, reached};
        use crate::exchange::{Outcome, concluded, is_unknown};
        let Some(file) = self.restored_file(id) else {
            return Ok(());
        };
        let failed = |error| crate::files::handles::failed(&file, error);
        let bytes = match crate::store::read_up_to(&file, 2 * MAX_CARRIED) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(failed(error)),
        };
        if crate::exchange::is_open(&self.state, id) {
            return Err(Error::RestoreUnfinished(id.to_string()));
        }
        // One that nobody will read says nothing, of whatever exchange.
        let note = serde_json::from_slice::<Restored>(&bytes).ok();
        let note = note.filter(|note| note.schema == 1);
        // Whether it came: `None` where nobody knows.
        let came = match (&note, concluded(&self.state, id)) {
            (Some(note), Ok(Some((mark, outcome)))) if mark == note.exchange => match outcome {
                Outcome::Came => Some(true),
                Outcome::TakenBack => Some(false),
                Outcome::Lost => None,
            },
            // It never got to its first file.
            (Some(_), Ok(None)) => Some(false),
            (Some(_), Ok(Some((mark, _)))) if !is_unknown(&mark) => Some(false),
            // Only bytes that are there and say what nothing writes are
            // read by no later try: all else is tried again, with the note.
            (_, Err(Error::Io { source, .. })) if source.kind() == ErrorKind::InvalidData => None,
            (_, Err(error)) => return Err(error),
            _ => None,
        };
        // Of a server that is listed no more nothing is noted.
        let is_listed = self.store.ids().iter().any(|listed| listed == id);
        if came != Some(false) && is_listed {
            // In doubt the app claims less: by the folder, which is looked
            // at only while it is this server's.
            let said = note.and_then(|note| note.record);
            let now = |server: &crate::model::Server| {
                // What cannot be read just now is not taken for nothing.
                let now = self.record_read(id)?;
                Ok(crate::packs::claiming_what_is_there(now, &server.dir))
            };
            let mut record = match said.filter(|_| came == Some(true)) {
                Some(record) => record,
                None => self.store.with_server(id, now)?,
            };
            record.last_change = None;
            self.replace_record(id, record)?;
            reached(Moment::Settling);
            crate::core_change::forget_pack_undo(&self.state, id)?;
            reached(Moment::Settling);
        }
        std::fs::remove_file(&file).map_err(failed)?;
        crate::exchange::forget_outcome(&self.state, id);
        Ok(())
    }

    /// The versions of a modpack of Modrinth's for these loaders, whatever
    /// game they are for, newest first.
    pub(crate) async fn pack_versions(
        &self,
        project: &str,
        loaders: Vec<&'static str>,
    ) -> crate::Result<Vec<Version>> {
        let fit = Fit {
            kind: Kind::Mod,
            loaders,
            game: String::new(),
        };
        self.modrinth.versions_of_any_game(project, &fit).await
    }

    pub(crate) fn modrinth(&self) -> &modrinth::Modrinth {
        &self.modrinth
    }

    /// These versions of Modrinth's, as far as it has them.
    pub(crate) async fn versions_by_id(&self, ids: &[String]) -> crate::Result<Vec<Version>> {
        self.modrinth.by_ids(ids).await
    }

    /// Whether a file of Modrinth's may be taken from this address.
    pub(crate) fn is_of_modrinth(&self, url: &str) -> bool {
        self.modrinth.is_ours(url)
    }

    /// Whether Modrinth clearly has nothing at the address of a file any more. `None`
    /// where it does not answer in time.
    pub(crate) async fn is_gone(&self, url: &str) -> crate::Result<Option<bool>> {
        let below = url.strip_prefix(mcsm_link::MODRINTH_FILES);
        let of_test = self.test_host().zip(below);
        let of_test = of_test.map(|(host, below)| format!("{host}{below}"));
        // The server of a test answers at once, if it does.
        let limit = Duration::from_secs(if of_test.is_some() { 2 } else { 10 });
        let url = of_test.as_deref().unwrap_or(url);
        self.http.is_gone(url, limit).await
    }

    /// The server of a test that stands in for the hosts of files, as
    /// `http://host:port/`. `None` in the app.
    pub(crate) fn test_host(&self) -> Option<&str> {
        self.modrinth.test_host()
    }

    fn held(&self, id: &str) -> Arc<Held> {
        lock(&self.servers)
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    fn record_file(&self, id: &str) -> Option<PathBuf> {
        let name = format!("{id}.json");
        is_file_name(&name).then(|| self.state.join("content").join(name))
    }

    /// The record of the server as it is written, by the one read there is
    /// of it. One that says what nothing writes is begun anew. One that
    /// cannot be read just now is an error, and nothing is taken for it.
    fn load(&self, id: &str) -> crate::Result<Record> {
        match self.record_file(id).map(|file| read_json(&file)) {
            Some(Ok(Some(record))) => Ok(record),
            None | Some(Ok(None)) => Ok(Record::default()),
            Some(Err(error @ Error::Json { .. })) => {
                let why = kind_of(&error);
                tracing::warn!(
                    server = id,
                    "the record of content is begun anew, the old one is {why}"
                );
                Ok(Record::default())
            }
            Some(Err(error)) => Err(error),
        }
    }

    /// The record of the server, read if it is not in memory yet, or the
    /// reason why it cannot be read just now.
    pub(crate) fn record_read(&self, id: &str) -> crate::Result<Record> {
        let held = self.held(id);
        let mut memory = lock(&held.memory);
        if memory.record.is_none() {
            memory.record = Some(self.load(id)?);
        }
        Ok(memory.record.clone().unwrap_or_default())
    }

    /// The record of the server, read if it is not in memory yet. While it
    /// cannot be read, an empty one stands in for it that is not kept.
    fn record<'a>(&self, id: &str, memory: &'a mut Memory) -> &'a mut Record {
        if memory.record.is_none() {
            match self.load(id) {
                Ok(record) => memory.record = Some(record),
                Err(error) => {
                    let why = kind_of(&error);
                    tracing::warn!(server = id, "the record of content is not read: {why}");
                    memory.blank = Record::default();
                    return &mut memory.blank;
                }
            }
        }
        memory.record.get_or_insert_with(Record::default)
    }

    /// Takes away what the record of a server keeps under `key` beside its
    /// own fields: written when this returns, or as it was.
    pub(crate) fn forget_noted(&self, id: &str, key: &str) -> crate::Result<()> {
        let held = self.held(id);
        let was = {
            let mut memory = lock(&held.memory);
            if memory.record.is_none() {
                memory.record = Some(self.load(id)?);
            }
            let record = memory.record.as_mut();
            record.and_then(|record| record.later.remove(key))
        };
        let Some(was) = was else {
            return Ok(());
        };
        let written = self.try_save(id, &held);
        if written.is_err() {
            let mut memory = lock(&held.memory);
            if let Some(record) = memory.record.as_mut() {
                record.later.insert(key.to_string(), was);
            }
        }
        written.map(drop)
    }

    /// Writes the record as it is in memory now, and tells whether it is
    /// written. A failure is only logged: the list goes by what is in memory.
    fn save(&self, id: &str, held: &Held) -> bool {
        match self.try_save(id, held) {
            Ok(written) => written,
            Err(error) => {
                let why = kind_of(&error);
                tracing::warn!(server = id, "the record of content was not written: {why}");
                false
            }
        }
    }

    /// Writes the record as it is in memory now. `Ok(false)` where there is
    /// none to write: for a server that was taken off the list.
    fn try_save(&self, id: &str, held: &Held) -> crate::Result<bool> {
        let _writing = lock(&self.writing);
        // Not for a server that was taken off the list meanwhile.
        if !self.store.ids().iter().any(|listed| listed == id) {
            return Ok(false);
        }
        // Nor what was noted before that, once it was added again.
        let now = lock(&self.servers).get(id).cloned();
        if now.is_none_or(|now| !std::ptr::eq(&*now, held)) {
            return Ok(false);
        }
        let record = lock(&held.memory).record.clone();
        let (Some(record), Some(file)) = (record, self.record_file(id)) else {
            return Ok(false);
        };
        let made = file.parent().map_or(Ok(()), std::fs::create_dir_all);
        let written = made
            .map_err(|source| Error::Io {
                path: file.clone(),
                source,
            })
            .and_then(|()| write_json_through(&file, &record));
        written.map(|()| true)
    }
}

/// The sort of an error, without the path it names: logs hold none.
fn kind_of(error: &Error) -> String {
    match error {
        Error::Io { source, .. } => format!("{:?}", source.kind()),
        Error::Json { .. } => "not a record".to_string(),
        _ => "unusable".to_string(),
    }
}

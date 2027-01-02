//! What is said: a JSON body with its length before it. What is read is checked
//! as a stranger's: its length, its counts, its names and its addresses.

use std::collections::HashSet;

use serde::{Deserialize, Serialize, Serializer};

use crate::jvm;
use crate::names::{MODRINTH_FILES, is_file_name, is_short_name, is_url_segment};

mod read;

/// The version of the words. One apart still speaks with each other.
pub const VERSION: u32 = 1;
/// The oldest version there has been.
const FIRST_VERSION: u32 = 1;
/// The longest body that is sent or taken.
pub const MAX_FRAME: usize = 4 << 20;
pub const MAX_SERVERS: usize = 200;
pub const MAX_FILES: usize = 5000;
/// In characters, of every name and shown text.
pub const MAX_NAME: usize = 200;
pub const MAX_PORTS: usize = 32;
/// The largest file.
pub const MAX_SIZE: u64 = 2 << 30;
/// How many options for Java one server recommends.
pub const MAX_OPTIONS: usize = 100;
/// What the recommended memory is held to, in MB. The launcher holds it to what
/// the friend's PC has besides.
const MIN_MEMORY_MB: u32 = 512;
const MAX_MEMORY_MB: u32 = 65536;
/// The longest address of a file or a page.
const MAX_LINK: usize = 2000;
/// The longest version of a game or a loader, or id of Modrinth's.
const MAX_VERSION: usize = 64;
/// Where a page of CurseForge's is.
const PAGES: [&str; 2] = ["https://www.curseforge.com/", "https://curseforge.com/"];

/// Which of the two is to be updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Manager,
    Launcher,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the other side speaks another version")]
    Outdated { who: Who },
    #[error("the message is longer than may be sent")]
    TooLong,
    /// What of it, never what was in it.
    #[error("the message is not taken: {0}")]
    Bad(&'static str),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The servers of a manager, as they are now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Told {
    /// `VERSION` of the manager.
    pub version: u32,
    pub servers: Vec<ServerCard>,
    /// How many servers or ports of what was read this program does not know.
    /// A newer version says them; so the user is told to update.
    #[serde(skip_serializing)]
    pub left_out: usize,
    /// Whether the manager answers `Ask::Seen`. One of before does not say it.
    #[serde(skip_serializing_if = "is_not")]
    pub sees: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerCard {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub game: String,
    /// The mod loader a friend's game needs.
    pub loader: Option<Loader>,
    pub state: State,
    pub online: u32,
    /// Where the game can go without this connection, if that is confirmed.
    pub address: Option<String>,
    /// The same where nobody but the manager itself has looked. An older launcher passes
    /// over it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forward: Option<String>,
    /// What the game and the mods connect to. The first for TCP is the game's.
    pub ports: Vec<Port>,
    /// The number of `Pack::list`, which is larger whenever that list changes.
    pub list: u64,
    /// Whether the friend who is told can join, as who they said they are
    /// (`Ask::Me`). `None` where that cannot be told. The server decides.
    pub let_in: Option<bool>,
    /// How many can be on the server at once. 0 where it is not said.
    pub max: u32,
}

impl ServerCard {
    /// A number for the ways to the server that are told beside this connection: another one
    /// where friends are told of another way. Both sides count it the same (FNV-1a).
    pub fn offer(&self) -> u64 {
        let mut number = 0xcbf2_9ce4_8422_2325_u64;
        for way in [&self.address, &self.forward] {
            // No text has such a byte, so it is seen where each begins and ends.
            let (begins, text) = match way {
                Some(way) => (0xfe, way.as_str()),
                None => (0xff, ""),
            };
            for byte in std::iter::once(begins).chain(text.bytes()) {
                number = (number ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        number
    }
}

/// What a server is, as the manager names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Vanilla,
    Fabric,
    Forge,
    NeoForge,
    Quilt,
    Paper,
    Spigot,
    Purpur,
    Arclight,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Loader {
    pub kind: LoaderKind,
    /// `None` for the newest there is for the game's version.
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoaderKind {
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

/// One this program does not know is read as `Off`: nothing is started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Off,
    Starting,
    On,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Port {
    pub number: u16,
    pub proto: Proto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Proto {
    Tcp,
    Udp,
}

/// What a friend's game needs for one server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pack {
    pub list: u64,
    pub memory_mb: u32,
    /// Only what `jvm_allowed` lets through is sent and taken.
    #[serde(serialize_with = "only_allowed")]
    pub jvm: Vec<String>,
    pub modpack: Option<Modpack>,
    pub files: Vec<File>,
    /// How many files are not on the list: those the sender could not put on
    /// it, and those of what was read that this program does not know.
    pub left_out: usize,
    /// Whether something the game may not be without was among them.
    pub left_out_needed: bool,
    /// How many of those the sender left out the game may not be without. None,
    /// where some are said to be, is a number that is not known: a manager of
    /// before did not tell it.
    #[serde(skip_serializing_if = "is_none")]
    pub needed_out: usize,
    /// How many entries that the game may not be without were read here and are
    /// of a kind this program does not know: a newer one would.
    #[serde(skip)]
    pub unread_out: usize,
}

fn is_none(many: &usize) -> bool {
    *many == 0
}

fn is_not(so: &bool) -> bool {
    !so
}

/// The modpack the server was made of, whose settings the friend takes over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Modpack {
    pub title: String,
    pub number: Option<String>,
    pub size: u64,
    #[serde(serialize_with = "hex::serialize")]
    pub sha512: [u8; 64],
    /// Whether the friend has to download it, as it alone brings something the
    /// game may not be without.
    #[serde(skip_serializing_if = "is_not")]
    pub must: bool,
    pub from: Source,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct File {
    pub place: Place,
    pub name: String,
    pub title: String,
    /// The version, as its maker names it.
    pub number: Option<String>,
    pub size: u64,
    #[serde(serialize_with = "hex::serialize")]
    pub sha512: [u8; 64],
    /// Whether the game may not be without it.
    pub must: bool,
    pub from: Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Mod,
    ResourcePack,
    Shader,
}

/// Where a file is taken from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "at", rename_all = "lowercase")]
pub enum Source {
    Modrinth {
        url: String,
        project: String,
        version: String,
    },
    /// The manager sends it, by its SHA-512.
    Host,
    /// The friend takes it from this page of CurseForge's.
    Web { page: String },
}

/// What the launcher asks, one on each stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "ask", rename_all = "lowercase")]
pub enum Ask {
    Servers,
    /// `Servers`, and again whenever they change.
    Watch,
    Pack {
        id: String,
    },
    /// The bytes of a listed file, from this one on.
    Bytes {
        #[serde(serialize_with = "hex::serialize")]
        sha512: [u8; 64],
        from: u64,
    },
    /// A TCP connection to a port of a server.
    Game {
        id: String,
        port: u16,
    },
    /// The datagrams to and from a UDP port of a server.
    Udp {
        id: String,
        port: u16,
    },
    /// Whether the game's port of a server is connected to from outside of its PC, within a
    /// moment that the launcher says: it tells a wrong address from the right one, and is no
    /// proof of who is there. Only of a manager that `Told::sees`. `offer` is
    /// `ServerCard::offer` as the launcher has it: of another one nothing is looked at.
    Seen {
        id: String,
        offer: u64,
    },
    /// Who plays on this launcher: the name and the number of their account. Said
    /// once on each link, and again when another logs in. What it says is nothing
    /// that is gone by: it only says how the friend is told of each server.
    Me {
        /// Larger for each that is said on a connection: one that comes after a
        /// later one is thrown away.
        number: u64,
        /// Nothing where nobody is signed in there, any more.
        #[serde(flatten)]
        who: Option<Player>,
    },
}

/// Who plays on a launcher: the name and the number of their account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Player {
    pub name: String,
    #[serde(serialize_with = "hex::serialize")]
    pub id: [u8; 16],
}

/// The length of the body after this head, which is looked at before anything of
/// that size is taken from the memory.
pub fn body_length(head: [u8; 4]) -> Result<usize> {
    let length = u32::from_be_bytes(head) as usize;
    if length > MAX_FRAME {
        return Err(Error::TooLong);
    }
    Ok(length)
}

impl Told {
    /// The head and the body that are sent.
    pub fn frame(&self) -> Result<Vec<u8>> {
        self.check()?;
        framed(self)
    }

    fn check(&self) -> Result<()> {
        limit(self.servers.len(), MAX_SERVERS)?;
        self.servers.iter().try_for_each(ServerCard::check)?;
        let ids = self.servers.iter().map(|card| folded_name(&card.id));
        ensure(all_apart(ids), "two servers of one id")
    }
}

impl ServerCard {
    fn check(&self) -> Result<()> {
        ensure(is_id(&self.id), "an id")?;
        ensure(is_shown(&self.name), "a name")?;
        ensure(is_version(&self.game), "a version of the game")?;
        let loader = self.loader.as_ref().and_then(|one| one.version.as_deref());
        ensure(loader.is_none_or(is_version), "a version of a loader")?;
        let address = self.address.as_deref();
        ensure(address.is_none_or(is_address), "an address")?;
        let forward = self.forward.as_deref();
        ensure(forward.is_none_or(is_address), "an address")?;
        limit(self.ports.len(), MAX_PORTS)?;
        ensure(self.ports.iter().all(|port| port.number != 0), "a port")
    }
}

impl Pack {
    /// The head and the body that are sent.
    pub fn frame(&self) -> Result<Vec<u8>> {
        limit(jvm::allowed(&self.jvm).len(), MAX_OPTIONS)?;
        self.check()?;
        framed(self)
    }

    /// All but the options, which are sieved rather than refused.
    fn check(&self) -> Result<()> {
        limit(self.files.len(), MAX_FILES)?;
        self.modpack.iter().try_for_each(Modpack::check)?;
        self.files.iter().try_for_each(File::check)?;
        let names = self
            .files
            .iter()
            .map(|file| (file.place, folded_name(&file.name)));
        ensure(all_apart(names), "two files of one name")
    }
}

impl Modpack {
    fn check(&self) -> Result<()> {
        ensure(is_shown(&self.title), "a title")?;
        ensure(self.number.as_deref().is_none_or(is_shown), "a number")?;
        ensure(self.size <= MAX_SIZE, "a file too large")?;
        self.from.check()
    }
}

impl File {
    /// Whether the other side takes this file: a list is refused whole over one
    /// that it does not, and one under a short name of Windows is left out there.
    pub fn is_sendable(&self) -> bool {
        self.check().is_ok() && !is_short_name(&self.name)
    }

    fn check(&self) -> Result<()> {
        let name = &self.name;
        let plain = !name.contains(turns);
        ensure(
            is_file_name(name) && is_shown(name) && plain,
            "a name of a file",
        )?;
        ensure(is_shown(&self.title), "a title")?;
        ensure(self.number.as_deref().is_none_or(is_shown), "a number")?;
        ensure(self.size <= MAX_SIZE, "a file too large")?;
        self.from.check()
    }
}

impl Source {
    /// Whether the other side takes a file from here.
    pub fn is_sendable(&self) -> bool {
        self.check().is_ok()
    }

    fn check(&self) -> Result<()> {
        match self {
            Source::Modrinth {
                url,
                project,
                version,
            } => {
                ensure(is_file_of(url, project), "an address of a file")?;
                let ids = [project, version];
                let ids = ids
                    .iter()
                    .all(|id| is_url_segment(id) && id.len() <= MAX_VERSION);
                ensure(ids, "an id of Modrinth's")
            }
            Source::Host => Ok(()),
            // It is opened by the shell: nothing that could end the address there.
            Source::Web { page } => {
                let page_of_curseforge = PAGES.iter().any(|start| page.starts_with(start))
                    && page.len() <= MAX_LINK
                    && page
                        .bytes()
                        .all(|b| b.is_ascii_graphic() && !br#""<>\^`{|}"#.contains(&b));
                ensure(page_of_curseforge, "an address of a page")
            }
        }
    }
}

impl Ask {
    /// The head and the body that are sent.
    pub fn frame(&self) -> Result<Vec<u8>> {
        self.check()?;
        framed(self)
    }

    fn check(&self) -> Result<()> {
        match self {
            Ask::Servers | Ask::Watch => Ok(()),
            Ask::Me { who, .. } => ensure(
                who.as_ref().is_none_or(|who| is_player(&who.name)),
                "a name of a player",
            ),
            Ask::Pack { id } | Ask::Seen { id, .. } => ensure(is_id(id), "an id"),
            Ask::Bytes { from, .. } => ensure(*from <= MAX_SIZE, "a place in a file"),
            Ask::Game { id, port } | Ask::Udp { id, port } => {
                ensure(is_id(id), "an id")?;
                ensure(*port != 0, "a port")
            }
        }
    }
}

/// Who is to be updated, where the manager says `theirs` and the launcher `ours`.
fn outdated(theirs: u32, ours: u32) -> Option<Who> {
    if theirs < FIRST_VERSION {
        Some(Who::Manager)
    } else if theirs.abs_diff(ours) <= 1 {
        None
    } else if theirs > ours {
        Some(Who::Launcher)
    } else {
        Some(Who::Manager)
    }
}

fn framed(message: &impl Serialize) -> Result<Vec<u8>> {
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, message).map_err(|_| Error::Bad("what cannot be written"))?;
    let length = frame.len() - 4;
    if length > MAX_FRAME {
        return Err(Error::TooLong);
    }
    frame[..4].copy_from_slice(&(length as u32).to_be_bytes());
    Ok(frame)
}

fn only_allowed<S: Serializer>(options: &[String], serializer: S) -> Result<S::Ok, S::Error> {
    jvm::allowed(options).serialize(serializer)
}

fn ensure(good: bool, what: &'static str) -> Result<()> {
    if good { Ok(()) } else { Err(Error::Bad(what)) }
}

fn limit(count: usize, most: usize) -> Result<()> {
    ensure(count <= most, "too many")
}

/// A title or a number as it can be sent: without what would refuse the list it
/// is in, and no longer than a name may be.
pub fn shown_text(text: &str) -> String {
    text.chars()
        .filter(|&c| !c.is_control() && !turns(c))
        .take(MAX_NAME)
        .collect()
}

/// Whether a text can be shown as it is.
fn is_shown(text: &str) -> bool {
    text.chars().count() <= MAX_NAME && !text.chars().any(char::is_control)
}

/// Whether a character turns the direction of writing, so that what follows is
/// not shown in the order it is in.
fn turns(c: char) -> bool {
    matches!(
        c,
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// Whether nothing is drawn for a character, so that two texts look alike, or one
/// like none.
fn is_unseen(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200d}'
            | '\u{2028}'..='\u{2029}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// A text that is only shown, without what `turns` and what `is_unseen`. `None` if
/// nothing is left to be read.
fn seen(text: &str) -> Option<String> {
    let text = text.chars().filter(|&c| !turns(c) && !is_unseen(c));
    let text: String = text.collect();
    (!text.trim().is_empty()).then_some(text)
}

/// A name as Windows compares it: each character by itself in upper case, and
/// then in lower case, which brings together two that are upper case alike. Two
/// files of one list may not be one in this.
pub fn folded_name(name: &str) -> String {
    let upper = |c: char| {
        let mut upper = c.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(one), None) => one,
            // Windows has no two letters for one.
            _ => c,
        }
    };
    name.chars()
        .map(upper)
        .flat_map(char::to_lowercase)
        .collect()
}

fn all_apart<T: Eq + std::hash::Hash>(mut items: impl Iterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    items.all(|item| seen.insert(item))
}

/// Whether it is a name as Minecraft gives them.
fn is_player(name: &str) -> bool {
    (1..=16).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Whether the id of a server can be part of the name of a folder.
fn is_id(id: &str) -> bool {
    is_file_name(id) && is_shown(id) && !id.contains(turns)
}

/// Whether `url` is that of a file of `project` on Modrinth:
/// `data/<project>/versions/<version>/<file>` on its host. In old files what
/// stands for the version is not its id, so it is not compared.
fn is_file_of(url: &str, project: &str) -> bool {
    let Some(path) = url.strip_prefix(MODRINTH_FILES) else {
        return false;
    };
    // What reads an address cuts a space off its end.
    if url.len() > MAX_LINK || url.ends_with(' ') || url.chars().any(char::is_control) {
        return false;
    }
    // A part that leads up, or ends the path, would make it that of another.
    let is_part = |part: &str| {
        let plain = part.to_ascii_lowercase().replace("%2e", ".");
        !matches!(plain.as_str(), "" | "." | "..") && !part.contains(['\\', '?', '#'])
    };
    let parts: Vec<&str> = path.split('/').collect();
    matches!(
        parts[..],
        ["data", of, "versions", version, file]
            if of == project && is_part(version) && is_part(file)
    )
}

/// Whether a version can be part of the name of a folder and of an address.
pub fn is_version(version: &str) -> bool {
    version.len() <= MAX_VERSION
        && is_file_name(version)
        && version.starts_with(|c: char| c.is_ascii_alphanumeric())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+- ".contains(&b))
}

/// A host name or an address, with a port or without. It is given to the game
/// as an argument, so it cannot begin as an option does.
fn is_address(address: &str) -> bool {
    address.len() <= MAX_NAME
        && address.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
        && address
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
}

/// Bytes as two hex digits each, as of a SHA-512.
mod hex {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer, const N: usize>(
        bytes: &[u8; N],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut text = String::with_capacity(2 * N);
        for byte in bytes {
            text.push_str(&format!("{byte:02x}"));
        }
        serializer.serialize_str(&text)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
        deserializer: D,
    ) -> Result<[u8; N], D::Error> {
        let text = String::deserialize(deserializer)?;
        let no = || de::Error::custom("not as many hex digits");
        if text.len() != 2 * N || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(no());
        }
        let mut bytes = [0; N];
        for (at, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[at * 2..at * 2 + 2], 16).map_err(|_| no())?;
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests;

//! What is said: a JSON body with its length before it. What is read is checked
//! as a stranger's: its length, its counts, its names and its addresses.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::jvm;
use crate::names::{MODRINTH_FILES, is_file_name, is_url_segment};

/// The version of the words. One apart still speaks with each other.
pub const VERSION: u32 = 1;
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
/// The longest address of a file or a page.
const MAX_LINK: usize = 2000;
/// The longest version of a game or a loader, or id of Modrinth's.
const MAX_VERSION: usize = 64;
/// Where a page of CurseForge's is.
const PAGES: [&str; 2] = ["https://www.curseforge.com/", "https://curseforge.com/"];
/// What `Source` calls its kinds.
const SOURCES: [&str; 3] = ["modrinth", "host", "web"];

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// What the game and the mods connect to.
    pub ports: Vec<Port>,
    /// The number of `Pack::list`, which is larger whenever that list changes.
    pub list: u64,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    /// How many files of what was read this program does not know, as
    /// `Told::left_out`.
    #[serde(skip_serializing)]
    pub left_out: usize,
}

/// The modpack the server was made of, whose settings the friend takes over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modpack {
    pub title: String,
    pub number: Option<String>,
    pub size: u64,
    #[serde(with = "hex")]
    pub sha512: [u8; 64],
    pub from: Source,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub place: Place,
    pub name: String,
    pub title: String,
    /// The version, as its maker names it.
    pub number: Option<String>,
    pub size: u64,
    #[serde(with = "hex")]
    pub sha512: [u8; 64],
    /// Whether the game may not be without it.
    pub must: bool,
    pub from: Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Mod,
    ResourcePack,
    Shader,
}

/// Where a file is taken from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
        #[serde(with = "hex")]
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
        limit(self.servers.len(), MAX_SERVERS)?;
        self.servers.iter().try_for_each(ServerCard::check)?;
        framed(self)
    }

    pub fn read(body: &[u8]) -> Result<Told> {
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        #[derive(Deserialize)]
        struct Raw {
            version: u32,
            servers: Vec<Value>,
        }
        // Before the rest, whose shape a newer version may have changed.
        let Version { version } = parsed(body)?;
        if let Some(who) = outdated(version, VERSION) {
            return Err(Error::Outdated { who });
        }
        let raw: Raw = parsed(body)?;
        limit(raw.servers.len(), MAX_SERVERS)?;
        let mut left_out = 0;
        let mut servers = Vec::new();
        for value in raw.servers {
            servers.extend(ServerCard::of(value, &mut left_out)?);
        }
        Ok(Told {
            version: raw.version,
            servers,
            left_out,
        })
    }
}

impl ServerCard {
    /// `None` for one whose kind this program does not know.
    fn of(mut value: Value, left_out: &mut usize) -> Result<Option<ServerCard>> {
        let loader = value.get("loader").and_then(|loader| loader.get("kind"));
        if unknown::<Kind>(value.get("kind")) || unknown::<LoaderKind>(loader) {
            *left_out += 1;
            return Ok(None);
        }
        if unknown::<State>(value.get("state")) {
            value["state"] = "off".into();
        }
        if let Some(Value::Array(ports)) = value.get_mut("ports") {
            let all = ports.len();
            limit(all, MAX_PORTS)?;
            ports.retain(|port| !unknown::<Proto>(port.get("proto")));
            *left_out += all - ports.len();
        }
        let card: ServerCard = of_value(value)?;
        card.check()?;
        Ok(Some(card))
    }

    fn check(&self) -> Result<()> {
        ensure(is_id(&self.id), "an id")?;
        ensure(is_shown(&self.name), "a name")?;
        ensure(is_version(&self.game), "a version of the game")?;
        let loader = self.loader.as_ref().and_then(|one| one.version.as_deref());
        ensure(loader.is_none_or(is_version), "a version of a loader")?;
        let address = self.address.as_deref();
        ensure(address.is_none_or(is_address), "an address")?;
        limit(self.ports.len(), MAX_PORTS)?;
        ensure(self.ports.iter().all(|port| port.number != 0), "a port")
    }
}

impl Pack {
    /// The head and the body that are sent.
    pub fn frame(&self) -> Result<Vec<u8>> {
        limit(jvm::allowed(&self.jvm).len(), MAX_OPTIONS)?;
        limit(self.files.len(), MAX_FILES)?;
        self.modpack.iter().try_for_each(Modpack::check)?;
        self.files.iter().try_for_each(File::check)?;
        framed(self)
    }

    pub fn read(body: &[u8]) -> Result<Pack> {
        #[derive(Deserialize)]
        struct Raw {
            list: u64,
            memory_mb: u32,
            jvm: Vec<String>,
            modpack: Option<Value>,
            files: Vec<Value>,
        }
        let raw: Raw = parsed(body)?;
        let jvm = jvm::allowed(&raw.jvm);
        limit(jvm.len(), MAX_OPTIONS)?;
        limit(raw.files.len(), MAX_FILES)?;
        let mut left_out = 0;
        let mut modpack = None;
        if let Some(value) = raw.modpack {
            if unknown_source(&value) {
                left_out += 1;
            } else {
                let one: Modpack = of_value(value)?;
                one.check()?;
                modpack = Some(one);
            }
        }
        let mut files = Vec::new();
        for value in raw.files {
            if unknown::<Place>(value.get("place")) || unknown_source(&value) {
                left_out += 1;
                continue;
            }
            let file: File = of_value(value)?;
            file.check()?;
            files.push(file);
        }
        Ok(Pack {
            list: raw.list,
            memory_mb: raw.memory_mb,
            jvm,
            modpack,
            files,
            left_out,
        })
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
    fn check(&self) -> Result<()> {
        let name = &self.name;
        ensure(is_file_name(name) && is_shown(name), "a name of a file")?;
        ensure(is_shown(&self.title), "a title")?;
        ensure(self.number.as_deref().is_none_or(is_shown), "a number")?;
        ensure(self.size <= MAX_SIZE, "a file too large")?;
        self.from.check()
    }
}

impl Source {
    fn check(&self) -> Result<()> {
        match self {
            Source::Modrinth {
                url,
                project,
                version,
            } => {
                let file = url.starts_with(MODRINTH_FILES)
                    && url.len() <= MAX_LINK
                    && !url.chars().any(char::is_control);
                ensure(file, "an address of a file")?;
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

    pub fn read(body: &[u8]) -> Result<Ask> {
        let ask: Ask = parsed(body)?;
        ask.check()?;
        Ok(ask)
    }

    fn check(&self) -> Result<()> {
        match self {
            Ask::Servers | Ask::Watch => Ok(()),
            Ask::Pack { id } => ensure(is_id(id), "an id"),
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
    if theirs.abs_diff(ours) <= 1 {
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

fn parsed<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    if body.len() > MAX_FRAME {
        return Err(Error::TooLong);
    }
    // What serde says of it may quote it.
    serde_json::from_slice(body).map_err(|_| Error::Bad("not the words"))
}

fn of_value<T: DeserializeOwned>(value: Value) -> Result<T> {
    T::deserialize(value).map_err(|_| Error::Bad("not the words"))
}

/// Whether `value` is a word that is none of those of `T`. What is no word at
/// all is not of a newer version, and is refused when it is read.
fn unknown<'a, T: Deserialize<'a>>(value: Option<&'a Value>) -> bool {
    value.is_some_and(|value| value.is_string() && T::deserialize(value).is_err())
}

/// As `unknown`, for the `from` of a file or a modpack.
fn unknown_source(holder: &Value) -> bool {
    let at = holder.get("from").and_then(|from| from.get("at"));
    at.and_then(Value::as_str)
        .is_some_and(|at| !SOURCES.contains(&at))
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

/// Whether a text can be shown as it is.
fn is_shown(text: &str) -> bool {
    text.chars().count() <= MAX_NAME && !text.chars().any(char::is_control)
}

/// Whether the id of a server can be part of the name of a folder.
fn is_id(id: &str) -> bool {
    is_file_name(id) && is_shown(id)
}

/// Whether a version can be part of the name of a folder and of an address.
fn is_version(version: &str) -> bool {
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

/// A SHA-512 as 128 hex digits.
mod hex {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &[u8; 64], serializer: S) -> Result<S::Ok, S::Error> {
        let mut text = String::with_capacity(128);
        for byte in bytes {
            text.push_str(&format!("{byte:02x}"));
        }
        serializer.serialize_str(&text)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 64], D::Error> {
        let text = String::deserialize(deserializer)?;
        let no = || de::Error::custom("not a SHA-512");
        if text.len() != 128 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(no());
        }
        let mut bytes = [0; 64];
        for (at, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[at * 2..at * 2 + 2], 16).map_err(|_| no())?;
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests;

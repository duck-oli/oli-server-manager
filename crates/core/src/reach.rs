//! Friends from outside: what was found about the connection of each server,
//! kept in the app's own folder, so that a folder got from someone else brings
//! no address along. `outside` asks the two services.

pub mod firewall;
mod found;
mod held;
mod outside;
mod ports;
mod says;
mod start;

use std::fmt;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub use firewall::{NotAllowed, Wall};
use found::Told;
pub use found::{Astray, Found};
pub use held::{Held, Holder, Other, held};
pub use outside::{Answer, Checked, Outside, split_domain};
pub use ports::{Port, What, bedrock_ping, gateway, ports, taken};
pub use says::ServerSays;
pub use start::{Lookout, News, Started};

use crate::paths::{Paths, is_file_name};
use crate::store::{Store, read_up_to, write_json};
use crate::{Error, Result};

/// The folder of the records, below `state`.
const FOLDER: &str = "connection";
/// Beside the records, below `state`: what the starts of servers have told the
/// user of, for all servers together.
const TOLD: &str = "connection-told.json";
/// The largest record that is read.
const MAX_RECORD: u64 = 1 << 20;

/// What a port is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Proto {
    Tcp,
    Udp,
}

/// A port the user added to those to open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnPort {
    pub name: String,
    pub number: u16,
    pub proto: Proto,
}

/// What tells one port from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PortKey {
    pub number: u16,
    pub proto: Proto,
}

/// What is kept for one server. The domain and the addresses are private: the
/// `Debug` text leaves them out, and nothing else writes them anywhere.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    /// The user's own domain or DDNS name, without a port.
    pub domain: Option<String>,
    /// The port that was written with the domain.
    pub domain_port: Option<u16>,
    #[serde(deserialize_with = "of_known_protocols")]
    pub extra: Vec<OwnPort>,
    /// The ports that are not to be opened.
    #[serde(deserialize_with = "of_known_protocols")]
    pub(crate) closed: Vec<PortKey>,
    /// The ports that are to be opened although they are not on their own,
    /// as those of web maps.
    #[serde(deserialize_with = "of_known_protocols")]
    pub(crate) opened: Vec<PortKey>,
    /// The ports of the user's own that were taken out of the list: the firewall may
    /// let them in still.
    #[serde(deserialize_with = "of_known_protocols")]
    pub(crate) taken_out: Vec<PortKey>,
    pub last: Option<Checked>,
    /// The address of the home at the last look.
    pub outside: Option<Ipv4Addr>,
    /// The address of this PC at home when friends could last connect.
    pub inside: Option<Ipv4Addr>,
    /// How many checks in a row found the server not reachable.
    pub fails: u8,
    /// The port the last check asked about.
    pub asked_port: Option<u16>,
    /// Where the last check found the domain to lead, if not home.
    pub astray: Option<Astray>,
    /// This PC itself kept friends out while the last check asked.
    pub shut_here: bool,
    /// When the address of the home was seen not to be the one friends were
    /// last told any more: the look at a start of the server notes it, and a
    /// check that learns the address takes it back.
    pub moved: Option<SystemTime>,
    /// What the app found by itself since the user's last check. All the rest here is as if
    /// it never had.
    pub itself: Option<Itself>,
}

/// What the app found by itself: each means the same as in [`Kept`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Itself {
    pub(crate) checked: Checked,
    pub(crate) port: u16,
    pub(crate) outside: Option<Ipv4Addr>,
    pub(crate) inside: Option<Ipv4Addr>,
    pub(crate) astray: Option<Astray>,
    /// The domain was seen to lead to the home, by this check or one before.
    pub(crate) leads_here: bool,
    /// By this one.
    pub(crate) seen_now: bool,
    pub(crate) shut_here: bool,
}

impl Kept {
    /// Turns a port on or off, the one way to: it is in one of the two lists
    /// then, and in no other.
    pub fn set_open(&mut self, key: PortKey, open: bool) {
        self.closed.retain(|other| *other != key);
        self.opened.retain(|other| *other != key);
        let list = if open {
            &mut self.opened
        } else {
            &mut self.closed
        };
        list.push(key);
    }

    /// The ports the user turned off.
    pub fn closed(&self) -> &[PortKey] {
        &self.closed
    }

    /// The ports the user turned on.
    pub fn opened(&self) -> &[PortKey] {
        &self.opened
    }

    /// The ports of their own that the user took out of the list.
    pub fn taken_out(&self) -> &[PortKey] {
        &self.taken_out
    }
}

impl fmt::Debug for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kept")
            .field("domain", &self.domain.is_some())
            .field("domain_port", &self.domain_port)
            .field("extra", &self.extra.len())
            .field("closed", &self.closed)
            .field("opened", &self.opened)
            .field("taken_out", &self.taken_out)
            .field("last", &self.last)
            .field("outside", &self.outside.is_some())
            .field("inside", &self.inside.is_some())
            .field("fails", &self.fails)
            .field("asked_port", &self.asked_port)
            .field("astray", &self.astray)
            .field("shut_here", &self.shut_here)
            .field("moved", &self.moved)
            .field("itself", &self.itself.as_ref().map(|one| &one.checked))
            .finish()
    }
}

/// The entries of a list, without those of a protocol that only a newer version
/// knows: the rest of the record is still good.
fn of_known_protocols<'de, D, T>(entries: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let known = |entry: &Value| match entry.get("proto") {
        Some(name @ Value::String(_)) => Proto::deserialize(name).is_ok(),
        _ => true,
    };
    Vec::<Value>::deserialize(entries)?
        .into_iter()
        .filter(known)
        .map(|entry| serde_json::from_value(entry).map_err(D::Error::custom))
        .collect()
}

/// The records of all servers, `state\connection\<id>.json`.
pub struct Reach {
    dir: PathBuf,
    told: PathBuf,
    /// Held from reading a record to writing it, so that no change is lost.
    changing: Mutex<()>,
}

impl Reach {
    pub fn open(paths: &Paths) -> Arc<Reach> {
        Arc::new(Reach {
            dir: paths.state.join(FOLDER),
            told: paths.state.join(TOLD),
            changing: Mutex::new(()),
        })
    }

    /// What is kept for the server: nothing, if it cannot be read now.
    pub fn get(&self, id: &str) -> Kept {
        let _changing = self.lock();
        self.load(id).unwrap_or_default()
    }

    /// As [`get`](Reach::get), for whoever has to know that it cannot be read.
    pub fn read(&self, id: &str) -> Result<Kept> {
        let _changing = self.lock();
        self.load(id)
    }

    /// Changes the record of the server and gives what it is then. `change` must
    /// not ask this for anything: it would wait for itself. A server that is not
    /// in the list of `store` any more gets no record, and `UnknownServer` is the
    /// answer, which whoever comes late can let go.
    ///
    /// The lock of this is taken before that of the list, never the other way
    /// round: the list removes a record under its own lock and takes none of
    /// this.
    pub fn change(&self, store: &Store, id: &str, change: impl FnOnce(&mut Kept)) -> Result<Kept> {
        let _changing = self.lock();
        let before = self.load(id)?;
        let mut kept = before.clone();
        change(&mut kept);
        // It cannot leave the list between the look and the writing.
        let written = store.if_listed(id, || {
            if kept != before {
                std::fs::create_dir_all(&self.dir).map_err(|source| failed(&self.dir, source))?;
                write_json(&self.dir.join(name(id)?), &kept)?;
            }
            Ok(())
        });
        written.unwrap_or_else(|| Err(Error::UnknownServer(id.to_string())))?;
        Ok(kept)
    }

    /// Changes what the starts of servers have told the user of, and gives what
    /// `change` says. If that cannot be read or written, news is at worst told
    /// once more than it should be.
    fn told<T>(&self, change: impl FnOnce(&mut Told) -> T) -> T {
        let _changing = self.lock();
        let bytes = read_up_to(&self.told, MAX_RECORD).ok();
        let before: Told = bytes.and_then(|bytes| object(&bytes)).unwrap_or_default();
        let mut told = before.clone();
        let said = change(&mut told);
        if told != before {
            let folder = self.told.parent().map_or(Ok(()), std::fs::create_dir_all);
            let written = folder.is_ok() && write_json(&self.told, &told).is_ok();
            if !written {
                tracing::warn!("cannot keep what was told of an address");
            }
        }
        said
    }

    /// Removes what is kept for the server, if anything.
    pub fn forget(&self, id: &str) -> Result<()> {
        let _changing = self.lock();
        remove(&self.dir, id)
    }

    /// The record as it is. One that cannot be understood is put aside, and
    /// nothing is kept then. One that cannot be read is an error, so that the
    /// next change is not written over it.
    fn load(&self, id: &str) -> Result<Kept> {
        let file = self.dir.join(name(id)?);
        let bytes = match read_up_to(&file, MAX_RECORD) {
            Ok(bytes) => Some(bytes),
            Err(source) if source.kind() == ErrorKind::NotFound => return Ok(Kept::default()),
            Err(source) if source.kind() == ErrorKind::FileTooLarge => None,
            Err(source) => return Err(failed(&file, source)),
        };
        if let Some(kept) = bytes.and_then(|bytes| object(&bytes)) {
            return Ok(kept);
        }
        std::fs::rename(&file, aside(&file)).map_err(|source| failed(&file, source))?;
        // Not what the reader says: it can quote what is private.
        tracing::warn!(
            server = id,
            "the record of a connection cannot be read and is put aside"
        );
        Ok(Kept::default())
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        // Nothing is behind it that a panic could have left half done.
        self.changing.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a JSON object says. Serde alone would also take a list, by the order of
/// the fields.
fn object<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    let object = serde_json::from_slice(bytes).ok()?;
    serde_json::from_value(serde_json::Value::Object(object)).ok()
}

/// Takes what is kept along with a server that leaves the list. A record that
/// stays is only logged: the server is gone from the list by then.
pub(crate) fn forget_reach(state: &Path, id: &str) {
    if let Err(Error::Io { source, .. }) = remove(&state.join(FOLDER), id) {
        tracing::warn!(server = id, kind = %source.kind(), "the record of a connection stays");
    }
}

/// Removes the record of the server and the one that was put aside.
fn remove(dir: &Path, id: &str) -> Result<()> {
    let file = dir.join(name(id)?);
    // In this order: a record can be put aside at any moment, not the other way
    // round.
    for file in [file.clone(), aside(&file)] {
        match std::fs::remove_file(&file) {
            Err(source) if source.kind() != ErrorKind::NotFound => {
                return Err(failed(&file, source));
            }
            _ => {}
        }
    }
    Ok(())
}

fn name(id: &str) -> Result<String> {
    // The id of an added folder is whatever its `server.json` says.
    if !is_file_name(id) {
        return Err(Error::BadName(id.to_string()));
    }
    Ok(format!("{id}.json"))
}

/// Where a record goes that cannot be understood.
fn aside(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".broken");
    PathBuf::from(name)
}

fn failed(path: &Path, source: std::io::Error) -> Error {
    match source.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        _ => Error::Io {
            path: path.to_path_buf(),
            source,
        },
    }
}

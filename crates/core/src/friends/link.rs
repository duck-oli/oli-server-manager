//! The link of this PC, in `state\friends.json`: the key and the secret of it, the
//! address each friend comes to the servers from, and who came without being on a
//! server's whitelist. With `state\friends\` that is all there is of friends. The
//! file is this user's alone, as whoever reads it can pass for this PC.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::io::{ErrorKind, Write};
use std::net::Ipv4Addr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcsm_link::Secret;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Friends;
use crate::files::handles::failed;
use crate::people::Account;
use crate::rights::keep_closed;
use crate::store::{persist, read_up_to, stage};
use crate::{Error, Result};

/// Longer than the record gets with all that is kept in it.
const MOST: u64 = 8 << 20;
const SCHEMA: u32 = 1;
/// As many as the connection keeps.
const MAX_ADDRESSES: usize = 4096;
/// How many of those who came wait for one server.
const MAX_ASKED: usize = 20;
/// How long they wait.
const WAITS: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The same that is said again sooner than this writes nothing.
const AGAIN: u64 = 24 * 60 * 60;
/// From which the port of the link is picked: below those that Windows gives to who
/// asks for any, and above those that programs are known by.
const PORTS: Range<u16> = 30_000..48_000;
/// How much of each kind waits to be written, at most.
const MOST_NOTED: usize = 4096;

/// Held while the record is read and written. Nothing else is waited for under
/// it but the list of the servers.
static LINKING: Mutex<()> = Mutex::new(());

fn linking() -> MutexGuard<'static, ()> {
    LINKING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Not `Debug`: it holds the key, the secret and names.
#[derive(Serialize, Deserialize)]
struct Record {
    schema: u32,
    key: [u8; 32],
    secret: [u8; 32],
    /// The UDP port that friends come to, see [`Friends::port`].
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    addresses: Vec<([u8; 32], Ipv4Addr)>,
    /// By the id of the server, the latest last.
    #[serde(default)]
    asked: BTreeMap<String, Vec<Asker>>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Asker {
    /// The number of the launcher's end.
    launcher: [u8; 32],
    name: String,
    uuid: [u8; 16],
    /// Seconds since 1970.
    at: u64,
}

impl Record {
    fn new() -> Result<Record> {
        Ok(Record {
            schema: SCHEMA,
            key: by_chance()?,
            secret: by_chance()?,
            port: None,
            addresses: Vec::new(),
            asked: BTreeMap::new(),
        })
    }

    fn keys(&self) -> Keys {
        Keys {
            key: self.key,
            secret: Secret::new(self.secret),
        }
    }

    /// Drops those who have waited long enough. Each of these says whether it
    /// changed anything.
    fn sweep(&mut self, now: SystemTime) -> bool {
        let oldest = seconds(now).saturating_sub(WAITS.as_secs());
        self.drop_askers(|_, one| one.at < oldest)
    }

    fn drop_askers(&mut self, gone: impl Fn(&str, &Asker) -> bool) -> bool {
        let mut dropped = false;
        for (server, askers) in &mut self.asked {
            let before = askers.len();
            askers.retain(|one| !gone(server, one));
            dropped |= askers.len() != before;
        }
        self.asked.retain(|_, askers| !askers.is_empty());
        dropped
    }

    fn address(&mut self, friend: [u8; 32], address: Ipv4Addr) -> bool {
        let kept = &mut self.addresses;
        match kept.iter().position(|(other, _)| *other == friend) {
            Some(at) if kept[at].1 == address => false,
            Some(at) => {
                kept[at].1 = address;
                true
            }
            None if kept.len() >= MAX_ADDRESSES => false,
            None => {
                kept.push((friend, address));
                true
            }
        }
    }

    fn came(&mut self, server: &str, launcher: [u8; 32], who: &Account, now: SystemTime) -> bool {
        let askers = self.asked.entry(server.to_string()).or_default();
        let (uuid, at) = (who.uuid.into_bytes(), seconds(now));
        if askers.iter().any(|one| {
            (one.launcher, &one.name, one.uuid) == (launcher, &who.name, uuid)
                && at.saturating_sub(one.at) < AGAIN
        }) {
            return false;
        }
        // One launcher waits once, and so does one player.
        askers.retain(|one| one.launcher != launcher && !same_name(&one.name, &who.name));
        askers.push(Asker {
            launcher,
            name: who.name.clone(),
            uuid,
            at,
        });
        askers.drain(..askers.len().saturating_sub(MAX_ASKED));
        true
    }

    /// The launcher says that it is `name`: what it came as before is dropped, on
    /// every server.
    fn says(&mut self, launcher: [u8; 32], name: &str) -> bool {
        self.drop_askers(|_, one| one.launcher == launcher && !same_name(&one.name, name))
    }

    fn answered(&mut self, server: &str, names: &[String]) -> bool {
        self.drop_askers(|of, one| {
            of == server && names.iter().any(|name| same_name(name, &one.name))
        })
    }
}

fn by_chance() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| Error::Io {
        path: PathBuf::new(),
        source: std::io::Error::other("Windows gave nothing by chance"),
    })?;
    Ok(bytes)
}

fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |at| at.as_secs())
}

fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The record that is there, closed to others before it is read. What cannot be
/// read says nothing of what was in it.
fn read(file: &Path) -> Result<Option<Record>> {
    keep_closed(file)?;
    let bytes = match read_up_to(file, MOST) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(file, error)),
    };
    let record = serde_json::from_slice::<Record>(&bytes);
    let record = record.ok().filter(|record| record.schema == SCHEMA);
    record.map(Some).ok_or_else(|| Error::Json {
        path: file.to_path_buf(),
        source: serde_json::Error::io(ErrorKind::InvalidData.into()),
    })
}

/// Writes it into a file that is closed to others before anything is in it, which
/// then takes the place of the one before.
fn write(file: &Path, record: &Record) -> Result<()> {
    let bytes = serde_json::to_vec(record).map_err(|_| Error::Json {
        path: file.to_path_buf(),
        source: serde_json::Error::io(ErrorKind::InvalidData.into()),
    })?;
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder).map_err(|error| failed(folder, error))?;
    }
    let mut temp = stage(file, &[])?;
    keep_closed(temp.path())?;
    let written = temp.as_file_mut().write_all(&bytes);
    written
        .and_then(|()| temp.as_file().sync_all())
        .and_then(|()| persist(temp, file))
        .map_err(|error| failed(file, error))
}

/// One who was taken off the list of those who came to a server, to be put back
/// there.
#[derive(Clone, PartialEq, Eq)]
pub struct Waited {
    server: String,
    asker: Asker,
}

/// It holds a name.
impl fmt::Debug for Waited {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Waited(..)")
    }
}

/// What the link of this PC is made of.
#[derive(Clone, Copy)]
pub struct Keys {
    /// What this PC proves with that it is the one in the link. It stays.
    pub key: [u8; 32],
    /// What a friend shows to be let in. Another with each new link.
    pub secret: Secret,
}

/// Neither may get into a log.
impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Keys(..)")
    }
}

/// One who came to a server and is not on its whitelist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub name: String,
    /// The number of the account, as their launcher claims it. Anybody with the
    /// link can claim any: it is never what is put on a list. To add one, the
    /// number is looked up by the name, as the page of the players does.
    pub claimed: Uuid,
    pub at: SystemTime,
}

/// What was found of friends and is to be written down together. Of what takes
/// each other's place only the last is kept, and only so much of each kind.
#[derive(Default)]
pub struct Noted {
    addresses: HashMap<[u8; 32], Ipv4Addr>,
    says: HashMap<[u8; 32], String>,
    came: HashMap<(String, [u8; 32]), (Account, SystemTime)>,
    /// The server and the name.
    answered: HashSet<(String, String)>,
}

/// Puts it in, unless the map is full and has nothing under this key.
fn put<K: Eq + Hash, V>(map: &mut HashMap<K, V>, key: K, value: V) {
    if map.len() < MOST_NOTED || map.contains_key(&key) {
        map.insert(key, value);
    }
}

impl Noted {
    /// How much waits.
    pub fn len(&self) -> usize {
        self.addresses.len() + self.says.len() + self.came.len() + self.answered.len()
    }

    /// Takes back `older`, which could not be written: what was noted since wins,
    /// and has its room first.
    pub fn keep(&mut self, older: Noted) {
        for (friend, address) in older.addresses {
            if !self.addresses.contains_key(&friend) {
                put(&mut self.addresses, friend, address);
            }
        }
        for ((server, launcher), (who, at)) in older.came {
            let key = (server, launcher);
            let says_other = self.says.get(&launcher);
            let since = self.came.contains_key(&key)
                || says_other.is_some_and(|name| !same_name(name, &who.name))
                || self.has_answered(&key.0, &who.name);
            if !since {
                put(&mut self.came, key, (who, at));
            }
        }
        for (launcher, name) in older.says {
            if !self.says.contains_key(&launcher) {
                put(&mut self.says, launcher, name);
            }
        }
        for (server, name) in older.answered {
            let again = self
                .came
                .iter()
                .any(|((of, _), (who, _))| *of == server && same_name(&who.name, &name));
            if !again && self.answered.len() < MOST_NOTED {
                self.answered.insert((server, name));
            }
        }
    }

    /// Drops what waits of a server that is removed.
    pub fn forget(&mut self, server: &str) {
        self.came.retain(|(of, _), _| of != server);
        self.answered.retain(|(of, _)| of != server);
    }

    fn has_answered(&self, server: &str, name: &str) -> bool {
        let mut answered = self.answered.iter();
        answered.any(|(of, answered)| of == server && same_name(answered, name))
    }

    pub fn is_empty(&self) -> bool {
        self.addresses.is_empty()
            && self.says.is_empty()
            && self.came.is_empty()
            && self.answered.is_empty()
    }

    pub fn address(&mut self, friend: [u8; 32], address: Ipv4Addr) {
        put(&mut self.addresses, friend, address);
    }

    /// The launcher says that it is `name`, see [`Friends::says`].
    pub fn says(&mut self, launcher: [u8; 32], name: &str) {
        self.came
            .retain(|(_, of), (who, _)| *of != launcher || same_name(&who.name, name));
        put(&mut self.says, launcher, name.to_string());
    }

    /// See [`Friends::came`].
    pub fn came(&mut self, server: &str, launcher: [u8; 32], who: &Account, at: SystemTime) {
        self.answered
            .retain(|(of, name)| of != server || !same_name(name, &who.name));
        let key = (server.to_string(), launcher);
        put(&mut self.came, key, (who.clone(), at));
    }

    /// See [`Friends::answered`].
    pub fn answered(&mut self, server: &str, name: &str) {
        self.came
            .retain(|(of, _), (who, _)| of != server || !same_name(&who.name, name));
        if self.answered.len() < MOST_NOTED {
            self.answered.insert((server.to_string(), name.to_string()));
        }
    }
}

impl Friends {
    /// The link, if there was ever one.
    pub fn keys(&self) -> Result<Option<Keys>> {
        let _linking = linking();
        Ok(read(&self.link_file())?.map(|record| record.keys()))
    }

    /// The link, which is made now if there was none.
    pub fn invite(&self) -> Result<Keys> {
        let _linking = linking();
        let file = self.link_file();
        if let Some(record) = read(&file)? {
            return Ok(record.keys());
        }
        let record = Record::new()?;
        write(&file, &record)?;
        Ok(record.keys())
    }

    /// The link with a new secret, saved before it is given out.
    pub fn renew(&self) -> Result<Keys> {
        let _linking = linking();
        let file = self.link_file();
        let record = match read(&file)? {
            Some(mut record) => {
                record.secret = by_chance()?;
                record.sweep(SystemTime::now());
                record
            }
            None => Record::new()?,
        };
        write(&file, &record)?;
        Ok(record.keys())
    }

    /// The UDP port of this PC that friends come to. It stays, as a router can be told
    /// to let it through. `None` before there was a link, and where `or_new` is not
    /// said also until one was picked.
    pub fn port(&self, or_new: bool) -> Result<Option<u16>> {
        let _linking = linking();
        let file = self.link_file();
        let Some(mut record) = read(&file)? else {
            return Ok(None);
        };
        if record.port.is_none() && or_new {
            let [one, other, ..] = by_chance()?;
            let many = u16::from_be_bytes([one, other]) % (PORTS.end - PORTS.start);
            record.port = Some(PORTS.start + many);
            write(&file, &record)?;
        }
        Ok(record.port)
    }

    /// The address of each friend, as they were kept.
    pub fn addresses(&self) -> Result<HashMap<[u8; 32], Ipv4Addr>> {
        let _linking = linking();
        let record = read(&self.link_file())?;
        Ok(record.map_or_else(HashMap::new, |record| {
            record.addresses.into_iter().collect()
        }))
    }

    /// Drops from the file what has waited too long. Whatever else is written
    /// does so too.
    pub fn tidy(&self, now: SystemTime) -> Result<()> {
        self.note(now, |_| false)
    }

    /// Writes down at once what was found together.
    ///
    /// Nothing is noted of a server that is not `listed` by then.
    pub fn write_down(
        &self,
        noted: &Noted,
        now: SystemTime,
        listed: impl Fn(&str) -> bool,
    ) -> Result<()> {
        self.note(now, |record| {
            let mut changed = false;
            for (launcher, name) in &noted.says {
                changed |= record.says(*launcher, name);
            }
            let mut came: Vec<_> = noted.came.iter().collect();
            // In the order they came, the latest last.
            came.sort_by_key(|&((_, launcher), &(_, at))| (at, *launcher));
            for ((server, launcher), (who, at)) in came {
                changed |= listed(server) && record.came(server, *launcher, who, *at);
            }
            for (server, name) in &noted.answered {
                changed |= record.answered(server, std::slice::from_ref(name));
            }
            for (friend, address) in &noted.addresses {
                changed |= record.address(*friend, *address);
            }
            changed
        })
    }

    pub fn keep_address(&self, friend: [u8; 32], address: Ipv4Addr) -> Result<()> {
        self.note(SystemTime::now(), |record| record.address(friend, address))
    }

    /// Those who came to `server` and were not on its whitelist, the latest first.
    pub fn asked(&self, server: &str, now: SystemTime) -> Result<Vec<Asked>> {
        let _linking = linking();
        let Some(mut record) = read(&self.link_file())? else {
            return Ok(Vec::new());
        };
        record.sweep(now);
        let askers = record.asked.remove(server).unwrap_or_default();
        let asked = askers.into_iter().rev().map(|one| Asked {
            name: one.name,
            claimed: Uuid::from_bytes(one.uuid),
            at: UNIX_EPOCH + Duration::from_secs(one.at),
        });
        Ok(asked.collect())
    }

    /// `who` came to `server` on the launcher `launcher` and is not on its
    /// whitelist.
    pub fn came(
        &self,
        server: &str,
        launcher: [u8; 32],
        who: &Account,
        now: SystemTime,
    ) -> Result<()> {
        self.note(now, |record| record.came(server, launcher, who, now))
    }

    /// The launcher says that it is `name`: what it came as before is dropped, on
    /// every server.
    pub fn says(&self, launcher: [u8; 32], name: &str) -> Result<()> {
        self.note(SystemTime::now(), |record| record.says(launcher, name))
    }

    /// Those of these names wait no longer: they were put on the list, or taken away.
    pub fn answered(&self, server: &str, names: &[String]) -> Result<()> {
        self.note(SystemTime::now(), |record| record.answered(server, names))
    }

    /// Takes `name` off the list of those who came to `server`, and gives what
    /// puts them back there. None if they are not on it.
    pub fn take_asked(&self, server: &str, name: &str) -> Result<Option<Waited>> {
        let mut gone = None;
        self.note(SystemTime::now(), |record| {
            let Some(askers) = record.asked.get_mut(server) else {
                return false;
            };
            let Some(at) = askers.iter().position(|one| same_name(&one.name, name)) else {
                return false;
            };
            gone = Some(Waited {
                server: server.to_string(),
                asker: askers.remove(at),
            });
            if askers.is_empty() {
                record.asked.remove(server);
            }
            true
        })?;
        Ok(gone)
    }

    /// Puts back one who was taken off, unless they or their launcher came again
    /// since.
    pub fn restore_asked(&self, gone: &Waited) -> Result<()> {
        self.note(SystemTime::now(), |record| {
            let askers = record.asked.entry(gone.server.clone()).or_default();
            let back = &gone.asker;
            if askers
                .iter()
                .any(|one| one.launcher == back.launcher || same_name(&one.name, &back.name))
            {
                return false;
            }
            // The latest last.
            let at = askers.partition_point(|one| one.at < back.at);
            askers.insert(at, back.clone());
            askers.drain(..askers.len().saturating_sub(MAX_ASKED));
            true
        })
    }

    /// Drops who came to a server that is removed.
    pub(crate) fn forget_asked(&self, server: &str) -> Result<()> {
        self.note(SystemTime::now(), |record| {
            record.drop_askers(|of, _| of == server)
        })
    }

    /// Changes the record where there is one: no link is made by this. `change`
    /// says whether it did anything.
    fn note(&self, now: SystemTime, change: impl FnOnce(&mut Record) -> bool) -> Result<()> {
        let _linking = linking();
        let file = self.link_file();
        if let Some(mut record) = read(&file)? {
            let swept = record.sweep(now);
            if change(&mut record) || swept {
                write(&file, &record)?;
            }
        }
        Ok(())
    }

    /// `state\friends.json`, beside the folder of the choices for each server.
    fn link_file(&self) -> PathBuf {
        self.folder.with_extension("json")
    }
}

#[cfg(test)]
mod tests;

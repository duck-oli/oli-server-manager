//! The link of this PC, in `state\friends.json`: the key and the secret of it, the
//! address each friend comes to the servers from, and who came without being on a
//! server's whitelist. With `state\friends\` that is all there is of friends. The
//! file is this user's alone, as whoever reads it can pass for this PC.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::{ErrorKind, Write};
use std::net::Ipv4Addr;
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

/// Held while the record is read and written. Nothing else is waited for under it.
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
    #[serde(default)]
    addresses: Vec<([u8; 32], Ipv4Addr)>,
    /// By the id of the server, the latest last.
    #[serde(default)]
    asked: BTreeMap<String, Vec<Asker>>,
}

#[derive(Serialize, Deserialize)]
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

    /// Drops those who have waited long enough.
    fn sweep(&mut self, now: SystemTime) {
        let oldest = seconds(now).saturating_sub(WAITS.as_secs());
        for askers in self.asked.values_mut() {
            askers.retain(|one| one.at >= oldest);
        }
        self.asked.retain(|_, askers| !askers.is_empty());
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
    /// The number of the account, as their launcher told it.
    pub uuid: Uuid,
    pub at: SystemTime,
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
                record
            }
            None => Record::new()?,
        };
        write(&file, &record)?;
        Ok(record.keys())
    }

    /// The address of each friend, as they were kept.
    pub fn addresses(&self) -> Result<HashMap<[u8; 32], Ipv4Addr>> {
        let _linking = linking();
        let record = read(&self.link_file())?;
        Ok(record.map_or_else(HashMap::new, |record| {
            record.addresses.into_iter().collect()
        }))
    }

    pub fn keep_address(&self, friend: [u8; 32], address: Ipv4Addr) -> Result<()> {
        self.note(|record| {
            let kept = &mut record.addresses;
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
        })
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
            uuid: Uuid::from_bytes(one.uuid),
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
        self.note(|record| {
            record.sweep(now);
            let askers = record.asked.entry(server.to_string()).or_default();
            // One launcher waits once, and so does one player.
            askers.retain(|one| one.launcher != launcher && !same_name(&one.name, &who.name));
            askers.push(Asker {
                launcher,
                name: who.name.clone(),
                uuid: who.uuid.into_bytes(),
                at: seconds(now),
            });
            askers.drain(..askers.len().saturating_sub(MAX_ASKED));
            true
        })
    }

    /// The launcher says that it is `name`: what it came as before is dropped, on
    /// every server.
    pub fn says(&self, launcher: [u8; 32], name: &str) -> Result<()> {
        self.drop_askers(|_, one| one.launcher == launcher && !same_name(&one.name, name))
    }

    /// Those of these names wait no longer: they were put on the list, or taken away.
    pub fn answered(&self, server: &str, names: &[String]) -> Result<()> {
        self.drop_askers(|of, one| {
            of == server && names.iter().any(|name| same_name(name, &one.name))
        })
    }

    /// Drops who came to a server that is removed.
    pub(super) fn forget_asked(&self, server: &str) -> Result<()> {
        self.drop_askers(|of, _| of == server)
    }

    fn drop_askers(&self, gone: impl Fn(&str, &Asker) -> bool) -> Result<()> {
        self.note(|record| {
            let mut dropped = false;
            for (server, askers) in &mut record.asked {
                let before = askers.len();
                askers.retain(|one| !gone(server, one));
                dropped |= askers.len() != before;
            }
            record.asked.retain(|_, askers| !askers.is_empty());
            dropped
        })
    }

    /// Changes the record where there is one: no link is made by this. `change`
    /// says whether it did anything.
    fn note(&self, change: impl FnOnce(&mut Record) -> bool) -> Result<()> {
        let _linking = linking();
        let file = self.link_file();
        if let Some(mut record) = read(&file)?
            && change(&mut record)
        {
            write(&file, &record)?;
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

//! What the friend chose, kept in `state\choices.json`: for each server what they set
//! in place of what its manager recommends, and which one they played on last.

use std::{
    collections::HashMap,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use mcsm_core::store::{read_up_to, write_atomic};
use serde::{Deserialize, Serialize};

use crate::{
    Error, Result,
    paths::Paths,
    servers::put_aside,
    shown::{Id, Own},
};

pub(crate) const FILE: &str = "choices.json";
/// The folders the friend set for games, one to a line, beside the choices: the removal
/// of the launcher reads it and leaves them, see `tools/launcher.iss`.
pub const FOLDERS: &str = "game-folders.txt";
const SHAPE: u32 = 1;
const MAX_FILE: u64 = 4 << 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choices {
    file: PathBuf,
    own: HashMap<Id, Own>,
    last: Option<Id>,
    told_tray: bool,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    last: Option<StoredId>,
    #[serde(default)]
    told_tray: bool,
    servers: Vec<StoredServer>,
}

#[derive(Serialize, Deserialize)]
struct StoredId {
    manager: String,
    server: String,
}

#[derive(Serialize, Deserialize)]
struct StoredServer {
    #[serde(flatten)]
    id: StoredId,
    #[serde(flatten)]
    own: Own,
}

impl From<&Id> for StoredId {
    fn from(id: &Id) -> StoredId {
        StoredId {
            manager: id.host.iter().map(|byte| format!("{byte:02x}")).collect(),
            server: id.server.clone(),
        }
    }
}

impl StoredId {
    fn id(self) -> Option<Id> {
        let digits = self.manager.as_bytes();
        if digits.len() != 64 || !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let mut host = [0; 32];
        for (at, byte) in host.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&self.manager[at * 2..at * 2 + 2], 16).ok()?;
        }
        Some(Id {
            host,
            server: self.server,
        })
    }
}

impl Choices {
    /// Reads them. A file that cannot be read as such is put aside, and all is again
    /// as it is recommended.
    pub fn open(paths: &Paths) -> Result<Choices> {
        let file = paths.state.join(FILE);
        let read = match read_up_to(&file, MAX_FILE) {
            Ok(bytes) => serde_json::from_slice::<Stored>(&bytes).ok(),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Choices {
                    file,
                    ..Choices::default()
                });
            }
            Err(error) if error.kind() == ErrorKind::FileTooLarge => None,
            Err(source) => return Err(mcsm_core::Error::Io { path: file, source }.into()),
        };
        let Some(stored) = read.filter(|stored| stored.version == SHAPE) else {
            tracing::warn!("what the friend chose cannot be read, and is put aside");
            put_aside(&file)?;
            return Ok(Choices {
                file,
                ..Choices::default()
            });
        };
        let own = stored.servers.into_iter();
        let choices = Choices {
            own: own
                .filter_map(|one| Some((one.id.id()?, one.own)))
                .collect(),
            last: stored.last.and_then(StoredId::id),
            told_tray: stored.told_tray,
            file,
        };
        // One that was set before there was such a list is in it from here on.
        if choices.list_folders().is_err() {
            tracing::warn!("the game folders are not listed");
        }
        Ok(choices)
    }

    pub fn of(&self, id: &Id) -> Own {
        self.own.get(id).cloned().unwrap_or_default()
    }

    pub fn set(&mut self, id: &Id, own: Own) {
        if own == Own::default() {
            self.own.remove(id);
        } else {
            self.own.insert(id.clone(), own);
        }
    }

    /// The servers the friend chose a folder of their own for.
    pub fn folders(&self) -> impl Iterator<Item = (&Id, &PathBuf)> {
        let own = self.own.iter();
        own.filter_map(|(id, own)| Some((id, own.folder.as_ref()?)))
    }

    /// Shows all servers of a manager again.
    pub fn show_all(&mut self, host: &[u8; 32]) {
        self.own.retain(|id, own| {
            if id.host == *host {
                own.hidden = false;
            }
            *own != Own::default()
        });
    }

    pub fn last(&self) -> Option<&Id> {
        self.last.as_ref()
    }

    pub fn played(&mut self, id: &Id) {
        self.last = Some(id.clone());
    }

    pub fn told_tray(&self) -> bool {
        self.told_tray
    }

    pub fn tell_tray(&mut self) {
        self.told_tray = true;
    }

    /// Writes all of them. Waits for the disk.
    pub fn save(&self) -> Result<()> {
        let mut servers: Vec<StoredServer> = self
            .own
            .iter()
            .map(|(id, own)| StoredServer {
                id: id.into(),
                own: own.clone(),
            })
            .collect();
        servers.sort_by(|a, b| (&a.id.manager, &a.id.server).cmp(&(&b.id.manager, &b.id.server)));
        let stored = Stored {
            version: SHAPE,
            last: self.last.as_ref().map(StoredId::from),
            told_tray: self.told_tray,
            servers,
        };
        let text = serde_json::to_vec(&stored).map_err(|_| Error::NotWritten)?;
        write_atomic(&self.file, &text)?;
        self.list_folders()
    }

    fn list_folders(&self) -> Result<()> {
        let mut lines = Vec::new();
        for folder in self.own.values().filter_map(|own| own.folder.as_deref()) {
            lines.push(written(folder));
            // Also where it is, if a link leads there.
            if let Ok(whole) = folder.canonicalize() {
                lines.push(written(&whole));
            }
        }
        lines.sort();
        lines.dedup();
        // With the mark by which the installer knows UTF-8.
        let mut text = String::from('\u{feff}');
        for line in lines {
            text.push_str(&line);
            text.push_str("\r\n");
        }
        let list = self.file.with_file_name(FOLDERS);
        Ok(write_atomic(&list, text.as_bytes())?)
    }
}

/// A path as the installer writes one.
fn written(path: &Path) -> String {
    let path = path.to_string_lossy();
    let path = match path.strip_prefix(r"\\?\UNC\") {
        Some(shared) => format!(r"\\{shared}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_string(),
    };
    path.trim_end_matches('\\').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcsm_link::Place;

    fn id(number: u8, server: &str) -> Id {
        Id {
            host: [number; 32],
            server: server.into(),
        }
    }

    #[test]
    fn what_was_chosen_is_there_the_next_time() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let mut choices = Choices::open(&paths).unwrap();
        let own = Own {
            memory_mb: Some(6144),
            jvm: Some("-XX:+UseZGC".into()),
            off: vec![(Place::Shader, "a.zip".into())],
            folder: Some(r"D:\games\lab".into()),
            hidden: false,
        };
        choices.set(&id(1, "lab"), own.clone());
        let hidden = Own {
            hidden: true,
            ..Own::default()
        };
        choices.set(&id(1, "oak"), hidden.clone());
        choices.set(&id(2, "oak"), hidden);
        choices.played(&id(1, "lab"));
        choices.tell_tray();
        choices.save().unwrap();
        let mut again = Choices::open(&paths).unwrap();
        assert_eq!(again, choices);
        assert_eq!(again.of(&id(1, "lab")), own);
        assert_eq!(again.last(), Some(&id(1, "lab")));

        again.show_all(&[1; 32]);
        assert!(!again.of(&id(1, "oak")).hidden);
        assert!(again.of(&id(2, "oak")).hidden, "of another manager");
        assert_eq!(again.of(&id(1, "lab")), own);
    }

    #[test]
    fn what_cannot_be_read_is_put_aside() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        std::fs::write(paths.state.join(FILE), "{").unwrap();
        let choices = Choices::open(&paths).unwrap();
        assert_eq!(choices.last(), None);
        assert!(paths.state.join("choices.broken-1.json").exists());
    }
}

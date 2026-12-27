//! The folder the Java of one start of a server keeps its files in.
//!
//! The app makes it and writes into it whose it is. Only such a folder is ever
//! removed, and only once its process has ended.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::plain_error;
use crate::files::handles::{Stamp, erase, erase_resolved, hold, id_of, is_at, is_link};
use crate::install::private;
use crate::run::Process;
use crate::store::write_json;

/// The file that says whose the folder is.
const MARK: &str = "mc-server-manager.json";
/// More than a mark ever has.
const MAX_MARK: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Owner {
    pid: u32,
    /// As Windows counts. Another process can have the number later.
    started: u64,
}

impl Owner {
    fn of(process: &Process) -> io::Result<Owner> {
        Ok(Owner {
            pid: process.pid(),
            started: process.started()?,
        })
    }

    /// Whether the process has ended, as far as that can be told.
    fn has_ended(self) -> bool {
        match Process::open(self.pid, false) {
            Ok(None) => true,
            Ok(Some(process)) => match process.started() {
                Ok(started) => started != self.started || process.has_ended(),
                Err(_) => false,
            },
            Err(_) => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mark {
    /// The app that made it.
    app: Owner,
    /// The server it is for, once that runs. The app may end before it can say so.
    /// It has to be there all the same.
    #[serde(deserialize_with = "Option::deserialize")]
    server: Option<Owner>,
}

/// Dropping it removes the folder, unless a server was started with it.
///
/// Nothing can take its place while this lives, which is as long as the server and the
/// app do. What another program of the same user does to it once the app has ended is
/// not guarded against: that one could do as much to the server itself.
pub(crate) struct StartFolder {
    path: PathBuf,
    /// Keeps it from being renamed or removed, not from being written in.
    held: Option<File>,
    /// Which one was made.
    stamp: Stamp,
    /// Keeps those above it where they are.
    _above: Vec<File>,
    is_used: AtomicBool,
}

impl StartFolder {
    /// Makes a new one in `parent`, which has to be where its path says: elsewhere it
    /// would never be cleaned. `above` holds what is to stay as it is meanwhile, and
    /// only the user may get into the new one if that `is_shared`.
    ///
    /// Between making and opening it, another program of the same user could put an empty
    /// one of this random name in its place, but could do as much to the server itself.
    pub(super) fn make(
        parent: &Path,
        mut above: Vec<File>,
        is_shared: bool,
    ) -> io::Result<StartFolder> {
        above.push(hold_in_place(parent)?);
        let path = parent.join(Uuid::new_v4().simple().to_string());
        if is_shared {
            private::make_new(&path)?;
        } else {
            std::fs::create_dir(&path)?;
        }
        // If this fails it stays: it cannot be told whether it is still that one.
        let held = hold_in_place(&path)?;
        if std::fs::read_dir(&path)?.next().is_some() {
            // Another one, since nothing was put into that yet.
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let folder = StartFolder {
            stamp: stamp_of(&held)?,
            held: Some(held),
            path,
            _above: above,
            is_used: AtomicBool::new(false),
        };
        folder.mark(None)?;
        Ok(folder)
    }

    pub(super) fn name(&self) -> &str {
        let name = self.path.file_name().and_then(|name| name.to_str());
        name.unwrap_or_default()
    }

    /// A server runs with it, so it stays.
    pub(crate) fn is_taken(&self) {
        self.is_used.store(true, Ordering::SeqCst);
    }

    /// Writes down whose it is. Takes a while if something has the file open.
    pub(crate) fn belongs_to(&self, server: &Process) {
        let noted = Owner::of(server).and_then(|server| self.mark(Some(server)));
        if let Err(error) = noted {
            // Then it goes once the app has ended, unless Java has a file open there.
            tracing::warn!(kind = %error.kind(), "cannot note whose the files of a server are");
        }
    }

    fn mark(&self, server: Option<Owner>) -> io::Result<()> {
        let app = Process::open(std::process::id(), false)?.ok_or(io::ErrorKind::NotFound)?;
        let app = Owner::of(&app)?;
        write_json(&self.path.join(MARK), &Mark { app, server }).map_err(plain_error)
    }
}

impl Drop for StartFolder {
    fn drop(&mut self) {
        if self.is_used.load(Ordering::SeqCst) {
            return;
        }
        // Another one that is there from now on is not removed.
        self.held = None;
        // One that something still holds goes once this app has ended.
        if let Err(error) = remove(&self.path, self.stamp) {
            tracing::warn!(kind = %error.kind(), "cannot remove the folder of a start");
        }
    }
}

/// Holds a folder that is no link and not reached through one.
fn hold_in_place(folder: &Path) -> io::Result<File> {
    let held = hold(folder).map_err(plain_error)?;
    if !is_at(&held, folder)? {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(held)
}

/// Removes the folders in `parent` that are ours and whose process has ended.
pub(crate) fn clean(parent: &Path) {
    let held = match hold_in_place(parent) {
        Ok(held) => held,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(kind = %error.kind(), "cannot clean what servers left");
            return;
        }
    };
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let path = entry.path();
        // Which one it is comes first: only that one is removed, whatever is there
        // by then.
        let Ok(stamp) = stamp(&path) else { continue };
        if !read_mark(&path).is_some_and(|mark| mark.server.unwrap_or(mark.app).has_ended()) {
            continue;
        }
        if let Err(error) = remove(&path, stamp) {
            tracing::warn!(kind = %error.kind(), "cannot remove what a server left");
        }
    }
    drop(held);
}

/// Which folder is at `path`. Fails if it is none or a link.
fn stamp(path: &Path) -> io::Result<Stamp> {
    stamp_of(&hold(path).map_err(plain_error)?)
}

fn stamp_of(folder: &File) -> io::Result<Stamp> {
    Ok(Stamp {
        id: id_of(folder)?,
        file: None,
    })
}

/// Removes a folder with all in it, no link being followed. If something in it is
/// open, as by a server the app could not note, all of it stays.
fn remove(path: &Path, stamp: Stamp) -> io::Result<()> {
    erase(path, stamp, false).map_err(plain_error)?;
    erase_resolved(path, stamp).map_err(plain_error)
}

fn read_mark(folder: &Path) -> Option<Mark> {
    let path = folder.join(MARK);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if is_link(&meta) || !meta.is_file() {
        return None;
    }
    let mut text = Vec::new();
    let file = File::open(path).ok()?;
    file.take(MAX_MARK + 1).read_to_end(&mut text).ok()?;
    if text.len() as u64 > MAX_MARK {
        return None;
    }
    serde_json::from_slice(&text).ok()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::install::private::tests::junction;

    fn own() -> Owner {
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        Owner::of(&process).unwrap()
    }

    /// A process that has ended. No other gets its number while this has a handle.
    fn ended() -> (Owner, Process) {
        let mut child = Command::new("cmd").args(["/C", "exit"]).spawn().unwrap();
        let process = Process::open(child.id(), false).unwrap().unwrap();
        child.wait().unwrap();
        (Owner::of(&process).unwrap(), process)
    }

    fn put(parent: &Path, name: &str, mark: &Mark) -> PathBuf {
        let folder = parent.join(name);
        std::fs::create_dir_all(folder.join("inside")).unwrap();
        std::fs::write(folder.join("inside").join("a.jfr"), "x").unwrap();
        write_json(&folder.join(MARK), mark).unwrap();
        folder
    }

    /// A folder whose path has no link and no short name in it.
    fn root() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(root.path()).unwrap();
        (root, crate::paths::simplified(path))
    }

    #[test]
    fn only_what_has_ended_is_removed() {
        let (_root, parent) = root();
        let (gone, _process) = ended();
        let reused = Owner {
            started: own().started - 1,
            ..own()
        };
        let mark = |app, server| Mark { app, server };
        let kept = [
            put(&parent, "runs", &mark(gone, Some(own()))),
            put(&parent, "starts", &mark(own(), None)),
        ];
        let removed = [
            put(&parent, "ended", &mark(own(), Some(gone))),
            put(&parent, "cut off", &mark(gone, None)),
            put(&parent, "number used again", &mark(own(), Some(reused))),
        ];
        clean(&parent);
        assert!(
            kept.iter()
                .all(|folder| folder.join("inside/a.jfr").exists())
        );
        assert!(removed.iter().all(|folder| !folder.exists()));
    }

    #[test]
    fn a_mark_has_to_be_whole() {
        let (_root, parent) = root();
        let (gone, _process) = ended();
        let good = serde_json::to_string(&Mark {
            app: gone,
            server: None,
        })
        .unwrap();
        for bad in [
            "",
            "{}",
            &good[1..],
            &good.replace("app", "application"),
            &good.replace('}', r#","more":1}"#),
            // It has to say that there is no server yet.
            &good.replace(r#","server":null"#, ""),
            // Whole up to where reading ends.
            &format!("{good:<at$}x", at = MAX_MARK as usize),
        ] {
            let folder = parent.join("a");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(MARK), bad).unwrap();
            clean(&parent);
            assert!(folder.join(MARK).exists(), "{bad}");
        }
        std::fs::write(parent.join("a").join(MARK), good).unwrap();
        clean(&parent);
        assert!(!parent.join("a").exists());
    }

    #[test]
    fn a_link_inside_is_removed_and_not_followed() {
        let (_root, parent) = root();
        let (_other, elsewhere) = root();
        let (app, _process) = ended();
        std::fs::write(elsewhere.join("precious"), "x").unwrap();
        let ours = put(&parent, "ours", &Mark { app, server: None });
        junction(&ours.join("link"), &elsewhere);
        // One that is itself a link to a folder with a mark.
        let marked = put(&elsewhere, "marked", &Mark { app, server: None });
        junction(&parent.join("linked"), &marked);
        clean(&parent);
        assert!(!ours.exists());
        assert!(elsewhere.join("precious").exists());
        assert!(marked.join("inside/a.jfr").exists());
        assert!(std::fs::symlink_metadata(parent.join("linked")).is_ok());
    }

    #[test]
    fn one_with_an_open_file_stays_whole() {
        let (_root, parent) = root();
        let (app, _process) = ended();
        let folder = put(&parent, "a", &Mark { app, server: None });
        // As Java opens what it records to.
        let open = {
            use std::os::windows::fs::OpenOptionsExt;
            let mut options = File::options();
            options.write(true).create(true).share_mode(3);
            options.open(folder.join("z.jfr")).unwrap()
        };
        clean(&parent);
        assert!(folder.join("inside/a.jfr").exists() && folder.join(MARK).exists());
        drop(open);
        clean(&parent);
        assert!(!folder.exists());
    }

    #[test]
    fn nothing_takes_the_place_of_a_folder_that_is_in_use() {
        let (_root, parent) = root();
        let folder = StartFolder::make(&parent, Vec::new(), false).unwrap();
        let path = parent.join(folder.name());
        let aside = parent.join("aside");
        assert!(std::fs::rename(&path, &aside).is_err());
        // Java does all this in it.
        std::fs::create_dir(path.join("recorder")).unwrap();
        std::fs::write(path.join("recorder/a.jfr"), "x").unwrap();
        std::fs::rename(path.join("recorder/a.jfr"), path.join("recorder/b.jfr")).unwrap();
        std::fs::remove_file(path.join("recorder/b.jfr")).unwrap();
        std::fs::remove_dir(path.join("recorder")).unwrap();
        folder.is_taken();
        assert!(std::fs::rename(&path, &aside).is_err());
        drop(folder);
        std::fs::rename(&path, &aside).unwrap();
    }

    #[test]
    fn only_the_folder_that_was_made_is_removed() {
        let (_root, parent) = root();
        let mut folder = StartFolder::make(&parent, Vec::new(), false).unwrap();
        let path = parent.join(folder.name());
        // As in the moment before it is removed.
        folder.held = None;
        std::fs::rename(&path, parent.join("aside")).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("precious"), "x").unwrap();
        drop(folder);
        assert!(path.join("precious").exists());
        assert!(parent.join("aside").join(MARK).exists());
    }

    #[test]
    fn a_start_that_fails_leaves_nothing() {
        let (_root, parent) = root();
        let folder = StartFolder::make(&parent, Vec::new(), false).unwrap();
        let path = parent.join(folder.name());
        let mark = read_mark(&path).unwrap();
        assert_eq!((mark.app, mark.server), (own(), None));
        clean(&parent);
        assert!(path.exists());
        drop(folder);
        assert!(!path.exists());

        let folder = StartFolder::make(&parent, Vec::new(), false).unwrap();
        let path = parent.join(folder.name());
        folder.is_taken();
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        folder.belongs_to(&process);
        assert_eq!(read_mark(&path).unwrap().server, Some(own()));
        drop(folder);
        assert!(path.exists());
    }
}

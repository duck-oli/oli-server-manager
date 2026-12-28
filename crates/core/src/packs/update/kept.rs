//! The files of the user's own that an update of a modpack takes the place
//! of: where they are set aside, how they become the kept ones, and how the
//! user lets go of them.

use super::*;

/// Where the files of the user's own are kept that a pack took the place of,
/// among what is noted of the contents of a server.
pub(super) const MINE: &str = "mine";

/// Where they are put together until the pack has come.
pub(super) const MINE_NEXT: &str = "mine-next";

/// The files of the user's own that updates of the modpack took the place of,
/// by their places in `state\content\<id>\mine`, sorted.
pub fn kept_settings(ctx: &CoreCtx, id: &str) -> Vec<String> {
    let Some(mine) = side_dir(&ctx.paths.state, id, MINE) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut left = vec![(mine, String::new())];
    while let Some((folder, at)) = left.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            match kind.is_dir() {
                true => left.push((entry.path(), format!("{at}{name}/"))),
                false => found.push(format!("{at}{name}")),
            }
        }
    }
    found.sort();
    found
}

/// Sends the kept files of the user's own to the Recycle Bin, once the user
/// has looked at them.
pub fn forget_kept_settings(ctx: &CoreCtx, id: &str) -> Result<()> {
    forget_kept_with(&ctx.paths.state, id, &|folder| {
        trash::delete(folder).map_err(|error| io::Error::other(error.to_string()))
    })
}

pub(super) fn forget_kept_with(
    state: &Path,
    id: &str,
    recycle: &dyn Fn(&Path) -> io::Result<()>,
) -> Result<()> {
    let Some(mine) = side_dir(state, id, MINE) else {
        return Ok(());
    };
    match std::fs::symlink_metadata(&mine) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(&mine, error)),
        Ok(_) => {}
    }
    recycle(&mine).map_err(|error| Error::Trash {
        path: mine.clone(),
        reason: error.kind().to_string(),
    })
}

/// A folder beside what is noted of the contents of the server `id`.
pub(super) fn side_dir(state: &Path, id: &str, name: &str) -> Option<PathBuf> {
    is_file_name(id).then(|| state.join("content").join(id).join(name))
}

/// Makes the files that were set aside for an update the kept ones, now that
/// the pack has come: each goes under the name it was given. Done again it
/// does the rest.
pub(crate) fn keep_mine(state: &Path, id: &str, kept: &[String]) -> Result<()> {
    let (Some(mine), Some(next)) = (side_dir(state, id, MINE), side_dir(state, id, MINE_NEXT))
    else {
        return Ok(());
    };
    for name in kept {
        let (from, to) = (path_of(&next, name), path_of(&mine, name));
        if std::fs::symlink_metadata(&from).is_err() {
            // It is there already, from a try that broke off.
            continue;
        }
        let folder = to.parent().unwrap_or(&mine);
        std::fs::create_dir_all(folder).map_err(|error| unwritten(folder, error))?;
        std::fs::rename(&from, &to).map_err(|error| unwritten(&to, error))?;
    }
    unkeep(state, id);
    Ok(())
}

/// Removes what was set aside for an update that did not come: the files of
/// the user are where they were.
pub(crate) fn unkeep(state: &Path, id: &str) {
    if let Some(next) = side_dir(state, id, MINE_NEXT)
        && let Err(error) = std::fs::remove_dir_all(&next)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(server = id, kind = %error.kind(), "what was set aside for a modpack stays");
    }
}

/// The files of the user's own that are set aside for an update.
pub(super) struct Mine {
    pub(super) mine: PathBuf,
    pub(super) next: PathBuf,
    /// As they are named there.
    pub(super) kept: Vec<String>,
}

impl Mine {
    pub(super) fn new(state: &Path, id: &str) -> Result<Mine> {
        let dirs = side_dir(state, id, MINE).zip(side_dir(state, id, MINE_NEXT));
        let (mine, next) = dirs.ok_or_else(|| Error::BadName(id.to_string()))?;
        Ok(Mine {
            mine,
            next,
            kept: Vec::new(),
        })
    }

    /// Copies the file at `at` of the server folder `root` to where it is
    /// set aside, under a name that no kept file has.
    pub(super) fn keep(&mut self, root: &Path, at: &str) -> Result<()> {
        let from = path_of(root, at);
        let sha512 = sha512_of(&from).map_err(|error| failed(&from, error))?;
        let is_taken = |name: &String| {
            let is_kept = self.kept.iter().any(|kept| kept.eq_ignore_ascii_case(name));
            is_kept || std::fs::symlink_metadata(path_of(&self.mine, name)).is_ok()
        };
        // The number goes before the ending of the name, as with a world.
        let name_from = at.rfind('/').map_or(0, |slash| slash + 1);
        let dot = at[name_from..].rfind('.').filter(|dot| *dot > 0);
        let (stem, ending) = at.split_at(dot.map_or(at.len(), |dot| name_from + dot));
        let mut name = at.to_string();
        let mut nth = 2;
        while is_taken(&name) {
            name = format!("{stem} ({nth}){ending}");
            nth += 1;
        }
        copy_checked(&from, &path_of(&self.next, &name), &sha512)?;
        self.kept.push(name);
        Ok(())
    }
}

/// Copies a file that is no link to `to`, where nothing is, and reads the copy
/// once more: it has this hash, and is on the disk, when this returns.
pub(super) fn copy_checked(from: &Path, to: &Path, sha512: &Sha512) -> Result<()> {
    let unread = |error| failed(from, error);
    let unmade = |error| unwritten(to, error);
    let mut source = open_plain(from).map_err(unread)?;
    let found = source.metadata().map_err(unread)?;
    if !found.is_file() || is_link(&found) {
        return Err(Error::Link {
            name: crate::exchange::name_of(from),
        });
    }
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder).map_err(|error| unwritten(folder, error))?;
    }
    let mut copy = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(unmade)?;
    io::copy(&mut source, &mut copy).map_err(unmade)?;
    copy.sync_all().map_err(unmade)?;
    drop(copy);
    match sha512_of(to) {
        Ok(found) if found == *sha512 => Ok(()),
        Ok(_) => Err(Error::HashMismatch {
            file: crate::exchange::name_of(from),
        }),
        Err(error) => Err(failed(to, error)),
    }
}

/// The SHA-512 of the file at `file`.
pub(super) fn sha512_of(file: &Path) -> io::Result<Sha512> {
    let mut source = open_plain(file)?;
    let mut digest = sha2::Sha512::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match io::Read::read(&mut source, &mut buffer) {
            Ok(0) => return Ok(Sha512(digest.finalize().into())),
            Ok(read) => digest.update(&buffer[..read]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_set_aside_is_kept_under_a_name_of_its_own_and_goes_to_the_recycle_bin() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = (dir.path().join("state"), dir.path().join("server"));
        let side = state.join("content/a");
        std::fs::create_dir_all(root.join("config")).unwrap();
        let write = |text: &str| std::fs::write(root.join("config/a.toml"), text).unwrap();

        // Two updates, each of which takes the place of the same file.
        for text in ["mine", "mine too"] {
            write(text);
            let mut mine = Mine::new(&state, "a").unwrap();
            mine.keep(&root, "config/a.toml").unwrap();
            // Until the pack has come nothing is kept.
            assert!(!side.join(MINE).join(&mine.kept[0]).exists());
            keep_mine(&state, "a", &mine.kept).unwrap();
            // Done again, as after a break, it changes nothing.
            keep_mine(&state, "a", &mine.kept).unwrap();
        }
        assert!(!side.join(MINE_NEXT).exists());
        let read = |name: &str| std::fs::read_to_string(side.join(MINE).join(name)).unwrap();
        assert_eq!(read("config/a.toml"), "mine");
        assert_eq!(read("config/a (2).toml"), "mine too");

        // An update that did not come leaves nothing.
        let mut mine = Mine::new(&state, "a").unwrap();
        mine.keep(&root, "config/a.toml").unwrap();
        assert_eq!(mine.kept, ["config/a (3).toml"]);
        unkeep(&state, "a");
        assert!(!side.join(MINE_NEXT).exists());
        assert!(!side.join(MINE).join("config/a (3).toml").exists());

        // The Recycle Bin gets the folder, and what it refuses stays.
        let asked = std::cell::RefCell::new(Vec::new());
        let refuses = |folder: &Path| {
            asked.borrow_mut().push(folder.to_path_buf());
            Err(io::ErrorKind::PermissionDenied.into())
        };
        let refused = forget_kept_with(&state, "a", &refuses);
        assert!(matches!(refused, Err(Error::Trash { .. })), "{refused:?}");
        assert_eq!(*asked.borrow(), [side.join(MINE)]);
        forget_kept_with(&state, "b", &refuses).unwrap();
        assert_eq!(asked.borrow().len(), 1);
    }
}

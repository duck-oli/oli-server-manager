//! The files of the user's own that an update of a modpack takes the place
//! of: where they are set aside, how they become the kept ones, and how the
//! user lets go of them.

use serde::{Deserialize, Serialize};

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
    files_below(&mine)
}

/// Every file below `folder`, by its place there, sorted. No link is
/// followed, and none is named. Nothing of a folder that is a link itself.
fn files_below(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if !matches!(plain_dir(folder), Ok(true)) {
        return found;
    }
    let mut left = vec![(folder.to_path_buf(), String::new())];
    while let Some((folder, at)) = left.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if is_link(&meta) {
                continue;
            }
            match meta.is_dir() {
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

/// A file of the user's own that is set aside: the name it has there, and what
/// it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Kept {
    pub(crate) name: String,
    pub(crate) sha512: Sha512,
}

/// The folder in a server's own in which its kept files are put when it is
/// taken off the list.
pub const WITH_SERVER: &str = "kept-files";

/// Puts the kept files of the user's own into the folder of the server, in
/// [`WITH_SERVER`] there, before the server is taken off the list or goes to
/// the Recycle Bin: they stay with it, or go with it. Nothing that is there is
/// overwritten. Where that cannot be done, or the folder is not there, they
/// stay where they are, and are never removed with what is noted of the
/// server.
pub fn kept_go_with_server(ctx: &CoreCtx, id: &str) {
    let state = &ctx.paths.state;
    // What an update set aside and nobody settled is the user's too.
    adopt_left(state, id);
    let (Some(mine), Some(dir)) = (side_dir(state, id, MINE), ctx.store.dir(id)) else {
        return;
    };
    let with = dir.join(WITH_SERVER);
    let is_ready = matches!(plain_dir(&mine), Ok(true))
        && matches!(plain_dir(&dir), Ok(true))
        && plain_dir(&with).is_ok();
    if !is_ready {
        return;
    }
    let mut all = true;
    for name in files_below(&mine) {
        if let Err(error) = hand_over(&mine, &with, &name) {
            tracing::warn!(
                server = id,
                kind = error.kind(),
                "a kept file stays with the app"
            );
            all = false;
        }
    }
    if all {
        remove_empty(&mine);
    }
}

/// Copies the kept file `name` of `mine` into `with`, under a name that
/// nothing has there, and removes it where it was once the copy is read
/// back.
fn hand_over(mine: &Path, with: &Path, name: &str) -> Result<()> {
    plain_below(mine, name)?;
    let from = path_of(mine, name);
    let sha512 = sha512_of(&from).map_err(|error| failed(&from, error))?;
    let mut nth = 1;
    loop {
        let to = numbered(name, nth);
        plain_below(with, &to)?;
        let to = path_of(with, &to);
        if std::fs::symlink_metadata(&to).is_ok() {
            nth += 1;
            continue;
        }
        match copy_checked(&from, &to, &sha512) {
            // Someone put one there just now.
            Err(Error::Io { source, .. }) if source.kind() == ErrorKind::AlreadyExists => nth += 1,
            Err(error) => return Err(error),
            Ok(()) => break,
        }
    }
    std::fs::remove_file(&from).map_err(|error| failed(&from, error))
}

/// The name `at` as the `nth` of its kind: the number goes before the ending
/// of the name, as with a world. The first is the name itself.
fn numbered(at: &str, nth: u32) -> String {
    if nth < 2 {
        return at.to_string();
    }
    let name_from = at.rfind('/').map_or(0, |slash| slash + 1);
    let dot = at[name_from..].rfind('.').filter(|dot| *dot > 0);
    let (stem, ending) = at.split_at(dot.map_or(at.len(), |dot| name_from + dot));
    format!("{stem} ({nth}){ending}")
}

/// Whether `folder` is there: a folder and no link. Fails for what is there
/// and is something else, or cannot be looked at.
fn plain_dir(folder: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(folder, error)),
        Ok(found) if found.is_dir() && !is_link(&found) => Ok(true),
        Ok(_) => Err(Error::Link {
            name: crate::exchange::name_of(folder),
        }),
    }
}

/// Fails unless `name` is a place below `base` that leads nowhere else: names
/// with `/` between them, and no folder on the way, `base` among them, that
/// is a link.
fn plain_below(base: &Path, name: &str) -> Result<()> {
    if !name.split('/').all(is_stored_name) {
        return Err(unwritten(base, ErrorKind::InvalidInput.into()));
    }
    let mut folder = base.to_path_buf();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        if !plain_dir(&folder)? {
            // Nothing is there from here on.
            return Ok(());
        }
        if parts.peek().is_some() {
            folder.push(part);
        }
    }
    Ok(())
}

/// Removes the folders below and with `folder` that hold nothing, and no
/// file. A link is left as it is.
fn remove_empty(folder: &Path) {
    if !matches!(plain_dir(folder), Ok(true)) {
        return;
    }
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        remove_empty(&entry.path());
    }
    // Fails for one that still holds something, which is as it should be.
    let _ = std::fs::remove_dir(folder);
}

/// Makes the files that were set aside for an update the kept ones, now that
/// the pack has come: each goes under the name it was given, or under the
/// next one that nothing has. Done again it does the rest.
///
/// A file that is no longer where it was set aside counts as kept only if it
/// is found kept, with what it held: else nothing says where it went, and
/// what is set aside is left as it is, for the user to look at. Nothing is
/// reached through a link, and a name that leads out of the folders is
/// refused.
pub(crate) fn keep_mine(state: &Path, id: &str, kept: &[Kept]) -> Result<()> {
    let (Some(mine), Some(next)) = (side_dir(state, id, MINE), side_dir(state, id, MINE_NEXT))
    else {
        return Ok(());
    };
    let mut all = true;
    for Kept { name, sha512 } in kept {
        plain_below(&next, name)?;
        plain_below(&mine, name)?;
        let from = path_of(&next, name);
        match std::fs::symlink_metadata(&from) {
            Ok(found) if found.is_file() && !is_link(&found) => {}
            Ok(_) => {
                return Err(Error::Link {
                    name: crate::exchange::name_of(&from),
                });
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // From a try that broke off, if it is there as it was.
                all &= is_kept(&mine, name, sha512);
                continue;
            }
            Err(error) => return Err(failed(&from, error)),
        }
        let mut nth = 1;
        loop {
            let to = numbered(name, nth);
            plain_below(&mine, &to)?;
            let to = path_of(&mine, &to);
            let folder = to.parent().unwrap_or(&mine);
            std::fs::create_dir_all(folder).map_err(|error| unwritten(folder, error))?;
            match move_new(&from, &to) {
                // Something came to that name since it was given.
                Err(Error::Exists { .. }) => nth += 1,
                Err(error) => return Err(error),
                Ok(()) => break,
            }
        }
    }
    if all {
        // Only its folders are left, as far as anybody knows.
        match plain_dir(&next) {
            Ok(true) => remove_empty(&next),
            Ok(false) => {}
            Err(error) => return Err(error),
        }
    } else {
        tracing::warn!(
            server = id,
            "a file that was set aside for a modpack is not found, so the rest is left"
        );
    }
    Ok(())
}

/// Whether the file that was set aside as `name` is among the kept ones with
/// this hash, under its name or one with a number.
fn is_kept(mine: &Path, name: &str, sha512: &Sha512) -> bool {
    let mut nth = 1;
    loop {
        let file = path_of(mine, &numbered(name, nth));
        match std::fs::symlink_metadata(&file) {
            Ok(found) if found.is_file() && !is_link(&found) => {
                if sha512_of(&file).is_ok_and(|has| has == *sha512) {
                    return true;
                }
            }
            Ok(_) => {}
            Err(_) => return false,
        }
        nth += 1;
    }
}

/// Removes what was set aside for an update that did not come: the files of
/// the user are where they were. Nothing through a link.
pub(crate) fn unkeep(state: &Path, id: &str) {
    let Some(next) = side_dir(state, id, MINE_NEXT) else {
        return;
    };
    let removed = match plain_dir(&next) {
        Ok(true) => std::fs::remove_dir_all(&next).map_err(|error| failed(&next, error)),
        Ok(false) => Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = removed {
        tracing::warn!(
            server = id,
            kind = error.kind(),
            "what was set aside for a modpack stays"
        );
    }
}

/// Makes what is left of files that were set aside the kept ones, each under
/// a name that nothing has: nobody knows any more whether the update they
/// were set aside for came, so they may be all there is of them.
pub(crate) fn adopt_left(state: &Path, id: &str) {
    let Some(next) = side_dir(state, id, MINE_NEXT) else {
        return;
    };
    let mut kept = Vec::new();
    for name in files_below(&next) {
        match sha512_of(&path_of(&next, &name)) {
            Ok(sha512) => kept.push(Kept { name, sha512 }),
            Err(error) => {
                tracing::warn!(server = id, kind = %error.kind(), "a file that was set aside stays");
            }
        }
    }
    if let Err(error) = keep_mine(state, id, &kept) {
        tracing::warn!(
            server = id,
            kind = error.kind(),
            "what was set aside for a modpack stays"
        );
    }
}

/// The files of the user's own that are set aside for an update.
pub(super) struct Mine {
    pub(super) mine: PathBuf,
    pub(super) next: PathBuf,
    /// As they are named there.
    pub(super) kept: Vec<Kept>,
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
            let mut kept = self.kept.iter();
            let is_kept = kept.any(|kept| kept.name.eq_ignore_ascii_case(name));
            is_kept || std::fs::symlink_metadata(path_of(&self.mine, name)).is_ok()
        };
        let mut nth = 1;
        let mut name = numbered(at, nth);
        while is_taken(&name) {
            nth += 1;
            name = numbered(at, nth);
        }
        plain_below(&self.mine, &name)?;
        plain_below(&self.next, &name)?;
        copy_checked(&from, &path_of(&self.next, &name), &sha512)?;
        self.kept.push(Kept { name, sha512 });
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

    /// A folder of the app's records with one file set aside for the server
    /// `a`, and what is noted of it.
    fn set_aside(names: &[&str]) -> (tempfile::TempDir, PathBuf, Vec<Kept>) {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let server = dir.path().join("server");
        let mut mine = Mine::new(&state, "a").unwrap();
        for name in names {
            let file = server.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, format!("mine: {name}")).unwrap();
            mine.keep(&server, name).unwrap();
        }
        (dir, state, mine.kept)
    }

    fn junction(link: &Path, to: &Path) {
        // `mklink` takes a `/` for the start of an option.
        let plain = |path: &Path| path.components().collect::<PathBuf>();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([plain(link), plain(to)])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    fn text(file: &Path) -> String {
        std::fs::read_to_string(file).unwrap()
    }

    #[test]
    fn a_kept_file_never_goes_over_one_that_is_there() {
        let (_dir, state, kept) = set_aside(&["config/a.toml"]);
        let side = state.join("content/a");
        // Something came to its name since it was given.
        std::fs::create_dir_all(side.join("mine/config")).unwrap();
        std::fs::write(side.join("mine/config/a.toml"), "from before").unwrap();

        keep_mine(&state, "a", &kept).unwrap();

        assert_eq!(text(&side.join("mine/config/a.toml")), "from before");
        assert_eq!(
            text(&side.join("mine/config/a (2).toml")),
            "mine: config/a.toml"
        );
        assert!(!side.join(MINE_NEXT).exists());
    }

    #[test]
    fn what_is_missing_counts_as_kept_only_where_it_is_found_kept() {
        let (_dir, state, kept) = set_aside(&["config/a.toml", "config/b.toml"]);
        let side = state.join("content/a");
        // A try that broke off after the first of the two.
        std::fs::create_dir_all(side.join("mine/config")).unwrap();
        let (from, to) = ("mine-next/config/a.toml", "mine/config/a.toml");
        std::fs::rename(side.join(from), side.join(to)).unwrap();
        keep_mine(&state, "a", &kept).unwrap();
        assert_eq!(
            text(&side.join("mine/config/a.toml")),
            "mine: config/a.toml"
        );
        assert_eq!(
            text(&side.join("mine/config/b.toml")),
            "mine: config/b.toml"
        );
        assert!(!side.join(MINE_NEXT).exists());

        // One that is in neither place: nothing says where it went, so what
        // is set aside stays as it is.
        let (_dir, state, kept) = set_aside(&["config/a.toml", "config/b.toml"]);
        let side = state.join("content/a");
        std::fs::remove_file(side.join("mine-next/config/a.toml")).unwrap();
        std::fs::write(side.join("mine-next/other.txt"), "unknown").unwrap();
        keep_mine(&state, "a", &kept).unwrap();
        // The other is kept, and nothing of what was set aside is removed.
        assert_eq!(
            text(&side.join("mine/config/b.toml")),
            "mine: config/b.toml"
        );
        assert!(!side.join("mine/config/a.toml").exists());
        assert_eq!(text(&side.join("mine-next/other.txt")), "unknown");

        // Nor does one count that is there with other bytes.
        let (_dir, state, kept) = set_aside(&["config/a.toml"]);
        let side = state.join("content/a");
        std::fs::create_dir_all(side.join("mine/config")).unwrap();
        std::fs::remove_file(side.join("mine-next/config/a.toml")).unwrap();
        std::fs::write(side.join("mine/config/a.toml"), "another").unwrap();
        keep_mine(&state, "a", &kept).unwrap();
        assert_eq!(text(&side.join("mine/config/a.toml")), "another");
        assert!(side.join("mine-next").exists());
    }

    #[test]
    fn a_name_that_leads_elsewhere_is_not_followed() {
        let (dir, state, kept) = set_aside(&["config/a.toml"]);
        let side = state.join("content/a");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("victim.toml"), "not ours").unwrap();
        // A note that was tampered with.
        for name in [
            "../../../outside/victim.toml",
            "config/../../x",
            "C:/x",
            "/x",
            "",
        ] {
            let bad = Kept {
                name: name.to_string(),
                sha512: kept[0].sha512,
            };
            let done = keep_mine(&state, "a", &[bad]);
            assert!(done.is_err(), "{name}: {done:?}");
        }
        assert_eq!(text(&outside.join("victim.toml")), "not ours");
        assert_eq!(
            text(&side.join("mine-next/config/a.toml")),
            "mine: config/a.toml"
        );
    }

    #[test]
    fn nothing_is_kept_or_removed_through_a_link() {
        // The folder of the kept files is a link to somewhere else.
        let (dir, state, kept) = set_aside(&["config/a.toml"]);
        let side = state.join("content/a");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        junction(&side.join(MINE), &elsewhere);
        let done = keep_mine(&state, "a", &kept);
        assert!(done.is_err(), "{done:?}");
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert_eq!(
            text(&side.join("mine-next/config/a.toml")),
            "mine: config/a.toml"
        );

        // A folder inside it is one.
        let (dir, state, kept) = set_aside(&["config/a.toml"]);
        let side = state.join("content/a");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::create_dir_all(side.join(MINE)).unwrap();
        junction(&side.join(MINE).join("config"), &elsewhere);
        let done = keep_mine(&state, "a", &kept);
        assert!(done.is_err(), "{done:?}");
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert_eq!(
            text(&side.join("mine-next/config/a.toml")),
            "mine: config/a.toml"
        );

        // What was set aside is a link: what it leads to is not removed.
        let (dir, state, _) = set_aside(&["config/a.toml"]);
        let side = state.join("content/a");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("theirs.txt"), "theirs").unwrap();
        std::fs::remove_dir_all(side.join(MINE_NEXT)).unwrap();
        junction(&side.join(MINE_NEXT), &elsewhere);
        unkeep(&state, "a");
        assert_eq!(text(&elsewhere.join("theirs.txt")), "theirs");
    }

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
            assert!(!side.join(MINE).join(&mine.kept[0].name).exists());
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
        assert_eq!(mine.kept[0].name, "config/a (3).toml");
        assert_eq!(mine.kept.len(), 1);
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

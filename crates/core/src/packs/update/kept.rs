//! The files of the user's own that an update of a modpack takes the place
//! of. They are kept in the folder of the server itself, in `kept-files`,
//! under the pack that was left and at the place they had: they come with the
//! exchange that lays the pack, and go back with it. A folder of that name
//! that is a world is not the app's: then it is `kept-files-2`, and so on.

use super::*;
use crate::backup::world::is_below;

/// The folder in a server's own in which the files of the user's are kept
/// that a pack took the place of.
pub const KEPT_DIR: &str = "kept-files";

/// How many kept files are named at most.
const MAX_KEPT: usize = 10_000;

/// Where the kept files of a server are, whether or not there are any.
/// `None` if the folder that is listed is not that server's by now, or nobody
/// can tell which folder in it is the app's.
pub fn kept_dir(ctx: &CoreCtx, id: &str) -> Option<PathBuf> {
    let kept = |server: &Server| Ok(server.dir.join(kept_name(&server.dir)?));
    ctx.store.with_server(id, kept).ok()
}

/// The name of the folder in the server folder `dir` in which kept files
/// are: the first of `kept-files`, `kept-files-2` and so on that is no world,
/// neither by a `level.dat` in it nor by what the settings name. Fails if
/// the settings cannot be read.
pub(super) fn kept_name(dir: &Path) -> Result<String> {
    let settings = config::load(dir)?;
    let level = world_path(level_name(&settings)).unwrap_or_default();
    let level = level.to_lowercase();
    let is_world = |name: &String| {
        is_below(&level, name)
            || std::fs::symlink_metadata(dir.join(name).join("level.dat")).is_ok()
    };
    let names = (1u32..).map(|nth| match nth {
        1 => KEPT_DIR.to_string(),
        nth => format!("{KEPT_DIR}-{nth}"),
    });
    Ok(names
        .into_iter()
        .find(|name| !is_world(name))
        .unwrap_or_default())
}

/// The files of the user's own that updates of the modpack took the place of,
/// by their places in [`KEPT_DIR`], sorted: the pack that was left, then the
/// place the file had.
pub fn kept_settings(ctx: &CoreCtx, id: &str) -> Vec<String> {
    kept_dir(ctx, id).map_or_else(Vec::new, |kept| files_below(&kept, MAX_KEPT))
}

/// At most `limit` files below `folder`, by their places there, sorted. No
/// link is followed, and none is named. Nothing of a folder that is a link
/// itself.
fn files_below(folder: &Path, limit: usize) -> Vec<String> {
    let mut found = Vec::new();
    if !matches!(plain_dir(folder), Ok(true)) {
        return found;
    }
    let mut left = vec![(folder.to_path_buf(), String::new())];
    while let Some((folder, at)) = left.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if found.len() >= limit {
                break;
            }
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
/// has looked at them: that folder, and nothing else. `asked` is what
/// [`kept_settings`] named when the user was asked.
///
/// Fails, and sends nothing away, if the folder that is listed is not that
/// server's by now: it is held as that server's until all is done. Nor while
/// something is exchanged in it, nor if other files are kept by now:
/// [`Error::Changed`].
pub fn forget_kept_settings(ctx: &CoreCtx, id: &str, asked: &[String]) -> Result<()> {
    // An update that is being laid sets aside what nobody was asked about.
    let _writing = ctx.store.reserve_write(id)?;
    ctx.store.with_server(id, |server| {
        let kept = server.dir.join(kept_name(&server.dir)?);
        forget_asked(&kept, asked, &|folder| {
            trash::delete(folder).map_err(|error| io::Error::other(error.to_string()))
        })
    })
}

fn forget_asked(
    kept: &Path,
    asked: &[String],
    recycle: &dyn Fn(&Path) -> io::Result<()>,
) -> Result<()> {
    if files_below(kept, MAX_KEPT) != asked {
        let name = KEPT_DIR.to_string();
        return Err(Error::Changed { name });
    }
    forget_kept_with(kept, recycle)
}

fn forget_kept_with(kept: &Path, recycle: &dyn Fn(&Path) -> io::Result<()>) -> Result<()> {
    // A link is not sent away for the folder it leads to.
    if !plain_dir(kept)? {
        return Ok(());
    }
    recycle(kept).map_err(|error| Error::Trash {
        path: kept.to_path_buf(),
        reason: error.kind().to_string(),
    })
}

/// The name `at` as the `nth` of its kind: the number goes before the ending
/// of the name, as with a world. The first is the name itself.
pub(super) fn numbered(at: &str, nth: u32) -> String {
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

    fn write(file: &Path, text: &str) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    #[test]
    fn the_kept_files_are_named_up_to_a_limit_and_never_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join(KEPT_DIR);
        assert_eq!(files_below(&kept, 10), [""; 0]);
        write(&kept.join("1.0.0/config/a.toml"), "a");
        write(&kept.join("1.0.0/mods/b.jar"), "b");
        write(&kept.join("2.0.0/config/a (2).toml"), "a");
        let elsewhere = dir.path().join("elsewhere");
        write(&elsewhere.join("theirs.txt"), "theirs");
        junction(&kept.join("1.0.0/linked"), &elsewhere);

        let all = [
            "1.0.0/config/a.toml",
            "1.0.0/mods/b.jar",
            "2.0.0/config/a (2).toml",
        ];
        assert_eq!(files_below(&kept, 10), all);
        assert_eq!(files_below(&kept, 2).len(), 2);

        // Nor of a folder that is a link itself.
        let linked = dir.path().join("linked");
        junction(&linked, &elsewhere);
        assert_eq!(files_below(&linked, 10), [""; 0]);
    }

    #[test]
    fn letting_go_takes_the_folder_of_the_kept_files_and_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join(KEPT_DIR);
        let asked = std::cell::RefCell::new(Vec::new());
        let refuses = |folder: &Path| {
            asked.borrow_mut().push(folder.to_path_buf());
            Err(io::ErrorKind::PermissionDenied.into())
        };
        // There is none.
        forget_kept_with(&kept, &refuses).unwrap();
        assert_eq!(asked.borrow().len(), 0);

        // The Recycle Bin gets that folder, and what it refuses stays.
        write(&kept.join("1.0.0/config/a.toml"), "a");
        let refused = forget_kept_with(&kept, &refuses);
        assert!(matches!(refused, Err(Error::Trash { .. })), "{refused:?}");
        assert_eq!(asked.borrow().as_slice(), std::slice::from_ref(&kept));

        // A link in its place is not sent anywhere.
        let elsewhere = dir.path().join("elsewhere");
        write(&elsewhere.join("theirs.txt"), "theirs");
        let linked = dir.path().join("linked");
        junction(&linked, &elsewhere);
        let refused = forget_kept_with(&linked, &refuses);
        assert!(matches!(refused, Err(Error::Link { .. })), "{refused:?}");
        assert_eq!(asked.borrow().len(), 1);
    }

    #[test]
    fn letting_go_takes_only_what_was_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join(KEPT_DIR);
        write(&kept.join("1.0.0/config/a.toml"), "a");
        let asked = files_below(&kept, MAX_KEPT);
        let gone = std::cell::RefCell::new(Vec::new());
        let takes = |folder: &Path| {
            gone.borrow_mut().push(folder.to_path_buf());
            Ok(())
        };

        // Another came since the question: nothing goes.
        write(&kept.join("1.0.0/config/b.toml"), "b");
        let refused = forget_asked(&kept, &asked, &takes);
        assert!(matches!(refused, Err(Error::Changed { .. })), "{refused:?}");
        assert_eq!(gone.borrow().len(), 0);

        // Asked anew, the answer counts.
        forget_asked(&kept, &files_below(&kept, MAX_KEPT), &takes).unwrap();
        assert_eq!(gone.borrow().as_slice(), std::slice::from_ref(&kept));
    }

    #[test]
    fn a_name_that_is_taken_gets_a_number_before_its_ending() {
        assert_eq!(numbered("config/a.toml", 1), "config/a.toml");
        assert_eq!(numbered("config/a.toml", 2), "config/a (2).toml");
        assert_eq!(numbered("mods/a.b/c", 3), "mods/a.b/c (3)");
        assert_eq!(numbered("mods/.hidden", 2), "mods/.hidden (2)");
    }
}

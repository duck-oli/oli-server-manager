//! Which places of a server's folder hold its core: what was downloaded, what
//! an installer made of it, and what the server unpacks when it first runs.
//! Settings, worlds, logs, `eula.txt` and `server.json` are none of it.
//!
//! Held against the newest server of each of the nine kinds on 2026-12-28 with the
//! test `where_the_cores_of_the_nine_kinds_are` in `install.rs`. What stays out is
//! made anew at the next start: `.cache` (NeoForge, Quilt, Arclight), `config`, the
//! `.properties` of the launchers of Fabric and Quilt, and the logs of installers.

use crate::model::ServerKind;

/// Folders of a server's folder that are of the core with all that is in them.
const FOLDERS: [&str; 7] = [
    "libraries",
    "versions",
    "cache",
    "bundler",
    ".fabric",
    ".quilt",
    ".arclight",
];

/// Files of a core right in a server's folder, beside its jars.
const FILES: [&str; 3] = ["run.bat", "run.sh", "user_jvm_args.txt"];

/// Files that are the user's wherever they are.
const USERS: [&str; 3] = ["server.json", "eula.txt", "server.properties"];

/// Whether the file at `path`, below a server's folder and with `/` in it, is of
/// the core. The same places for every kind.
pub(crate) fn is_core(_kind: ServerKind, path: &str) -> bool {
    let is_one_of =
        |names: &[&str], found: &str| names.iter().any(|name| found.eq_ignore_ascii_case(name));
    match path.split_once('/') {
        Some((top, _)) => is_one_of(&FOLDERS, top) && !is_users(path),
        None => {
            let jar = path.rsplit_once('.');
            jar.is_some_and(|(_, end)| end.eq_ignore_ascii_case("jar")) || is_one_of(&FILES, path)
        }
    }
}

/// Whether the file at `path` is one that is never taken for a core.
pub(super) fn is_users(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    USERS.iter().any(|users| name.eq_ignore_ascii_case(users))
}

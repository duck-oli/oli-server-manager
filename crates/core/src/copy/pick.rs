//! Which of the things a copy can take along each file of a server is of.

/// What a file of a server is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    World,
    Content,
    Settings,
    Ops,
    Whitelist,
    Bans,
    /// What the server is started from, which always goes along.
    Core,
    /// What a copy never takes.
    Never,
}

/// Folders right in a server's folder that say what happened to that server.
const RECORDS: [&str; 2] = ["logs", "crash-reports"];
/// Files right in a server's folder that are written anew for a copy, or not at all.
const OWN: [&str; 2] = ["server.json", "eula.txt"];
/// Begins the names of what the app itself puts together in a server folder.
const OWN_PREFIX: &str = ".mcsm-";
/// The lock of the game on a world.
const LOCK_FILE: &str = "session.lock";
/// Ends the name of what the app keeps of a file as it was before a change.
const BACKUP_END: &str = ".bak";
/// Where the data packs of a world are.
pub(super) const DATAPACKS: &str = "datapacks";

const SETTINGS: [&str; 9] = [
    "server.properties",
    "bukkit.yml",
    "spigot.yml",
    "commands.yml",
    "help.yml",
    "permissions.yml",
    "paper.yml",
    "purpur.yml",
    "server-icon.png",
];
/// The settings of Paper that are in a folder.
const PAPER_SETTINGS: [&str; 2] = ["config/paper-global.yml", "config/paper-world-defaults.yml"];
const OPS: [&str; 2] = ["ops.json", "ops.txt"];
const WHITELIST: [&str; 2] = ["whitelist.json", "white-list.txt"];
const BANS: [&str; 4] = [
    "banned-players.json",
    "banned-ips.json",
    "banned-players.txt",
    "banned-ips.txt",
];

/// What the file at `path` is of, a place below the server's folder with `/` in
/// it. `worlds` are the folders of its worlds, and `core` tells whether a place is
/// of what it is started from. What is of nothing else is content.
pub(crate) fn part_of(path: &str, worlds: &[String], core: &dyn Fn(&str) -> bool) -> Part {
    // What is kept of a file as it was before a change is of what that file is of:
    // old settings hold what the settings hold. Not of the core: nothing is started
    // from an old one.
    if let Some(kept) = strip_end(path, BACKUP_END) {
        let part = part_of(kept, worlds, core);
        if !matches!(part, Part::Never | Part::Core) {
            return part;
        }
    }
    let is_one_of = |names: &[&str]| names.iter().any(|name| path.eq_ignore_ascii_case(name));
    if let Some(inside) = worlds.iter().find_map(|world| below(path, world)) {
        return match inside.split('/').next() {
            Some(first) if first.eq_ignore_ascii_case(DATAPACKS) => Part::Content,
            Some(first) if inside == first && first.eq_ignore_ascii_case(LOCK_FILE) => Part::Never,
            _ => Part::World,
        };
    }
    let (top, name) = (
        path.split('/').next().unwrap_or(path),
        path.rsplit('/').next().unwrap_or(path),
    );
    let is_top = |names: &[&str]| names.iter().any(|name| top.eq_ignore_ascii_case(name));
    let is_carried = path.eq_ignore_ascii_case(crate::content::CARRIED);
    if is_scratch(name) || starts_with(top, OWN_PREFIX) || is_carried {
        return Part::Never;
    }
    if top != path {
        return match () {
            () if is_top(&RECORDS) => Part::Never,
            () if is_one_of(&PAPER_SETTINGS) => Part::Settings,
            () if core(path) => Part::Core,
            () => Part::Content,
        };
    }
    match () {
        () if is_one_of(&OWN) || is_one_of(&[LOCK_FILE]) => Part::Never,
        () if is_one_of(&SETTINGS) => Part::Settings,
        () if is_one_of(&OPS) => Part::Ops,
        () if is_one_of(&WHITELIST) => Part::Whitelist,
        () if is_one_of(&BANS) => Part::Bans,
        () if core(path) => Part::Core,
        () => Part::Content,
    }
}

/// The places that are known by their names and lie below `folder`: what is
/// there is of a part of its own, whatever the folder itself is of.
pub(super) fn known_below(folder: &str) -> impl Iterator<Item = &'static str> {
    let known = PAPER_SETTINGS.into_iter();
    known.filter(move |place| below(place, folder).is_some())
}

/// What is left of `path` below `folder`, if it is in it. Windows takes no heed of
/// upper and lower case.
pub(super) fn below<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    let start = path.get(..folder.len())?;
    let rest = path[folder.len()..].strip_prefix('/')?;
    start.eq_ignore_ascii_case(folder).then_some(rest)
}

/// Whether a file is one the app writes into before it gives it its name: what
/// is left of one was never whole. What it keeps of a file as it was, `*.bak`,
/// is none.
fn is_scratch(name: &str) -> bool {
    // `.tmp` and six letters or digits. Downloads, `*.part`, the app makes only in
    // folders of its own: in a server such a file is the user's.
    let random = name.strip_prefix(".tmp").unwrap_or_default();
    random.len() == 6 && random.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn starts_with(name: &str, start: &str) -> bool {
    name.get(..start.len())
        .is_some_and(|found| found.eq_ignore_ascii_case(start))
}

/// `name` without `end`, whatever its case, if it ends so and is more than that.
fn strip_end<'a>(name: &'a str, end: &str) -> Option<&'a str> {
    let at = name.len().checked_sub(end.len()).filter(|at| *at > 0)?;
    let found = name.get(at..)?;
    found.eq_ignore_ascii_case(end).then(|| &name[..at])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cores::is_core;
    use crate::model::ServerKind;

    fn part(path: &str) -> Part {
        let worlds = ["world".to_string(), "maps/Lobby".to_string()];
        part_of(path, &worlds, &|path| {
            is_core(ServerKind::Paper, path) || path == "start/server.jar"
        })
    }

    #[test]
    fn each_file_belongs_to_one_part() {
        let table: [(Part, &[&str]); 8] = [
            (
                Part::World,
                &[
                    "world/level.dat",
                    "world/region/r.0.0.mca",
                    "world/playerdata/a.dat",
                    "world/DIM-1/session.lock",
                    "world/datapacks.txt",
                    "maps/lobby/level.dat",
                    "MAPS/Lobby/data/minecraft/weather.dat",
                ],
            ),
            (
                Part::Content,
                &[
                    "mods/a.jar",
                    "plugins/a.jar",
                    "plugins/a/config.yml",
                    "config/a.toml",
                    "plugins/a.jar.part",
                    "paper.jar.part",
                    "eula.txt.bak",
                    "world/datapacks/a.zip",
                    "World/Datapacks/a/pack.mcmeta",
                    "maps/Lobby/datapacks/a.zip",
                    "usercache.json",
                    "server.json.bak",
                    // What is kept of an old core is not started from.
                    "server.jar.bak",
                    "paper-26.4.1-6.JAR.BAK",
                    "run.bat.bak",
                    "user_jvm_args.txt.bak",
                    "a folder never seen/deep/file",
                    "maps/other/level.dat",
                    "world_nether/DIM-1/region/r.0.0.mca",
                    "logs.txt",
                    "plugins/logs/a.log",
                    "plugins/server.json",
                    ".tmplates",
                    "plugins/a/.tmp",
                    "plugins/ops.json",
                ],
            ),
            (
                Part::Settings,
                &[
                    "server.properties",
                    "Server.Properties",
                    "bukkit.yml",
                    "spigot.yml",
                    "commands.yml",
                    "help.yml",
                    "permissions.yml",
                    "paper.yml",
                    "purpur.yml",
                    "config/paper-global.yml",
                    "config/paper-world-defaults.yml",
                    "server-icon.png",
                    "server.properties.bak",
                    "config/paper-global.yml.BAK",
                ],
            ),
            (Part::Ops, &["ops.json", "ops.txt", "ops.json.bak"]),
            (Part::Whitelist, &["whitelist.json", "white-list.txt"]),
            (
                Part::Bans,
                &[
                    "banned-players.json",
                    "banned-ips.json",
                    "banned-players.txt",
                    "banned-ips.txt",
                ],
            ),
            (
                Part::Core,
                &[
                    "server.jar",
                    "paper-26.4.1-7.jar",
                    "libraries/net/a/a.jar",
                    "versions/26.4.1/a.jar",
                    "cache/mojang_26.4.1.jar",
                    "user_jvm_args.txt",
                    "run.bat",
                    "start/server.jar",
                ],
            ),
            (
                Part::Never,
                &[
                    "logs/latest.log",
                    "Logs/2026-12-28-1.log.gz",
                    "crash-reports/crash-1.txt",
                    "world/session.lock",
                    "maps/Lobby/SESSION.LOCK",
                    "session.lock",
                    "eula.txt",
                    "EULA.txt",
                    "server.json",
                    ".mcsm-restore/world/level.dat",
                    ".mcsm-aside",
                    // What a whole backup carries of what is noted.
                    ".oli-contents.json",
                    ".tmpAb12Cd",
                    "plugins/a/.tmpAb12Cd",
                    "logs/latest.log.bak",
                ],
            ),
        ];
        for (expected, paths) in table {
            for path in paths {
                assert_eq!(part(path), expected, "{path}");
            }
        }
    }

    #[test]
    fn a_place_is_below_a_folder_whatever_its_case() {
        assert_eq!(below("World/a/b", "world"), Some("a/b"));
        assert_eq!(below("world", "world"), None);
        assert_eq!(below("world_nether/a", "world"), None);
        assert_eq!(below("월드/a", "월드"), Some("a"));
        assert_eq!(below("a", "월드"), None);
    }
}

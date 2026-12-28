//! Where each kind of server looks for a world, and what has to be moved so that
//! another kind finds it. A server that does not find its Nether or End makes them
//! anew, which looks like a lost world.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::backup::world::{loads_programs, path_of, resolved};
use crate::config::{level_name, load, world_path};
use crate::files::handles::failed;
use crate::level::{LevelVersion, level_version};
use crate::model::ServerKind;
use crate::provider::GameVersion;
use crate::{Error, Result};

/// The first release that keeps a world the new way.
const FIRST_NEW: &str = "26.1";
/// The last release that keeps it the old way. The snapshots between the two
/// changed it on the way, so a world of one of those is not guessed at.
const LAST_OLD: &str = "1.21.11";
/// What Paper keeps with the overworld since 26.1, and the five other kinds in the
/// world itself. Of the clock Paper leaves one at 0 there as well, the only
/// file that was found at both places with real servers.
pub(crate) const DATA_FILES: [(&str, Lands); 6] = [
    ("game_rules.dat", Lands::Free),
    ("scheduled_events.dat", Lands::Free),
    ("wandering_trader.dat", Lands::Free),
    ("weather.dat", Lands::Free),
    ("world_gen_settings.dat", Lands::Free),
    ("world_clocks.dat", Lands::Over),
];
/// What Spigot writes behind the name of the version in a `level.dat`.
const SPIGOT_ENDING: &str = " Unobfuscated";
/// The folders beside the world that Paper and Spigot kept the Nether and the
/// End in before 26.1, and what is in each as the others have it in the world.
const DIMENSIONS: [(&str, &str); 2] = [("_nether", "DIM-1"), ("_the_end", "DIM1")];

/// What a file of the world meets where it is moved to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lands {
    /// Nothing: with something there the kind is not changed.
    Free,
    /// One that the other kind made anew, which goes aside with the old core.
    Over,
}

/// Whether a server of another kind finds the world of this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// As it is.
    Fine,
    /// Once all of these are moved.
    Moves(Vec<Move>),
    /// The kind is not to be changed.
    Refused(Why),
}

/// What is moved, with `/` between the names, both places in the server folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub from: String,
    pub to: String,
    /// Whether it goes over what is at `to`, which is put aside with the old
    /// core. Any other is moved to where nothing is.
    pub over: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// A world as Spigot keeps it since 26.1, which no other kind can take.
    SpigotWorld,
    /// No one has tried this change with a real server.
    NotTried,
    /// Something is at this place already, where something of the world has to go.
    InTheWay(String),
    /// A folder is at this place, where a file of the new core comes.
    FolderInTheWay(String),
    /// The server is started from this file, which no backup would hold: it
    /// is not there, or is a link or behind one. The change could not be taken
    /// back.
    NoWayBack(String),
    /// The list of versions does not tell whether the world is from before 26.1:
    /// it lacks the version, or that is one of 26.1 before its release.
    UnknownVersion,
}

/// How a kind keeps the Nether and the End.
#[derive(Clone, Copy)]
enum Keeps {
    /// In the world, as Mojang's server does.
    InWorld,
    /// As Paper does.
    Paper,
    Spigot,
    Arclight,
}

fn keeps(kind: ServerKind) -> Keeps {
    use ServerKind as Kind;
    match kind {
        Kind::Vanilla | Kind::Fabric | Kind::Quilt | Kind::Forge | Kind::NeoForge => Keeps::InWorld,
        Kind::Paper | Kind::Purpur => Keeps::Paper,
        Kind::Spigot => Keeps::Spigot,
        Kind::Arclight => Keeps::Arclight,
    }
}

/// What a change between two kinds asks of a world.
#[derive(Clone, Copy)]
enum Rule {
    /// Nothing: it is found as it is.
    Stays,
    /// Moves, which ones by the version of the world.
    FromPaper,
    /// Moves if the folders are there that Paper keeps the Nether and the End
    /// in: it takes them from the world itself only into ones it can make.
    ToPaper,
    /// As Spigot left it, of which only a world from before 26.1 can be taken:
    /// `moved` for a kind that keeps the Nether and the End in the world. Paper
    /// was made from Spigot and keeps them at the same places.
    FromSpigot {
        moved: bool,
    },
    NeverTried,
}

/// The changes that are open. What was never tried with a real server is refused,
/// and this is the only place to open it once it was.
fn rule(from: ServerKind, to: ServerKind) -> Rule {
    use Keeps::{Arclight, InWorld, Paper, Spigot};
    match (keeps(from), keeps(to)) {
        _ if from == to => Rule::Stays,
        (InWorld, InWorld) | (Paper, Paper) => Rule::Stays,
        (InWorld, Paper) => Rule::ToPaper,
        (Paper, InWorld) => Rule::FromPaper,
        (Spigot, InWorld) => Rule::FromSpigot { moved: true },
        (Spigot, Paper) => Rule::FromSpigot { moved: false },
        (Arclight, _) | (_, Arclight) | (InWorld | Paper, Spigot) | (Spigot, Spigot) => {
            Rule::NeverTried
        }
    }
}

/// What has to be done in the server folder `root` for a server of the kind `to`
/// to find the world `level_name` of one of the kind `from`. `versions` is the
/// Vanilla list of the catalog, the newest first.
///
/// Moves nothing. [`Error::BadName`] if `level_name` leads out of the folder,
/// [`Error::WorldLoadsPrograms`] if it names a folder the server loads programs
/// from, and [`Error::WorldIsLink`] if what is to be looked at or moved is a
/// link or is reached through one.
pub fn world_moves(
    root: &Path,
    level_name: &str,
    from: ServerKind,
    to: ServerKind,
    versions: &[GameVersion],
) -> Result<Verdict> {
    let rule = rule(from, to);
    if let Some(told) = whatever_the_world(rule) {
        return Ok(told);
    }
    let world = world_path(level_name).ok_or_else(|| Error::BadName(level_name.to_string()))?;
    // As for a backup, such a folder is no world, whatever is in it: nothing
    // is moved into one, where the new core has its own files.
    if loads_programs(&world) {
        return Err(Error::WorldLoadsPrograms(level_name.to_string()));
    }
    let root = resolved(root)?;
    // Where nothing is to be moved the world is not asked what it is.
    if matches!(rule, Rule::ToPaper) && back_to_paper(&root, &world)?.is_empty() {
        return Ok(Verdict::Fine);
    }
    let level = level_of(&root, &world)?;
    moves_of(&root, &world, rule, level.as_ref(), versions)
}

/// Of the kinds `to`, those that a server of the kind `from` in the folder `root`
/// cannot be changed to, with why. The world is the one `running` names, that of
/// a server that runs, or else the one its settings name, and it is looked at
/// once for all of them. A kind for which it cannot be looked at is left out:
/// that is told of when the change is asked about.
pub fn refused_kinds(
    root: &Path,
    running: Option<String>,
    from: ServerKind,
    to: &[ServerKind],
    versions: &[GameVersion],
) -> Vec<(ServerKind, Why)> {
    let looked = || {
        let name = match running {
            Some(name) => name,
            None => level_name(&load(root).ok()?).to_string(),
        };
        let world = world_path(&name)?;
        let root = resolved(root).ok()?;
        let level = level_of(&root, &world).ok()?;
        Some((root, world, level))
    };
    let looked = looked();
    let refused = |to: ServerKind| {
        let rule = rule(from, to);
        let verdict = match whatever_the_world(rule) {
            Some(told) => told,
            None => {
                let (root, world, level) = looked.as_ref()?;
                moves_of(root, world, rule, level.as_ref(), versions).ok()?
            }
        };
        match verdict {
            Verdict::Refused(why) => Some((to, why)),
            _ => None,
        }
    };
    to.iter().copied().filter_map(refused).collect()
}

/// Whether nobody tried what a server of the kind `to` makes of a world of one
/// of the kind `from`.
pub(crate) fn never_tried(from: ServerKind, to: ServerKind) -> bool {
    matches!(rule(from, to), Rule::NeverTried)
}

/// Whether the world `level_name` in `root` is one from before 26.1 that has
/// only its overworld: that lies alike for every kind of server, so nothing
/// is to be moved for any.
pub(crate) fn is_plain_old(
    root: &Path,
    level_name: &str,
    versions: &[GameVersion],
) -> Result<bool> {
    let Some(world) = world_path(level_name) else {
        return Ok(false);
    };
    let root = resolved(root)?;
    let Some(version) = level_of(&root, &world)? else {
        return Ok(false);
    };
    if since_26_1(version.as_ref(), versions) != Some(false) {
        return Ok(false);
    }
    // Only a folder is a Nether or an End, whatever a file is called.
    for place in dimension_places(&world) {
        let is_folder =
            matches!(found(&root, &place)?, Found::There) && path_of(&root, &place).is_dir();
        if is_folder {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Where a world from before 26.1 may have its Nether and its End: in the
/// world, and the folders beside it.
pub(crate) fn dimension_places(world: &str) -> Vec<String> {
    let places = DIMENSIONS.iter().flat_map(|(suffix, dimension)| {
        [format!("{world}/{dimension}"), format!("{world}{suffix}")]
    });
    places.collect()
}

/// For a kind that keeps the Nether and the End beside the world: each folder
/// beside the world `world`, with the place of that dimension in the world,
/// from where such a server takes it only if it can make that folder.
pub(crate) fn taken_into(kind: ServerKind, world: &str) -> Vec<(String, String)> {
    if matches!(keeps(kind), Keeps::InWorld | Keeps::Arclight) {
        return Vec::new();
    }
    let sides = DIMENSIONS
        .iter()
        .map(|(suffix, dimension)| (format!("{world}{suffix}"), format!("{world}/{dimension}")));
    sides.collect()
}

/// What is said of a change whatever the world is.
fn whatever_the_world(rule: Rule) -> Option<Verdict> {
    match rule {
        Rule::Stays => Some(Verdict::Fine),
        // Also where no world is yet: what such a server makes of one was not
        // looked at either.
        Rule::NeverTried => Some(Verdict::Refused(Why::NotTried)),
        Rule::FromPaper | Rule::ToPaper | Rule::FromSpigot { .. } => None,
    }
}

/// The version that the world `world` in `root` was saved by, which it may not
/// name. `None` if there is no world.
fn level_of(root: &Path, world: &str) -> Result<Option<Option<LevelVersion>>> {
    let level = level_file(root, world)?;
    level.map(|level| level_version(&level)).transpose()
}

/// [`world_moves`] of the world as it was looked at.
fn moves_of(
    root: &Path,
    world: &str,
    rule: Rule,
    level: Option<&Option<LevelVersion>>,
    versions: &[GameVersion],
) -> Result<Verdict> {
    let Some(version) = level else {
        return Ok(Verdict::Fine);
    };
    // Paper takes a Nether and an End out of the world by itself, but not
    // into a folder that is there already, as an earlier change away from it
    // leaves one: it begins them anew then. Without such a folder nothing is
    // asked of the world, whatever the list of versions tells.
    let back = match rule {
        Rule::ToPaper => Some(back_to_paper(root, world)?),
        _ => None,
    };
    if back.as_ref().is_some_and(Vec::is_empty) {
        return Ok(Verdict::Fine);
    }
    let Some(new_way) = since_26_1(version.as_ref(), versions) else {
        return Ok(Verdict::Refused(Why::UnknownVersion));
    };
    let (places, are) = match (rule, new_way, back) {
        (Rule::FromPaper, true, _) => (data_files(world), Are::Files),
        (Rule::FromPaper | Rule::FromSpigot { moved: true }, false, _) => {
            (dimensions(world), Are::Folders)
        }
        (Rule::FromSpigot { moved: false }, false, _) => return Ok(Verdict::Fine),
        (Rule::FromSpigot { .. }, true, _) => return Ok(Verdict::Refused(Why::SpigotWorld)),
        (Rule::ToPaper, false, Some(back)) => (back, Are::Folders),
        // Since 26.1 neither is kept in a folder of its own.
        (Rule::ToPaper, true, _) => return Ok(Verdict::Fine),
        _ => return Ok(Verdict::Refused(Why::NotTried)),
    };
    moves_among(root, places, are)
}

/// What the things are that a rule moves.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Are {
    Files,
    Folders,
}

/// Of `places`, those that have something to move, or why they cannot be.
///
/// What is of another kind than the rule moves is in the way wherever it lies:
/// a folder that has the name of a file would go aside with all that is in it.
fn moves_among(root: &Path, places: Vec<Move>, are: Are) -> Result<Verdict> {
    let is_other = |at: &str| {
        let place = path_of(root, at);
        let found = std::fs::symlink_metadata(&place).map_err(|error| failed(&place, error))?;
        Ok::<_, Error>(found.is_dir() != (are == Are::Folders))
    };
    let mut moves = Vec::new();
    for place in places {
        if !matches!(found(root, &place.from)?, Found::There) {
            continue;
        }
        if is_other(&place.from)? {
            return Ok(Verdict::Refused(Why::InTheWay(place.from)));
        }
        match found(root, &place.to)? {
            // Nothing is put aside where nothing is.
            Found::Nothing => moves.push(Move {
                over: false,
                ..place
            }),
            Found::There if place.over && !is_other(&place.to)? => moves.push(place),
            Found::There => return Ok(Verdict::Refused(Why::InTheWay(place.to))),
            Found::FileAt(at) => return Ok(Verdict::Refused(Why::InTheWay(at))),
        }
    }
    Ok(if moves.is_empty() {
        Verdict::Fine
    } else {
        Verdict::Moves(moves)
    })
}

/// The version of the game that saved the world `level_name` in the server
/// folder `root` last. `None` if there is no world, or it names no version.
pub(super) fn saved_by(root: &Path, level_name: &str) -> Result<Option<String>> {
    let world = world_path(level_name).ok_or_else(|| Error::BadName(level_name.to_string()))?;
    let Some(level) = level_file(&resolved(root)?, &world)? else {
        return Ok(None);
    };
    Ok(level_version(&level)?.map(|version| version.name))
}

/// The file that says what the world `world` is, if there is a world. The game
/// takes the older one where a save broke off and left no newer one.
fn level_file(root: &Path, world: &str) -> Result<Option<PathBuf>> {
    for name in ["level.dat", "level.dat_old"] {
        let at = format!("{world}/{name}");
        if matches!(found(root, &at)?, Found::There) {
            return Ok(Some(path_of(root, &at)));
        }
    }
    Ok(None)
}

/// Whether a world of this version is kept the way of 26.1, or `None` if the list
/// does not tell.
fn since_26_1(world: Option<&LevelVersion>, versions: &[GameVersion]) -> Option<bool> {
    // One that names no version is from before 1.9.
    let Some(world) = world else {
        return Some(false);
    };
    let place = |id: &str| versions.iter().position(|version| version.id == id);
    // The newest first, so the newer mark has to be above the older one.
    let (new, old) = (place(FIRST_NEW)?, place(LAST_OLD)?);
    if new >= old {
        return None;
    }
    // Spigot adds this to the name of the version since 1.21.11. Only that
    // ending is read past, and only where the whole name is not listed.
    let plain = world.name.strip_suffix(SPIGOT_ENDING);
    let name = match place(&world.name) {
        None => plain.unwrap_or(&world.name),
        Some(_) => &world.name,
    };
    let at = place(name)?;
    // The list goes by the day of release, and a 1.x can still get one.
    if at >= old || name.starts_with("1.") {
        Some(false)
    } else {
        (at <= new).then_some(true)
    }
}

/// The Nether and End as Paper and Spigot kept them before 26.1, and where the
/// others look for them.
fn dimensions(world: &str) -> Vec<Move> {
    DIMENSIONS
        .map(|(suffix, dimension)| Move {
            from: format!("{world}{suffix}/{dimension}"),
            to: format!("{world}/{dimension}"),
            over: false,
        })
        .into()
}

/// The way back of [`dimensions`], for each of the two whose folder beside the
/// world is there. Where it is not, Paper makes it and moves by itself.
fn back_to_paper(root: &Path, world: &str) -> Result<Vec<Move>> {
    let mut back = Vec::new();
    for Move { from, to, over } in dimensions(world) {
        let (folder, _) = from.rsplit_once('/').unwrap_or_default();
        let is_there = |at: &str| Ok::<_, Error>(matches!(found(root, at)?, Found::There));
        if is_there(&to)? && is_there(folder)? {
            back.push(Move {
                from: to,
                to: from,
                over,
            });
        }
    }
    Ok(back)
}

fn data_files(world: &str) -> Vec<Move> {
    DATA_FILES
        .map(|(name, lands)| Move {
            from: format!("{world}/dimensions/minecraft/overworld/data/minecraft/{name}"),
            to: format!("{world}/data/minecraft/{name}"),
            over: lands == Lands::Over,
        })
        .into()
}

/// What is at a place of the server folder.
enum Found {
    Nothing,
    There,
    /// A file, at this place on the way, where a folder would have to be.
    FileAt(String),
}

/// What is at `at` in `root`. [`Error::WorldIsLink`] for a link there or on the
/// way: what is moved through one leaves the server folder.
fn found(root: &Path, at: &str) -> Result<Found> {
    let mut path = root.to_path_buf();
    let mut parts = at.split('/').peekable();
    let mut walked = Vec::new();
    while let Some(part) = parts.next() {
        path.push(part);
        walked.push(part);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Found::Nothing),
            Err(error) => return Err(failed(&path, error)),
        };
        if meta.file_type().is_symlink() {
            return Err(Error::WorldIsLink(walked.join("/")));
        }
        if parts.peek().is_some() && !meta.is_dir() {
            return Ok(Found::FileAt(walked.join("/")));
        }
    }
    Ok(Found::There)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::level::fixtures;

    use ServerKind::{Arclight, Fabric, Forge, NeoForge, Paper, Purpur, Quilt, Spigot, Vanilla};

    const FIVE: [ServerKind; 5] = [Vanilla, Fabric, Quilt, Forge, NeoForge];
    const ALL: [ServerKind; 9] = [
        Vanilla, Fabric, Quilt, Forge, NeoForge, Paper, Purpur, Spigot, Arclight,
    ];
    const DATA_FILES: [&str; 5] = [
        "game_rules.dat",
        "scheduled_events.dat",
        "wandering_trader.dat",
        "weather.dat",
        "world_gen_settings.dat",
    ];

    /// As the Vanilla list of the catalog orders them.
    fn versions() -> Vec<GameVersion> {
        [
            "26.4.1",
            "26.4",
            "26.1.1",
            "26.1",
            "26.1-rc-3",
            "26.1-snapshot-1",
            "1.21.11",
            "1.20.1",
            "1.8.9",
        ]
        .map(release)
        .into()
    }

    fn release(id: &str) -> GameVersion {
        GameVersion {
            id: id.to_string(),
            stable: true,
        }
    }

    /// A server folder.
    struct Folder(TempDir);

    impl Folder {
        fn new() -> Folder {
            Folder(tempfile::tempdir().unwrap())
        }

        /// With a world `name` whose `level.dat` holds `level`.
        fn with_world(name: &str, level: &[u8]) -> Folder {
            let folder = Folder::new();
            folder.write(&format!("{name}/level.dat"), level);
            folder
        }

        fn path(&self, at: &str) -> PathBuf {
            let mut path = self.0.path().to_path_buf();
            path.extend(at.split('/'));
            path
        }

        fn write(&self, at: &str, bytes: &[u8]) {
            let path = self.path(at);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }

        fn mkdir(&self, at: &str) {
            fs::create_dir_all(self.path(at)).unwrap();
        }

        fn moves(&self, level_name: &str, from: ServerKind, to: ServerKind) -> Result<Verdict> {
            world_moves(self.0.path(), level_name, from, to, &versions())
        }

        fn verdict(&self, level_name: &str, from: ServerKind, to: ServerKind) -> Verdict {
            self.moves(level_name, from, to).unwrap()
        }
    }

    fn moved(from: &str, to: &str) -> Move {
        Move {
            from: from.to_string(),
            to: to.to_string(),
            over: false,
        }
    }

    fn dimensions(world: &str) -> Verdict {
        Verdict::Moves(vec![
            moved(&format!("{world}_nether/DIM-1"), &format!("{world}/DIM-1")),
            moved(&format!("{world}_the_end/DIM1"), &format!("{world}/DIM1")),
        ])
    }

    /// A Paper world from before 26.1 with its Nether and End, named `world`.
    fn split(world: &str, level: &[u8]) -> Folder {
        let folder = Folder::with_world(world, level);
        folder.write(&format!("{world}_nether/DIM-1/region/r.0.0.mca"), b"n");
        folder.write(&format!("{world}_the_end/DIM1/region/r.0.0.mca"), b"e");
        folder
    }

    /// A Paper world since 26.1 with its five data files.
    fn overworld_data(level: &[u8]) -> Folder {
        let folder = Folder::with_world("world", level);
        for name in DATA_FILES {
            let at = format!("world/dimensions/minecraft/overworld/data/minecraft/{name}");
            folder.write(&at, b"x");
        }
        folder
    }

    #[test]
    fn the_refused_kinds_of_a_server_are_found_for_the_world_it_has() {
        use ServerKind::{Arclight, Paper, Spigot, Vanilla};
        let folder = split("other", &fixtures::as_26_4_1());
        folder.write("server.properties", b"level-name=other\n");
        let to = [Vanilla, Paper, Spigot, Arclight];
        let refused = |running: Option<&str>| {
            let running = running.map(str::to_string);
            refused_kinds(folder.0.path(), running, Spigot, &to, &versions())
        };
        // As the settings name it.
        let as_each_alone: Vec<_> = to
            .into_iter()
            .filter_map(|to| match folder.verdict("other", Spigot, to) {
                Verdict::Refused(why) => Some((to, why)),
                _ => None,
            })
            .collect();
        assert_eq!(refused(None), as_each_alone);
        assert_eq!(refused(None)[0], (Vanilla, Why::SpigotWorld));
        // A server that runs goes by the world it was started with: none yet.
        let kinds: Vec<_> = refused(Some("new")).into_iter().map(|of| of.0).collect();
        // And never its own kind, which is no change of it.
        assert_eq!(kinds, [Arclight]);
    }

    #[test]
    fn among_the_five_nothing_moves() {
        // Also where the level file cannot be read: it is not asked.
        let folder = split("world", b"broken");
        for from in FIVE {
            for to in FIVE.into_iter().chain([Paper, Purpur]) {
                assert_eq!(folder.verdict("world", from, to), Verdict::Fine);
            }
        }
    }

    #[test]
    fn paper_and_purpur_keep_the_world_alike_and_a_kind_keeps_its_own() {
        let folder = split("world", b"broken");
        assert_eq!(folder.verdict("world", Paper, Purpur), Verdict::Fine);
        assert_eq!(folder.verdict("world", Purpur, Paper), Verdict::Fine);
        for kind in ALL {
            assert_eq!(folder.verdict("world", kind, kind), Verdict::Fine);
        }
    }

    #[test]
    fn where_there_is_no_world_nothing_is_to_be_done_between_kinds_that_were_tried() {
        let folder = Folder::new();
        folder.mkdir("world");
        let tried = |from, to| {
            let with_world = split("world", &fixtures::as_1_20_1());
            with_world.verdict("world", from, to) != Verdict::Refused(Why::NotTried)
        };
        let mut refused = 0;
        for from in ALL {
            for to in ALL {
                // What nobody tried is not opened by the world being new.
                let expected = match tried(from, to) {
                    true => Verdict::Fine,
                    false => Verdict::Refused(Why::NotTried),
                };
                refused += usize::from(expected != Verdict::Fine);
                assert_eq!(
                    folder.verdict("world", from, to),
                    expected,
                    "{from:?} {to:?}"
                );
            }
        }
        // To and from Arclight, and to Spigot.
        assert_eq!(refused, 16 + 7);
    }

    #[test]
    fn paper_from_before_26_1_gets_its_nether_and_end_in_place() {
        let folder = split("mine", &fixtures::as_1_20_1());
        for from in [Paper, Purpur, Spigot] {
            for to in FIVE {
                assert_eq!(folder.verdict("mine", from, to), dimensions("mine"));
            }
        }
        // From before 1.9 is before 26.1 too.
        let folder = split("mine", &fixtures::from_before_1_9());
        assert_eq!(folder.verdict("mine", Paper, Vanilla), dimensions("mine"));
    }

    #[test]
    fn paper_takes_a_spigot_world_from_before_26_1_where_it_is() {
        let folder = split("world", &fixtures::as_1_20_1());
        for to in [Paper, Purpur] {
            assert_eq!(folder.verdict("world", Spigot, to), Verdict::Fine, "{to:?}");
        }
        // The world is still asked what it is.
        let folder = split("world", &fixtures::level_dat("99.9", 4700));
        assert_eq!(
            folder.verdict("world", Spigot, Paper),
            Verdict::Refused(Why::UnknownVersion)
        );
    }

    #[test]
    fn only_what_is_there_is_moved() {
        let folder = Folder::with_world("world", &fixtures::as_1_20_1());
        assert_eq!(folder.verdict("world", Paper, Vanilla), Verdict::Fine);
        folder.mkdir("world_the_end/DIM1");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            Verdict::Moves(vec![moved("world_the_end/DIM1", "world/DIM1")])
        );
        // What is in the other dimension's way is of no matter.
        folder.mkdir("world/DIM-1");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            Verdict::Moves(vec![moved("world_the_end/DIM1", "world/DIM1")])
        );
    }

    #[test]
    fn a_world_in_a_folder_of_its_own_is_followed_there() {
        let folder = split("maps/mine", &fixtures::as_1_20_1());
        assert_eq!(
            folder.verdict("maps\\mine", Paper, Vanilla),
            dimensions("maps/mine")
        );
    }

    #[test]
    fn paper_since_26_1_moves_its_five_data_files() {
        let expected = Verdict::Moves(
            DATA_FILES
                .into_iter()
                .map(|name| {
                    moved(
                        &format!("world/dimensions/minecraft/overworld/data/minecraft/{name}"),
                        &format!("world/data/minecraft/{name}"),
                    )
                })
                .collect(),
        );
        for level in [fixtures::as_26_4_1(), fixtures::level_dat("26.1", 4786)] {
            let folder = overworld_data(&level);
            // Another file of the game in the folder they go to.
            folder.write("world/data/minecraft/random_sequences.dat", b"r");
            for from in [Paper, Purpur] {
                for to in FIVE {
                    assert_eq!(folder.verdict("world", from, to), expected);
                }
            }
        }
    }

    #[test]
    fn a_version_the_list_does_not_tell_of_is_refused() {
        // Not listed, or between 1.21.11 and 26.1, where the places changed.
        for name in ["99.9", "26.1-rc-3", "26.1-snapshot-1"] {
            let folder = split("world", &fixtures::level_dat(name, 4700));
            assert_eq!(
                folder.verdict("world", Paper, Vanilla),
                Verdict::Refused(Why::UnknownVersion),
                "{name}"
            );
        }
        let folder = split("world", &fixtures::as_1_20_1());
        let got = world_moves(folder.0.path(), "world", Spigot, Vanilla, &[]);
        assert_eq!(got.unwrap(), Verdict::Refused(Why::UnknownVersion));
    }

    #[test]
    fn the_name_spigot_gives_a_version_is_read_as_that_version() {
        // As Spigot 1.21.11 writes it.
        let folder = split("world", &fixtures::level_dat("1.21.11 Unobfuscated", 4671));
        assert_eq!(
            folder.verdict("world", Spigot, Vanilla),
            dimensions("world")
        );
        // Any other name that the list does not have stays unknown.
        for name in [
            "1.21.11 Obfuscated",
            "1.21.11 unobfuscated",
            "99.9 Unobfuscated",
        ] {
            let folder = split("world", &fixtures::level_dat(name, 4671));
            assert_eq!(
                folder.verdict("world", Spigot, Vanilla),
                Verdict::Refused(Why::UnknownVersion),
                "{name}"
            );
        }
    }

    #[test]
    fn a_1_x_release_is_never_of_the_new_way_wherever_the_list_has_it() {
        let folder = split("world", &fixtures::level_dat("1.21.12", 4700));
        let mut list = versions();
        list.insert(0, release("1.21.12"));
        let got = world_moves(folder.0.path(), "world", Paper, Vanilla, &list);
        assert_eq!(got.unwrap(), dimensions("world"));
    }

    #[test]
    fn a_list_without_its_marks_in_order_tells_nothing() {
        let folder = split("world", &fixtures::as_1_20_1());
        let mut wrong_way_round = versions();
        wrong_way_round.reverse();
        let mut without_the_last_old = versions();
        without_the_last_old.retain(|version| version.id != "1.21.11");
        for list in [wrong_way_round, without_the_last_old] {
            let got = world_moves(folder.0.path(), "world", Paper, Vanilla, &list);
            assert_eq!(got.unwrap(), Verdict::Refused(Why::UnknownVersion));
        }
    }

    #[test]
    fn what_is_in_the_way_stops_it() {
        let refused = |at: &str| Verdict::Refused(Why::InTheWay(at.to_string()));

        let folder = split("world", &fixtures::as_1_20_1());
        folder.mkdir("world/DIM1");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            refused("world/DIM1")
        );
        folder.write("world/DIM-1", b"a file");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            refused("world/DIM-1")
        );

        let folder = overworld_data(&fixtures::as_26_4_1());
        folder.write("world/data/minecraft/weather.dat", b"x");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            refused("world/data/minecraft/weather.dat")
        );
        // A file where a folder would have to be made.
        let folder = overworld_data(&fixtures::as_26_4_1());
        folder.write("world/data", b"x");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            refused("world/data")
        );
    }

    #[test]
    fn a_nether_and_end_go_back_into_the_folders_that_paper_cannot_make() {
        // As a change from Paper left it: the folders stay, without the two.
        let left = || {
            let folder = Folder::with_world("world", &fixtures::as_1_20_1());
            folder.write("world/DIM-1/region/r.0.0.mca", b"nether");
            folder.write("world/DIM1/region/r.0.0.mca", b"end");
            folder.write("world_nether/uid.dat", b"uid");
            folder.write("world_the_end/uid.dat", b"uid");
            folder
        };
        let both = Verdict::Moves(vec![
            moved("world/DIM-1", "world_nether/DIM-1"),
            moved("world/DIM1", "world_the_end/DIM1"),
        ]);
        for from in FIVE {
            for to in [Paper, Purpur] {
                assert_eq!(left().verdict("world", from, to), both, "{from:?} {to:?}");
            }
        }

        // Only into a folder that is there: any other the server makes itself.
        let folder = left();
        std::fs::remove_dir_all(folder.path("world_the_end")).unwrap();
        let nether = Verdict::Moves(vec![moved("world/DIM-1", "world_nether/DIM-1")]);
        assert_eq!(folder.verdict("world", Vanilla, Paper), nether);
        std::fs::remove_dir_all(folder.path("world_nether")).unwrap();
        assert_eq!(folder.verdict("world", Vanilla, Paper), Verdict::Fine);

        // Both places hold one: nobody knows which is the world.
        let folder = left();
        folder.mkdir("world_nether/DIM-1");
        assert_eq!(
            folder.verdict("world", Vanilla, Paper),
            Verdict::Refused(Why::InTheWay("world_nether/DIM-1".to_string()))
        );

        // Asked of the world only where something is to be moved.
        let folder = left();
        folder.write("world/level.dat", &fixtures::level_dat("99.9", 4700));
        assert_eq!(
            folder.verdict("world", Vanilla, Paper),
            Verdict::Refused(Why::UnknownVersion)
        );
        // Since 26.1 neither kind keeps them so.
        let folder = left();
        folder.write("world/level.dat", &fixtures::as_26_4_1());
        assert_eq!(folder.verdict("world", Vanilla, Paper), Verdict::Fine);
    }

    #[test]
    fn the_clock_of_paper_goes_over_the_one_that_is_left_in_the_world() {
        let of_paper = "world/dimensions/minecraft/overworld/data/minecraft/world_clocks.dat";
        let of_world = "world/data/minecraft/world_clocks.dat";
        let clock = |over| Move {
            over,
            ..moved(of_paper, of_world)
        };
        let folder = Folder::with_world("world", &fixtures::as_26_4_1());
        folder.write(of_paper, b"day 12");
        // Nothing is there to put aside.
        let alone = Verdict::Moves(vec![clock(false)]);
        assert_eq!(folder.verdict("world", Paper, Vanilla), alone);
        // Paper leaves one at 0 where the others keep theirs.
        folder.write(of_world, b"day 0");
        let over = Verdict::Moves(vec![clock(true)]);
        assert_eq!(folder.verdict("world", Purpur, Fabric), over);
        // No other file may lie at both places.
        let weather = "world/data/minecraft/weather.dat";
        folder.write(
            "world/dimensions/minecraft/overworld/data/minecraft/weather.dat",
            b"x",
        );
        folder.write(weather, b"x");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            Verdict::Refused(Why::InTheWay(weather.to_string()))
        );
        // The way back is Paper's own: it takes the clock over as the others.
        let folder = Folder::with_world("world", &fixtures::as_26_4_1());
        folder.write(of_world, b"day 12");
        assert_eq!(folder.verdict("world", Vanilla, Paper), Verdict::Fine);
    }

    #[test]
    fn only_files_go_as_files_and_only_folders_as_dimensions() {
        let refused = |at: &str| Verdict::Refused(Why::InTheWay(at.to_string()));
        let of_paper = "world/dimensions/minecraft/overworld/data/minecraft";
        // A folder of the clock's name where the clock goes: it would go
        // aside with all in it.
        let folder = Folder::with_world("world", &fixtures::as_26_4_1());
        folder.write(&format!("{of_paper}/world_clocks.dat"), b"day 12");
        folder.write("world/data/minecraft/world_clocks.dat/mine.txt", b"mine");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            refused("world/data/minecraft/world_clocks.dat")
        );
        // Or where it comes from, as for any of the six.
        let folder = Folder::with_world("world", &fixtures::as_26_4_1());
        folder.write(&format!("{of_paper}/weather.dat/mine.txt"), b"mine");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            refused(&format!("{of_paper}/weather.dat"))
        );
        // A file where a dimension is looked for, either way.
        let folder = Folder::with_world("world", &fixtures::as_1_20_1());
        folder.write("world_nether/DIM-1", b"a file");
        assert_eq!(
            folder.verdict("world", Paper, Vanilla),
            refused("world_nether/DIM-1")
        );
        let folder = Folder::with_world("world", &fixtures::as_1_20_1());
        folder.write("world/DIM1", b"a file");
        folder.mkdir("world_the_end");
        assert_eq!(
            folder.verdict("world", Vanilla, Paper),
            refused("world/DIM1")
        );
    }

    #[test]
    fn a_file_that_is_marked_so_goes_over_the_one_that_is_there() {
        let folder = Folder::with_world("world", &fixtures::as_26_4_1());
        folder.write("world/a.dat", b"a");
        folder.write("world/data/a.dat", b"made anew");
        let place = |over| Move {
            over,
            ..moved("world/a.dat", "world/data/a.dat")
        };
        let root = folder.0.path().to_path_buf();
        assert_eq!(
            moves_among(&root, vec![place(false)], Are::Files).unwrap(),
            Verdict::Refused(Why::InTheWay("world/data/a.dat".to_string()))
        );
        assert_eq!(
            moves_among(&root, vec![place(true)], Are::Files).unwrap(),
            Verdict::Moves(vec![place(true)])
        );
        std::fs::remove_file(folder.path("world/data/a.dat")).unwrap();
        assert_eq!(
            moves_among(&root, vec![place(true)], Are::Files).unwrap(),
            Verdict::Moves(vec![place(false)])
        );
        folder.write("world/data/a.dat", b"made anew");
        // Never through a file where a folder has to be.
        folder.write("world/b.dat", b"b");
        let through = Move {
            over: true,
            ..moved("world/b.dat", "world/a.dat/b.dat")
        };
        assert_eq!(
            moves_among(&root, vec![through], Are::Files).unwrap(),
            Verdict::Refused(Why::InTheWay("world/a.dat".to_string()))
        );
    }

    #[test]
    fn what_was_never_tried_is_refused() {
        let never = Verdict::Refused(Why::NotTried);
        let folder = split("world", &fixtures::as_1_20_1());
        for other in ALL.into_iter().filter(|&kind| kind != Arclight) {
            assert_eq!(folder.verdict("world", Arclight, other), never);
            assert_eq!(folder.verdict("world", other, Arclight), never);
        }
        for from in FIVE.into_iter().chain([Paper, Purpur]) {
            assert_eq!(folder.verdict("world", from, Spigot), never, "{from:?}");
        }

        let folder = Folder::with_world("world", &fixtures::as_26_4_1());
        for to in ALL.into_iter().filter(|&kind| kind != Spigot) {
            let expected = if to == Arclight {
                Why::NotTried
            } else {
                Why::SpigotWorld
            };
            assert_eq!(
                folder.verdict("world", Spigot, to),
                Verdict::Refused(expected),
                "{to:?}"
            );
        }
    }

    #[test]
    fn the_older_level_file_counts_where_the_newer_one_is_gone() {
        // As after a save that broke off: the game then loads the older one.
        let folder = split("world", &fixtures::as_1_20_1());
        fs::rename(
            folder.path("world/level.dat"),
            folder.path("world/level.dat_old"),
        )
        .unwrap();
        assert_eq!(folder.verdict("world", Paper, Vanilla), dimensions("world"));
    }

    #[test]
    fn a_level_file_that_cannot_be_read_is_an_error() {
        let folder = split("world", b"broken");
        let got = folder.moves("world", Paper, Vanilla);
        assert!(matches!(got, Err(Error::BadLevelFile(_))), "{got:?}");
    }

    #[test]
    fn a_world_name_that_leads_out_of_the_folder_is_refused() {
        let folder = Folder::new();
        let got = folder.moves("../world", Paper, Vanilla);
        assert!(matches!(got, Err(Error::BadName(_))), "{got:?}");
    }

    #[test]
    fn nothing_is_moved_into_a_folder_the_server_loads_programs_from() {
        for name in ["plugins", "Versions", "libraries/world"] {
            let folder = split(name, &fixtures::as_1_20_1());
            let got = folder.moves(name, Paper, Vanilla);
            assert!(
                matches!(&got, Err(Error::WorldLoadsPrograms(named)) if named == name),
                "{name}: {got:?}"
            );
            // Where nothing of a world moves, its name is not asked about.
            assert_eq!(folder.verdict(name, Paper, Purpur), Verdict::Fine, "{name}");
        }
    }

    #[test]
    fn nothing_is_moved_through_a_link() {
        let junction = |folder: &Folder, link: &str, target: &str| {
            fs::rename(folder.path(link), folder.path(target)).unwrap();
            // `mklink` takes a `/` for the start of an option.
            let at = |at: &str| folder.path(at).display().to_string().replace('/', "\\");
            let made = Command::new("cmd")
                .args(["/C", "mklink", "/J", &at(link), &at(target)])
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        };
        for link in ["world", "world_nether", "world_nether/DIM-1"] {
            let folder = split("world", &fixtures::as_1_20_1());
            junction(&folder, link, "elsewhere");
            let got = folder.moves("world", Paper, Vanilla);
            assert!(
                matches!(&got, Err(Error::WorldIsLink(at)) if at == link),
                "{link}: {got:?}"
            );
        }
        // And nothing into one.
        let folder = overworld_data(&fixtures::as_26_4_1());
        folder.mkdir("world/data");
        junction(&folder, "world/data", "elsewhere");
        let got = folder.moves("world", Paper, Vanilla);
        assert!(
            matches!(&got, Err(Error::WorldIsLink(at)) if at == "world/data"),
            "{got:?}"
        );
    }
}

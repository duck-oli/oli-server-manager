//! What server a server pack is for: by what `import` knows a server folder by,
//! by the names of installers, by the `variables.txt` of ServerPackCreator and by
//! the `manifest.json` of CurseForge. Nothing of the pack is run.

use std::path::Path;

use serde_json::Value;

use super::archive::{Listed, Zip, check_place, extract, read_entry};
use super::read::{MANIFEST, MAX_INDEX, curseforge_list, version};
use crate::content::{Tab, tabs};
use crate::http::write_error_to_error;
use crate::import::{script_names, told};
use crate::model::ServerKind;
use crate::provider::neoforge_game;
use crate::{Error, Result};

/// The most that is unpacked of a server pack to tell its server, all together.
const MAX_LOOKED: u64 = 512 << 20;
/// The longest script, settings or file of arguments that is looked into.
const MAX_SCRIPT: u64 = 1 << 20;

pub(super) struct Told {
    pub(super) kind: ServerKind,
    pub(super) game: String,
    pub(super) build: Option<String>,
    /// Whether nobody has to be asked.
    pub(super) sure: bool,
}

/// What one of them says, as far as it does.
#[derive(Default)]
struct Claim {
    kind: Option<ServerKind>,
    game: Option<String>,
    build: Option<String>,
    /// Whether a server can be made by it: one that was found, or a name or
    /// variables with all three. The others only have to agree.
    whole: bool,
}

/// All that the files of a pack say of its server.
#[derive(Default)]
struct Said {
    /// Those of the servers that were found come first, the most likely first.
    claims: Vec<Claim>,
    /// Whether there are the settings that only a server of Purpur writes, and
    /// those that Paper and its forks write.
    purpur: bool,
    paper: bool,
    /// Whether the variables or the list name a loader the app has not.
    unknown_loader: bool,
}

/// `files` are those of the pack, each with its place in the server folder.
pub(super) fn tell(zip: &mut Zip, files: &[(&str, &Listed)]) -> Result<Told> {
    let mut said = Said::default();
    detected(zip, files, &mut said)?;
    // Installers lie right in the folder.
    let installers = files
        .iter()
        .filter(|(at, _)| !at.contains('/'))
        .filter_map(|(at, _)| installer(at));
    said.claims.extend(installers);
    let found = |name: &str| files.iter().find(|(at, _)| at.eq_ignore_ascii_case(name));
    if let Some((_, entry)) = found("variables.txt")
        && entry.size <= MAX_SCRIPT
    {
        let bytes = read_entry(zip, entry.index, entry.size, MAX_SCRIPT)?;
        variables(&String::from_utf8_lossy(&bytes), &mut said);
    }
    // One that cannot be read says nothing of the server.
    if let Some((_, entry)) = found(MANIFEST)
        && let Ok(bytes) = read_entry(zip, entry.index, entry.size, MAX_INDEX)
    {
        manifest(&bytes, &mut said);
    }
    said.purpur = found("purpur.yml").is_some();
    said.paper = found("paper.yml").is_some() || found("config/paper-global.yml").is_some();
    Ok(settle(said))
}

/// A pack is taken at its word only where all of it agrees, as far as each part
/// says something. Asking once too often costs the user a click, a wrong core
/// costs the server.
fn settle(mut said: Said) -> Told {
    // The server of Mojang lies beside every mod loader: there it says the game,
    // and not what runs.
    let modded = said
        .claims
        .iter()
        .filter_map(|claim| claim.kind)
        .any(|kind| tabs(kind).contains(&Tab::Mods));
    if modded {
        let beside = said
            .claims
            .iter_mut()
            .filter(|claim| claim.kind == Some(ServerKind::Vanilla));
        for claim in beside {
            claim.kind = None;
            claim.build = None;
            claim.whole = false;
        }
    }

    let mut all = Claim::default();
    let mut differ = said.unknown_loader;
    for claim in &said.claims {
        differ |= !agrees(&mut all.kind, &claim.kind);
        differ |= !agrees(&mut all.game, &claim.game);
        differ |= !agrees(&mut all.build, &claim.build);
    }
    if let Some(kind) = all.kind {
        differ |= said.purpur && kind != ServerKind::Purpur;
        differ |= said.paper && !matches!(kind, ServerKind::Paper | ServerKind::Purpur);
    }
    // A version of NeoForge is for one game, and the provider goes by the version:
    // the one that would be used has to fit, wherever it and the game are from.
    if all.kind == Some(ServerKind::NeoForge)
        && let Some(build) = &all.build
    {
        differ |= neoforge_game(build) != all.game;
    }

    let whole = said
        .claims
        .iter()
        .any(|claim| claim.whole && claim.kind == all.kind);
    if !differ
        && whole
        && let (Some(kind), Some(game)) = (all.kind, &all.game)
        // It needs to be told its mod loader.
        && kind != ServerKind::Arclight
    {
        return Told {
            kind,
            game: game.clone(),
            build: all.build,
            sure: true,
        };
    }
    // What the user finds chosen: the first that a server can be made by, or else
    // that names a kind.
    let first = said
        .claims
        .iter()
        .find(|claim| claim.whole)
        .or_else(|| said.claims.iter().find(|claim| claim.kind.is_some()));
    Told {
        kind: first
            .and_then(|claim| claim.kind)
            .unwrap_or(ServerKind::Vanilla),
        game: first
            .and_then(|claim| claim.game.clone())
            .or(all.game)
            .unwrap_or_default(),
        build: None,
        sure: false,
    }
}

/// Takes `said` into `all`. `false` if they are two different things.
fn agrees<T: Clone + PartialEq>(all: &mut Option<T>, said: &Option<T>) -> bool {
    match (&*all, said) {
        (Some(one), Some(other)) => one == other,
        (None, Some(_)) => {
            all.clone_from(said);
            true
        }
        _ => true,
    }
}

/// Whether the file at `at` is one by which `import` knows a server, and then
/// whether it is a jar, which may be long.
fn is_looked_at(at: &str) -> Option<bool> {
    let parts: Vec<&str> = at.split('/').collect();
    let is = |name: &str, wanted: &[&str]| wanted.iter().any(|one| name.eq_ignore_ascii_case(one));
    match parts[..] {
        [name]
            if Path::new(name)
                .extension()
                .is_some_and(|ending| ending.eq_ignore_ascii_case("jar")) =>
        {
            Some(true)
        }
        // What the older forks of Paper are told apart by is that they are there.
        [name]
            if is(
                name,
                &["run.bat", "user_jvm_args.txt", "purpur.yml", "paper.yml"],
            ) =>
        {
            Some(false)
        }
        [folder, name] if is(folder, &["config"]) && is(name, &["paper-global.yml"]) => Some(false),
        // In any case, as Windows finds them.
        [libraries, net, group, _, _, name]
            if is(libraries, &["libraries"])
                && is(net, &["net"])
                && is(group, &["neoforged", "minecraftforge"])
                && is(name, &["win_args.txt"]) =>
        {
            Some(false)
        }
        _ => None,
    }
}

/// What `import` tells of a server folder, asked of the files of the pack that it
/// reads, which are unpacked on the side for that.
fn detected(zip: &mut Zip, files: &[(&str, &Listed)], said: &mut Said) -> Result<()> {
    let side = tempfile::tempdir().map_err(|error| write_error_to_error(error.kind()))?;
    let mut left = MAX_LOOKED;
    // The small ones first, so that large jars leave room for them.
    for jars in [false, true] {
        let limit = if jars { MAX_LOOKED } else { MAX_SCRIPT };
        for &(at, entry) in files {
            if is_looked_at(at) != Some(jars) || entry.size > limit || entry.size > left {
                continue;
            }
            left -= entry.size;
            check_place(at)?;
            let to = side.path().join(at);
            extract(zip, entry.index, entry.size, &to, &mut |_| {
                Ok::<_, Error>(())
            })?;
        }
    }

    let usable = |text: Option<String>| text.as_deref().and_then(version);
    // Every server that there is, not only the most likely one.
    let found = told(side.path()).into_iter();
    said.claims.extend(found.map(|(kind, game, build)| Claim {
        kind,
        game: usable(game),
        // Of one that is not known, the version may still say the game.
        build: usable(build).filter(|_| kind.is_some()),
        whole: kind.is_some(),
    }));
    // The script names what it starts, also where that is not in the pack.
    if let Ok(script) = std::fs::read(side.path().join("run.bat")) {
        let named = script_names(&String::from_utf8_lossy(&script)).into_iter();
        said.claims.extend(named.map(|(kind, game, build)| Claim {
            kind: Some(kind),
            game: usable(game),
            build: usable(build),
            whole: false,
        }));
    }
    Ok(())
}

/// A version of the game or of a loader, if the text is one and not a word.
fn number(text: &str) -> Option<String> {
    version(text).filter(|text| text.starts_with(char::is_numeric))
}

/// A loader with both versions, if each is one.
fn all_of(kind: ServerKind, game: &str, build: &str) -> Option<Claim> {
    Some(Claim {
        kind: Some(kind),
        game: Some(number(game)?),
        build: Some(number(build)?),
        whole: true,
    })
}

/// A loader that is named without all of it.
fn named(kind: ServerKind, game: Option<String>) -> Claim {
    Claim {
        kind: Some(kind),
        game,
        ..Claim::default()
    }
}

/// What the name of an installer in the server folder says. `None` for the name
/// of something else.
fn installer(name: &str) -> Option<Claim> {
    let name = name.to_ascii_lowercase();
    let stem = name.strip_suffix(".jar")?;
    // What Fabric's own site gives: `fabric-server-mc.<game>-loader.<build>-launcher.<x>`.
    if let Some(rest) = stem.strip_prefix("fabric-server-mc.") {
        let all = rest.split_once("-loader.").and_then(|(game, rest)| {
            let (build, _) = rest.split_once("-launcher.")?;
            all_of(ServerKind::Fabric, game, build)
        });
        return Some(all.unwrap_or_else(|| named(ServerKind::Fabric, None)));
    }
    if !stem.contains("installer") {
        return None;
    }
    let (rest, kind) = [
        ("neoforge-", ServerKind::NeoForge),
        ("forge-", ServerKind::Forge),
        ("fabric-", ServerKind::Fabric),
        ("quilt-", ServerKind::Quilt),
    ]
    .into_iter()
    .find_map(|(prefix, kind)| Some((stem.strip_prefix(prefix)?, kind)))?;
    let versions = rest.strip_suffix("-installer");
    let all = versions.and_then(|versions| match kind {
        // `<game>-<build>`, and the game once more for 1.7.10 and its like.
        ServerKind::Forge => {
            let mut parts = versions.split('-');
            let (game, build) = (parts.next()?, parts.next()?);
            let more = parts.next();
            let usual = more.is_none_or(|more| more == game) && parts.next().is_none();
            all_of(kind, game, build).filter(|_| usual)
        }
        ServerKind::NeoForge => all_of(kind, &neoforge_game(versions)?, versions),
        _ => None,
    });
    Some(all.unwrap_or_else(|| {
        // Forge's may still say the game, which begins with `1.`.
        let game = versions
            .filter(|_| kind == ServerKind::Forge)
            .and_then(|versions| versions.split('-').next())
            .filter(|game| game.starts_with("1."))
            .and_then(number);
        named(kind, game)
    }))
}

/// The mod loader of this name, in any case.
fn loader_named(name: &str) -> Option<ServerKind> {
    [
        ("forge", ServerKind::Forge),
        ("neoforge", ServerKind::NeoForge),
        ("fabric", ServerKind::Fabric),
        ("quilt", ServerKind::Quilt),
    ]
    .into_iter()
    .find_map(|(known, kind)| name.eq_ignore_ascii_case(known).then_some(kind))
}

/// Takes what the `manifest.json` of CurseForge says of the server: the game and
/// the primary mod loaders, such as `forge-47.2.0`. It only has to agree with the
/// rest, so it makes no server by itself.
fn manifest(bytes: &[u8], said: &mut Said) {
    let Some(json) = curseforge_list(bytes) else {
        return;
    };
    let minecraft = &json["minecraft"];
    let loaders = minecraft["modLoaders"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    // Each that is marked, or the only one.
    let mut primary: Vec<&Value> = loaders
        .iter()
        .filter(|loader| loader["primary"] == true)
        .collect();
    if primary.is_empty()
        && let [only] = loaders
    {
        primary.push(only);
    }
    let game = minecraft["version"].as_str().and_then(number);
    // The game counts also where no loader is named.
    said.claims.push(Claim {
        game: game.clone(),
        ..Claim::default()
    });
    for loader in primary {
        let Some(id) = loader["id"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        let (name, build) = id.split_once('-').unwrap_or((id, ""));
        let kind = loader_named(name);
        said.unknown_loader |= kind.is_none();
        said.claims.push(Claim {
            kind,
            game: game.clone(),
            build: number(build),
            whole: false,
        });
    }
}

/// Takes what the `variables.txt` of ServerPackCreator says: lines of `KEY=value`,
/// the value in quotes or not. Each of them counts, whatever the others are.
fn variables(text: &str, said: &mut Said) {
    let value = |key: &str| {
        let text = text.trim_start_matches('\u{feff}');
        // The last of a key counts, as for the script that reads it.
        let found = text.lines().rev().find_map(|line| {
            let (name, value) = line.split_once('=')?;
            if !name.trim().eq_ignore_ascii_case(key) {
                return None;
            }
            let value = value.trim();
            let bare = ['"', '\'']
                .iter()
                .find_map(|&quote| value.strip_prefix(quote)?.strip_suffix(quote));
            Some(bare.unwrap_or(value))
        });
        found.filter(|value| !value.is_empty())
    };
    let loader = value("MODLOADER");
    let kind = loader.and_then(loader_named);
    let game = value("MINECRAFT_VERSION").and_then(number);
    let build = value("MODLOADER_VERSION").and_then(number);
    said.unknown_loader |= loader.is_some() && kind.is_none();
    said.claims.push(Claim {
        whole: kind.is_some() && game.is_some() && build.is_some(),
        kind,
        game,
        build,
    });
}

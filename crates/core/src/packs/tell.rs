//! What server a server pack is for: by what `import` knows a server folder by,
//! by the names of installers, and by the `variables.txt` of ServerPackCreator.
//! Nothing of the pack is run.

use std::path::Path;

use super::archive::{Listed, Zip, check_place, extract, read_entry};
use super::read::version;
use crate::http::write_error_to_error;
use crate::import::told;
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
}

/// What a name or the variables say.
enum Said {
    /// The loader and both versions.
    All(Claim),
    /// A loader is meant, but not all of it is said. `None` for one the app has
    /// not.
    Loader(Option<ServerKind>),
}

/// `files` are those of the pack, each with its place in the server folder.
pub(super) fn tell(zip: &mut Zip, files: &[(&str, &Listed)]) -> Result<Told> {
    let found = detected(zip, files)?;
    // Installers lie right in the folder.
    let mut said: Vec<Said> = files
        .iter()
        .filter(|(at, _)| !at.contains('/'))
        .filter_map(|(at, _)| installer(at))
        .collect();
    let listed = files
        .iter()
        .find(|(at, _)| at.eq_ignore_ascii_case("variables.txt"));
    if let Some((_, entry)) = listed
        && entry.size <= MAX_SCRIPT
    {
        let bytes = read_entry(zip, entry.index, entry.size, MAX_SCRIPT)?;
        said.extend(variables(&String::from_utf8_lossy(&bytes)));
    }
    Ok(settle(found, said))
}

/// Puts together what was found and said. Where two say different things, the
/// user is asked.
fn settle(mut found: Claim, said: Vec<Said>) -> Told {
    let mut claims = Vec::new();
    let mut named = Vec::new();
    for one in said {
        match one {
            Said::All(claim) => claims.push(claim),
            Said::Loader(kind) => named.push(kind),
        }
    }
    // The server of Mojang lies beside every server with mods: it says the game,
    // and not what runs on it.
    let loader_is_said = !claims.is_empty() || !named.is_empty();
    if found.kind == Some(ServerKind::Vanilla) && loader_is_said {
        found.kind = None;
        found.build = None;
    }
    claims.insert(0, found);

    let mut all = Claim::default();
    let mut differ = false;
    for claim in &claims {
        differ |= !agrees(&mut all.kind, &claim.kind);
        differ |= !agrees(&mut all.game, &claim.game);
        differ |= !agrees(&mut all.build, &claim.build);
    }
    let named_other = |kind| named.iter().flatten().any(|other| *other != kind);
    differ |= all.kind.is_some_and(named_other);

    if !differ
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
    // What the user finds chosen: the first that names a kind, with its game.
    let first = claims.iter().find(|claim| claim.kind.is_some());
    Told {
        kind: first
            .and_then(|claim| claim.kind)
            .or_else(|| named.iter().flatten().next().copied())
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
        [
            "libraries",
            "net",
            "neoforged" | "minecraftforge",
            _,
            _,
            "win_args.txt",
        ] => Some(false),
        _ => None,
    }
}

/// What `import` tells of a server folder, asked of the files of the pack that it
/// reads, which are unpacked on the side for that.
fn detected(zip: &mut Zip, files: &[(&str, &Listed)]) -> Result<Claim> {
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

    let found = told(side.path());
    let usable = |text: &Option<String>| text.as_deref().and_then(version);
    Ok(match found.first() {
        // The most likely one.
        Some((Some(kind), game, build)) => Claim {
            kind: Some(*kind),
            game: usable(game),
            build: usable(build),
        },
        // Of one that is not known, the server of Mojang may still say the game.
        _ => Claim {
            game: found.iter().find_map(|(_, game, _)| usable(game)),
            ..Claim::default()
        },
    })
}

/// A loader with both versions, if each is one.
fn all_of(kind: ServerKind, game: &str, build: &str) -> Option<Said> {
    let number = |text: &str| version(text).filter(|text| text.starts_with(char::is_numeric));
    Some(Said::All(Claim {
        kind: Some(kind),
        game: Some(number(game)?),
        build: Some(number(build)?),
    }))
}

/// What the name of an installer in the server folder says. `None` for the name
/// of something else.
fn installer(name: &str) -> Option<Said> {
    let name = name.to_ascii_lowercase();
    let stem = name.strip_suffix(".jar")?;
    // What Fabric's own site gives: `fabric-server-mc.<game>-loader.<build>-launcher.<x>`.
    if let Some(rest) = stem.strip_prefix("fabric-server-mc.") {
        let all = rest.split_once("-loader.").and_then(|(game, rest)| {
            let (build, _) = rest.split_once("-launcher.")?;
            all_of(ServerKind::Fabric, game, build)
        });
        return Some(all.unwrap_or(Said::Loader(Some(ServerKind::Fabric))));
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
    let all = rest
        .strip_suffix("-installer")
        .and_then(|versions| match kind {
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
    Some(all.unwrap_or(Said::Loader(Some(kind))))
}

/// What the `variables.txt` of ServerPackCreator says: lines of `KEY=value`, the
/// value in quotes or not. `None` if it names no loader.
fn variables(text: &str) -> Option<Said> {
    let value = |key: &str| {
        let text = text.trim_start_matches('\u{feff}');
        // The last of a key counts, as for the script that reads it.
        text.lines().rev().find_map(|line| {
            let (name, value) = line.split_once('=')?;
            if !name.trim().eq_ignore_ascii_case(key) {
                return None;
            }
            let value = value.trim();
            let bare = ['"', '\'']
                .iter()
                .find_map(|&quote| value.strip_prefix(quote)?.strip_suffix(quote));
            Some(bare.unwrap_or(value))
        })
    };
    let loader = value("MODLOADER")?;
    let kind = [
        ("forge", ServerKind::Forge),
        ("neoforge", ServerKind::NeoForge),
        ("fabric", ServerKind::Fabric),
        ("quilt", ServerKind::Quilt),
    ]
    .into_iter()
    .find_map(|(name, kind)| loader.eq_ignore_ascii_case(name).then_some(kind));
    let all = kind.and_then(|kind| {
        all_of(
            kind,
            value("MINECRAFT_VERSION")?,
            value("MODLOADER_VERSION")?,
        )
    });
    Some(all.unwrap_or(Said::Loader(kind)))
}

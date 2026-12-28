//! Telling what a server folder holds by looking into its files. Nothing is run,
//! written or asked of the network, and no link is followed. The files are from
//! anyone, so what is read of each has a limit.
//!
//! The marks are those of the publishers' own files.

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::Value;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
};
use zip::ZipArchive;

use crate::config::Properties;
use crate::files::handles::is_link;
use crate::install::{relative, script_args};
use crate::java::arg_file_words;
use crate::model::{ArclightLoader, LaunchSpec, ServerKind};
use crate::paths::is_file_name;
use crate::provider::neoforge_game;

/// The largest text read from a folder or a jar, such as a `version.json` or a
/// file of arguments.
pub(super) const MAX_TEXT: u64 = 1 << 20;
/// The largest script, and the largest `eula.txt`.
pub(super) const MAX_SCRIPT: u64 = 64 * 1024;
/// The largest jar that is looked into.
const MAX_JAR: u64 = 1 << 30;
/// The most entries a jar may claim, and the most of them that are looked at.
const MAX_ENTRIES: usize = 100_000;
/// The most entries of a folder that are looked at.
const MAX_LISTED: usize = 4096;
/// The most jars that are looked into.
const MAX_JARS: usize = 64;
/// The most that is read of all the jars of a folder together.
const JAR_BUDGET: u64 = 2 << 30;
/// The longest version or build that is taken from a file.
const MAX_VERSION: usize = 64;
/// Where Forge and NeoForge put the arguments of each of their builds.
const LIBRARIES: [(&str, ServerKind); 3] = [
    ("libraries/net/neoforged/neoforge", ServerKind::NeoForge),
    // NeoForge for 1.20.1.
    ("libraries/net/neoforged/forge", ServerKind::NeoForge),
    ("libraries/net/minecraftforge/forge", ServerKind::Forge),
];
/// System properties that list library files in Forge and NeoForge arguments.
const LIBRARY_PROPERTIES: &[&str] = &["legacyClassPath"];

/// What may still be read of the jars of one folder.
#[derive(Clone)]
pub(super) struct Budget(Rc<Cell<u64>>);

impl Budget {
    fn new(bytes: u64) -> Budget {
        Budget(Rc::new(Cell::new(bytes)))
    }

    fn left(&self) -> u64 {
        self.0.get()
    }
}

impl Default for Budget {
    fn default() -> Budget {
        Budget::new(JAR_BUDGET)
    }
}

/// How likely something is the server of its folder, the most likely first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    /// It brings Forge and such along, so it comes before them.
    Arclight,
    ArgFiles,
    ForgeJar,
    Quilt,
    Fabric,
    /// Spigot, and what is made from it.
    Bukkit,
    /// Also beside what runs on it.
    Vanilla,
    Unknown,
}

/// What a file says about the server it is.
struct Facts {
    rank: Rank,
    kind: Option<ServerKind>,
    loader: Option<ArclightLoader>,
    game: Option<String>,
    build: Option<String>,
    /// From the `version.json` of the file itself.
    java: Option<u32>,
}

impl Facts {
    fn unknown() -> Facts {
        Facts {
            rank: Rank::Unknown,
            kind: None,
            loader: None,
            game: None,
            build: None,
            java: None,
        }
    }
}

/// One thing that could be started.
pub(super) struct Candidate {
    pub(super) launch: LaunchSpec,
    pub(super) kind: Option<ServerKind>,
    pub(super) loader: Option<ArclightLoader>,
    pub(super) game: Option<String>,
    pub(super) build: Option<String>,
    java: Option<u32>,
    rank: Rank,
    /// The folder's own script starts it.
    scripted: bool,
}

impl Candidate {
    fn new(launch: LaunchSpec, facts: Facts) -> Candidate {
        Candidate {
            launch,
            kind: facts.kind,
            loader: facts.loader,
            game: facts.game,
            build: facts.build,
            java: facts.java,
            rank: facts.rank,
            scripted: false,
        }
    }
}

/// What is at `relative`, which has `/` in it, below `root`: `None` also when it
/// or a folder on the way is a link.
fn walk(root: &Path, relative: &str) -> Option<(PathBuf, Metadata)> {
    let mut path = root.to_path_buf();
    let mut found = None;
    for part in relative.split('/') {
        path.push(part);
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if is_link(&metadata) {
            return None;
        }
        found = Some(metadata);
    }
    found.map(|metadata| (path, metadata))
}

/// The path of the file at `relative` below `root`, if no link leads there.
pub(super) fn plain_file(root: &Path, relative: &str) -> Option<PathBuf> {
    walk(root, relative)
        .filter(|(_, metadata)| metadata.is_file())
        .map(|(path, _)| path)
}

/// Opens a file for reading, and a link itself rather than what it leads to.
fn open(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let metadata = file.metadata()?;
    if is_link(&metadata) || !metadata.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// All of `from`, if it is no longer than `limit`.
fn read_up_to(from: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    from.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// All of the file at `path`, itself and not what a link there leads to, if it is
/// no longer than `limit`.
pub(super) fn read_whole(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    read_up_to(open(path)?, limit)
}

/// The file at `relative` below `root`, if it is one of at most `limit` bytes.
pub(super) fn read_small(root: &Path, relative: &str, limit: u64) -> Option<Vec<u8>> {
    read_whole(&plain_file(root, relative)?, limit).ok()
}

/// The names in the folder at `relative` below `root`, sorted.
fn names(root: &Path, relative: &str) -> Vec<String> {
    let folder = match relative {
        "" => Some(root.to_path_buf()),
        _ => walk(root, relative)
            .filter(|(_, metadata)| metadata.is_dir())
            .map(|(path, _)| path),
    };
    let entries = folder.and_then(|folder| std::fs::read_dir(folder).ok());
    let mut names: Vec<String> = entries
        .into_iter()
        .flatten()
        .take(MAX_LISTED)
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Whether some end of a zip in `file`, which is `length` bytes long, claims more
/// entries than a jar has. The room for them would be made before they are read.
/// Only the long form of the end can claim so many, and it is looked for wherever
/// it is, because it need not be where it should.
pub(crate) fn claims_too_many(mut file: impl Read, length: u64) -> io::Result<bool> {
    /// Of the record, up to the number of entries.
    const RECORD: usize = 40;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut kept = 0;
    loop {
        let read = file.read(&mut buffer[kept..])?;
        if read == 0 {
            return Ok(false);
        }
        let end = kept + read;
        let found = buffer[..end].windows(RECORD).any(|record| {
            record.starts_with(b"PK\x06\x06")
                && record[32..].try_into().is_ok_and(|claimed| {
                    let claimed = u64::from_le_bytes(claimed);
                    // One that claims more than there are bytes is not believed.
                    claimed > MAX_ENTRIES as u64 && claimed <= length
                })
        });
        if found {
            return Ok(true);
        }
        kept = end.min(RECORD - 1);
        buffer.copy_within(end - kept..end, 0);
    }
}

/// A jar's file, of which no more is read than the budget has.
struct Metered {
    file: File,
    budget: Budget,
}

impl Read for Metered {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.budget.left();
        if left == 0 && !buffer.is_empty() {
            return Err(io::Error::other("enough was read of the jars"));
        }
        let most = buffer
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX));
        let read = self.file.read(&mut buffer[..most])?;
        self.budget.0.set(left - read as u64);
        Ok(read)
    }
}

impl Seek for Metered {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

type Jar = ZipArchive<Metered>;

/// `None` for what is no zip, or not one to look into. One that is longer than
/// what may still be read is not: all of it is read here.
fn open_jar(path: &Path, budget: &Budget) -> Option<Jar> {
    let file = open(path).ok()?;
    let length = file.metadata().ok()?.len();
    if length > MAX_JAR || length > budget.left() {
        return None;
    }
    let mut file = Metered {
        file,
        budget: budget.clone(),
    };
    if claims_too_many(&mut file, length).ok()? {
        return None;
    }
    file.rewind().ok()?;
    ZipArchive::new(file).ok()
}

/// The text of an entry that is not too long.
fn entry_text(jar: &mut Jar, name: &str) -> Option<String> {
    let entry = jar.by_name(name).ok()?;
    let bytes = read_up_to(entry, MAX_TEXT).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn has(jar: &Jar, name: &str) -> bool {
    jar.index_for_name(name).is_some()
}

fn has_under(jar: &Jar, prefix: &str) -> bool {
    jar.file_names()
        .take(MAX_ENTRIES)
        .any(|name| name.is_ok_and(|name| name.starts_with(prefix)))
}

/// The main attributes of a manifest, with its folded lines put together.
pub(crate) fn manifest(text: &str) -> HashMap<String, String> {
    let text = text.replace("\r\n", "\n").replace("\n ", "");
    text.lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(": "))
        .map(|(key, value)| (key.to_string(), value.trim().to_string()))
        .collect()
}

/// A version or a build as a file names it, if it can be one.
fn version(text: &str) -> Option<String> {
    let usable = !text.is_empty()
        && text.len() <= MAX_VERSION
        && !text
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\');
    usable.then(|| text.to_string())
}

/// The game version and the Java that a `version.json` names.
fn version_json(text: &str) -> (Option<String>, Option<u32>) {
    let Ok(json) = serde_json::from_str::<Value>(text) else {
        return (None, None);
    };
    let game = json["id"].as_str().and_then(version);
    let java = json["java_version"]
        .as_u64()
        .and_then(|java| u32::try_from(java).ok())
        .filter(|java| (1..1000).contains(java));
    (game, java)
}

/// The version the library under `prefix` has in a `Class-Path`.
fn library_version(classpath: &str, prefix: &str) -> Option<String> {
    let after = classpath
        .split_whitespace()
        .find_map(|path| path.split_once(prefix))?
        .1;
    version(after.split_once('/')?.0)
}

/// What is between `prefix` and `.jar` in a file name that is a version.
fn name_version(name: &str, prefix: &str) -> Option<String> {
    let rest = name.strip_prefix(prefix)?.strip_suffix(".jar")?;
    rest.starts_with(|c: char| c.is_ascii_digit())
        .then(|| version(rest))?
}

/// The game and the build in `forge-<game>-<build>.jar`, however it goes on.
fn forge_name(name: &str) -> (Option<String>, Option<String>) {
    let Some(rest) = name_version(name, "forge-") else {
        return (None, None);
    };
    let mut parts = rest.split('-');
    let game = parts.next().and_then(version);
    (game, parts.next().and_then(version))
}

/// What a jar in the server folder `dir` says. `None` for an installer, which is
/// no server.
fn classify(dir: &Path, name: &str, jar: &mut Jar) -> Option<Facts> {
    let attributes = entry_text(jar, "META-INF/MANIFEST.MF")
        .map(|text| manifest(&text))
        .unwrap_or_default();
    let attribute = |key: &str| attributes.get(key).map(String::as_str);
    let main = attribute("Main-Class").unwrap_or_default();
    let classpath = attribute("Class-Path").unwrap_or_default();
    let installers = [
        "net.fabricmc.installer.Main",
        "org.quiltmc.installer.Main",
        "org.spigotmc.builder.Bootstrap",
    ];
    if has(jar, "install_profile.json") || installers.contains(&main) {
        return None;
    }
    let (game, java) = entry_text(jar, "version.json")
        .map(|text| version_json(&text))
        .unwrap_or_default();
    let is = |rank, kind, game: Option<String>, build: Option<String>| Facts {
        rank,
        kind,
        loader: None,
        game,
        build,
        java,
    };
    let fabric_launcher = [
        "net.fabricmc.loader.launch.server.FabricServerLauncher",
        "net.fabricmc.loader.impl.launch.server.FabricServerLauncher",
    ];
    let paperclips = [
        "io.papermc.paperclip.Main",
        "io.papermc.paperclip.Paperclip",
        "com.destroystokyo.paperclip.Paperclip",
    ];

    let facts = match main {
        "io.izzel.arclight.server.Launcher" => {
            arclight(jar, attribute("Implementation-Version"), java)
        }
        "net.fabricmc.installer.ServerLauncher" => {
            let install = entry_text(jar, "install.properties")
                .map(|text| Properties::parse(text.as_bytes()));
            let get = |key| install.as_ref()?.get(key).and_then(version);
            is(
                Rank::Fabric,
                Some(ServerKind::Fabric),
                get("game-version"),
                get("fabric-loader-version"),
            )
        }
        // Quilt's own loader jar starts as Fabric's does, and is not it.
        _ if fabric_launcher.contains(&main)
            && (has(jar, "fabric-server-launch.properties")
                || classpath.contains("/fabric-loader/")) =>
        {
            is(
                Rank::Fabric,
                Some(ServerKind::Fabric),
                library_version(classpath, "net/fabricmc/intermediary/"),
                library_version(classpath, "net/fabricmc/fabric-loader/"),
            )
        }
        _ if main.starts_with("org.quiltmc.") && main.ends_with("ServerLauncher") => is(
            Rank::Quilt,
            Some(ServerKind::Quilt),
            library_version(classpath, "net/fabricmc/intermediary/")
                .or_else(|| library_version(classpath, "org/quiltmc/hashed/")),
            library_version(classpath, "org/quiltmc/quilt-loader/"),
        ),
        _ if main.starts_with("net.minecraftforge.bootstrap.shim.") => {
            let (game, build) = forge_name(name);
            is(Rank::ForgeJar, Some(ServerKind::Forge), game, build)
        }
        _ if paperclips.contains(&main) => paperclip(dir, name, jar, game, java),
        "net.minecraft.bundler.Main" => {
            let list = entry_text(jar, "META-INF/versions.list").unwrap_or_default();
            if list.contains("/server-") {
                is(Rank::Vanilla, Some(ServerKind::Vanilla), game.clone(), game)
            } else {
                is(Rank::Unknown, None, game, None)
            }
        }
        "org.bukkit.craftbukkit.bootstrap.Main" => {
            let list = entry_text(jar, "META-INF/versions.list").unwrap_or_default();
            let named = list.split_once("spigot-").map(|(_, rest)| rest);
            let game = game.or_else(|| {
                let end = named?.find("-R")?;
                version(&named?[..end])
            });
            let kind = named.map(|_| ServerKind::Spigot);
            is(
                Rank::Bukkit,
                kind,
                game.clone(),
                game.filter(|_| kind.is_some()),
            )
        }
        "org.bukkit.craftbukkit.Main" => bukkit(name, jar, game, java),
        _ => match forge_jar(name, jar, &attributes) {
            Some((game, build)) => is(Rank::ForgeJar, Some(ServerKind::Forge), game, build),
            None if [
                "net.minecraft.server.MinecraftServer",
                "net.minecraft.server.Main",
            ]
            .contains(&main)
                && !has_under(jar, "org/bukkit/") =>
            {
                let game = game.or_else(|| name_version(name, "minecraft_server."));
                is(Rank::Vanilla, Some(ServerKind::Vanilla), game.clone(), game)
            }
            None => is(Rank::Unknown, None, game, None),
        },
    };
    Some(facts)
}

/// The game and build of the jar that Forge before 1.17 is started from, if this
/// is one.
fn forge_jar(
    name: &str,
    jar: &mut Jar,
    attributes: &HashMap<String, String>,
) -> Option<(Option<String>, Option<String>)> {
    let attribute = |key: &str| attributes.get(key).map(String::as_str);
    // Since 1.13 the manifest says it all.
    if let Some(args) = attribute("ServerLaunchArgs") {
        let words: Vec<&str> = args.split_whitespace().collect();
        let after = |flag| {
            let at = words.iter().position(|word| *word == flag)?;
            words.get(at + 1).copied().and_then(version)
        };
        let build = after("--fml.forgeVersion")?;
        return Some((after("--fml.mcVersion"), Some(build)));
    }
    let tweaker = attribute("Tweak-Class").or_else(|| attribute("TweakClass"));
    let wrapper = attribute("Main-Class")
        .is_some_and(|main| main.ends_with(".fml.relauncher.ServerLaunchWrapper"));
    if !(wrapper || tweaker.is_some_and(|class| class.ends_with(".FMLTweaker"))) {
        return None;
    }
    // Its `version.json`, if it has one, is that of a game's profile.
    let profile = entry_text(jar, "version.json").and_then(|text| version_json(&text).0);
    let told = profile.as_deref().and_then(|id| id.split_once("-Forge"));
    Some(match told {
        // 1.7.10 ends in the game version once more.
        Some((game, build)) => (version(game), build.split('-').next().and_then(version)),
        None => forge_name(name),
    })
}

/// Which loader an Arclight jar is for is told by the services it offers. Its
/// installer's notes name all loaders alike.
fn arclight(jar: &mut Jar, implementation: Option<&str>, java: Option<u32>) -> Facts {
    let loaders = [
        ("net.neoforged.", "neoforge", ArclightLoader::NeoForge),
        ("net.minecraftforge.", "forge", ArclightLoader::Forge),
        ("net.fabricmc.", "fabric", ArclightLoader::Fabric),
    ];
    let loader = loaders.into_iter().find_map(|(service, boot, loader)| {
        let found = has_under(jar, &format!("META-INF/services/{service}"))
            || has_under(jar, &format!("io/izzel/arclight/boot/{boot}/"));
        found.then_some(loader)
    });
    // `arclight-<game>-<build>`
    let named = implementation.and_then(|text| text.strip_prefix("arclight-"));
    let installer = entry_text(jar, "META-INF/installer.json")
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let game = installer
        .as_ref()
        .and_then(|json| json["installer"]["minecraft"].as_str())
        .or_else(|| Some(named?.split_once('-')?.0))
        .and_then(version);
    let build = game
        .as_ref()
        .and_then(|game| named?.strip_prefix(game.as_str())?.strip_prefix('-'))
        .and_then(version);
    Facts {
        rank: Rank::Arclight,
        kind: Some(ServerKind::Arclight),
        loader,
        game,
        build,
        java,
    }
}

/// What Paper and Purpur, and other forks of Paper, are downloaded as.
fn paperclip(
    dir: &Path,
    name: &str,
    jar: &mut Jar,
    game: Option<String>,
    java: Option<u32>,
) -> Facts {
    let forks = [("purpur", ServerKind::Purpur), ("paper", ServerKind::Paper)];
    // Since 1.18 it names the jar it makes.
    let (kind, game) = if has(jar, "META-INF/versions.list") {
        let list = entry_text(jar, "META-INF/versions.list").unwrap_or_default();
        let made = forks
            .into_iter()
            .find(|(fork, _)| list.contains(&format!("/{fork}-")));
        (made.map(|(_, kind)| kind), game)
    } else {
        // Before that the forks look alike: what the file is called tells them
        // apart, or else what the server wrote.
        let called = forks
            .into_iter()
            .find(|(fork, _)| name.starts_with(&format!("{fork}-")))
            .map(|(_, kind)| kind);
        let wrote = |file| plain_file(dir, file).is_some();
        let kind = called.or_else(|| {
            if wrote("purpur.yml") {
                Some(ServerKind::Purpur)
            } else if wrote("paper.yml") || wrote("config/paper-global.yml") {
                Some(ServerKind::Paper)
            } else {
                None
            }
        });
        let patch = entry_text(jar, "patch.properties");
        let patched = patch
            .map(|text| Properties::parse(text.as_bytes()))
            .and_then(|patch| patch.get("version").and_then(version));
        (kind, game.or(patched))
    };
    // `paper-<game>-<build>.jar`, as it is downloaded.
    let build = forks
        .into_iter()
        .find(|&(_, fork)| Some(fork) == kind)
        .zip(game.as_ref())
        .and_then(|((fork, _), game)| {
            let build = name.strip_prefix(&format!("{fork}-{game}-"))?;
            let build = build.strip_suffix(".jar")?;
            let number = !build.is_empty() && build.bytes().all(|b| b.is_ascii_digit());
            number.then(|| version(build))?
        });
    Facts {
        rank: Rank::Bukkit,
        kind,
        loader: None,
        game,
        build,
        java,
    }
}

/// A whole server made from CraftBukkit: Spigot before 1.18, or a jar that a
/// Paperclip made.
fn bukkit(name: &str, jar: &mut Jar, game: Option<String>, java: Option<u32>) -> Facts {
    let kind = if has_under(jar, "org/purpurmc/") || has_under(jar, "net/pl3x/") {
        Some(ServerKind::Purpur)
    } else if has_under(jar, "com/destroystokyo/paper/") || has_under(jar, "io/papermc/paper/") {
        Some(ServerKind::Paper)
    } else if has_under(jar, "org/spigotmc/") {
        Some(ServerKind::Spigot)
    } else {
        None
    };
    let game = game.or_else(|| {
        if kind != Some(ServerKind::Spigot) {
            return None;
        }
        let pom = entry_text(jar, "META-INF/maven/org.spigotmc/spigot/pom.properties")
            .map(|text| Properties::parse(text.as_bytes()));
        let built = pom.and_then(|pom| {
            let version = pom.get("version")?;
            version.split_once("-R").map(|(game, _)| game.to_string())
        });
        built
            .as_deref()
            .and_then(version)
            .or_else(|| name_version(name, "spigot-"))
    });
    Facts {
        rank: Rank::Bukkit,
        kind,
        loader: None,
        build: game.clone().filter(|_| kind == Some(ServerKind::Spigot)),
        game,
        java,
    }
}

/// Whether the text of an argument file is one of Forge or NeoForge, as `kind`
/// says: whether a word of it names that one as the publisher's own files do.
fn names_it(text: &str, kind: ServerKind) -> bool {
    let forge = kind != ServerKind::NeoForge;
    let (group, targets): (_, &[_]) = if forge {
        (
            "minecraftforge",
            &["forge_server", "forgeserver", "fmlserver"],
        )
    } else {
        ("neoforged", &["neoforgeserver", "forgeserver"])
    };
    let package = format!("net.{group}");
    let classes = format!("{package}.");
    let library = format!("net/{group}/");
    let below = format!("/{library}");
    let names_library = |paths: &str| {
        paths.split([';', '=']).any(|path| {
            let path = path.replace('\\', "/");
            path.ends_with(".jar") && (path.starts_with(&library) || path.contains(&below))
        })
    };
    let mut before = "";
    for word in &arg_file_words(text) {
        let word = word.as_str();
        let named = match (before, word.strip_prefix("-D")) {
            ("--launchTarget", _) => targets.contains(&word),
            // The jar that Forge since 1.17 is started with.
            ("-jar", None) => {
                let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
                forge && name.starts_with("forge-") && name.ends_with("-shim.jar")
            }
            ("-jar", Some(_)) => false,
            (_, Some(property)) => property.split_once('=').is_some_and(|(name, value)| {
                LIBRARY_PROPERTIES.contains(&name) && names_library(value)
            }),
            // A class of theirs, or a library of theirs among the paths.
            (_, None) => word == package || word.starts_with(&classes) || names_library(word),
        };
        if named {
            return true;
        }
        before = word;
    }
    false
}

/// What the arguments of a Forge or NeoForge build say: the folder they are in
/// names the build, if they are about it.
fn arg_facts(dir: &Path, files: &[String]) -> Facts {
    let build = files.iter().find_map(|file| {
        let (folder, name) = file.rsplit_once('/')?;
        let (root, build) = folder.rsplit_once('/')?;
        let (_, kind) = LIBRARIES.into_iter().find(|(known, _)| *known == root)?;
        (name == "win_args.txt").then_some((file, root, kind, build))
    });
    // Unless they say what they are of, it is not known to be a server.
    let mut facts = Facts::unknown();
    let Some((file, root, kind, build)) = build else {
        return facts;
    };
    let text = read_small(dir, file, MAX_TEXT).unwrap_or_default();
    if !names_it(&String::from_utf8_lossy(&text), kind) {
        return facts;
    }
    facts.rank = Rank::ArgFiles;
    facts.kind = Some(kind);
    (facts.game, facts.build) = folder_facts(root, build);
    facts
}

/// The game and the build that the folder `build` below `root`, one of
/// `LIBRARIES`, is for.
fn folder_facts(root: &str, build: &str) -> (Option<String>, Option<String>) {
    if root.ends_with("/neoforge") {
        (neoforge_game(build), version(build))
    } else if let Some((game, build)) = build.split_once('-') {
        (version(game), version(build))
    } else {
        (None, None)
    }
}

/// What the files of arguments that a `run.bat` names are for, told by the folders
/// they are in, whether they are there or not. The script of a server pack has to
/// agree with the rest of it.
pub(crate) fn script_names(script: &str) -> Vec<(ServerKind, Option<String>, Option<String>)> {
    script_args(script)
        .into_iter()
        .flatten()
        .filter_map(|file| {
            let parts: Vec<&str> = file
                .split(['/', '\\'])
                .filter(|part| !matches!(*part, "" | "."))
                .collect();
            let [above @ .., build, name] = &parts[..] else {
                return None;
            };
            if !name.eq_ignore_ascii_case("win_args.txt") {
                return None;
            }
            let above = above.join("/");
            let (root, kind) = LIBRARIES
                .into_iter()
                .find(|(root, _)| root.eq_ignore_ascii_case(&above))?;
            let (game, build) = folder_facts(root, build);
            Some((kind, game, build))
        })
        .collect()
}

/// Whether every one of these is a file of the folder that Java can be given.
fn startable(dir: &Path, files: &[String]) -> bool {
    !files.is_empty()
        && files
            .iter()
            .all(|file| !file.starts_with(['-', '@']) && plain_file(dir, file).is_some())
}

/// The argument files of `run.bat`, and of every other build in the libraries.
fn arg_candidates(dir: &Path) -> Vec<Candidate> {
    let mut found: Vec<Candidate> = Vec::new();
    let add = |found: &mut Vec<Candidate>, files: Vec<String>, scripted| {
        let facts = arg_facts(dir, &files);
        let launch = LaunchSpec::ArgFiles { files };
        if !found.iter().any(|other| other.launch == launch) {
            let mut candidate = Candidate::new(launch, facts);
            candidate.scripted = scripted;
            found.push(candidate);
        }
    };
    let script = read_small(dir, "run.bat", MAX_SCRIPT).unwrap_or_default();
    let script = String::from_utf8_lossy(&script);
    let named: Option<Vec<String>> = script_args(&script).and_then(|files| {
        let files = files.into_iter();
        files.map(|file| relative(file, "run.bat").ok()).collect()
    });
    if let Some(files) = named
        && startable(dir, &files)
    {
        add(&mut found, files, true);
    }
    let own = "user_jvm_args.txt".to_string();
    let own = plain_file(dir, &own).is_some().then_some(own);
    for (root, _) in LIBRARIES {
        for build in names(dir, root) {
            let args = format!("{root}/{build}/win_args.txt");
            if relative(&args, "a folder").is_ok() && plain_file(dir, &args).is_some() {
                add(
                    &mut found,
                    own.iter().cloned().chain([args]).collect(),
                    false,
                );
            }
        }
    }
    found
}

/// The numbers in a version, to tell the newer of two.
fn numbers(version: &Option<String>) -> Vec<u64> {
    version
        .as_deref()
        .unwrap_or_default()
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

/// Everything in the server folder `dir` that could be started, the most likely
/// first.
pub(super) fn scan(dir: &Path, budget: &Budget) -> Vec<Candidate> {
    let mut found = arg_candidates(dir);
    let jars = names(dir, "")
        .into_iter()
        .filter(|name| {
            let (_, extension) = name.rsplit_once('.').unwrap_or_default();
            extension.eq_ignore_ascii_case("jar")
                && is_file_name(name)
                && !name.starts_with(['-', '@'])
        })
        .filter_map(|name| Some((plain_file(dir, &name)?, name)))
        .take(MAX_JARS);
    for (path, name) in jars {
        let facts = match open_jar(&path, budget) {
            Some(mut jar) => match classify(dir, &name, &mut jar) {
                // What was cut short says nothing for sure.
                _ if budget.left() == 0 => Some(Facts::unknown()),
                facts => facts,
            },
            // A damaged jar is one that nothing is known of.
            None => Some(Facts::unknown()),
        };
        if let Some(facts) = facts {
            found.push(Candidate::new(LaunchSpec::Jar { file: name }, facts));
        }
    }

    // A launch jar of Fabric or Quilt need not name the game: Mojang's jar
    // beside it does.
    let mut games: Vec<String> = found
        .iter()
        .filter(|candidate| candidate.kind == Some(ServerKind::Vanilla))
        .filter_map(|candidate| candidate.game.clone())
        .collect();
    games.dedup();
    if let [game] = &games[..] {
        let launchers = found
            .iter_mut()
            .filter(|candidate| matches!(candidate.rank, Rank::Fabric | Rank::Quilt));
        for candidate in launchers {
            candidate.game.get_or_insert_with(|| game.clone());
        }
    }

    // The jars are sorted by name already, which stays for what is alike.
    found.sort_by_cached_key(|candidate| {
        (
            candidate.rank,
            !candidate.scripted,
            Reverse(numbers(&candidate.game)),
            Reverse(numbers(&candidate.build)),
        )
    });
    found
}

/// What the servers that `dir` holds say they are, the most likely first: the
/// kind, the game version and the build. For a server pack, of which `dir` holds
/// the files that tell it.
pub(crate) fn told(dir: &Path) -> Vec<(Option<ServerKind>, Option<String>, Option<String>)> {
    scan(dir, &Budget::default())
        .into_iter()
        .map(|found| (found.kind, found.game, found.build))
        .collect()
}

/// The Java that the jar at `file` below `dir` names itself.
pub(super) fn jar_java(dir: &Path, file: &str, budget: &Budget) -> Option<u32> {
    let mut jar = open_jar(&plain_file(dir, file)?, budget)?;
    version_json(&entry_text(&mut jar, "version.json")?).1
}

/// The Java that the jars in `dir` name for starting `chosen`, one of `found`,
/// for this game version: its own, else that of Mojang's jar of the version.
pub(super) fn java_of(
    dir: &Path,
    found: &[Candidate],
    chosen: Option<&Candidate>,
    game: Option<&str>,
    budget: &Budget,
) -> Option<u32> {
    if let Some(java) = chosen.and_then(|chosen| chosen.java) {
        return Some(java);
    }
    let game = game?;
    let beside = found
        .iter()
        .filter(|candidate| candidate.kind == Some(ServerKind::Vanilla))
        .find(|candidate| candidate.game.as_deref() == Some(game))
        .and_then(|candidate| candidate.java);
    if beside.is_some() {
        return beside;
    }
    // Where the installers of Forge and NeoForge put it.
    if !is_file_name(game) {
        return None;
    }
    let folder = format!("libraries/net/minecraft/server/{game}");
    [
        format!("server-{game}-bundled.jar"),
        format!("server-{game}.jar"),
    ]
    .into_iter()
    .find_map(|name| jar_java(dir, &format!("{folder}/{name}"), budget))
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;

    /// Mojang's server before 1.18, large, so that about its length is read of it.
    fn large_vanilla() -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zip.start_file("META-INF/MANIFEST.MF", stored).unwrap();
        zip.write_all(b"Main-Class: net.minecraft.server.MinecraftServer\r\n")
            .unwrap();
        zip.start_file("padding", stored).unwrap();
        zip.write_all(&vec![0; 1 << 20]).unwrap();
        zip.finish().unwrap().into_inner()
    }

    /// The shapes of the real files, and what only looks like them.
    #[test]
    fn an_argument_file_is_known_by_a_word_of_it() {
        use ServerKind::{Forge, NeoForge};
        let real = [
            (
                NeoForge,
                "-p libraries/cpw/mods/a.jar;libraries/net/neoforged/JarJarFileSystems/0.4.1/J.jar",
            ),
            (
                NeoForge,
                "-DlegacyClassPath=libraries\\net\\neoforged\\loader\\4.0.45\\loader.jar",
            ),
            (
                NeoForge,
                "-classpath\nlibraries/net/neoforged/a.jar;libraries/b.jar",
            ),
            (
                NeoForge,
                "-DlibraryDirectory=libraries\nnet.neoforged.fml.startup.Server",
            ),
            (
                NeoForge,
                "--launchTarget neoforgeserver --fml.neoForgeVersion 21.1.268",
            ),
            (NeoForge, "--fml.forgeGroup net.neoforged"),
            (
                Forge,
                "-p libraries/cpw/mods/a.jar;libraries/net/minecraftforge/JarJarFileSystems/J.jar",
            ),
            (
                Forge,
                "-Djava.net.preferIPv6Addresses=system -jar forge-1.20.4-49.2.13-shim.jar\n",
            ),
            (
                Forge,
                "cpw.mods.bootstraplauncher.BootstrapLauncher\n--launchTarget forgeserver",
            ),
            (Forge, "--launchTarget forge_server"),
            (Forge, "net.minecraftforge.bootstrap.ForgeBootstrap"),
            (NeoForge, "'net.neoforged.fml.startup.Server'"),
            (
                NeoForge,
                "-classpath \"C:/my servers/libraries/net/neoforged/a.jar\"",
            ),
            (
                NeoForge,
                "\"-Dnote=a # b\" net.neoforged.fml.startup.Server",
            ),
            (Forge, "-jar 'forge-1.20.4-49.2.13-shim.jar'"),
        ];
        let not = [
            (NeoForge, "-Dnotes=notneoforged"),
            (
                NeoForge,
                "-Dnotes=\"backup net.neoforged.fml.startup.Server marker\"",
            ),
            (Forge, "-Dnotes='x --launchTarget forge_server'"),
            (NeoForge, "-Dnotes=net.neoforged.fml"),
            (NeoForge, "# libraries/net/neoforged/a.jar"),
            (NeoForge, "libraries/net/neoforgedother/a.jar"),
            (NeoForge, "-jar forge-1.20.4-49.2.13-shim.jar"),
            (Forge, "-Dnotes=notminecraftforge"),
            (Forge, "-jar server.jar"),
            (Forge, "-jar forge-notes.jar"),
            (Forge, "--launchTarget client"),
            (
                Forge,
                "-Dsee=https://maven.minecraftforge.net/net/minecraftforge/",
            ),
            (Forge, "-p libraries/net/neoforged/a.jar"),
        ];
        let wrong: Vec<_> = real
            .iter()
            .map(|case| (case, true))
            .chain(not.iter().map(|case| (case, false)))
            .filter(|((kind, text), is)| names_it(text, *kind) != *is)
            .map(|((kind, text), _)| (kind, text))
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn all_jars_of_a_folder_share_one_budget() {
        let dir = tempfile::tempdir().unwrap();
        let jar = large_vanilla();
        for name in ["a.jar", "b.jar", "c.jar"] {
            std::fs::write(dir.path().join(name), &jar).unwrap();
        }
        let kinds = |budget: u64| -> Vec<Option<ServerKind>> {
            let found = scan(dir.path(), &Budget::new(budget));
            found.iter().map(|candidate| candidate.kind).collect()
        };
        let vanilla = Some(ServerKind::Vanilla);
        let one_and_a_half = jar.len() as u64 * 3 / 2;

        assert_eq!(kinds(JAR_BUDGET), [vanilla; 3]);
        // Those that there is nothing left for are offered all the same.
        assert_eq!(kinds(one_and_a_half), [vanilla, None, None]);
    }
}

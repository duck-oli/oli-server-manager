//! What the files of a version name: the version file of Mojang and that of a loader
//! made one, and the files that are needed of it. All of it comes from outside. An
//! address is one of the publishers we know, and a name leads to a place in the folder
//! it is for, or the version is refused.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use mcsm_core::store::{read_up_to, write_atomic};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::args::{Argument, OLD_JVM, Rule, allows, chosen, with_our_class_path};
use crate::loaders::{failed, inside, is_plain, maven_path};
use crate::{Error, Result};

/// Where Mojang has its files, and what is below these names.
const MOJANG: [&str; 2] = ["mojang.com", "minecraft.net"];
/// Where the makers of the loaders have theirs.
const LOADERS: [&str; 4] = [
    "maven.fabricmc.net",
    "maven.quiltmc.org",
    "maven.neoforged.net",
    "maven.minecraftforge.net",
];
const LIBRARIES: &str = "https://libraries.minecraft.net/";
const OBJECTS: &str = "https://resources.download.minecraft.net/";
/// Far more than any library has of code of its own.
const MAX_NATIVES: u64 = 256 << 20;
const MAX_ENTRIES: usize = 4096;

/// A version file, of Mojang or of a loader.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct VersionFile {
    pub id: String,
    pub inherits_from: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    main_class: Option<String>,
    minecraft_arguments: Option<String>,
    arguments: Option<Arguments>,
    #[serde(default)]
    libraries: Vec<Library>,
    asset_index: Option<Index>,
    downloads: Option<Downloads>,
    logging: Option<Logging>,
    java_version: Option<JavaVersion>,
}

#[derive(Deserialize, Default)]
struct Arguments {
    #[serde(default)]
    game: Vec<Argument>,
    #[serde(default)]
    jvm: Vec<Argument>,
    /// Read only where it is given: what is wrong with it keeps no game from starting.
    #[serde(default, rename = "default-user-jvm")]
    of_mojang: Option<Value>,
}

#[derive(Deserialize)]
struct Library {
    name: String,
    /// Where the folders of a library begin, for one that has no `downloads`.
    url: Option<String>,
    sha1: Option<String>,
    size: Option<u64>,
    downloads: Option<LibraryFiles>,
    rules: Option<Vec<Rule>>,
    /// By system, which of the classifiers has code of its own.
    natives: Option<HashMap<String, String>>,
    extract: Option<Extract>,
}

#[derive(Deserialize)]
struct LibraryFiles {
    artifact: Option<Listed>,
    #[serde(default)]
    classifiers: HashMap<String, Listed>,
}

#[derive(Deserialize, Default)]
struct Extract {
    #[serde(default)]
    exclude: Vec<String>,
}

#[derive(Deserialize)]
struct Listed {
    #[serde(default)]
    path: String,
    #[serde(default)]
    url: String,
    sha1: Option<String>,
    size: Option<u64>,
}

#[derive(Deserialize)]
struct Index {
    id: String,
    #[serde(flatten)]
    file: Listed,
}

#[derive(Deserialize)]
struct Downloads {
    client: Option<Listed>,
}

#[derive(Deserialize)]
struct Logging {
    client: Option<Log>,
}

#[derive(Deserialize)]
struct Log {
    argument: String,
    file: Index,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JavaVersion {
    major_version: u32,
}

/// A file that is needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Wanted {
    /// Where it lies, from the folder of the game files.
    pub way: PathBuf,
    /// `None` for one that an installer has made and nobody else has.
    pub url: Option<String>,
    /// `None` if the version file does not tell it.
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

/// A library with code of its own that is unpacked.
pub(super) struct Natives {
    pub way: PathBuf,
    exclude: Vec<String>,
}

/// All that a version needs but its assets.
pub(super) struct Version {
    pub files: Vec<Wanted>,
    pub game_jar: Wanted,
    pub index: Wanted,
    pub index_id: String,
    /// In their order, without the game itself.
    pub classpath: Vec<PathBuf>,
    pub natives: Vec<Natives>,
    /// The argument that names the settings of the log, and where these are.
    pub log: Option<(String, PathBuf)>,
    pub java: u32,
    pub main_class: String,
    pub kind: String,
    /// With `${…}` still in them, as in those of the game.
    pub jvm: Vec<String>,
    /// The options that Mojang lists for the Java the version asks for.
    pub of_mojang: Option<Value>,
    pub game: Vec<String>,
}

fn bad<T>(why: &'static str) -> Result<T> {
    Err(Error::BadVersion(why))
}

/// Whether an address is one of Mojang's, or with `loaders` also of a loader's maker.
pub(super) fn check_address(url: &str, loaders: bool) -> Result<()> {
    let of = |url: &Url| {
        let host = url.host_str()?;
        let mojang = MOJANG.iter().any(|name| {
            host.strip_suffix(name)
                .is_some_and(|before| before.ends_with('.'))
        });
        let known = mojang || (loaders && LOADERS.contains(&host));
        let plain = url.username().is_empty() && url.password().is_none() && url.port().is_none();
        (known && plain && url.scheme() == "https").then_some(())
    };
    match Url::parse(url).ok().as_ref().and_then(of) {
        Some(()) => Ok(()),
        None => bad("a file is at an address that is not its publisher's"),
    }
}

fn check_sha1(sha1: &str) -> Result<()> {
    match sha1.len() == 40 && sha1.bytes().all(|it| it.is_ascii_hexdigit()) {
        true => Ok(()),
        false => bad("a hash is none"),
    }
}

impl Listed {
    /// The file with its hash, for one of which that must be told.
    fn wanted(self, way: PathBuf, loaders: bool) -> Result<Wanted> {
        check_address(&self.url, loaders)?;
        let Some(sha1) = self.sha1 else {
            return bad("a file has no hash");
        };
        check_sha1(&sha1)?;
        Ok(Wanted {
            way,
            url: Some(self.url),
            sha1: Some(sha1),
            size: self.size,
        })
    }
}

fn under(folder: &str, path: &str) -> Result<PathBuf> {
    Ok(Path::new(folder).join(inside(path.split('/'))?))
}

impl Library {
    /// What makes two libraries one: the name without its version.
    fn key(&self) -> String {
        let (name, extension) = self.name.split_once('@').unwrap_or((&self.name, "jar"));
        let mut parts: Vec<&str> = name.split(':').collect();
        if parts.len() > 2 {
            parts.remove(2);
        }
        format!("{}@{extension}", parts.join(":"))
    }

    /// Whether it is code for another processor than that of the Java there is, which is
    /// always one for x64. The rules only speak of Windows.
    fn is_for_another_processor(&self) -> bool {
        let name = self.name.split('@').next().unwrap_or_default();
        let classifier = name.split(':').nth(3).unwrap_or_default();
        ["-arm64", "-aarch64", "-aarch_64", "-x86"]
            .iter()
            .any(|other| classifier.ends_with(other))
    }

    /// Its file for the class path, `None` if it has none.
    fn file(&mut self, loaders: bool) -> Result<Option<Wanted>> {
        let Some(downloads) = &mut self.downloads else {
            if self.natives.is_some() {
                // Nothing tells of such a file.
                return Ok(None);
            }
            let path = maven_path(&self.name)?;
            let base = self.url.as_deref().unwrap_or(LIBRARIES);
            let folders = path.to_string_lossy().replace('\\', "/");
            let url = format!("{}/{folders}", base.trim_end_matches('/'));
            check_address(&url, loaders)?;
            if let Some(sha1) = &self.sha1 {
                check_sha1(sha1)?;
            }
            return Ok(Some(Wanted {
                way: Path::new("libraries").join(path),
                url: Some(url),
                sha1: self.sha1.take(),
                size: self.size,
            }));
        };
        let Some(artifact) = downloads.artifact.take() else {
            return Ok(None);
        };
        let way = under("libraries", &artifact.path)?;
        if loaders && artifact.url.is_empty() {
            // Made by the installer, which was looked at when it was laid.
            let sha1 = artifact.sha1.filter(|it| !it.is_empty());
            return Ok(Some(Wanted {
                way,
                url: None,
                sha1,
                size: artifact.size,
            }));
        }
        artifact.wanted(way, loaders).map(Some)
    }

    /// Its file with code for this Windows, for a library that is unpacked.
    fn code(&mut self, loaders: bool) -> Result<Option<Wanted>> {
        let name = self.natives.as_ref().and_then(|it| it.get("windows"));
        let (Some(name), Some(downloads)) = (name, &mut self.downloads) else {
            return Ok(None);
        };
        let name = name.replace("${arch}", "64");
        let Some(file) = downloads.classifiers.remove(&name) else {
            return bad("the code of a library is not there");
        };
        let way = under("libraries", &file.path)?;
        file.wanted(way, loaders).map(Some)
    }
}

impl Version {
    /// Makes one of the version file of the game and that of a loader. What both have is
    /// taken from the loader's. `joins` says whether a server is joined at once.
    pub fn new(game: VersionFile, loader: Option<VersionFile>, joins: bool) -> Result<Version> {
        let mut version = Version {
            files: Vec::new(),
            game_jar: match game.downloads.and_then(|it| it.client) {
                Some(client) => client.wanted(jar(&game.id), false)?,
                None => return bad("it has no game"),
            },
            index: Wanted {
                way: PathBuf::new(),
                url: None,
                sha1: None,
                size: None,
            },
            index_id: String::new(),
            classpath: Vec::new(),
            natives: Vec::new(),
            log: None,
            // Those of before had it for all of them.
            java: game.java_version.as_ref().map_or(8, |it| it.major_version),
            main_class: String::new(),
            kind: String::new(),
            jvm: Vec::new(),
            of_mojang: None,
            game: Vec::new(),
        };
        let Some(index) = game.asset_index else {
            return bad("it has no assets");
        };
        if !is_plain(&index.id) {
            return bad("its assets have a name that leads elsewhere");
        }
        let way = Path::new("assets/indexes").join(format!("{}.json", index.id));
        version.index = index.file.wanted(way, false)?;
        version.index_id = index.id;

        let (mut logging, mut line) = (game.logging, game.minecraft_arguments);
        let (mut main_class, mut kind) = (game.main_class, game.kind);
        let mut game_arguments = game.arguments.unwrap_or_default();
        // An option that another Java does not know would keep it from starting.
        let of_mojang = game_arguments.of_mojang.take();
        version.of_mojang = of_mojang.filter(|_| game.java_version.is_some());
        // Whole before a loader adds to it: an old version has none, and is started with
        // what the official launcher knows by itself.
        let mut jvm = chosen(&game_arguments.jvm, joins);
        if jvm.is_empty() {
            jvm = OLD_JVM.map(str::to_owned).to_vec();
        }
        let mut arguments = vec![game_arguments];
        let mut libraries = Vec::new();
        if let Some(loader) = loader {
            logging = loader.logging.filter(|it| it.client.is_some()).or(logging);
            line = loader.minecraft_arguments.or(line);
            main_class = loader.main_class.or(main_class);
            kind = loader.kind.or(kind);
            let loader_arguments = loader.arguments.unwrap_or_default();
            jvm.extend(chosen(&loader_arguments.jvm, joins));
            arguments.push(loader_arguments);
            libraries.extend(loader.libraries.into_iter().map(|it| (it, true)));
        }
        version.jvm = with_our_class_path(jvm);
        libraries.extend(game.libraries.into_iter().map(|it| (it, false)));

        version.main_class = main_class.unwrap_or_default();
        // It stands where Java would also take an option.
        if !version.main_class.starts_with(|c: char| c.is_alphabetic())
            || version.main_class.contains(char::is_whitespace)
        {
            return bad("it has no main class");
        }
        version.kind = kind.unwrap_or_default();
        version.add_libraries(libraries, joins)?;
        if let Some(log) = logging.and_then(|it| it.client) {
            if !is_plain(&log.file.id) {
                return bad("the settings of its log have a name that leads elsewhere");
            }
            let way = Path::new("assets/log_configs").join(&log.file.id);
            version
                .files
                .push(log.file.file.wanted(way.clone(), false)?);
            version.log = Some((log.argument, way));
        }
        version.game = line
            .iter()
            .flat_map(|line| line.split_whitespace().map(str::to_owned))
            .chain(arguments.iter().flat_map(|it| chosen(&it.game, joins)))
            .collect();
        Ok(version)
    }

    /// Adds the files of `libraries`, those of the loader first. A library can bring one
    /// for the class path, one with code that is unpacked, or both; the loader's takes the
    /// place of the game's own of the same kind.
    fn add_libraries(&mut self, libraries: Vec<(Library, bool)>, joins: bool) -> Result<()> {
        let mut of_the_loader = HashSet::new();
        // Windows makes no difference between large and small letters.
        let mut known = HashSet::new();
        for (mut library, loader) in libraries {
            if !allows(library.rules.as_deref(), joins) || library.is_for_another_processor() {
                continue;
            }
            for unpacked in [false, true] {
                let key = (library.key(), unpacked);
                if !loader && of_the_loader.contains(&key) {
                    continue;
                }
                let file = match unpacked {
                    true => library.code(loader)?,
                    false => library.file(loader)?,
                };
                let Some(file) = file else { continue };
                if loader {
                    of_the_loader.insert(key);
                }
                if !known.insert(file.way.to_string_lossy().to_lowercase()) {
                    continue;
                }
                if unpacked {
                    self.natives.push(Natives {
                        way: file.way.clone(),
                        exclude: library.extract.take().unwrap_or_default().exclude,
                    });
                } else {
                    self.classpath.push(file.way.clone());
                }
                self.files.push(file);
            }
        }
        Ok(())
    }
}

/// Where the game of the version `id` lies.
pub(super) fn jar(id: &str) -> PathBuf {
    Path::new("versions").join(id).join(format!("{id}.jar"))
}

/// The list of the assets of a version.
#[derive(Deserialize)]
pub(super) struct Assets {
    /// Set for the versions that look for the files by their names, in a folder of the
    /// launcher or in that of the game.
    #[serde(default, rename = "virtual")]
    pub is_virtual: bool,
    #[serde(default)]
    pub map_to_resources: bool,
    objects: BTreeMap<String, Object>,
}

#[derive(Deserialize)]
struct Object {
    hash: String,
    size: u64,
}

impl Assets {
    pub fn read(text: &[u8]) -> Result<Assets> {
        let Ok(assets) = serde_json::from_slice::<Assets>(text) else {
            return bad("the list of its assets cannot be read");
        };
        for object in assets.objects.values() {
            check_sha1(&object.hash)?;
        }
        Ok(assets)
    }

    /// Their files, each once.
    pub fn files(&self) -> Vec<Wanted> {
        let mut known = HashSet::new();
        self.objects
            .values()
            .filter(|object| known.insert(object.hash.to_lowercase()))
            .map(Object::wanted)
            .collect()
    }

    /// Each by its name, from the folder of the names.
    pub fn named(&self) -> Result<Vec<(PathBuf, Wanted)>> {
        self.objects
            .iter()
            .map(|(name, object)| Ok((inside(name.split('/'))?, object.wanted())))
            .collect()
    }
}

impl Object {
    fn wanted(&self) -> Wanted {
        let hash = self.hash.to_lowercase();
        let place = format!("{}/{hash}", &hash[..2]);
        Wanted {
            way: Path::new("assets/objects").join(&place),
            url: Some(format!("{OBJECTS}{place}")),
            sha1: Some(hash),
            size: Some(self.size),
        }
    }
}

/// The entry of `game` in the list of all versions: where its file is, and its hash.
pub(super) fn listed_in(manifest: &[u8], game: &str) -> Result<(String, String)> {
    #[derive(Deserialize)]
    struct Manifest {
        versions: Vec<Value>,
    }
    let Ok(manifest) = serde_json::from_slice::<Manifest>(manifest) else {
        return bad("the list of the versions cannot be read");
    };
    let entry = manifest.versions.iter().find(|entry| entry["id"] == game);
    let entry = entry.ok_or_else(|| mcsm_core::Error::UnknownVersion(game.to_owned()))?;
    let (Some(url), Some(sha1)) = (entry["url"].as_str(), entry["sha1"].as_str()) else {
        return bad("the list of the versions does not tell its file");
    };
    check_address(url, false)?;
    check_sha1(sha1)?;
    Ok((url.to_owned(), sha1.to_owned()))
}

impl Natives {
    /// Unpacks it from the folder of the game files into `folder`. What is there as it
    /// should be is not written again.
    pub fn unpack(&self, minecraft: &Path, folder: &Path) -> Result<()> {
        let jar = minecraft.join(&self.way);
        let unreadable = || Error::BadVersion("the code of a library cannot be read");
        let file = File::open(&jar).map_err(failed(&jar))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|_| unreadable())?;
        if zip.len() > MAX_ENTRIES {
            return Err(unreadable());
        }
        let mut left = MAX_NATIVES;
        for at in 0..zip.len() {
            let entry = zip.by_index(at).map_err(|_| unreadable())?;
            let name = entry.name().map_err(|_| unreadable())?.into_owned();
            let excluded = self.exclude.iter().any(|it| name.starts_with(it));
            if excluded || entry.is_dir() {
                continue;
            }
            if entry.is_symlink() {
                return Err(unreadable());
            }
            let to = folder.join(inside(name.split('/'))?);
            let mut bytes = Vec::new();
            // One more than may be, to see that there is more.
            let mut entry = entry.take(left + 1);
            entry.read_to_end(&mut bytes).map_err(|_| unreadable())?;
            left = left
                .checked_sub(bytes.len() as u64)
                .ok_or_else(unreadable)?;
            if read_up_to(&to, bytes.len() as u64).is_ok_and(|there| there == bytes) {
                continue;
            }
            let above = to.parent().expect("it is in a folder");
            std::fs::create_dir_all(above).map_err(failed(above))?;
            write_atomic(&to, &bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn more_code_than_any_library_has_is_not_unpacked() {
        let folder = tempfile::tempdir().unwrap();
        let mut zip = zip::ZipWriter::new(File::create(folder.path().join("a.jar")).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        let block = vec![0u8; 1 << 20];
        for name in ["one.dll", "two.dll"] {
            zip.start_file(name, options).unwrap();
            for _ in 0..MAX_NATIVES / 2 / block.len() as u64 + 1 {
                zip.write_all(&block).unwrap();
            }
        }
        zip.finish().unwrap();
        let natives = Natives {
            way: "a.jar".into(),
            exclude: Vec::new(),
        };
        let into = folder.path().join("into");
        let refused = natives.unpack(folder.path(), &into);
        assert!(matches!(refused, Err(Error::BadVersion(_))), "{refused:?}");
        assert!(!into.join("two.dll").exists());
    }
}

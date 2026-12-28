//! What a mod, plugin or data pack says of itself, read from the files its maker
//! put in it. Nothing in them is run or opened by a name they give, and a text
//! that is too big or does not parse tells nothing. Only the publishers' own
//! names are looked up, so a file of the pack cannot send the reading anywhere.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use saphyr_parser::{Event, Parser};
use serde_json::Value;
use toml_edit::{DocumentMut, Item};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use zip::ZipArchive;

use crate::content::Kind;
use crate::error::{Error, Result};
use crate::files::handles::is_link;

/// The most that is read of one text file.
const MAX_TEXT: u64 = 1 << 20;
/// The most entries of a zip that are looked at.
const MAX_ENTRIES: usize = 100_000;
/// What a Forge or NeoForge file writes when the version is that of the jar.
const JAR_VERSION: &str = "${file.jarVersion}";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Facts {
    pub kinds: Vec<Kind>,
    pub id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub loaders: Vec<&'static str>,
    pub makes_terrain: bool,
}

/// What a jar or a zip says of itself. An `Err` is only for a file that cannot be
/// opened; one that is no zip, or is too big to read, says nothing.
pub fn facts_of(file: &Path) -> Result<Facts> {
    let opened = open_plain(file).map_err(|source| Error::Io {
        path: file.to_path_buf(),
        source,
    })?;
    let Ok(mut archive) = ZipArchive::new(opened) else {
        return Ok(Facts::default());
    };
    if archive.len() > MAX_ENTRIES {
        return Ok(Facts::default());
    }
    Ok(gather(&mut Zip(&mut archive)))
}

/// What a folder data pack says of itself.
pub fn facts_of_folder(dir: &Path) -> Result<Facts> {
    fs::read_dir(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    Ok(gather(&mut Folder(dir.to_path_buf())))
}

/// Where the files of one mod or pack are read from: a zip or a folder. Names
/// are always fixed ones of the publishers, never taken from the pack.
trait Source {
    /// The text of the file at `name`, if it is there and not too big.
    fn text(&mut self, name: &str) -> Option<String>;
    /// Whether the folder `dir` is there, with a file or folder inside it.
    fn has_dir(&mut self, dir: &str) -> bool;
    /// Whether a folder `data/<namespace>/worldgen/` is there.
    fn has_worldgen(&mut self) -> bool;
}

struct Zip<'a>(&'a mut ZipArchive<File>);

impl Source for Zip<'_> {
    fn text(&mut self, name: &str) -> Option<String> {
        let entry = self.0.by_name(name).ok()?;
        read_text(entry)
    }

    fn has_dir(&mut self, dir: &str) -> bool {
        let prefix = format!("{dir}/");
        self.0
            .file_names()
            .any(|name| name.is_ok_and(|name| name.starts_with(&prefix)))
    }

    fn has_worldgen(&mut self) -> bool {
        self.0
            .file_names()
            .any(|name| name.is_ok_and(|name| is_worldgen_path(&name)))
    }
}

/// `data/<namespace>/worldgen/` and something under it, in a path of a zip.
fn is_worldgen_path(path: &str) -> bool {
    let mut parts = path.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("data"), Some(namespace), Some("worldgen"), Some(_)) if !namespace.is_empty()
    )
}

struct Folder(PathBuf);

impl Source for Folder {
    fn text(&mut self, name: &str) -> Option<String> {
        let file = open_plain(&self.0.join(name)).ok()?;
        read_text(file)
    }

    fn has_dir(&mut self, dir: &str) -> bool {
        plain_dir(&self.0.join(dir))
    }

    fn has_worldgen(&mut self) -> bool {
        let Ok(namespaces) = fs::read_dir(self.0.join("data")) else {
            return false;
        };
        namespaces
            .take(MAX_ENTRIES)
            .filter_map(|entry| entry.ok())
            .any(|namespace| plain_dir(&namespace.path().join("worldgen")))
    }
}

/// What one file says, before the files of a pack are put together.
#[derive(Default)]
struct Said {
    kind: Option<Kind>,
    loader: Option<&'static str>,
    id: Option<String>,
    name: Option<String>,
    version: Option<String>,
}

/// Reads the files in the order of their names' first use, so that the first
/// one to tell a name or version is the one kept.
fn gather(source: &mut impl Source) -> Facts {
    let said = [
        fabric(source),
        quilt(source),
        forge(source, "META-INF/mods.toml", "forge"),
        forge(source, "META-INF/neoforge.mods.toml", "neoforge"),
        plugin(source, "plugin.yml"),
        plugin(source, "paper-plugin.yml"),
        data_pack(source),
    ];
    let mut facts = Facts {
        makes_terrain: source.has_worldgen(),
        ..Facts::default()
    };
    for said in said.into_iter().flatten() {
        let Said {
            kind,
            loader,
            id,
            name,
            version,
        } = said;
        if let Some(kind) = kind
            && !facts.kinds.contains(&kind)
        {
            facts.kinds.push(kind);
        }
        if let Some(loader) = loader
            && !facts.loaders.contains(&loader)
        {
            facts.loaders.push(loader);
        }
        first(&mut facts.id, id);
        first(&mut facts.name, name);
        first(&mut facts.version, version);
    }
    facts
}

fn first(slot: &mut Option<String>, value: Option<String>) {
    if slot.is_none() {
        *slot = value;
    }
}

fn fabric(source: &mut impl Source) -> Option<Said> {
    let json = json(source, "fabric.mod.json")?;
    Some(Said {
        kind: Some(Kind::Mod),
        loader: Some("fabric"),
        id: text_at(&json, &["id"]),
        name: text_at(&json, &["name"]),
        version: text_at(&json, &["version"]),
    })
}

fn quilt(source: &mut impl Source) -> Option<Said> {
    let json = json(source, "quilt.mod.json")?;
    Some(Said {
        kind: Some(Kind::Mod),
        loader: Some("quilt"),
        id: text_at(&json, &["quilt_loader", "id"]),
        name: text_at(&json, &["metadata", "name"]),
        version: text_at(&json, &["quilt_loader", "version"]),
    })
}

/// A `mods.toml` of Forge or NeoForge, whose first mod is the one the jar is.
fn forge(source: &mut impl Source, name: &str, loader: &'static str) -> Option<Said> {
    let text = source.text(name)?;
    let document = body(&text).parse::<DocumentMut>().ok()?;
    let first = document
        .get("mods")
        .and_then(Item::as_array_of_tables)
        .and_then(|mods| mods.iter().next());
    let field = |key: &str| {
        first
            .and_then(|mod_table| mod_table.get(key))
            .and_then(Item::as_str)
            .and_then(kept)
    };
    let version = match field("version") {
        Some(version) if version == JAR_VERSION => implementation_version(source),
        other => other,
    };
    Some(Said {
        kind: Some(Kind::Mod),
        loader: Some(loader),
        id: field("modId"),
        name: field("displayName"),
        version,
    })
}

/// The version a jar's manifest gives, where a `mods.toml` leaves it to the jar.
fn implementation_version(source: &mut impl Source) -> Option<String> {
    let manifest = source.text("META-INF/MANIFEST.MF")?;
    // A long line is folded: its continuation starts with one space.
    let manifest = manifest.replace("\r\n", "\n").replace("\n ", "");
    manifest
        .lines()
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix("Implementation-Version: "))
        .and_then(|version| kept(version.trim()))
}

/// A `plugin.yml` or `paper-plugin.yml`. Its version is the text as it is written,
/// so `1.10` is not read as the number `1.1`.
fn plugin(source: &mut impl Source, name: &str) -> Option<Said> {
    let text = source.text(name)?;
    let values = top_level_scalars(body(&text), &["name", "version"])?;
    Some(Said {
        kind: Some(Kind::Plugin),
        name: values.get("name").and_then(|value| kept(value)),
        version: values.get("version").and_then(|value| kept(value)),
        ..Said::default()
    })
}

/// A data pack is a `pack.mcmeta` next to a `data` folder. A resource pack has
/// no `data` folder.
fn data_pack(source: &mut impl Source) -> Option<Said> {
    if !source.has_dir("data") {
        return None;
    }
    json(source, "pack.mcmeta")?;
    Some(Said {
        kind: Some(Kind::DataPack),
        ..Said::default()
    })
}

/// The text of a file, if it is no longer than `MAX_TEXT`. A byte that is not
/// UTF-8 becomes the replacement character.
fn read_text(reader: impl Read) -> Option<String> {
    let mut bytes = Vec::new();
    reader.take(MAX_TEXT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_TEXT {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn json(source: &mut impl Source, name: &str) -> Option<Value> {
    let text = source.text(name)?;
    serde_json::from_str(&escape_raw_controls(body(&text))).ok()
}

/// The JSON text with the raw line breaks and tabs inside its strings written as
/// the escapes they stand for. Makers write such texts by hand, and a strict
/// reader refuses them, though the game reads them.
fn escape_raw_controls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for c in text.chars() {
        if !in_string {
            in_string = c == '"';
            out.push(c);
        } else if escaped {
            escaped = false;
            out.push(c);
        } else {
            match c {
                '\\' => {
                    escaped = true;
                    out.push(c);
                }
                '"' => {
                    in_string = false;
                    out.push(c);
                }
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                _ => out.push(c),
            }
        }
    }
    out
}

fn text_at(json: &Value, path: &[&str]) -> Option<String> {
    let value = path.iter().try_fold(json, |value, key| value.get(*key))?;
    kept(value.as_str()?)
}

/// A text that tells something, that is, one that is not empty.
fn kept(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

/// The text without the byte order mark that some editors put first.
fn body(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// The values of the given keys in the top mapping of a YAML document, as they
/// are written. `None` when the text is no mapping. The first of a repeated key
/// is kept.
fn top_level_scalars(text: &str, keys: &[&str]) -> Option<HashMap<String, String>> {
    let mut found = HashMap::new();
    let mut depth = 0usize;
    let mut key: Option<String> = None;
    let mut opened = false;
    for item in Parser::new_from_str(text) {
        let (event, _) = item.ok()?;
        if !opened {
            match event {
                Event::StreamStart | Event::DocumentStart(_) => {}
                Event::MappingStart(..) => {
                    opened = true;
                    depth = 1;
                }
                _ => return None,
            }
            continue;
        }
        if depth > 1 {
            match event {
                Event::MappingStart(..) | Event::SequenceStart(..) => depth += 1,
                Event::MappingEnd | Event::SequenceEnd => depth -= 1,
                _ => {}
            }
            continue;
        }
        match event {
            Event::MappingEnd => return Some(found),
            Event::Scalar(value, ..) => match key.take() {
                None => key = Some(value.to_string()),
                Some(name) => {
                    if keys.contains(&name.as_str()) {
                        found.entry(name).or_insert_with(|| value.to_string());
                    }
                }
            },
            Event::MappingStart(..) | Event::SequenceStart(..) => {
                // A value over several lines or a list: it is passed over.
                key.take()?;
                depth = 2;
            }
            _ => return None,
        }
    }
    None
}

/// Whether a path of the folder is a plain folder, and not a link.
fn plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir() && !is_link(&metadata))
}

/// A file opened without following a link. A link, or a folder, is refused.
fn open_plain(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if is_link(&metadata) || !metadata.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use tempfile::TempDir;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn jar(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (entry, bytes) in entries {
            zip.start_file(*entry, SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        let path = dir.join(name);
        fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        path
    }

    fn folder(root: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
        for (entry, bytes) in entries {
            let path = root.join(entry);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        root.to_path_buf()
    }

    const FABRIC: &[u8] = br#"{"schemaVersion":1,"id":"sodium","version":"0.6.1","name":"Sodium"}"#;
    const PLUGIN: &[u8] = b"name: EssentialsX\nversion: 2.21.0\nmain: com.example.Main\n";
    const PACK: &[u8] = br#"{"pack":{"pack_format":48,"description":"packs"}}"#;

    #[test]
    fn each_kind_of_file_tells_its_name_and_version() {
        let dir = TempDir::new().unwrap();
        let fabric = facts_of(&jar(dir.path(), "a.jar", &[("fabric.mod.json", FABRIC)])).unwrap();
        assert_eq!(fabric.kinds, vec![Kind::Mod]);
        assert_eq!(fabric.id.as_deref(), Some("sodium"));
        assert_eq!(fabric.name.as_deref(), Some("Sodium"));
        assert_eq!(fabric.version.as_deref(), Some("0.6.1"));
        assert_eq!(fabric.loaders, vec!["fabric"]);

        let plugin = facts_of(&jar(dir.path(), "b.jar", &[("plugin.yml", PLUGIN)])).unwrap();
        assert_eq!(plugin.kinds, vec![Kind::Plugin]);
        assert_eq!(plugin.name.as_deref(), Some("EssentialsX"));
        assert_eq!(plugin.version.as_deref(), Some("2.21.0"));

        let pack = facts_of(&jar(
            dir.path(),
            "c.zip",
            &[
                ("pack.mcmeta", PACK),
                ("data/example/recipes/a.json", b"{}"),
            ],
        ))
        .unwrap();
        assert_eq!(pack.kinds, vec![Kind::DataPack]);
        assert_eq!(pack.name, None);
    }

    #[test]
    fn the_version_of_a_forge_mod_is_found_in_the_manifest() {
        let dir = TempDir::new().unwrap();
        let mods = b"[[mods]]\nmodId = \"create\"\ndisplayName = \"Create\"\nversion = \"${file.jarVersion}\"\n";
        let manifest = b"Manifest-Version: 1.0\r\nImplementation-Version: 6.0.4\r\n\r\n";
        let facts = facts_of(&jar(
            dir.path(),
            "create.jar",
            &[
                ("META-INF/mods.toml", mods),
                ("META-INF/MANIFEST.MF", manifest),
            ],
        ))
        .unwrap();
        assert_eq!(facts.kinds, vec![Kind::Mod]);
        assert_eq!(facts.loaders, vec!["forge"]);
        assert_eq!(facts.id.as_deref(), Some("create"));
        assert_eq!(facts.name.as_deref(), Some("Create"));
        assert_eq!(facts.version.as_deref(), Some("6.0.4"));

        let without = facts_of(&jar(
            dir.path(),
            "bare.jar",
            &[("META-INF/mods.toml", mods)],
        ))
        .unwrap();
        assert_eq!(without.version, None);
    }

    #[test]
    fn a_file_for_two_loaders_tells_both() {
        let dir = TempDir::new().unwrap();
        let mods = b"[[mods]]\nmodId = \"both\"\nversion = \"1.0\"\n";
        let facts = facts_of(&jar(
            dir.path(),
            "both.jar",
            &[("fabric.mod.json", FABRIC), ("META-INF/mods.toml", mods)],
        ))
        .unwrap();
        assert_eq!(facts.kinds, vec![Kind::Mod]);
        assert_eq!(facts.loaders, vec!["fabric", "forge"]);
        assert_eq!(facts.name.as_deref(), Some("Sodium"));
        assert_eq!(facts.id.as_deref(), Some("sodium"));
    }

    #[test]
    fn a_resource_pack_is_no_data_pack() {
        let dir = TempDir::new().unwrap();
        let facts = facts_of(&jar(
            dir.path(),
            "res.zip",
            &[
                ("pack.mcmeta", PACK),
                ("assets/minecraft/lang/en_us.json", b"{}"),
            ],
        ))
        .unwrap();
        assert!(facts.kinds.is_empty());
        assert!(!facts.makes_terrain);
    }

    #[test]
    fn a_pack_that_makes_terrain_says_so() {
        let dir = TempDir::new().unwrap();
        let entries: &[(&str, &[u8])] = &[
            ("pack.mcmeta", PACK),
            ("data/terra/worldgen/biome/forest.json", b"{}"),
        ];
        let zipped = facts_of(&jar(dir.path(), "terra.zip", entries)).unwrap();
        assert!(zipped.makes_terrain);
        assert_eq!(zipped.kinds, vec![Kind::DataPack]);

        let root = folder(&dir.path().join("folder"), entries);
        let folded = facts_of_folder(&root).unwrap();
        assert!(folded.makes_terrain);
        assert_eq!(folded.kinds, vec![Kind::DataPack]);

        let plain = folder(
            &dir.path().join("plain"),
            &[("pack.mcmeta", PACK), ("data/terra/recipes/a.json", b"{}")],
        );
        assert!(!facts_of_folder(&plain).unwrap().makes_terrain);
    }

    #[test]
    fn a_broken_or_huge_file_tells_nothing_and_does_not_fail() {
        let dir = TempDir::new().unwrap();
        let broken = jar(
            dir.path(),
            "broken.jar",
            &[("fabric.mod.json", b"{\"id\": ")],
        );
        assert_eq!(facts_of(&broken).unwrap(), Facts::default());

        let huge = format!(r#"{{"id":"big","name":"{}"}}"#, "x".repeat(2 << 20));
        let huge = jar(
            dir.path(),
            "huge.jar",
            &[("fabric.mod.json", huge.as_bytes())],
        );
        assert_eq!(facts_of(&huge).unwrap(), Facts::default());

        let not_a_zip = dir.path().join("text.jar");
        fs::write(&not_a_zip, b"not a zip at all").unwrap();
        assert_eq!(facts_of(&not_a_zip).unwrap(), Facts::default());
    }

    #[test]
    fn a_file_that_cannot_be_opened_is_an_error() {
        let dir = TempDir::new().unwrap();
        assert!(facts_of(&dir.path().join("missing.jar")).is_err());
    }

    #[test]
    fn a_raw_line_break_in_a_fabric_text_keeps_the_name() {
        let dir = TempDir::new().unwrap();
        let json = b"{\"id\": \"lines\", \"name\": \"Lines\", \"version\": \"1.2\", \"description\": \"first\nsecond\tpart\"}";
        let facts = facts_of(&jar(dir.path(), "lines.jar", &[("fabric.mod.json", json)])).unwrap();
        assert_eq!(facts.name.as_deref(), Some("Lines"));
        assert_eq!(facts.version.as_deref(), Some("1.2"));
    }

    #[test]
    fn a_plugin_in_an_old_encoding_still_tells_its_name() {
        let dir = TempDir::new().unwrap();
        let bytes = b"name: Caf\xe9Plugin\nversion: 1.0\n";
        let facts = facts_of(&jar(dir.path(), "old.jar", &[("plugin.yml", bytes)])).unwrap();
        assert_eq!(facts.name.as_deref(), Some("Caf\u{fffd}Plugin"));
    }

    #[test]
    fn a_numeric_version_is_taken_as_it_is_written() {
        let dir = TempDir::new().unwrap();
        let facts = facts_of(&jar(
            dir.path(),
            "num.jar",
            &[("plugin.yml", b"name: Num\nversion: 1.10\n")],
        ))
        .unwrap();
        assert_eq!(facts.version.as_deref(), Some("1.10"));

        let plain = facts_of(&jar(
            dir.path(),
            "one.jar",
            &[("plugin.yml", b"name: One\nversion: 1.0\n")],
        ))
        .unwrap();
        assert_eq!(plain.version.as_deref(), Some("1.0"));
    }
}

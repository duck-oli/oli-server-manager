//! What a mod, plugin or data pack says of itself, read from the files its maker
//! put in it. Nothing in them is run or opened by a name they give, and a text
//! that is too big or does not parse tells nothing. Only the publishers' own
//! names are looked up, so a file of the pack cannot send the reading anywhere.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use saphyr_parser::{Event, Parser};
use serde_json::Value;
use toml_edit::{DocumentMut, InlineTable, Item, Table, Value as TomlValue};
use zip::ZipArchive;

use crate::content::Kind;
use crate::error::{Error, Result};
use crate::files::handles::{is_link, open_plain};

/// The most that is read of one text file.
const MAX_TEXT: u64 = 1 << 20;
/// The most entries of a zip that are looked at.
pub(crate) const MAX_ENTRIES: usize = 100_000;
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
    /// Those of `loaders` whose file calls it a mod of the server alone.
    pub server_only: Vec<&'static str>,
}

/// What a jar or a zip says of itself. An `Err` is only for a file that cannot be
/// opened; one that is no zip, or is too big to read, says nothing.
pub fn facts_of(file: &Path) -> Result<Facts> {
    let opened = open_file(file).map_err(|source| Error::Io {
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

/// What a folder data pack says of itself. A folder that is a link is refused, and
/// so is nothing inside it that leads through a link.
pub fn facts_of_folder(dir: &Path) -> Result<Facts> {
    let refuse = |source: io::Error| Error::Io {
        path: dir.to_path_buf(),
        source,
    };
    let metadata = fs::symlink_metadata(dir).map_err(refuse)?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(refuse(io::ErrorKind::InvalidInput.into()));
    }
    Ok(gather(&mut Folder(dir.to_path_buf())))
}

/// Where the files of one mod or pack are read from: a zip or a folder. Names
/// are always fixed ones of the publishers, never taken from the pack.
trait Source {
    /// The text of the file at `name`, if it is there and not too big.
    fn text(&mut self, name: &str) -> Option<String>;
    /// Whether the folder `dir` is there, even if it is empty.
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

impl Folder {
    /// Whether each folder of `parts`, one inside the next from the pack's folder,
    /// is a plain folder. A link in the middle would lead the reading elsewhere.
    fn plain_folders(&self, parts: &[&str]) -> bool {
        let mut path = self.0.clone();
        parts.iter().all(|part| {
            path.push(part);
            plain_dir(&path)
        })
    }
}

impl Source for Folder {
    fn text(&mut self, name: &str) -> Option<String> {
        let mut folders: Vec<&str> = name.split('/').collect();
        folders.pop();
        if !self.plain_folders(&folders) {
            return None;
        }
        let file = open_file(&self.0.join(name)).ok()?;
        read_text(file)
    }

    fn has_dir(&mut self, dir: &str) -> bool {
        self.plain_folders(&[dir])
    }

    fn has_worldgen(&mut self) -> bool {
        if !self.plain_folders(&["data"]) {
            return false;
        }
        let Ok(namespaces) = fs::read_dir(self.0.join("data")) else {
            return false;
        };
        namespaces
            .take(MAX_ENTRIES)
            .filter_map(|entry| entry.ok())
            .map(|namespace| namespace.path())
            .filter(|namespace| plain_dir(namespace))
            .any(|namespace| plain_dir(&namespace.join("worldgen")))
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
    server_only: bool,
}

/// Reads the files in the order of their names' first use, so that the first
/// one to tell a name or version is the one kept.
fn gather(source: &mut impl Source) -> Facts {
    let said = [
        fabric(source),
        quilt(source),
        forge(source, "META-INF/mods.toml", "forge"),
        forge(source, "META-INF/neoforge.mods.toml", "neoforge"),
        plugin(source, "plugin.yml", "spigot"),
        plugin(source, "paper-plugin.yml", "paper"),
        data_pack(source),
    ];
    let mut facts = Facts::default();
    for said in said.into_iter().flatten() {
        let Said {
            kind,
            loader,
            id,
            name,
            version,
            server_only,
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
        if let Some(loader) = loader.filter(|_| server_only) {
            facts.server_only.push(loader);
        }
        first(&mut facts.id, id);
        first(&mut facts.name, name);
        first(&mut facts.version, version);
    }
    // A folder that tells nothing of a pack is no data pack, so its terrain is not asked.
    if !facts.kinds.is_empty() {
        facts.makes_terrain = source.has_worldgen();
    }
    facts
}

fn first(slot: &mut Option<String>, value: Option<String>) {
    if slot.is_none() {
        *slot = value;
    }
}

fn fabric(source: &mut impl Source) -> Option<Said> {
    let json = object(source, "fabric.mod.json")?;
    Some(Said {
        kind: Some(Kind::Mod),
        loader: Some("fabric"),
        id: text_at(&json, &["id"]),
        name: text_at(&json, &["name"]),
        version: text_at(&json, &["version"]),
        server_only: text_at(&json, &["environment"]).as_deref() == Some("server"),
    })
}

/// A `quilt.mod.json`, whose id, name and version are under `quilt_loader`.
fn quilt(source: &mut impl Source) -> Option<Said> {
    let json = object(source, "quilt.mod.json")?;
    Some(Said {
        kind: Some(Kind::Mod),
        loader: Some("quilt"),
        id: text_at(&json, &["quilt_loader", "id"]),
        name: text_at(&json, &["quilt_loader", "metadata", "name"]),
        version: text_at(&json, &["quilt_loader", "version"]),
        server_only: matches!(
            text_at(&json, &["minecraft", "environment"]).as_deref(),
            Some("dedicated_server" | "server")
        ),
    })
}

/// A `mods.toml` of Forge or NeoForge, whose first mod is the one the jar is.
fn forge(source: &mut impl Source, name: &str, loader: &'static str) -> Option<Said> {
    let text = source.text(name)?;
    let document = body(&text).parse::<DocumentMut>().ok()?;
    let first_mod = first_mod(&document)?;
    let version = match first_mod.text("version") {
        Some(version) if version == JAR_VERSION => implementation_version(source),
        other => other,
    };
    Some(Said {
        kind: Some(Kind::Mod),
        loader: Some(loader),
        id: first_mod.text("modId"),
        name: first_mod.text("displayName"),
        version,
        server_only: is_server_only(&document),
    })
}

/// Whether a `mods.toml` says of all its mods that a player need not have them:
/// its `displayTest` is the one Forge gives for a mod of the server alone.
fn is_server_only(document: &DocumentMut) -> bool {
    const SERVER: &str = "IGNORE_SERVER_VERSION";
    if let Some(test) = document.get("displayTest") {
        return test.as_str() == Some(SERVER);
    }
    let mut mods = mod_tables(document).peekable();
    mods.peek().is_some() && mods.all(|one| one.text("displayTest").as_deref() == Some(SERVER))
}

/// The first entry of `mods`.
fn first_mod(document: &DocumentMut) -> Option<ModTable<'_>> {
    mod_tables(document).next()
}

/// The entries of `mods`, as `[[mods]]` writes them or as an array of inline
/// tables.
fn mod_tables(document: &DocumentMut) -> impl Iterator<Item = ModTable<'_>> {
    let mods = document.get("mods");
    let sections = mods.and_then(Item::as_array_of_tables).into_iter();
    let inline = mods.and_then(Item::as_array).into_iter();
    let inline = inline.flatten().filter_map(TomlValue::as_inline_table);
    let sections = sections.flatten().map(ModTable::Section);
    sections.chain(inline.map(ModTable::Inline))
}

/// One mod of a `mods.toml`, in either of the two forms TOML has for it.
enum ModTable<'a> {
    Section(&'a Table),
    Inline(&'a InlineTable),
}

impl ModTable<'_> {
    /// The text of a key. A number is kept as it is written, so `1.10` stays so.
    fn text(&self, key: &str) -> Option<String> {
        let value = match self {
            Self::Section(table) => table.get(key)?.as_value()?,
            Self::Inline(table) => table.get(key)?,
        };
        match value {
            TomlValue::String(text) => kept(text.value()),
            TomlValue::Integer(number) => kept(&number.display_repr()),
            TomlValue::Float(number) => kept(&number.display_repr()),
            _ => None,
        }
    }
}

/// The version a jar's manifest gives, where a `mods.toml` leaves it to the jar.
/// An attribute's name is kept in no case, and a line ends in LF, CRLF or CR.
fn implementation_version(source: &mut impl Source) -> Option<String> {
    let manifest = source.text("META-INF/MANIFEST.MF")?;
    let manifest = body(&manifest)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        // A long line is folded: its continuation starts with one space.
        .replace("\n ", "");
    manifest
        .lines()
        .take_while(|line| !line.is_empty())
        .find_map(|line| {
            let (attribute, value) = line.split_once(':')?;
            attribute
                .eq_ignore_ascii_case("Implementation-Version")
                .then(|| kept(value.trim()))?
        })
}

/// A `plugin.yml` or `paper-plugin.yml`. Its version is the text as it is written,
/// so `1.10` is not read as the number `1.1`.
fn plugin(source: &mut impl Source, name: &str, loader: &'static str) -> Option<Said> {
    let text = source.text(name)?;
    let values = top_level_scalars(body(&text), &["name", "version"])?;
    Some(Said {
        kind: Some(Kind::Plugin),
        loader: Some(loader),
        name: values.get("name").and_then(|value| kept(value)),
        version: values.get("version").and_then(|value| kept(value)),
        ..Said::default()
    })
}

/// A data pack is a `pack.mcmeta` with its `pack` object, next to a `data` folder.
/// A resource pack has no `data` folder.
fn data_pack(source: &mut impl Source) -> Option<Said> {
    if !source.has_dir("data") {
        return None;
    }
    let mcmeta = object(source, "pack.mcmeta")?;
    mcmeta
        .get("pack")
        .is_some_and(Value::is_object)
        .then_some(())?;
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

/// The JSON object of a file, if it parses as one.
fn object(source: &mut impl Source, name: &str) -> Option<Value> {
    let text = source.text(name)?;
    let value: Value = serde_json::from_str(&escape_raw_controls(body(&text))).ok()?;
    value.is_object().then_some(value)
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

/// A text or a number at a path of JSON keys. A number is taken as serde_json reads it.
fn text_at(json: &Value, path: &[&str]) -> Option<String> {
    let value = path.iter().try_fold(json, |value, key| value.get(*key))?;
    match value {
        Value::String(text) => kept(text),
        Value::Number(number) => kept(&number.to_string()),
        _ => None,
    }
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
/// is kept. An alias is passed over like a list: as a value, or as a key that is
/// no name of ours.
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
            Event::Alias(_) => match key.take() {
                // An alias as a value: the key before it is done with.
                Some(_) => {}
                // An alias as a key: no name of ours, so its value is skipped.
                None => key = Some(String::new()),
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

/// A plain file opened without following a link. A link or a folder is refused.
fn open_file(path: &Path) -> io::Result<File> {
    let file = open_plain(path)?;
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

    /// A junction, as `mklink /J` makes it, which needs no privilege.
    fn junction(link: &Path, to: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([link, to])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    const FABRIC: &[u8] = br#"{"schemaVersion":1,"id":"sodium","version":"0.6.1","name":"Sodium"}"#;
    const PLUGIN: &[u8] = b"name: EssentialsX\nversion: 2.21.0\nmain: com.example.Main\n";
    const PACK: &[u8] = br#"{"pack":{"pack_format":48,"description":"packs"}}"#;
    const MODS: &[u8] =
        b"[[mods]]\nmodId = \"create\"\ndisplayName = \"Create\"\nversion = \"${file.jarVersion}\"\n";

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
        let manifest = b"Manifest-Version: 1.0\r\nImplementation-Version: 6.0.4\r\n\r\n";
        let facts = facts_of(&jar(
            dir.path(),
            "create.jar",
            &[
                ("META-INF/mods.toml", MODS),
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
            &[("META-INF/mods.toml", MODS)],
        ))
        .unwrap();
        assert_eq!(without.version, None);
    }

    #[test]
    fn a_manifest_names_its_version_in_any_case_with_any_blanks_and_bare_cr() {
        let dir = TempDir::new().unwrap();
        let manifest = "\u{feff}Manifest-Version: 1.0\rimplementation-version:   7.1\r\r";
        let facts = facts_of(&jar(
            dir.path(),
            "cased.jar",
            &[
                ("META-INF/mods.toml", MODS),
                ("META-INF/MANIFEST.MF", manifest.as_bytes()),
            ],
        ))
        .unwrap();
        assert_eq!(facts.version.as_deref(), Some("7.1"));
    }

    #[test]
    fn a_neoforge_mod_tells_its_loader_and_name() {
        let dir = TempDir::new().unwrap();
        let facts = facts_of(&jar(
            dir.path(),
            "neo.jar",
            &[("META-INF/neoforge.mods.toml", MODS)],
        ))
        .unwrap();
        assert_eq!(facts.kinds, vec![Kind::Mod]);
        assert_eq!(facts.loaders, vec!["neoforge"]);
        assert_eq!(facts.name.as_deref(), Some("Create"));
    }

    #[test]
    fn the_first_mod_may_be_written_as_an_inline_array() {
        let dir = TempDir::new().unwrap();
        let mods =
            b"mods = [{ modId = \"inline\", displayName = \"Inline\", version = \"2.0\" }]\n";
        let facts = facts_of(&jar(
            dir.path(),
            "inline.jar",
            &[("META-INF/mods.toml", mods)],
        ))
        .unwrap();
        assert_eq!(facts.id.as_deref(), Some("inline"));
        assert_eq!(facts.name.as_deref(), Some("Inline"));
        assert_eq!(facts.version.as_deref(), Some("2.0"));
    }

    #[test]
    fn a_mods_toml_without_a_mod_tells_nothing() {
        let dir = TempDir::new().unwrap();
        let facts = facts_of(&jar(
            dir.path(),
            "empty.jar",
            &[("META-INF/mods.toml", b"license = \"MIT\"\n")],
        ))
        .unwrap();
        assert_eq!(facts, Facts::default());
    }

    #[test]
    fn a_numeric_version_in_a_mods_toml_is_kept_as_written() {
        let dir = TempDir::new().unwrap();
        let mods = b"[[mods]]\nmodId = \"num\"\nversion = 1.10\n";
        let facts = facts_of(&jar(
            dir.path(),
            "num-mods.jar",
            &[("META-INF/mods.toml", mods)],
        ))
        .unwrap();
        assert_eq!(facts.version.as_deref(), Some("1.10"));
    }

    #[test]
    fn a_numeric_version_in_json_is_taken_as_serde_json_gives_it() {
        let dir = TempDir::new().unwrap();
        let json = br#"{"id":"n","name":"N","version":2}"#;
        let facts = facts_of(&jar(
            dir.path(),
            "json-num.jar",
            &[("fabric.mod.json", json)],
        ))
        .unwrap();
        assert_eq!(facts.version.as_deref(), Some("2"));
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
    fn a_quilt_mod_tells_its_name_under_quilt_loader() {
        let dir = TempDir::new().unwrap();
        let json = br#"{
  "schema_version": 1,
  "quilt_loader": {
    "group": "example",
    "id": "qmod",
    "version": "0.3.0",
    "metadata": { "name": "Quilt Mod" },
    "entrypoints": { "init": "example.Main" }
  }
}"#;
        let facts = facts_of(&jar(dir.path(), "quilt.jar", &[("quilt.mod.json", json)])).unwrap();
        assert_eq!(facts.kinds, vec![Kind::Mod]);
        assert_eq!(facts.loaders, vec!["quilt"]);
        assert_eq!(facts.id.as_deref(), Some("qmod"));
        assert_eq!(facts.name.as_deref(), Some("Quilt Mod"));
        assert_eq!(facts.version.as_deref(), Some("0.3.0"));
    }

    #[test]
    fn a_plugin_tells_the_loader_its_file_names() {
        let dir = TempDir::new().unwrap();
        let spigot = facts_of(&jar(dir.path(), "s.jar", &[("plugin.yml", PLUGIN)])).unwrap();
        assert_eq!(spigot.loaders, vec!["spigot"]);

        let paper_yaml = b"name: PaperOnly\nversion: 1.0\n";
        let paper = facts_of(&jar(
            dir.path(),
            "p.jar",
            &[("paper-plugin.yml", paper_yaml)],
        ))
        .unwrap();
        assert_eq!(paper.kinds, vec![Kind::Plugin]);
        assert_eq!(paper.loaders, vec!["paper"]);
        assert_eq!(paper.name.as_deref(), Some("PaperOnly"));

        let both = facts_of(&jar(
            dir.path(),
            "both-plugins.jar",
            &[("plugin.yml", PLUGIN), ("paper-plugin.yml", paper_yaml)],
        ))
        .unwrap();
        assert_eq!(both.loaders, vec!["spigot", "paper"]);
        assert_eq!(both.name.as_deref(), Some("EssentialsX"));
    }

    #[test]
    fn an_alias_as_a_top_value_or_a_merge_key_does_not_lose_the_plugin() {
        let dir = TempDir::new().unwrap();
        let aliased = b"base: &text hello\nname: Alias\nversion: 2.0\ndescription: *text\n";
        let facts = facts_of(&jar(dir.path(), "alias.jar", &[("plugin.yml", aliased)])).unwrap();
        assert_eq!(facts.kinds, vec![Kind::Plugin]);
        assert_eq!(facts.name.as_deref(), Some("Alias"));
        assert_eq!(facts.version.as_deref(), Some("2.0"));

        let merged = b"defaults: &d\n  permission: x\nname: Merged\nversion: 3.0\n<<: *d\n";
        let facts = facts_of(&jar(dir.path(), "merge.jar", &[("plugin.yml", merged)])).unwrap();
        assert_eq!(facts.name.as_deref(), Some("Merged"));
        assert_eq!(facts.version.as_deref(), Some("3.0"));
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
    fn a_json_that_is_no_object_tells_nothing() {
        let dir = TempDir::new().unwrap();
        let facts = facts_of(&jar(dir.path(), "num.jar", &[("fabric.mod.json", b"123")])).unwrap();
        assert_eq!(facts, Facts::default());

        let pack = folder(
            &dir.path().join("pack"),
            &[("pack.mcmeta", b"[]"), ("data/x/a.json", b"{}")],
        );
        assert_eq!(facts_of_folder(&pack).unwrap(), Facts::default());
    }

    #[test]
    fn a_zip_with_more_entries_than_the_limit_tells_nothing() {
        let dir = TempDir::new().unwrap();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("fabric.mod.json", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(FABRIC).unwrap();
        for index in 0..MAX_ENTRIES {
            zip.start_file(format!("filler/{index}"), SimpleFileOptions::default())
                .unwrap();
        }
        let path = dir.path().join("many.jar");
        fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        assert_eq!(facts_of(&path).unwrap(), Facts::default());
    }

    #[test]
    fn a_file_that_cannot_be_opened_is_an_error() {
        let dir = TempDir::new().unwrap();
        assert!(facts_of(&dir.path().join("missing.jar")).is_err());
    }

    #[test]
    fn a_folder_that_is_a_link_is_refused() {
        let dir = TempDir::new().unwrap();
        let pack = folder(
            &dir.path().join("pack"),
            &[("pack.mcmeta", PACK), ("data/x/recipes/a.json", b"{}")],
        );
        let linked = dir.path().join("linked");
        junction(&linked, &pack);
        assert!(facts_of_folder(&linked).is_err());
    }

    #[test]
    fn a_linked_meta_inf_is_not_read() {
        let dir = TempDir::new().unwrap();
        let outside = folder(&dir.path().join("outside"), &[("mods.toml", MODS)]);
        let pack = folder(&dir.path().join("pack"), &[("pack.mcmeta", PACK)]);
        junction(&pack.join("META-INF"), &outside);
        let facts = facts_of_folder(&pack).unwrap();
        assert!(facts.kinds.is_empty());
        assert!(facts.loaders.is_empty());
    }

    #[test]
    fn a_linked_data_folder_is_not_read() {
        let dir = TempDir::new().unwrap();
        let outside = folder(
            &dir.path().join("outside"),
            &[("worldgen/biome/a.json", b"{}")],
        );
        let pack = folder(&dir.path().join("pack"), &[("pack.mcmeta", PACK)]);
        junction(&pack.join("data"), &outside);
        let facts = facts_of_folder(&pack).unwrap();
        assert!(facts.kinds.is_empty());
        assert!(!facts.makes_terrain);
    }

    #[test]
    fn a_linked_namespace_is_not_read_for_terrain() {
        let dir = TempDir::new().unwrap();
        let outside = folder(
            &dir.path().join("outside"),
            &[("worldgen/biome/a.json", b"{}")],
        );
        let pack = folder(
            &dir.path().join("pack"),
            &[("pack.mcmeta", PACK), ("data/real/recipes/a.json", b"{}")],
        );
        junction(&pack.join("data").join("linked"), &outside);
        let facts = facts_of_folder(&pack).unwrap();
        assert_eq!(facts.kinds, vec![Kind::DataPack]);
        assert!(!facts.makes_terrain);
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

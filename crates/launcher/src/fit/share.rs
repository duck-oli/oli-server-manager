//! The controls, the language, the sound and the picture are the same on every
//! server: the launcher keeps the last values in a file of its own, puts them
//! into the folder of a game before it starts, and takes from there afterwards
//! what the friend changed. What stood there at the start is noted, so that this
//! is made up for later where the launcher was not there at the end.
//!
//! A value goes only into a game that writes it the same way.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::UNIX_EPOCH;

use mcsm_core::store::{read_up_to, write_atomic};
use mcsm_link::{LoaderKind, Pack};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::lines::{self, Lines, Read};
use super::{Game, options, packs};

/// The last values, among what the launcher keeps.
const SHARED: &str = "shared-options.json";
/// The folder there of what is noted of each game folder.
const NOTES: &str = "options";
const SCHEMA: u32 = 1;
const MAX_FILE: u64 = 8 << 20;
/// Mods add keys, but not without end.
const MAX_KEYS: usize = 4096;
const MAX_VALUE: usize = 4096;
/// What the game takes a file without a version for is older than the names of
/// the keys: this is that of 1.13.
const FIRST_NAMED: &str = "1519";
/// The game leaves this line out where it is set to "Current", so a line that is
/// gone is a choice too: it is kept as the empty value.
const LEFT_OUT: &str = "fullscreenResolution";

/// One at a time reads and writes these files.
static ONE: Mutex<()> = Mutex::new(());

/// The version of a game, as far as its name is that of a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Version(u32, u32, u32);

impl Version {
    pub(super) fn of(name: &str) -> Option<Version> {
        let release = name.split_once('-').map_or(name, |(release, _)| release);
        let mut numbers = release.split('.').map(|it| it.parse::<u32>().ok());
        let version = Version(
            numbers.next()??,
            numbers.next()??,
            numbers.next().unwrap_or(Some(0))?,
        );
        numbers.next().is_none().then_some(version)
    }

    /// Since 1.13 keys have names, and a pack is listed as `file/<name>`.
    pub(super) fn has_named_keys(self) -> bool {
        self >= Version(1, 13, 0)
    }
}

/// The game a value is read from or put into.
#[derive(Debug, Clone, Copy)]
struct Writes {
    version: Version,
    /// Forge and NeoForge write a second key that is held behind the first.
    held: bool,
}

impl Writes {
    /// The way the value is written, if it is one this game writes so: values
    /// of one way are put over each other. `None` for what is none of this
    /// game's.
    fn form(self, key: &str, value: &str) -> Option<String> {
        if value.len() > MAX_VALUE {
            return None;
        }
        let since = |major, minor, patch| u8::from(self.version >= Version(major, minor, patch));
        if key.starts_with("key_") {
            return self.key_form(value);
        }
        let form = match key {
            "lang" => {
                let lower = !value.bytes().any(|byte| byte.is_ascii_uppercase());
                let new = since(1, 11, 0);
                (lower == (new == 1)).then_some(new)?
            }
            "ao" => since(1, 19, 4),
            "renderClouds" | "soundDevice" => since(1, 19, 0),
            "fullscreenResolution" => since(1, 13, 0) + since(26, 3, 0),
            _ => 0,
        };
        Some(form.to_string())
    }

    /// Keys were numbers before 1.13. Since 26.3 those without a name are
    /// numbered otherwise than before.
    fn key_form(self, value: &str) -> Option<String> {
        let (of, held) = match value.split_once(':') {
            Some((of, _)) => (of, "+held"),
            None => (value, ""),
        };
        if !held.is_empty() && !self.held {
            return None;
        }
        if !self.version.has_named_keys() {
            of.parse::<i32>().ok()?;
            return Some(format!("0{held}"));
        }
        let renumbered = self.version >= Version(26, 3, 0);
        let digits = |it: &str| it.len() > 1 && it.bytes().all(|byte| byte.is_ascii_digit());
        let only = if of.starts_with("scancode.") || of.starts_with("key.keyboard.world.") {
            (!renumbered).then_some("+glfw")?
        } else if of.strip_prefix("key.keyboard.").is_some_and(digits) {
            renumbered.then_some("+sdl")?
        } else {
            of.starts_with("key.").then_some("")?
        };
        Some(format!("1{only}{held}"))
    }
}

/// Whether a key is one the servers share. Of a server of a modpack those are
/// only the language and the volumes: the controls and the picture are the
/// pack's.
fn is_shared(key: &str, of_pack: bool) -> bool {
    match of_pack {
        true => options::is_the_friends(key),
        false => key != "version" && options::is_taken_over(key),
    }
}

fn shared_of(lines: &Lines, of_pack: bool) -> BTreeMap<String, String> {
    let all = lines.all().filter(|(key, _)| is_shared(key, of_pack));
    all.map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Value {
    value: String,
    /// When the game had written it, in milliseconds.
    at: u64,
}

/// The last values, each by its key and the way it is written.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Shared {
    schema: u32,
    values: BTreeMap<String, BTreeMap<String, Value>>,
}

/// What stood in the folder of a game when it was started.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Started {
    folder: PathBuf,
    version: String,
    held: bool,
    of_pack: bool,
    values: BTreeMap<String, String>,
}

/// What is noted of the folder of a game.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Note {
    schema: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    packs: Option<packs::Done>,
    /// Not yet looked at after the game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started: Option<Started>,
}

fn note_of(state: &Path, name: &str) -> PathBuf {
    state.join(NOTES).join(format!("{name}.json"))
}

fn read_json<T: DeserializeOwned>(file: &Path) -> Option<T> {
    serde_json::from_slice(&read_up_to(file, MAX_FILE).ok()?).ok()
}

fn write_json<T: Serialize>(file: &Path, what: &T) -> bool {
    let written = || {
        std::fs::create_dir_all(file.parent()?).ok()?;
        write_atomic(file, &serde_json::to_vec(what).ok()?).ok()
    };
    let written = written().is_some();
    if !written {
        tracing::warn!("the settings of the games are not noted");
    }
    written
}

/// The values as they are kept, `None` while they cannot be had. A file that is
/// torn is put aside as it is, and one of a newer launcher stays where it is.
fn read_shared(state: &Path) -> Option<Shared> {
    let file = state.join(SHARED);
    let bytes = match read_up_to(&file, MAX_FILE) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(Shared::default()),
        Err(_) => return None,
    };
    match serde_json::from_slice::<Shared>(&bytes) {
        Ok(shared) => (shared.schema == SCHEMA).then_some(shared),
        Err(_) => {
            let aside = state.join(format!("{SHARED}.damaged"));
            std::fs::rename(&file, aside).ok()?;
            Some(Shared::default())
        }
    }
}

/// Takes what was changed in the folder of one game that has ended. `false`
/// where that is to be tried again.
fn take_from(state: &Path, started: &Started) -> bool {
    let file = started.folder.join(options::FILE);
    let text = match lines::read(&file) {
        Read::Is(text) => text,
        Read::Not => return true,
        Read::Held => return false,
    };
    let Some(version) = Version::of(&started.version) else {
        return true;
    };
    let writes = Writes {
        version,
        held: started.held,
    };
    let at = std::fs::metadata(&file)
        .and_then(|found| found.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_millis() as u64);
    let mut now = shared_of(&text, started.of_pack);
    // Only of a file that the game wrote, one that knows the key.
    let is_gone = text.get(LEFT_OUT).is_none() && text.get("version").is_some();
    if is_gone && version.has_named_keys() && started.values.contains_key(LEFT_OUT) {
        now.insert(LEFT_OUT.to_string(), String::new());
    }
    let changed: Vec<(String, String, String)> = now
        .into_iter()
        .filter(|(key, value)| started.values.get(key) != Some(value))
        .filter_map(|(key, value)| {
            let form = writes.form(&key, &value)?;
            Some((key, form, value))
        })
        .collect();
    if changed.is_empty() {
        return true;
    }
    let Some(mut shared) = read_shared(state) else {
        return false;
    };
    shared.schema = SCHEMA;
    for (key, form, value) in changed {
        if shared.values.len() >= MAX_KEYS && !shared.values.contains_key(&key) {
            continue;
        }
        let forms = shared.values.entry(key).or_default();
        // What was chosen later stays, also where it is looked at earlier.
        if forms.get(&form).is_none_or(|had| had.at <= at) {
            forms.insert(form, Value { value, at });
        }
    }
    write_json(&state.join(SHARED), &shared)
}

/// Looks at every game that was started and has ended since.
fn take_all(state: &Path, runs: &dyn Fn(&Path) -> bool) {
    let Ok(notes) = std::fs::read_dir(state.join(NOTES)) else {
        return;
    };
    for file in notes.flatten().map(|entry| entry.path()) {
        let Some(mut note) = read_json::<Note>(&file) else {
            continue;
        };
        let ended = note.started.as_ref().filter(|it| !runs(&it.folder));
        if ended.is_some_and(|started| take_from(state, started)) {
            note.started = None;
            write_json(&file, &note);
        }
    }
}

/// Whether the game has yet to turn the numbers of the keys in this file into
/// names, which it does by the version the file names. A name among them would
/// spoil that.
fn has_numbers_to_turn(lines: &Lines) -> bool {
    let first: u32 = FIRST_NAMED.parse().unwrap_or(0);
    match lines.get("version") {
        Some(version) => version.parse::<u32>().is_ok_and(|version| version < first),
        None => lines
            .all()
            .any(|(key, value)| key.starts_with("key_") && value.parse::<i32>().is_ok()),
    }
}

/// Puts the last values into `lines`, as far as this game writes them so. Of
/// the ways that it writes, the newest.
fn put(shared: &Shared, writes: Writes, of_pack: bool, lines: &mut Lines) {
    let mut named = false;
    // The names of the keys wait until the game has written the file anew.
    let no_keys = writes.version.has_named_keys() && has_numbers_to_turn(lines);
    for (key, forms) in &shared.values {
        if !is_shared(key, of_pack) || (no_keys && key.starts_with("key_")) {
            continue;
        }
        let fits = forms
            .iter()
            .filter(|(form, it)| writes.form(key, &it.value).as_ref() == Some(*form));
        let Some((_, newest)) = fits.max_by_key(|(_, it)| it.at) else {
            continue;
        };
        if lines.get(key) == Some(newest.value.as_str())
            || newest.value.contains(['\r', '\n'])
            || key.contains([':', '\r', '\n'])
        {
            continue;
        }
        if key == LEFT_OUT && newest.value.is_empty() {
            lines.remove(key);
            continue;
        }
        lines.set(key, &newest.value);
        named |= key.starts_with("key_") && writes.version.has_named_keys();
    }
    if named && lines.get("version").is_none() {
        lines.set_first("version", FIRST_NAMED);
    }
}

/// See [`super::before_start`].
pub(super) fn before_start(game: &Game, pack: &Pack, version: &str, loader: Option<LoaderKind>) {
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    if game.outside.runs(&game.folder) {
        return;
    }
    take_all(&game.state, &|folder| game.outside.runs(folder));
    let file = note_of(&game.state, &game.name);
    let mut note: Note = read_json(&file).unwrap_or_default();
    note.schema = SCHEMA;
    let options = game.folder.join(options::FILE);
    if let (Some(known), Read::Is(mut text)) = (Version::of(version), lines::read(&options)) {
        let writes = Writes {
            version: known,
            held: matches!(loader, Some(LoaderKind::Forge | LoaderKind::NeoForge)),
        };
        let of_pack = pack.modpack.is_some();
        let before = text.bytes();
        if let Some(shared) = read_shared(&game.state) {
            put(&shared, writes, of_pack, &mut text);
        }
        let done = packs::switch(game, pack, known, &mut text, note.packs.as_ref());
        // What the game reads is what is there, whether this could be written.
        let written = text.bytes() == before || lines::write(&options, &text);
        if written {
            note.packs = done.or(note.packs);
        } else {
            tracing::warn!("the settings of a game are not written");
            text = Lines::of(&before);
        }
        note.started = Some(Started {
            folder: game.folder.clone(),
            version: version.to_string(),
            held: writes.held,
            of_pack,
            values: shared_of(&text, of_pack),
        });
    }
    write_json(&file, &note);
}

/// See [`super::after_games`].
pub(super) fn after_games(state: &Path, runs: &dyn Fn(&Path) -> bool) {
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    take_all(state, runs);
}

/// Forgets what was noted of the folder of this game, which goes.
pub(super) fn forget(game: &Game) {
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    match std::fs::remove_file(note_of(&game.state, &game.name)) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            tracing::warn!("what was noted of a game folder stays");
        }
        _ => {}
    }
}

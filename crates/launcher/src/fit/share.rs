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
use crate::shown::Base;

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
/// The number of 1.21.8. Of a later one it is not known here whether it is that of a
/// version before 26.3.
const LAST_KNOWN: u32 = 4440;
/// The game leaves this line out where it is set to "Current". A line that is gone tells
/// that, or that the file was cut short: it stays gone there, and says nothing to the
/// other games.
const LEFT_OUT: &str = "fullscreenResolution";

/// Lines that every version of the game writes, and never leaves out. Others
/// it may: of keys it does not know, of mods that are gone.
const ALWAYS: [&str; 4] = [
    "lang",
    "key_key.jump",
    "key_key.attack",
    "soundCategory_master",
];

/// One at a time reads and writes these files.
static ONE: Mutex<()> = Mutex::new(());

/// The number each release writes into the first line of its options, the newest
/// last. Before 1.9 there was none.
const NUMBERS: &[(Version, u32)] = &[
    (Version(1, 9, 0), 169),
    (Version(1, 9, 1), 175),
    (Version(1, 9, 2), 176),
    (Version(1, 9, 3), 183),
    (Version(1, 9, 4), 184),
    (Version(1, 10, 0), 510),
    (Version(1, 10, 1), 511),
    (Version(1, 10, 2), 512),
    (Version(1, 11, 0), 819),
    (Version(1, 11, 1), 921),
    (Version(1, 11, 2), 922),
    (Version(1, 12, 0), 1139),
    (Version(1, 12, 1), 1241),
    (Version(1, 12, 2), 1343),
    (Version(1, 13, 0), 1519),
    (Version(1, 13, 1), 1628),
    (Version(1, 13, 2), 1631),
    (Version(1, 14, 0), 1952),
    (Version(1, 14, 1), 1957),
    (Version(1, 14, 2), 1963),
    (Version(1, 14, 3), 1968),
    (Version(1, 14, 4), 1976),
    (Version(1, 15, 0), 2225),
    (Version(1, 15, 1), 2227),
    (Version(1, 15, 2), 2230),
    (Version(1, 16, 0), 2566),
    (Version(1, 16, 1), 2567),
    (Version(1, 16, 2), 2578),
    (Version(1, 16, 3), 2580),
    (Version(1, 16, 4), 2584),
    (Version(1, 16, 5), 2586),
    (Version(1, 17, 0), 2724),
    (Version(1, 17, 1), 2730),
    (Version(1, 18, 0), 2860),
    (Version(1, 18, 1), 2865),
    (Version(1, 18, 2), 2975),
    (Version(1, 19, 0), 3105),
    (Version(1, 19, 1), 3117),
    (Version(1, 19, 2), 3120),
    (Version(1, 19, 3), 3218),
    (Version(1, 19, 4), 3337),
    (Version(1, 20, 0), 3463),
    (Version(1, 20, 1), 3465),
    (Version(1, 20, 2), 3578),
    (Version(1, 20, 3), 3698),
    (Version(1, 20, 4), 3700),
    (Version(1, 20, 5), 3837),
    (Version(1, 20, 6), 3839),
    (Version(1, 21, 0), 3953),
    (Version(1, 21, 1), 3955),
    (Version(1, 21, 2), 4080),
    (Version(1, 21, 3), 4082),
    (Version(1, 21, 4), 4189),
    (Version(1, 21, 5), 4325),
    (Version(1, 21, 6), 4435),
    (Version(1, 21, 7), 4438),
    (Version(1, 21, 8), LAST_KNOWN),
    (Version(1, 21, 9), 4554),
    (Version(1, 21, 10), 4556),
    (Version(1, 21, 11), 4671),
    (Version(26, 1, 0), 4786),
    (Version(26, 1, 1), 4788),
    (Version(26, 1, 2), 4790),
    (Version(26, 2, 0), 4903),
    (Version(26, 3, 0), 5023),
    (Version(26, 4, 0), 5136),
    (Version(26, 4, 1), 5141),
];

/// The newest number that is certainly not newer than the game of this name: its
/// own, or that of one that was out before it.
fn number_of(name: &str) -> Option<u32> {
    let version = Version::of(name)?;
    if Version::of_snapshot(name).is_some() {
        // Named by its week: what was out when its year began.
        return Some(match name.split_once('w')?.0.parse::<u32>().ok()? {
            ..=18 => 1343,
            19 => 1631,
            20 => 2227,
            21 => 2584,
            22 => 2865,
            23 => 3218,
            24 => 3700,
            25 => 4189,
            _ => 4671,
        });
    }
    // Where more follows the name of a release, it came before that one.
    let is_release = name.split('.').all(|it| it.parse::<u32>().is_ok());
    let out = |of: Version| of < version || of == version && is_release;
    let found = NUMBERS.iter().rev().find(|(of, _)| out(*of));
    found.map(|(_, number)| *number)
}

/// Puts a number that is not newer than the game of `base` in the place of a
/// newer one: by it the game turns what is older, and would take none of that
/// for newer. A game that writes none gets none.
pub(super) fn not_newer(lines: &mut Vec<String>, base: Option<&Base>) {
    let Some((game, _)) = base.filter(|(game, _)| Version::of(game).is_some()) else {
        return;
    };
    let newest = number_of(game);
    lines.retain_mut(|line| {
        let number = line.strip_prefix("version:");
        let Some(number) = number.and_then(|it| it.parse::<u32>().ok()) else {
            return true;
        };
        newest.is_some_and(|newest| {
            *line = format!("version:{}", number.min(newest));
            true
        })
    });
}

/// The version of a game, as far as its name is that of a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Version(u32, u32, u32);

impl Version {
    pub(super) fn of(name: &str) -> Option<Version> {
        if let Some(version) = Version::of_snapshot(name) {
            return Some(version);
        }
        // What comes before a release counts as it.
        let release = name.split(['-', ' ']).next().unwrap_or(name);
        let mut numbers = release.split('.').map(|it| it.parse::<u32>().ok());
        let version = Version(
            numbers.next()??,
            numbers.next()??,
            numbers.next().unwrap_or(Some(0))?,
        );
        numbers.next().is_none().then_some(version)
    }

    /// A snapshot named by its week, as `24w14a`, from 2018 on: it counts as a
    /// release it led to, as far as values are written differently there, and
    /// as the newest where that is not known.
    fn of_snapshot(name: &str) -> Option<Version> {
        let (year, rest) = name.split_once('w')?;
        let (week, letter) = rest.split_at_checked(2)?;
        let is_one = letter.len() == 1 && letter.bytes().all(|byte| byte.is_ascii_lowercase());
        let (year, week) = (year.parse::<u32>().ok()?, week.parse::<u32>().ok()?);
        if !is_one || year < 18 {
            return None;
        }
        Some(match (year, week) {
            _ if (year, week) < (22, 11) => Version(1, 14, 0),
            _ if (year, week) < (23, 3) => Version(1, 19, 0),
            (..26, _) => Version(1, 19, 4),
            _ => Version(u32::MAX, 0, 0),
        })
    }

    /// The version that writes this number into the first line of its options, as far as
    /// values are written differently there. Before 1.9 there was none.
    fn of_marker(marker: Option<u32>) -> Version {
        match marker {
            None => Version(1, 8, 0),
            Some(..819) => Version(1, 9, 0),
            Some(..1519) => Version(1, 11, 0),
            Some(..3105) => Version(1, 13, 0),
            Some(..3337) => Version(1, 19, 0),
            Some(..=LAST_KNOWN) => Version(1, 19, 4),
            Some(_) => Version(u32::MAX, 0, 0),
        }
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
    fn of(version: Version, loader: Option<LoaderKind>) -> Writes {
        let held = matches!(loader, Some(LoaderKind::Forge | LoaderKind::NeoForge));
        Writes { version, held }
    }

    /// The way the value is written, if it is one this game writes so: values
    /// of one way are put over each other. `None` for what is none of this
    /// game's, and for no value at all.
    fn form(self, key: &str, value: &str) -> Option<String> {
        if value.is_empty() || value.len() > MAX_VALUE {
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

/// Of the lines of the friend's own game those that the game of `base` reads, by what is
/// asked of a value that the servers share. The number of their version comes along where
/// both write alike since before or after 1.13: by it the game turns older lines.
pub(super) fn readable(mut lines: Vec<String>, base: Option<&Base>) -> Vec<String> {
    let known = base.and_then(|(game, loader)| Some((Version::of(game)?, loader)));
    let Some((version, loader)) = known else {
        return Vec::new();
    };
    let writes = Writes::of(version, loader.as_ref().map(|loader| loader.kind));
    let marker = |line: &String| line.strip_prefix("version:")?.parse::<u32>().ok();
    let marker = lines.iter().find_map(marker);
    let theirs = Writes {
        version: Version::of_marker(marker),
        held: true,
    };
    let is_alike = theirs.version.has_named_keys() == version.has_named_keys();
    lines.retain(|line| {
        let Some((key, value)) = line.split_once(':') else {
            return false;
        };
        let form = writes.form(key, value);
        match key {
            "version" => is_alike && marker.is_some(),
            LEFT_OUT if marker > Some(LAST_KNOWN) => false,
            // How they are written tells it by itself.
            _ if key.starts_with("key_") => form.is_some(),
            _ => form.is_some() && form == theirs.form(key, value),
        }
    });
    lines
}

/// What the game of `base` calls the language `windows`, if it surely has it. One it does
/// not have could keep an old version from joining a server.
pub(super) fn language(windows: &str, base: Option<&Base>) -> Option<String> {
    let new = match windows {
        "ko-KR" => "ko_kr",
        "ja-JP" => "ja_jp",
        "zh-CN" => "zh_cn",
        "zh-TW" => "zh_tw",
        "de-DE" => "de_de",
        "fr-FR" => "fr_fr",
        "es-ES" => "es_es",
        "pt-BR" => "pt_br",
        "ru-RU" => "ru_ru",
        _ => return None,
    };
    let (game, _) = base?;
    let writes = Writes::of(Version::of(game)?, None);
    let ways = [new.to_string(), windows.replace('-', "_")];
    ways.into_iter()
        .find(|way| writes.form("lang", way).is_some())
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
    /// What was read of the folder and could not be taken over yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read: Option<Changes>,
    /// The folder went to the bin: nothing there is looked at any more.
    #[serde(default)]
    gone: bool,
    /// A game was started on a file that was cut: what it wrote in its place
    /// says nothing of what the friend chose.
    #[serde(default)]
    torn: bool,
}

/// What the friend changed in a game: keys, the ways their values are written,
/// and the values, from a file of this time.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Changes {
    changed: Vec<(String, String, String)>,
    at: u64,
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
    /// The file had a [`LEFT_OUT`] once.
    #[serde(default)]
    had: bool,
}

fn note_of(state: &Path, name: &str) -> PathBuf {
    state.join(NOTES).join(format!("{name}.json"))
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

/// A file of the launcher's own: what is in it, or nothing yet where there is
/// none. `None` while it cannot be had. One that is torn is put aside as it is,
/// and one of a newer launcher stays where it is.
fn read_own<T: DeserializeOwned + Default>(file: &Path, schema: fn(&T) -> u32) -> Option<T> {
    let bytes = match read_up_to(file, MAX_FILE) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(T::default()),
        Err(_) => return None,
    };
    match serde_json::from_slice::<T>(&bytes) {
        Ok(read) => (schema(&read) == SCHEMA).then_some(read),
        Err(_) => {
            let mut aside = file.as_os_str().to_owned();
            aside.push(".damaged");
            std::fs::rename(file, aside).ok()?;
            Some(T::default())
        }
    }
}

/// The values as they are kept.
fn read_shared(state: &Path) -> Option<Shared> {
    read_own(&state.join(SHARED), |shared: &Shared| shared.schema)
}

/// What is noted of the folder of a game.
fn read_note(file: &Path) -> Option<Note> {
    read_own(file, |note: &Note| note.schema)
}

/// Whether a file of settings was broken off while it was written, as far as
/// that can be told: its last line has no end, or a line is gone that stood there
/// when the game was started and that no game leaves out.
fn is_cut(text: &Lines, started: Option<&Started>) -> bool {
    let lacks = |started: &Started| {
        let mut always = ALWAYS.iter();
        always.any(|key| started.values.contains_key(*key) && text.get(key).is_none())
    };
    text.is_cut() || started.is_some_and(lacks)
}

/// What was changed in this file of settings since the game was started.
fn changes(started: &Started, file: &Path, text: &Lines) -> Option<Changes> {
    let version = Version::of(&started.version)?;
    let writes = Writes {
        version,
        held: started.held,
    };
    let at = std::fs::metadata(file)
        .and_then(|found| found.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_millis() as u64);
    // Only what is written there: a file can have been cut short.
    let changed = shared_of(text, started.of_pack)
        .into_iter()
        .filter(|(key, value)| started.values.get(key) != Some(value))
        .filter_map(|(key, value)| {
            let form = writes.form(&key, &value)?;
            Some((key, form, value))
        })
        .collect();
    Some(Changes { changed, at })
}

/// Takes what was changed in the folder of one game that has ended. `false`
/// where that is to be tried again: what was read is noted in `started` then.
fn take_from(state: &Path, started: &mut Started) -> bool {
    let file = started.folder.join(options::FILE);
    let read = match (!started.gone).then(|| lines::read(&file)) {
        // Nothing is taken over from a file that was cut.
        Some(Read::Is(text)) if is_cut(&text, Some(started)) => return false,
        // The next start notes anew what is there.
        Some(Read::Is(_)) if started.torn => started.read.clone(),
        Some(Read::Is(text)) => changes(started, &file, &text),
        Some(Read::Held) => return false,
        // What was read before it went, or nothing.
        Some(Read::Not) | None => started.read.clone(),
    };
    let Some(read) = read else {
        return true;
    };
    if read.changed.is_empty() || put_shared(state, &read) {
        return true;
    }
    started.read = Some(read);
    false
}

/// Puts what was changed into the file of the launcher.
fn put_shared(state: &Path, changes: &Changes) -> bool {
    let Some(mut shared) = read_shared(state) else {
        return false;
    };
    shared.schema = SCHEMA;
    let at = changes.at;
    for (key, form, value) in changes.changed.iter().cloned() {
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
    let notes = notes.flatten().map(|entry| entry.path());
    for file in notes.filter(|file| file.extension().is_some_and(|it| it == "json")) {
        // One that cannot be had is left as it is.
        let Some(mut note) = read_note(&file) else {
            continue;
        };
        let Some(started) = note.started.as_mut().filter(|it| !runs(&it.folder)) else {
            continue;
        };
        if take_from(state, started) {
            note.started = None;
        }
        write_json(&file, &note);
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
/// the ways that it writes, the newest. With `took_out` it has no [`LEFT_OUT`] any more.
fn put(shared: &Shared, writes: Writes, of_pack: bool, took_out: bool, lines: &mut Lines) {
    let mut named = false;
    // The names of the keys wait until the game has written the file anew.
    let no_keys = writes.version.has_named_keys() && has_numbers_to_turn(lines);
    for (key, forms) in &shared.values {
        if !is_shared(key, of_pack)
            || (no_keys && key.starts_with("key_"))
            || (took_out && key == LEFT_OUT)
        {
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
    // While it cannot be told what was noted of this folder, nothing is written
    // into it, and no new note is made.
    let Some(mut note) = read_note(&file) else {
        return;
    };
    note.schema = SCHEMA;
    let options = game.folder.join(options::FILE);
    // While something of an earlier game could not be taken over, its note
    // stays, and nothing shared is written over what is there.
    let waits = note.started.is_some();
    // A file that was cut is not written.
    let of_here = note.started.as_ref();
    let of_here = of_here.filter(|it| it.folder == game.folder && !it.gone);
    let (read, torn) = match lines::read(&options) {
        Read::Is(text) if is_cut(&text, of_here) => (None, true),
        Read::Is(text) => (Some(text), false),
        _ => (None, false),
    };
    let of_this = |it: &&mut Started| torn && it.folder == game.folder && !it.gone;
    if let Some(started) = note.started.as_mut().filter(of_this) {
        started.torn = true;
    }
    if let Some(done) = note.packs.as_mut().filter(|_| torn) {
        done.was_cut(&game.folder);
    }
    if let (Some(known), Some(mut text)) = (Version::of(version), read) {
        let writes = Writes::of(known, loader);
        let of_pack = pack.modpack.is_some();
        let before = text.bytes();
        let done = note.packs.as_ref();
        let mended = done.is_some_and(|done| done.put_back(&game.folder, &mut text));
        if let Some(shared) = read_shared(&game.state).filter(|_| !waits) {
            let took_out = note.had && !mended && text.get(LEFT_OUT).is_none();
            put(&shared, writes, of_pack, took_out, &mut text);
        }
        note.had |= text.get(LEFT_OUT).is_some();
        let done = packs::switch(game, pack, known, &mut text, note.packs.as_ref());
        // What the game reads is what is there, whether this could be written.
        let written = text.bytes() == before || lines::write(&options, &text);
        if written {
            note.packs = done.or(note.packs);
            if let Some(done) = &mut note.packs {
                done.note(&text);
            }
        } else {
            tracing::warn!("the settings of a game are not written");
            text = Lines::of(&before);
        }
        if !waits {
            note.started = Some(Started {
                folder: game.folder.clone(),
                version: version.to_string(),
                held: writes.held,
                of_pack,
                values: shared_of(&text, of_pack),
                read: None,
                gone: false,
                torn: false,
            });
        }
    }
    write_json(&file, &note);
}

/// See [`super::after_games`].
pub(super) fn after_games(state: &Path, runs: &dyn Fn(&Path) -> bool) {
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    take_all(state, runs);
}

/// Forgets what was noted of the folder of this game, which goes. What could
/// not be taken over from it stays noted.
pub(super) fn forget(game: &Game) {
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let file = note_of(&game.state, &game.name);
    // One that cannot be had may hold what is not yet taken.
    let Some(mut note) = read_note(&file) else {
        return;
    };
    if let Some(started) = &mut note.started {
        started.gone = true;
        note.packs = None;
        write_json(&file, &note);
        return;
    }
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            tracing::warn!("what was noted of a game folder stays");
        }
        _ => {}
    }
}

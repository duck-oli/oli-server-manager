//! The resource packs of a server, and those the friend put in by the launcher, are
//! switched on in the game, once: what the friend switches off there stays off, also
//! in the next version of the pack. The list of the game holds what the friend put in
//! too, which stays as it is written, in its order.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mcsm_core::content::{Sha512, sha512_of};
use mcsm_link::{Pack, Place, Source};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::check::{self, folder_of};
use super::lines::Lines;
use super::share::Version;
use super::{Game, key, path_of, record};

/// The line of the packs that are on, the later the higher.
const ON: &str = "resourcePacks";
/// The line of those that are on although they are made for another version of
/// the game. Without it the game drops them. One that fits it takes out itself, and
/// leaves that pack off for this one start: see [`List::twice`].
const ANYWAY: &str = "incompatibleResourcePacks";

/// How many packs that left are remembered as switched off.
const MAX_OFF: usize = 200;

/// What was done for the packs in the folder of a game.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Done {
    folder: PathBuf,
    packs: Vec<One>,
    /// Those that left the list while the friend had them off.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    off: Vec<One>,
    /// The lines of the packs as they stood when a game was last started.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    lines: BTreeMap<String, String>,
    /// A game was started on a file that was cut: what it wrote of the packs says
    /// nothing of what the friend chose.
    #[serde(default)]
    cut: bool,
}

impl Done {
    /// Notes the lines as a game is started with them.
    pub(super) fn note(&mut self, text: &Lines) {
        let lines = [ON, ANYWAY].into_iter();
        let lines = lines.filter_map(|key| Some((key.to_string(), text.get(key)?.to_string())));
        self.lines = lines.collect();
        self.cut = false;
    }

    /// The game of `folder` is started on a file that was cut.
    pub(super) fn was_cut(&mut self, folder: &Path) {
        self.cut |= self.folder == folder;
    }

    /// Puts the lines of before a cut into what a game wrote over it, and tells
    /// whether there was one.
    pub(super) fn put_back(&self, folder: &Path, text: &mut Lines) -> bool {
        let cut = self.cut && self.folder == folder;
        for (key, line) in self.lines.iter().filter(|_| cut) {
            text.set(key, line);
        }
        cut
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct One {
    /// The name of its file.
    name: String,
    /// What it is a version of, where Modrinth says so.
    project: Option<String>,
    /// Its hash, or what else tells it from another file under its name.
    sha512: String,
    /// The launcher switched it on, and not the friend.
    added: bool,
}

/// The packs of the server that are in the folder, in the order of the list, and
/// above them those of the friend's.
fn there(game: &Game, pack: &Pack) -> Option<Vec<One>> {
    let wanted = check::wanted(game, pack).ok()?;
    let ours = record::read(game).ok()?.map(|record| record.now.ours);
    let ours = ours.unwrap_or_default();
    let is_file = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|found| found.is_file());
    let packs = wanted.files.iter();
    let packs = packs.filter(|want| want.file.place == Place::ResourcePack);
    let found = packs.filter_map(|want| {
        let project = match &want.file.from {
            Source::Modrinth { project, .. } if !project.is_empty() => Some(project.clone()),
            _ => None,
        };
        let laid = ours.iter().find(|one| key(one.listed()) == key(&want.at));
        let laid = laid.filter(|one| is_file(&path_of(&game.folder, &one.at)));
        let (at, sha512) = match laid {
            Some(one) => (one.at.clone(), one.sha512.clone()),
            // The very file the friend had there already.
            None => {
                let file = path_of(&game.folder, &want.at);
                let sha512 = Sha512(want.file.sha512);
                if !is_file(&file) || sha512_of(&file).ok()? != sha512 {
                    return None;
                }
                (want.at.clone(), sha512.hex())
            }
        };
        let name = at.rsplit('/').next()?.to_string();
        Some(One {
            name,
            project,
            sha512,
            added: false,
        })
    });
    let mut all: Vec<One> = found.collect();
    let own = crate::own::packs_on(game).ok()?;
    let own = own.into_iter().map(|one| One {
        name: one.name,
        project: one.project,
        sha512: one.which,
        added: false,
    });
    for one in own {
        // What the server has too is there already.
        if !all.iter().any(|other| key(&other.name) == key(&one.name)) {
            all.push(one);
        }
    }
    Some(all)
}

/// A name without what tells one version of a file from the next.
fn stem(name: &str) -> String {
    let name = key(name);
    let name = name.strip_suffix(&key(".zip")).unwrap_or(&name);
    let tells = |it: &char| !it.is_ascii_digit() && !" ._-+()[]".contains(*it);
    name.chars().filter(tells).collect()
}

/// Which of `new` takes the place of `gone`, if one does.
fn next_of(gone: &One, new: &[One], taken: &[Option<bool>]) -> Option<usize> {
    // Packs of two projects are never one, however they are named.
    let may_be = |at: &usize| {
        let other = new[*at].project.as_ref();
        other.is_none() || gone.project.is_none() || other == gone.project.as_ref()
    };
    let free = || (0..new.len()).filter(|at| taken[*at].is_none() && may_be(at));
    let project = gone.project.as_ref();
    let of_project =
        project.and_then(|project| free().find(|at| new[*at].project.as_ref() == Some(project)));
    of_project.or_else(|| {
        let stem_of_gone = stem(&gone.name);
        let mut alike = free().filter(|at| stem(&new[*at].name) == stem_of_gone);
        let first = alike.next()?;
        (!stem_of_gone.is_empty() && alike.next().is_none()).then_some(first)
    })
}

/// Whether the two are one pack: under one name, and not of two projects.
fn same(one: &One, other: &One) -> bool {
    let of_two = one.project.is_some() && other.project.is_some() && one.project != other.project;
    key(&one.name) == key(&other.name) && !of_two
}

/// A list of names as the game writes one, of which every entry keeps the letters
/// it was written with.
#[derive(Clone, PartialEq, Eq)]
struct List(Vec<(String, String)>);

impl List {
    /// `None` for what is no list of names.
    fn read(line: Option<&str>) -> Option<List> {
        let Some(line) = line else {
            return Some(List(Vec::new()));
        };
        let raw: Vec<&RawValue> = serde_json::from_str(line).ok()?;
        let entries = raw.into_iter().map(|raw| {
            let name = serde_json::from_str::<String>(raw.get()).ok()?;
            Some((raw.get().to_string(), name))
        });
        entries.collect::<Option<_>>().map(List)
    }

    fn line(&self) -> String {
        let raw: Vec<&str> = self.0.iter().map(|(raw, _)| raw.as_str()).collect();
        format!("[{}]", raw.join(","))
    }

    /// Where the pack of this file is, in whichever way it is written.
    fn position(&self, name: &str) -> Option<usize> {
        let (bare, long) = (key(name), key(&format!("file/{name}")));
        let mut all = self.0.iter();
        all.position(|(_, entry)| key(entry) == bare || key(entry) == long)
    }

    fn remove(&mut self, name: &str) {
        while let Some(at) = self.position(name) {
            self.0.remove(at);
        }
    }

    /// Puts the pack of this file in a second time, right after the first, by its bare
    /// name, which the game since 1.13 reads as the same file. Of a pack that is in the
    /// other list too and fits, the game only takes the entry out of that list, and goes
    /// on without the pack. The bare name is not in that list, so the pack is on by it.
    /// One that does not fit is on by the first, and the game drops the second.
    fn twice(&mut self, name: &str) {
        let is_bare = |(_, entry): &(String, String)| key(entry) == key(name);
        if let Some(at) = self.position(name).filter(|_| !self.0.iter().any(is_bare)) {
            self.0.insert(at + 1, written(name));
        }
    }

    fn push(&mut self, name: &str, entry: &str) {
        if self.position(name).is_none() {
            self.0.push(written(entry));
        }
    }
}

/// An entry as it is put in: letters of no code page are given by their numbers,
/// as games before 1.9 read the file in that of the PC.
fn written(name: &str) -> (String, String) {
    let plain = serde_json::Value::from(name).to_string();
    let mut raw = String::new();
    for letter in plain.chars() {
        match letter.is_ascii() {
            true => raw.push(letter),
            false => {
                let mut units = [0; 2];
                for unit in letter.encode_utf16(&mut units) {
                    raw.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    (raw, name.to_string())
}

/// Sets the lists of the game to what the server has now, and tells what was
/// done. `None` where the list of the game cannot be read: then nothing is
/// changed, and it is tried again the next time.
pub(super) fn switch(
    game: &Game,
    pack: &Pack,
    version: Version,
    lines: &mut Lines,
    done: Option<&Done>,
) -> Option<Done> {
    let mut now = there(game, pack)?;
    let mut on = List::read(lines.get(ON))?;
    let anyway = List::read(lines.get(ANYWAY));
    let (on_before, anyway_before) = (on.clone(), anyway.clone());
    let mut anyway = anyway.unwrap_or(List(Vec::new()));
    let entry = |name: &str| match version.has_named_keys() {
        true => format!("file/{name}"),
        false => name.to_string(),
    };

    // A note of another folder says nothing of this one.
    let before = done.filter(|done| done.folder == game.folder);
    let mut off = before.map_or_else(Vec::new, |done| done.off.clone());
    let before = before.map_or(&[][..], |done| &done.packs);
    let new: Vec<One> = now
        .iter()
        .filter(|one| !before.iter().any(|had| same(had, one)))
        .cloned()
        .collect();
    // For each new one, whether the launcher had switched on the one before it.
    let mut taken = vec![None; new.len()];
    for gone in before
        .iter()
        .filter(|had| !now.iter().any(|one| same(had, one)))
    {
        let Some(at) = next_of(gone, &new, &taken) else {
            if on.position(&gone.name).is_none() {
                off.push(gone.clone());
            }
            // One the friend had themselves, and still has, stays.
            let file = format!("{}/{}", folder_of(Place::ResourcePack), gone.name);
            if gone.added || !path_of(&game.folder, &file).exists() {
                on.remove(&gone.name);
                anyway.remove(&gone.name);
            }
            continue;
        };
        taken[at] = Some(gone.added);
        let name = &new[at].name;
        anyway.remove(&gone.name);
        let Some(place) = on.position(&gone.name) else {
            continue;
        };
        match on.position(name) {
            Some(_) => on.remove(&gone.name),
            None => {
                on.0[place] = written(&entry(name));
                on.remove(&gone.name);
            }
        }
        anyway.push(name, &entry(name));
    }

    // One that comes back stays off.
    off.retain(|left| {
        let same_name = (0..new.len()).find(|at| taken[*at].is_none() && same(left, &new[*at]));
        let Some(at) = same_name.or_else(|| next_of(left, &new, &taken)) else {
            return true;
        };
        taken[at] = Some(left.added);
        false
    });
    off.drain(..off.len().saturating_sub(MAX_OFF));

    for one in &mut now {
        if let Some(had) = before.iter().find(|had| same(had, one)) {
            one.added = had.added;
            // Another file under its name may be made for another version.
            if had.sha512 != one.sha512 && on.position(&one.name).is_some() {
                anyway.push(&one.name, &entry(&one.name));
            }
            continue;
        }
        let at = new.iter().position(|it| same(it, one));
        if let Some(added) = at.and_then(|at| taken[at]) {
            one.added = added;
            continue;
        }
        if on.position(&one.name).is_none() {
            one.added = true;
            on.push(&one.name, &entry(&one.name));
            anyway.push(&one.name, &entry(&one.name));
        }
    }

    if version.has_named_keys() {
        let had = anyway_before.as_ref();
        for one in &now {
            let is_new = had.is_some_and(|had| had.position(&one.name).is_none());
            if is_new && anyway.position(&one.name).is_some() {
                on.twice(&one.name);
            }
        }
    }
    if on != on_before {
        lines.set(ON, &on.line());
    }
    let had = anyway_before.as_ref();
    if had.is_some_and(|had| *had != anyway) {
        lines.set(ANYWAY, &anyway.line());
    }
    Some(Done {
        folder: game.folder.clone(),
        packs: now,
        off,
        lines: BTreeMap::new(),
        cut: false,
    })
}

//! What will be there once all that waits is done, and what would not work
//! then: what a mod or plugin needs is looked at by that, and not by what is
//! there now.

use std::collections::HashMap;
use std::sync::Arc;

use super::{FoundIn, Step, is_off, key};
use crate::content::list;
use crate::content::modrinth::How;
use crate::content::{Contents, Held, Kind, Known, lock};
use crate::model::Server;

/// One file or folder of a server, as it is or as it will be.
#[derive(Debug, Clone)]
pub(in crate::content) struct There {
    /// Where it is, as Windows compares it.
    pub(in crate::content) place: String,
    pub(in crate::content) on: bool,
    /// What is noted of it.
    pub(in crate::content) known: Option<Known>,
    /// By which the user knows it.
    pub(in crate::content) name: String,
}

impl There {
    pub(in crate::content) fn project(&self) -> Option<&str> {
        self.known.as_ref()?.project.as_deref()
    }
}

/// What is there once `steps` are done to what is there as `now`.
pub(in crate::content) fn after<'a>(
    now: &[There],
    steps: impl IntoIterator<Item = &'a Step>,
) -> Vec<There> {
    let mut there: HashMap<String, There> = now
        .iter()
        .map(|one| (one.place.clone(), one.clone()))
        .collect();
    for step in steps {
        let was = step.was.as_ref();
        let had = was.and_then(|was| there.remove(&key(&was.path)));
        let Some(then) = &step.then else {
            continue;
        };
        let place = key(&then.path);
        let had = had.or_else(|| there.remove(&place));
        // The same bytes are the same file, whose name alone changes.
        let is_same = was.is_some_and(|was| was.sha512 == then.sha512);
        let noted = then.known.as_deref().cloned();
        let (known, name) = match had.filter(|_| is_same) {
            Some(had) => (had.known.or(noted), had.name),
            None => (noted, step.title.clone()),
        };
        let on = !is_off(&then.path);
        let one = There {
            place: place.clone(),
            on,
            known,
            name,
        };
        there.insert(place, one);
    }
    there.into_values().collect()
}

/// What one step that waits makes of the server.
pub(in crate::content) struct Coming {
    pub(in crate::content) kind: Kind,
    /// Where what it is about is now; none of what comes where nothing is.
    pub(in crate::content) was: Option<String>,
    /// Whether it will be on; none if it goes.
    pub(in crate::content) on: Option<bool>,
    /// Another file comes: what is noted of that one, if anything.
    pub(in crate::content) other: Option<Option<Known>>,
}

pub(in crate::content) fn coming_of<'a>(steps: &'a [Step]) -> impl Iterator<Item = Coming> + 'a {
    steps.iter().map(|step| {
        let was = step.was.as_ref();
        let then = step.then.as_ref();
        let other = then.filter(|then| was.is_none_or(|was| was.sha512 != then.sha512));
        Coming {
            kind: step.kind,
            was: was.map(|was| key(&was.path)),
            on: then.map(|then| !is_off(&then.path)),
            other: other.map(|then| then.known.as_deref().cloned()),
        }
    })
}

/// The projects that one of which this is known does not work without.
pub(in crate::content) fn required(known: &Known) -> impl Iterator<Item = &str> {
    let needs = known.needs.iter().filter(|need| need.how == How::Required);
    needs
        .filter_map(|need| need.project.as_deref())
        .filter(|project| known.project.as_deref() != Some(*project))
}

/// The projects of what is on and does not work without `project`.
pub(super) fn needers<'a>(there: &'a [There], project: &'a str) -> impl Iterator<Item = &'a str> {
    let on = there.iter().filter(|one| one.on);
    on.filter_map(|one| one.known.as_ref())
        .filter(move |known| required(known).any(|needed| needed == project))
        .filter_map(|known| known.project.as_deref())
}

/// The project of what the step turns off or takes out, if it does either to
/// something that is on.
pub(super) fn taken_away(step: &Step, now: &[There]) -> Option<String> {
    let was = step.was.as_ref().filter(|was| !is_off(&was.path))?;
    let goes = step.then.as_ref();
    let goes = goes.is_none_or(|then| step.is_renamed() && is_off(&then.path));
    let place = key(&was.path);
    let there = now.iter().find(|one| one.place == place);
    let project = there
        .and_then(There::project)
        .map(str::to_string)
        .or_else(|| step.project.clone());
    project.filter(|_| goes)
}

impl Contents {
    /// What the server has of contents now, with what is noted of each.
    pub(super) fn there_now(&self, id: &str, held: &Arc<Held>, server: &Server) -> Vec<There> {
        let found = FoundIn::of(server).entries;
        let mut memory = lock(&held.memory);
        let record = self.record(id, &mut memory);
        let there = found.iter().map(|(_, entry)| There {
            place: key(&entry.path),
            on: entry.on,
            known: list::known(record, entry).cloned(),
            name: entry.name_on().to_string(),
        });
        there.collect()
    }
}

//! Noting in the record what the app did of a change. What was done is
//! written down with what waited first, so that a record that cannot be
//! written loses nothing: it is tried again at the next start, change or
//! look, and until then the change is known by what is written down.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::SystemTime;

use serde_json::Map;

use super::apply::ids_and_stamps;
use super::keep::{OLD_DEPTH, Place, is_plain, own_files};
use super::{Applied, Before, ChangeId, LastChange, Next, SCHEMA, key, last_change, turned};
use crate::backup::moment::{Moment, reached};
use crate::backup::world::path_of;
use crate::content::list::{seconds, sha512_of, without_off};
use crate::content::{Contents, Held, Known, Record, lock};
use crate::exchange::last;
use crate::model::Server;
use crate::{Error, Result};

impl Contents {
    /// Notes in the record what the steps of `next` say the app did: what is
    /// known of the files that came, the file that each took the place of,
    /// and the change as a whole. Then what was written down goes. Tells
    /// whether the record did not know of the change yet.
    ///
    /// `ids` says which thing each file was before any of them was moved.
    /// Without it this is a later try, and the folder is looked at as it is
    /// now: a file is only noted if it still is the one that came.
    ///
    /// `Err` if the record cannot be written. What was written down stays
    /// then, to be noted another time.
    pub(super) fn note_done(
        &self,
        id: &str,
        held: &Arc<Held>,
        server: &Server,
        next: &Next,
        ids: Option<&HashMap<String, String>>,
    ) -> Result<bool> {
        let old = self
            .old_dir(id)
            .ok_or_else(|| Error::BadName(id.to_string()))?;
        let now = ids_and_stamps(server);
        let later = ids.is_none();
        let found: HashMap<String, String> = match later {
            true => now
                .iter()
                .map(|(place, (at, _, _))| (place.clone(), at.clone()))
                .collect(),
            false => HashMap::new(),
        };
        let ids = ids.unwrap_or(&found);
        // The files that the record names as kept.
        let named = |record: &Record| -> HashSet<String> {
            let before = record.files.values();
            let before = before.filter_map(|known| Some(known.before.as_ref()?.sha512));
            let last = last_change(record).map_or_else(Vec::new, |last| last.parts);
            let gone = last.iter().filter_map(|part| part.was.as_ref()?.sha512);
            before.chain(gone).map(|sha| sha.hex()).collect()
        };
        let mut memory = lock(&held.memory);
        // Into the record itself: while that cannot be read nothing is
        // noted, and what waits to be stays for the next try.
        if memory.record.is_none() {
            memory.record = Some(self.load(id)?);
        }
        let record = self.record(id, &mut memory);
        // In the record already: of this run of the app, where it could not
        // be written, or written before the app ended.
        let is_new = !last_change(record).is_some_and(|last| last.id == next.change);
        let named_before = named(record);
        if is_new {
            let mut parts = Vec::new();
            for step in next.steps.iter().filter(|step| step.done) {
                let mut part = step.clone();
                (part.begun, part.done) = (false, false);
                let had = step.was.as_ref().and_then(|was| {
                    let sha512 = was.sha512?;
                    let is_it = |known: &Known| known.sha512 == sha512;
                    let noted = match ids.get(&key(&was.path)).filter(|_| !later) {
                        Some(at) => record.files.remove(at),
                        // The folder was looked at with the file at its new
                        // place: it was noted by its place while on, or by
                        // its own.
                        None => {
                            let places = [turned(&was.path, false, true), was.path.clone()];
                            let at = places
                                .into_iter()
                                .find(|at| record.files.get(at).is_some_and(is_it));
                            at.and_then(|at| record.files.remove(&at))
                        }
                    };
                    // Only of this very file: one that was put there by hand
                    // since is not what the record knows.
                    noted.filter(is_it)
                });
                if let Some(was) = &mut part.was {
                    was.known = had.clone().map(Box::new);
                }
                if let Some(then) = step.then.as_ref()
                    && let Some(sha512) = then.sha512
                    && let Some((at, size, modified)) = now.get(&key(&then.path))
                    // Later, only the file that came is what is known of it.
                    && (!later || {
                        let file = path_of(&server.dir, &then.path);
                        sha512_of(&file).is_ok_and(|found| found == sha512)
                    })
                {
                    let mut known = match step.is_renamed() {
                        true => had.clone(),
                        false => then.known.clone().map(|known| *known),
                    }
                    .unwrap_or_else(|| Known::new(*size, *modified, sha512));
                    (known.size, known.modified, known.sha512) = (*size, *modified, sha512);
                    if !step.is_renamed() {
                        let gone = step
                            .was
                            .as_ref()
                            .zip(step.was.as_ref().and_then(|was| was.sha512));
                        known.before = gone.map(|(was, sha512)| {
                            let name = last(&was.path);
                            let mut noted = had.clone();
                            if let Some(noted) = &mut noted {
                                noted.before = None;
                            }
                            Before {
                                sha512,
                                file: without_off(name).unwrap_or(name).to_string(),
                                number: noted.as_ref().and_then(|noted| noted.number.clone()),
                                known: noted.map(Box::new),
                            }
                        });
                    }
                    record.files.insert(at.clone(), known);
                }
                parts.push(part);
            }
            let ran = next.noting.as_ref().is_some_and(|noting| noting.ran);
            let last = LastChange {
                id: next.change.clone(),
                at: seconds(SystemTime::now()),
                ran: next.undo || ran,
                parts,
                later: Map::new(),
            };
            record.last_change = serde_json::to_value(last).ok();
        }
        // Only the one file before each is kept, and what the last change
        // took away.
        let kept = named(record);
        drop(memory);
        // Nothing that was kept goes before the record that names it no more
        // is written.
        self.try_save(id, held)?;
        // Only what this record itself named until now goes, and only where
        // the app keeps files. What no record names, as after one that could
        // not be read, goes by its age alone.
        if is_new && is_plain(&old, OLD_DEPTH) {
            for file in own_files(&old, Place::Kept) {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                if named_before.contains(&*name) && !kept.contains(&*name) {
                    let _ = std::fs::remove_file(&file);
                }
            }
        }
        reached(Moment::ContentNoted);
        // What was not done and may pass waits on, as a change of its own.
        let waits = next.noting.as_ref().map(|noting| &noting.waits);
        let waits = waits.filter(|steps| !steps.is_empty());
        let waits = waits.map(|steps| Next {
            schema: SCHEMA,
            change: ChangeId::new(),
            undo: next.undo,
            steps: steps.clone(),
            earlier: None,
            noting: None,
            later: next.later.clone(),
        });
        self.write_next(id, held, waits.as_ref())?;
        Ok(is_new)
    }

    /// Tries again to note a change that is done, at a start. What was left
    /// of it is told if the app was started again since: whoever asked then
    /// has not heard of it.
    pub(super) fn note_again(&self, id: &str, held: &Arc<Held>, next: &Next) -> Applied {
        let noted = self
            .store
            .with_server(id, |server| self.note_done(id, held, server, next, None));
        match noted {
            Ok(true) => Applied {
                changed: next.steps.iter().filter(|step| step.done).count(),
                left: next.noting.clone().unwrap_or_default().left,
                left_at: Vec::new(),
                still_waits: false,
            },
            Ok(false) => Applied::default(),
            Err(error) => {
                tracing::warn!(server = %id, kind = error.kind(), "a change of contents is not noted yet");
                Applied::default()
            }
        }
    }

    /// Notes a change that is done and only written down so far, if there
    /// is one. For whoever holds the turn to change the contents.
    pub(super) fn note_what_waits(&self, id: &str, held: &Arc<Held>) -> Result<()> {
        let Some(next) = self.read_next_anew(id, held)? else {
            return Ok(());
        };
        if next.noting.is_none() {
            return Ok(());
        }
        let noted = self
            .store
            .with_server(id, |server| self.note_done(id, held, server, &next, None));
        noted.map(drop)
    }

    /// The same, at a look, unless the contents are being changed just now.
    /// A failure stays for the next time.
    pub(super) fn note_if_free(&self, id: &str, held: &Arc<Held>) {
        let waits = self.read_next(id, held);
        if !waits.is_some_and(|next| next.noting.is_some()) {
            return;
        }
        if let Ok(_changing) = held.changing.try_lock() {
            let _ = self.note_what_waits(id, held);
        }
    }
}

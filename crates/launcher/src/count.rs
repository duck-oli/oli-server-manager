//! What is done on the disk, counted by the tests: nobody else hears of it.

#[cfg(not(test))]
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Does {
    /// The names in a folder are gone through.
    Walks,
    /// A jar is opened for what it says of itself.
    Opens,
    /// A file is read whole, to be compared.
    Reads,
    /// Something the launcher notes is written.
    Writes,
    /// It is begun to look at all the files of a game.
    Looks,
    /// Bytes that came are put into a file.
    Puts,
    /// It is tried whether a second name of a file goes into a folder.
    Links,
}

#[cfg(not(test))]
pub(crate) fn count(_: Does, _: &Path) {}

#[cfg(test)]
pub(crate) use tests::count;

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};
    use std::thread::ThreadId;

    use super::Does;

    /// Of all tests at once, which are told apart by their folders.
    static ALL: Mutex<Vec<(Does, PathBuf, ThreadId)>> = Mutex::new(Vec::new());

    pub(crate) fn count(does: Does, path: &Path) {
        let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        all.push((does, path.to_path_buf(), std::thread::current().id()));
    }

    /// The threads that did it under `root`.
    pub(crate) fn threads(root: &Path, does: Does) -> Vec<ThreadId> {
        let all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        let of = |one: &&(Does, PathBuf, ThreadId)| one.0 == does && one.1.starts_with(root);
        all.iter().filter(of).map(|(.., thread)| *thread).collect()
    }

    /// Whether that was done under `root` since [`taken`] was asked last.
    pub(crate) fn was(root: &Path, does: Does) -> bool {
        let all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        all.iter()
            .any(|(one, path, _)| *one == does && path.starts_with(root))
    }

    /// How often each was done under `root` since this was asked last: walks, opens,
    /// reads and writes.
    pub(crate) fn taken(root: &Path) -> [usize; 4] {
        let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        let of = |does| {
            let mut its = all.iter();
            its.by_ref()
                .filter(|(one, path, _)| *one == does && path.starts_with(root))
                .count()
        };
        let counts = [Does::Walks, Does::Opens, Does::Reads, Does::Writes].map(of);
        all.retain(|(_, path, _)| !path.starts_with(root));
        counts
    }
}

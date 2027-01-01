//! The license of the app, and those of what others made and is in the exe.

use std::path::{Path, PathBuf};

use mcsm_core::{Error, Result, files::RelPath, paths::Paths, store::write_atomic};

use crate::{
    messages::kind_of,
    open::{self, OpenError, Place},
};

/// Made by `tools/third_party_notices.py`.
pub const NOTICES: &str = include_str!("../../../THIRD-PARTY-NOTICES.txt");
const FILE: &str = "THIRD-PARTY-NOTICES.txt";

/// Writes them into the app's own folder and opens them with the user's program
/// for text.
pub(crate) fn show(paths: &Paths) -> std::result::Result<(), OpenError> {
    let file = put(paths).map_err(|error| {
        tracing::warn!(kind = kind_of(&error), "cannot write the licenses");
        OpenError::Failed
    })?;
    let dir = file.parent().ok_or(OpenError::Failed)?;
    let at = RelPath::parse(FILE).map_err(|_| OpenError::Failed)?;
    open::open(dir, &Place::File(at))
}

/// Puts them where the app keeps its own files, unless they are there.
fn put(paths: &Paths) -> Result<PathBuf> {
    let file = paths.state.with_file_name(FILE);
    if std::fs::read(&file).is_ok_and(|there| there == NOTICES.as_bytes()) {
        return Ok(file);
    }
    let folder = file.parent().unwrap_or(Path::new(""));
    std::fs::create_dir_all(folder).map_err(|source| Error::Io {
        path: folder.to_path_buf(),
        source,
    })?;
    // Takes the place of whatever is there instead of writing into it.
    write_atomic(&file, NOTICES.as_bytes())?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_licenses_are_written_anew_where_they_are_not_those_of_this_version() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let file = put(&paths).unwrap();
        assert_eq!(file.parent(), paths.state.parent());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), NOTICES);
        std::fs::write(&file, "old").unwrap();
        assert_eq!(put(&paths).unwrap(), file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), NOTICES);
        let beside = std::fs::read_dir(file.parent().unwrap()).unwrap();
        assert_eq!(beside.count(), 1);
    }

    #[test]
    fn the_licenses_are_written_through_no_name_that_is_there() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let mine = temp.path().join("mine");
        std::fs::write(&mine, "mine").unwrap();
        let file = paths.state.with_file_name(FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Another name of the same file, in both places.
        std::fs::hard_link(&mine, file.with_extension("new")).unwrap();
        std::fs::hard_link(&mine, &file).unwrap();
        put(&paths).unwrap();
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), NOTICES);
    }
}

use std::path::Path;

/// Puts `program` at `exe`, in the place of an installed one, if it is not there
/// already: Windows can hold the file for a moment after it ran, and nothing can be
/// written over it then.
pub fn stand_in(exe: &Path, program: &[u8]) {
    if std::fs::read(exe).ok().as_deref() != Some(program) {
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(exe, program).unwrap();
    }
}

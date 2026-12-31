use std::path::Path;
use std::time::{Duration, Instant};

/// Another program has the file open and lets nobody else.
const SHARING_VIOLATION: i32 = 32;

/// Puts `program` at `exe`, in the place of an installed one, if it is not there
/// already: Windows can hold the file for a moment after it ran, and nothing can be
/// written over it then. One that cannot even be read for a moment is waited for.
pub fn stand_in(exe: &Path, program: &[u8]) {
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    let start = Instant::now();
    while std::fs::read(exe).ok().as_deref() != Some(program) {
        match std::fs::write(exe, program) {
            Err(error)
                if error.raw_os_error() == Some(SHARING_VIOLATION)
                    && start.elapsed() < Duration::from_secs(10) =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            written => return written.unwrap(),
        }
    }
}

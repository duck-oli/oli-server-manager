use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};

/// Puts `program` at `exe`, in the place of an installed one, if it is not there
/// already. Windows can hold a program for a moment after it was written or ran: it
/// cannot be written over then, and sometimes not even be read, which is waited for.
pub fn stand_in(exe: &Path, program: &[u8]) {
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    let start = Instant::now();
    loop {
        let result = match std::fs::read(exe) {
            Ok(there) if there == program => return,
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => std::fs::write(exe, program),
        };
        match result {
            Ok(()) => return,
            Err(error) if start.elapsed() > Duration::from_secs(10) => {
                panic!("{}: {error}", exe.display())
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

//! Reading a file from the drive itself, and not what Windows still has of it in its
//! memory: only that tells whether the drive has what it was given.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;

/// Reading so goes by whole sectors, into memory that lies by them. No drive has larger
/// ones.
const SECTOR: usize = 4096;
const CHUNK: usize = 256 * 1024;

fn open(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    let opened = options
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING)
        .open(path);
    #[cfg(test)]
    tests::ASKED.lock().unwrap().push(path.to_path_buf());
    match opened {
        Err(error) if is_refused(&error) => File::open(path),
        opened => opened,
    }
}

/// Gives `take` all of the file at `path`, part after part, and tells how much that was.
/// Where a drive cannot be asked so, it is read as any file.
pub(super) fn read(path: &Path, mut take: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<u64> {
    let mut file = open(path)?;
    // Of a small file no more is asked for than it has, and one sector more, so that the
    // read that does not fill it says that this was the end.
    let size = file.metadata()?.len();
    let room = size.min(CHUNK as u64) as usize;
    let room = room.next_multiple_of(SECTOR) + SECTOR;
    let mut memory = vec![0; room + SECTOR];
    let from = memory.as_ptr().align_offset(SECTOR);
    let buffer = &mut memory[from..from + room];
    let mut done = 0;
    loop {
        let length = match file.read(buffer) {
            Ok(length) => length,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if done == 0 && is_refused(&error) => {
                file = File::open(path)?;
                continue;
            }
            Err(error) => return Err(error),
        };
        take(&buffer[..length])?;
        done += length as u64;
        // Nothing comes after a part of a sector.
        if length == 0 || !length.is_multiple_of(SECTOR) {
            return Ok(done);
        }
    }
}

/// All of a file that is no longer than `limit`. A longer one is
/// [`ErrorKind::FileTooLarge`].
pub(super) fn read_within(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read(path, |part| {
        if (bytes.len() + part.len()) as u64 > limit {
            return Err(ErrorKind::FileTooLarge.into());
        }
        bytes.extend_from_slice(part);
        Ok(())
    })?;
    Ok(bytes)
}

/// A file that is read so from any place in it.
pub(super) struct Past {
    file: File,
    memory: Vec<u8>,
    /// Where the part begins in `memory`, how long it is and where it is in the file.
    from: usize,
    length: usize,
    at: u64,
    /// Where is read next.
    next: u64,
}

impl Past {
    pub(super) fn open(path: &Path) -> io::Result<Past> {
        let memory = vec![0; CHUNK + SECTOR];
        let from = memory.as_ptr().align_offset(SECTOR);
        let mut past = Past {
            file: open(path)?,
            memory,
            from,
            length: 0,
            at: 0,
            next: 0,
        };
        match past.load() {
            Err(error) if is_refused(&error) => {
                past.file = File::open(path)?;
                past.load()?;
            }
            loaded => loaded?,
        }
        Ok(past)
    }

    /// Reads the part that `next` is in.
    fn load(&mut self) -> io::Result<()> {
        self.length = 0;
        self.at = self.next - self.next % CHUNK as u64;
        self.file.seek(SeekFrom::Start(self.at))?;
        let part = &mut self.memory[self.from..self.from + CHUNK];
        // Nothing comes after a part of a sector.
        while self.length < CHUNK && self.length.is_multiple_of(SECTOR) {
            match self.file.read(&mut part[self.length..]) {
                Ok(0) => break,
                Ok(length) => self.length += length,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl Read for Past {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if !(self.at..self.at + self.length as u64).contains(&self.next) {
            self.load()?;
        }
        let part = &self.memory[self.from..self.from + self.length];
        let skipped = usize::try_from(self.next - self.at).unwrap_or(usize::MAX);
        let part = part.get(skipped..).unwrap_or_default();
        let length = part.len().min(into.len());
        into[..length].copy_from_slice(&part[..length]);
        self.next += length as u64;
        Ok(length)
    }
}

impl Seek for Past {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let next = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.next.checked_add_signed(by),
            SeekFrom::End(by) => self.file.metadata()?.len().checked_add_signed(by),
        };
        self.next = next.ok_or(ErrorKind::InvalidInput)?;
        Ok(self.next)
    }
}

/// Whether a drive says so that it cannot be asked this way: `ERROR_INVALID_FUNCTION`,
/// `ERROR_NOT_SUPPORTED` or `ERROR_INVALID_PARAMETER`.
fn is_refused(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(1 | 50 | 87))
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::*;

    /// The files that a drive was asked for so.
    pub(super) static ASKED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// How many of them are in `folder`.
    pub(in crate::backup) fn asked_in(folder: &Path) -> usize {
        let asked = ASKED.lock().unwrap();
        // They may be written in the long way.
        let name = folder.file_name();
        let is_in = |path: &&PathBuf| path.iter().any(|part| Some(part) == name);
        asked.iter().filter(is_in).count()
    }

    #[test]
    fn all_of_a_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let sizes = [0, 1, SECTOR - 1, SECTOR, SECTOR + 1, CHUNK];
        for size in sizes.into_iter().chain([CHUNK + 1, 3 * CHUNK + SECTOR]) {
            let content: Vec<u8> = (0..size).map(|at| (at % 251) as u8).collect();
            std::fs::write(&path, &content).unwrap();
            assert!(
                read_within(&path, size as u64).unwrap() == content,
                "{size}"
            );
            if size > 0 {
                let error = read_within(&path, size as u64 - 1).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::FileTooLarge);
            }
        }
    }

    #[test]
    fn a_file_is_read_from_any_place_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        for size in [0, 1, SECTOR, CHUNK, 2 * CHUNK + SECTOR + 1] {
            let content: Vec<u8> = (0..size).map(|at| (at % 251) as u8).collect();
            std::fs::write(&path, &content).unwrap();
            let mut past = Past::open(&path).unwrap();
            for at in [0, 1, SECTOR - 1, CHUNK - 1, CHUNK, 2 * CHUNK + 5, 7, size] {
                past.seek(SeekFrom::Start(at as u64)).unwrap();
                let mut rest = Vec::new();
                past.read_to_end(&mut rest).unwrap();
                assert!(rest == content[at.min(size)..], "{size} from {at}");
            }
            assert_eq!(past.seek(SeekFrom::End(-(size as i64))).unwrap(), 0);
            assert!(past.seek(SeekFrom::Current(-1)).is_err());
        }
    }
}

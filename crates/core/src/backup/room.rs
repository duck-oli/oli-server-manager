//! The room that a backup leaves on its drive: a running server saves its world on it.

use std::io::{self, ErrorKind, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU64, Ordering};

/// What a backup leaves free.
pub(super) const SPARE: u64 = 256 * 1024 * 1024;
/// A file takes whole ones of these.
const CLUSTER: u64 = 4096;

type Free<'a> = dyn Fn() -> Option<u64> + Sync + 'a;

/// Asked before anything is written, however much a server has taken since.
#[derive(Default)]
pub(super) struct Room<'a> {
    /// What the drive has left. Without it nothing is asked.
    free: Option<Box<Free<'a>>>,
    /// What all threads together are about to write.
    about: AtomicU64,
}

/// What somebody is writing, until this is dropped.
pub(super) struct Taken<'a> {
    room: &'a Room<'a>,
    bytes: u64,
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        self.room.about.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

impl<'a> Room<'a> {
    pub(super) fn of(free: impl Fn() -> Option<u64> + Sync + 'a) -> Room<'a> {
        Room {
            free: Some(Box::new(free)),
            about: AtomicU64::new(0),
        }
    }

    /// Before `bytes` are written. As when the drive is full if less than [`SPARE`]
    /// would be left then.
    pub(super) fn take(&self, bytes: u64) -> io::Result<Taken<'_>> {
        let bytes = bytes.next_multiple_of(CLUSTER);
        let about = self.about.fetch_add(bytes, Ordering::AcqRel) + bytes;
        let taken = Taken { room: self, bytes };
        let free = self.free.as_ref().and_then(|free| free());
        match free.is_some_and(|free| free < SPARE.saturating_add(about)) {
            true => Err(ErrorKind::StorageFull.into()),
            false => Ok(taken),
        }
    }
}

/// Writes to a file as long as there is room.
pub(super) struct Roomed<'a, W> {
    pub(super) to: W,
    pub(super) room: &'a Room<'a>,
}

impl<W: Write> Write for Roomed<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _taken = self.room.take(bytes.len() as u64)?;
        self.to.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

impl<W: Seek> Seek for Roomed<'_, W> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.to.seek(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_all_are_about_to_write_is_reckoned_before_it_is_written() {
        let free = AtomicU64::new(SPARE + 3 * CLUSTER);
        let room = Room::of(|| Some(free.load(Ordering::Relaxed)));
        let first = room.take(1).unwrap();
        let second = room.take(CLUSTER + 1).unwrap();
        assert!(room.take(1).is_err());
        drop(second);
        let second = room.take(2 * CLUSTER).unwrap();
        // Somebody else took it.
        drop((first, second));
        free.store(SPARE + CLUSTER - 1, Ordering::Relaxed);
        assert!(room.take(1).is_err());
        let mut into = Roomed {
            to: Vec::new(),
            room: &room,
        };
        let full = into.write_all(b"a").unwrap_err();
        assert_eq!(full.kind(), ErrorKind::StorageFull);
        assert!(into.to.is_empty());
        assert_eq!(room.about.load(Ordering::Relaxed), 0);
    }
}

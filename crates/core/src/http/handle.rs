//! Renaming and deleting a file through the handle that has it open, so that it
//! happens to that very file, whatever its path names by then.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, Prefix};

use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, GENERIC_WRITE,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_INFO_BY_HANDLE_CLASS, FILE_RENAME_INFO,
    FILE_SHARE_READ, FileDispositionInfo, FileDispositionInfoEx, FileRenameInfo, FileRenameInfoEx,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::WindowsProgramming::{
    FILE_RENAME_FLAG_POSIX_SEMANTICS, FILE_RENAME_FLAG_REPLACE_IF_EXISTS,
};

/// Opens or creates a file that can then be renamed and deleted through the
/// handle. Until it is closed, others may read the file but not write, rename or
/// delete it. The content is left as it was.
pub(super) fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .access_mode(GENERIC_WRITE | DELETE)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

/// Moves a file from `open` to `to`, on the same volume, replacing what is there.
/// A file there may be open elsewhere if it is shared for deleting. Where the
/// file system cannot do that, such a file makes this fail.
pub(super) fn rename(file: &File, to: &Path) -> io::Result<()> {
    let name = full_name(to)?;
    // The structure ends in an array of one, from which the name runs on.
    let size = size_of::<FILE_RENAME_INFO>() + size_of_val(name.as_slice());
    // Of `u64` to be aligned for the structure. Zeroed: no root directory.
    let mut buffer = vec![0u64; size.div_ceil(size_of::<u64>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `info` is aligned and points at `size` zeroed bytes, which hold
    // the structure followed by the whole of `name`.
    unsafe {
        // In bytes, without the closing zero.
        (*info).FileNameLength = ((name.len() - 1) * size_of::<u16>()) as u32;
        (&raw mut (*info).FileName)
            .cast::<u16>()
            .copy_from_nonoverlapping(name.as_ptr(), name.len());
    }
    // SAFETY: `info` is the structure this class takes, filled in above, and
    // `buffer` outlives the call.
    let posix = unsafe {
        (*info).Anonymous.Flags =
            FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
        set(file, FileRenameInfoEx, info, size)
    };
    // SAFETY: the same structure, which the older class reads with a yes or no
    // where the newer one has flags.
    or_older(posix, || unsafe {
        (*info).Anonymous.ReplaceIfExists = true;
        set(file, FileRenameInfo, info, size)
    })
}

/// Deletes a file from `open`. It is gone once `file` is closed, even if others
/// still read it. Where the file system cannot do that, it goes when the last
/// of them closes it.
pub(super) fn delete(file: &File) -> io::Result<()> {
    let posix = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    // SAFETY: the structure this class takes, with its own size.
    let done = unsafe { set(file, FileDispositionInfoEx, &posix, size_of_val(&posix)) };
    or_older(done, || {
        let plain = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the structure this class takes, with its own size.
        unsafe { set(file, FileDispositionInfo, &plain, size_of_val(&plain)) }
    })
}

/// Runs `older` if Windows or the file system does not know the newer call. Any
/// other failure, such as a refusal, is returned as it is.
fn or_older(newer: io::Result<()>, older: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    const UNKNOWN: [u32; 3] = [
        ERROR_INVALID_FUNCTION,
        ERROR_NOT_SUPPORTED,
        ERROR_INVALID_PARAMETER,
    ];
    match newer {
        Err(error)
            if error
                .raw_os_error()
                .is_some_and(|code| UNKNOWN.contains(&(code as u32))) =>
        {
            older()
        }
        result => result,
    }
}

/// # Safety
///
/// `info` must point at `size` bytes holding what `class` takes.
unsafe fn set<T>(
    file: &File,
    class: FILE_INFO_BY_HANDLE_CLASS,
    info: *const T,
    size: usize,
) -> io::Result<()> {
    // SAFETY: the handle stays open while `file` is borrowed, and the caller
    // answers for `info` and `size`.
    let done = unsafe {
        SetFileInformationByHandle(file.as_raw_handle(), class, info.cast(), size as u32)
    };
    if done == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The absolute `\\?\` spelling of a path, which Windows takes at any length,
/// ready for Windows: UTF-16 with a closing zero.
fn full_name(path: &Path) -> io::Result<Vec<u16>> {
    let full = std::path::absolute(path)?;
    // How much of the plain spelling the long prefix replaces.
    let (prefix, replaced) = match full.components().next() {
        Some(Component::Prefix(start)) => match start.kind() {
            Prefix::Disk(_) => (r"\\?\", 0),
            Prefix::UNC(..) => (r"\\?\UNC\", 2),
            _ => ("", 0),
        },
        _ => ("", 0),
    };
    Ok(prefix
        .encode_utf16()
        .chain(full.as_os_str().encode_wide().skip(replaced))
        .chain([0])
        .collect())
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};

    use super::*;

    #[test]
    fn only_an_unsupported_call_falls_back() {
        let failed = |code: u32| Err(io::Error::from_raw_os_error(code as i32));
        for code in [
            ERROR_INVALID_FUNCTION,
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_PARAMETER,
        ] {
            assert!(or_older(failed(code), || Ok(())).is_ok(), "{code}");
        }
        for code in [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION] {
            let kept = or_older(failed(code), || panic!("fell back on {code}"));
            assert_eq!(kept.unwrap_err().raw_os_error(), Some(code as i32));
        }
        or_older(Ok(()), || panic!("fell back on success")).unwrap();
    }

    #[test]
    fn full_names_take_the_long_prefix_once() {
        let full = |path: &str| {
            let name = full_name(Path::new(path)).unwrap();
            assert_eq!(name.last(), Some(&0));
            String::from_utf16(&name[..name.len() - 1]).unwrap()
        };
        assert_eq!(full(r"C:\mc\a b\서버.jar"), r"\\?\C:\mc\a b\서버.jar");
        assert_eq!(full("C:/mc/./server.jar"), r"\\?\C:\mc\server.jar");
        assert_eq!(full(r"\\nas\mc\server.jar"), r"\\?\UNC\nas\mc\server.jar");
        assert_eq!(full(r"\\?\C:\mc\server.jar"), r"\\?\C:\mc\server.jar");
        let relative = full("server.jar");
        assert!(relative.starts_with(r"\\?\"), "{relative}");
        assert!(relative.ends_with(r"\server.jar"), "{relative}");
    }
}

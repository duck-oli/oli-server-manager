//! Work on the disk through handles: checking and holding folders, so that
//! no link is followed, and renaming, copying and deleting.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_NAME_NORMALIZED,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FileBasicInfo, FileIdType, GetFileAttributesExW, GetFileExInfoStandard,
    GetFileInformationByHandle, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    GetLongPathNameW, GetVolumeInformationByHandleW, GetVolumePathNameW, MoveFileExW, OpenFileById,
    VOLUME_NAME_DOS, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

use super::text::MAX_TEXT_BYTES;
use crate::backup::auto::from_ticks;
use crate::http::{handle, long_path};
use crate::{Error, Result};

/// Which file or folder something is: its volume, its number there, and when it
/// was made, because FAT gives a number again. It stays while the thing is
/// written to, and on NTFS while it is renamed.
pub(crate) type Identity = (u32, u64, u64);

/// A file or folder as it was when looked at, to tell before deleting it that
/// it is still that one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) id: Identity,
    /// Of a file, its size and when it was last written. `None` for a folder,
    /// whose contents come and go.
    pub(crate) file: Option<(u64, u64)>,
}

/// What tells whether a file was changed since it was looked at.
///
/// Its size and the time it was last written are not enough: whoever writes to it
/// can put the time back, and another file can take its place with both the same.
/// So there is its number too, and when Windows last saw anything of it change,
/// which it notes by itself: at every write through a handle, and when the file is
/// renamed or gets a second name. What it never notes there is a write through a map
/// of the file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Marks {
    pub(crate) size: u64,
    /// As Windows counts, like `changed`.
    pub(crate) modified: u64,
    /// 0 on a drive that gives none.
    pub(crate) number: u64,
    /// 0 on a drive that does not note it.
    pub(crate) changed: u64,
}

/// What `copy` made: every entry by its path below the copy, the copy itself
/// being empty.
pub(super) type Copied = HashMap<PathBuf, Stamp>;

/// The folder of a server, as it was when opened.
pub(super) struct Root {
    /// Where it really is, no link on the way.
    pub(super) path: PathBuf,
    pub(super) id: Identity,
}

impl Root {
    /// Follows links, once: what `dir` leads to now is the folder from then on.
    pub(super) fn find(dir: &Path) -> std::io::Result<Root> {
        let path = std::fs::canonicalize(dir)?;
        let folder = open_attributes(&path)?;
        if !folder.metadata()?.is_dir() {
            return Err(ErrorKind::NotADirectory.into());
        }
        let id = id_of(&folder)?;
        Ok(Root { path, id })
    }

    /// Holds the folder, checked to still be the one that was found, and where
    /// it was found.
    pub(super) fn enter(&self) -> Result<File> {
        let changed = || Error::RootChanged(self.path.clone());
        let held = match hold(&self.path) {
            Err(Error::Link { .. }) => return Err(changed()),
            held => held?,
        };
        let id = id_of(&held).map_err(|error| failed(&self.path, error))?;
        // A folder on the way may since have become a link that still leads
        // here, and could be turned elsewhere after this. So Windows is asked
        // where this very handle is. From then on the way stays as it is: NTFS
        // renames no folder while something below it is held open, and only an
        // empty folder can be made a link.
        let there = is_at(&held, &self.path).map_err(|error| failed(&self.path, error))?;
        if id != self.id || !there {
            return Err(changed());
        }
        Ok(held)
    }
}

/// A place in the folder, checked on the way there.
pub(super) struct Place {
    /// With the long names Windows has for what is there.
    pub(super) path: PathBuf,
    /// The names below the server folder, as on disk.
    pub(super) names: Vec<String>,
    /// The names below the server folder, in lowercase.
    pub(super) key: Vec<String>,
    /// Of the place itself, a link not followed. `None` when nothing is there.
    pub(super) meta: Option<Metadata>,
    /// The folders on the way.
    pub(super) _held: Vec<File>,
}

impl Place {
    pub(super) fn existing(&self) -> Result<&Metadata> {
        self.meta
            .as_ref()
            .ok_or_else(|| failed(&self.path, ErrorKind::NotFound.into()))
    }

    /// The path, if it is a folder and no link.
    pub(super) fn folder(&self) -> Option<&Path> {
        let is_folder = self
            .meta
            .as_ref()
            .is_some_and(|meta| !is_link(meta) && meta.is_dir());
        is_folder.then_some(self.path.as_path())
    }
}

/// The bytes of a file, no more than one past the limit of a text file.
pub(super) fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let file = open_plain(path).map_err(|error| failed(path, error))?;
    read_start(&file, path)
}

/// The bytes from a handle on `path`, no more than one past the limit.
pub(super) fn read_start(file: &File, path: &Path) -> Result<Vec<u8>> {
    let meta = file.metadata().map_err(|error| failed(path, error))?;
    if is_link(&meta) {
        return Err(Error::Link {
            name: name_of(path),
        });
    }
    let mut bytes = Vec::new();
    file.take(MAX_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| failed(path, error))?;
    Ok(bytes)
}

/// Opens a file so that nobody can write to it until the handle is closed. It
/// can still be replaced by renaming over it.
pub(crate) fn open_unwritable(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Opens a file for reading, a link itself rather than what it points at.
pub(crate) fn open_plain(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        // Backup semantics also open a junction, to tell that it is a link.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Checks that `folder` is a folder and no link. While the handle is open it
/// cannot be renamed or removed, so it stays one.
pub(crate) fn hold(folder: &Path) -> Result<File> {
    let (file, meta) = open_held(folder)?;
    if !meta.is_dir() {
        return Err(failed(folder, ErrorKind::NotADirectory.into()));
    }
    Ok(file)
}

/// Holds the file or folder at `path`, a resolved one, so that it stays there
/// while the handle is open: no link, not reached through one, and neither
/// renamed nor deleted meanwhile. For what is handed to another program.
pub fn pin(path: &Path) -> Result<File> {
    let (file, _) = open_held(path)?;
    let read = |error| failed(path, error);
    let there = final_path(&file).map_err(read)?;
    let named = long_path(path).map_err(read)?;
    // Windows takes a name in any case. But a folder can keep names apart by it,
    // and then a link can lead to what differs in nothing else.
    let linked = there != named
        && (!there.as_os_str().eq_ignore_ascii_case(&named) || has_link(&named).map_err(read)?);
    if linked {
        return Err(Error::Link {
            name: name_of(path),
        });
    }
    Ok(file)
}

/// Whether a part of `path` is a junction or a symbolic link, which lead
/// elsewhere. What OneDrive makes of a folder is neither.
pub(super) fn has_link(path: &Path) -> std::io::Result<bool> {
    // The drive or the share at the start has no name of its own.
    for part in path.ancestors().filter(|part| part.file_name().is_some()) {
        if std::fs::symlink_metadata(part)?.file_type().is_symlink() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Opens what is at `path`, which must be no link, so that nobody can rename or
/// delete it until the handle is closed.
pub(crate) fn open_held(path: &Path) -> Result<(File, Metadata)> {
    open_shared(path, FILE_SHARE_READ | FILE_SHARE_WRITE)
}

/// As [`open_held`], and nobody can write to it either.
pub(crate) fn open_still(path: &Path) -> Result<(File, Metadata)> {
    open_shared(path, FILE_SHARE_READ)
}

fn open_shared(path: &Path, share: u32) -> Result<(File, Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| failed(path, error))?;
    let meta = file.metadata().map_err(|error| failed(path, error))?;
    if is_link(&meta) {
        return Err(Error::Link {
            name: name_of(path),
        });
    }
    Ok((file, meta))
}

pub(crate) fn is_link(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Whether another handle keeps `path` from being renamed or deleted.
pub(super) fn held_by_another(path: &Path) -> bool {
    let opened = OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    opened.is_err_and(|error| is_sharing_violation(&error))
}

/// `ERROR_SHARING_VIOLATION` or `ERROR_LOCK_VIOLATION`.
pub(crate) fn is_sharing_violation(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

pub(crate) fn failed(path: &Path, source: std::io::Error) -> Error {
    // Replacing a file that is open is refused as "access denied".
    let busy = is_sharing_violation(&source)
        || (source.kind() == ErrorKind::PermissionDenied && held_by_another(path));
    if busy {
        Error::InUse {
            name: name_of(path),
        }
    } else {
        Error::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

pub(super) fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub(super) fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// `path` with the long name of each part that was given as a short one.
pub(crate) fn long_name(path: &Path) -> Result<PathBuf> {
    let short = wide(path);
    let mut long = vec![0u16; 32_768];
    // SAFETY: `short` ends in a zero, and `long` has the length that is given.
    let length =
        unsafe { GetLongPathNameW(short.as_ptr(), long.as_mut_ptr(), long.len() as u32) } as usize;
    if length == 0 || length >= long.len() {
        return Err(failed(path, std::io::Error::last_os_error()));
    }
    Ok(OsString::from_wide(&long[..length]).into())
}

/// Renames, never over something that is there. Both are full `\\?\` paths.
pub(crate) fn move_new(from: &Path, to: &Path) -> Result<()> {
    let (old, new) = (wide(from), wide(to));
    // SAFETY: both end in a zero and outlive the call.
    if unsafe { MoveFileExW(old.as_ptr(), new.as_ptr(), 0) } != 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == ErrorKind::AlreadyExists {
        Err(Error::Exists { name: name_of(to) })
    } else {
        Err(failed(from, error))
    }
}

/// Copies a file or a folder to where nothing is. Links inside a folder are left
/// out and named in `skipped`.
pub(super) fn copy(source: &Path, to: &Path, skipped: &mut Vec<String>) -> Result<Copied> {
    let mut copied = Copied::new();
    let mut left = vec![(
        source.to_path_buf(),
        to.to_path_buf(),
        PathBuf::new(),
        name_of(source),
    )];
    while let Some((from, to, below, shown)) = left.pop() {
        let meta = std::fs::symlink_metadata(&from).map_err(|error| failed(&from, error))?;
        if is_link(&meta) {
            skipped.push(shown);
        } else if meta.is_dir() {
            std::fs::create_dir(&to).map_err(|error| failed(&to, error))?;
            copied.insert(below.clone(), stamp(&to)?);
            for entry in std::fs::read_dir(&from).map_err(|error| failed(&from, error))? {
                let name = entry.map_err(|error| failed(&from, error))?.file_name();
                let shown = format!("{shown}/{}", name.to_string_lossy());
                left.push((from.join(&name), to.join(&name), below.join(&name), shown));
            }
        } else {
            std::fs::copy(&from, &to).map_err(|error| failed(&from, error))?;
            copied.insert(below, stamp(&to)?);
        }
    }
    Ok(copied)
}

/// Opens what is at `path`, a link itself, to ask about it only. This works
/// whatever others have open.
fn open_attributes(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// How many names lead to the file that `file` is a handle on.
pub(crate) fn names_of(file: &File) -> std::io::Result<u32> {
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call, which fills `info`.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks)
}

pub(crate) fn stamp_of(file: &File) -> std::io::Result<Stamp> {
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call, which fills `info`.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let both = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    let number = both(info.nFileIndexHigh, info.nFileIndexLow);
    let made = info.ftCreationTime;
    let written = info.ftLastWriteTime;
    let is_folder = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    Ok(Stamp {
        id: (
            info.dwVolumeSerialNumber,
            number,
            both(made.dwHighDateTime, made.dwLowDateTime),
        ),
        file: (!is_folder).then(|| {
            (
                both(info.nFileSizeHigh, info.nFileSizeLow),
                both(written.dwHighDateTime, written.dwLowDateTime),
            )
        }),
    })
}

/// When what is at `path` was written last, asked of itself and not of the folder it is
/// in. Nothing is opened for it, as a folder can hold thousands.
pub(super) fn written_at(path: &Path) -> Option<SystemTime> {
    let path = path.as_os_str().encode_wide();
    let path: Vec<u16> = path.chain([0]).collect();
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
    let to = (&raw mut data).cast();
    // SAFETY: the path ends in a zero, and `data` outlives the call, which fills it.
    let done = unsafe { GetFileAttributesExW(path.as_ptr(), GetFileExInfoStandard, to) };
    let written = data.ftLastWriteTime;
    let ticks = u64::from(written.dwHighDateTime) << 32 | u64::from(written.dwLowDateTime);
    (done != 0).then(|| from_ticks(ticks))
}

/// The marks of the file that `file` is a handle on. `None` for a folder.
pub(crate) fn marks_of(file: &File) -> std::io::Result<Option<Marks>> {
    let stamp = stamp_of(file)?;
    let Some((size, modified)) = stamp.file else {
        return Ok(None);
    };
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call, which fills `info`, whose size is
    // given.
    let told = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    let changed = match told {
        0 => match std::io::Error::last_os_error() {
            error if is_not_known(&error) => 0,
            error => return Err(error),
        },
        _ => u64::try_from(info.ChangeTime).unwrap_or(0),
    };
    Ok(Some(Marks {
        size,
        modified,
        number: stamp.id.1,
        changed,
    }))
}

/// Whether a drive says that it does not know what it was asked for, and not that this
/// failed: `ERROR_INVALID_FUNCTION`, `ERROR_NOT_SUPPORTED`, `ERROR_INVALID_PARAMETER`,
/// `ERROR_CALL_NOT_IMPLEMENTED` or `ERROR_INVALID_LEVEL`.
fn is_not_known(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(1 | 50 | 87 | 120 | 124))
}

/// [`marks_at`], also of a file that OneDrive has. `None` for a folder and for a link,
/// which is not followed.
pub(crate) fn marks_of_any(path: &Path) -> std::io::Result<Option<Marks>> {
    if let Some(marks) = marks_at(path)? {
        return Ok(Some(marks));
    }
    let file = open_attributes(path)?;
    match file.metadata()?.file_type().is_symlink() {
        true => Ok(None),
        false => marks_of(&file),
    }
}

/// The marks of the file at `path` now, asked of the file itself without opening it
/// to read. `None` for what is no plain file: a folder, a link, or what is somewhere
/// else, as a file of OneDrive may be.
///
/// It finds out nothing about whoever has the file for themselves.
pub(crate) fn marks_at(path: &Path) -> std::io::Result<Option<Marks>> {
    #[cfg(test)]
    if let Some(error) = testing::fails(path) {
        return Err(error);
    }
    if let Some(by_name) = by_name()
        && let Some(marks) = marks_by_name(by_name, path)
    {
        return Ok(marks);
    }
    marks_through(path)
}

/// [`marks_at`] through a handle.
fn marks_through(path: &Path) -> std::io::Result<Option<Marks>> {
    let file = open_attributes(path)?;
    if is_link(&file.metadata()?) {
        return Ok(None);
    }
    marks_of(&file)
}

/// What Windows tells of a file by its name, `FILE_STAT_BASIC_INFORMATION`.
#[repr(C)]
#[derive(Clone, Copy)]
struct ByName {
    number: i64,
    made: i64,
    read: i64,
    modified: i64,
    changed: i64,
    allocated: i64,
    size: i64,
    attributes: u32,
    tag: u32,
    names: u32,
    device: u32,
    device_kind: u32,
    reserved: u32,
    volume: i64,
    long_number: [u8; 16],
}

type AskByName = unsafe extern "system" fn(*const u16, i32, *mut ByName, u32) -> i32;

/// `GetFileInformationByName`, which asks about a file without opening it and takes a
/// quarter of the time. Not every Windows has it, so it is looked for.
fn by_name() -> Option<AskByName> {
    static FOUND: OnceLock<Option<AskByName>> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let set = windows_sys::w!("api-ms-win-core-file-l2-1-4.dll");
        // SAFETY: the name ends in a zero, and only the folder of Windows is looked in.
        // It is never unloaded, so what is found in it stays.
        let found = unsafe {
            let set = LoadLibraryExW(set, std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if set.is_null() {
                return None;
            }
            GetProcAddress(set, windows_sys::s!("GetFileInformationByName"))
        }?;
        // SAFETY: the function of this name is declared so.
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, AskByName>(found)
        })
    })
}

/// `None` if Windows does not say it this way: then a handle tells it, or why not.
fn marks_by_name(ask: AskByName, path: &Path) -> Option<Option<Marks>> {
    /// `FileStatBasicByNameInfo`.
    const BASIC: i32 = 3;
    let name = wide(&long_path(path).ok()?);
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut info: ByName = unsafe { std::mem::zeroed() };
    // SAFETY: the name ends in a zero, and the size of `info`, which is filled, is given.
    let told = unsafe { ask(name.as_ptr(), BASIC, &mut info, size_of::<ByName>() as u32) };
    if told == 0 {
        return None;
    }
    if info.attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Some(None);
    }
    Some(Some(Marks {
        size: u64::try_from(info.size).ok()?,
        modified: u64::try_from(info.modified).ok()?,
        number: info.number as u64,
        changed: u64::try_from(info.changed).unwrap_or(0),
    }))
}

/// Whether what `file` is a handle on is at `path`, a resolved one, itself:
/// `false` if it is only reached from there through a link. While the handle is
/// open, no real folder on such a path can be renamed or become a link.
pub(crate) fn is_at(file: &File, path: &Path) -> std::io::Result<bool> {
    Ok(final_path(file)? == long_path(path)?)
}

/// Which file or folder is at `path`, a link itself, and where it really is.
pub(crate) fn locate(path: &Path) -> std::io::Result<(Identity, PathBuf)> {
    let file = open_attributes(path)?;
    Ok((id_of(&file)?, final_path(&file)?))
}

/// Identifies a directory without following a reparse point at its own name.
pub(crate) fn locate_directory(path: &Path) -> std::io::Result<(Identity, PathBuf)> {
    let file = open_attributes(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(ErrorKind::NotADirectory.into());
    }
    Ok((id_of(&file)?, final_path(&file)?))
}

/// A folder that is kept open, so that it can be asked where it is whatever becomes of its
/// path. It keeps nobody from moving it.
pub struct HeldFolder {
    file: File,
    id: Identity,
}

impl HeldFolder {
    /// `None` where there is no folder: nothing, a file, or a link to one.
    pub fn open(path: &Path) -> std::io::Result<Option<HeldFolder>> {
        let file = match open_attributes(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        if !meta.is_dir() || is_link(&meta) {
            return Ok(None);
        }
        let id = id_of(&file)?;
        Ok(Some(HeldFolder { file, id }))
    }

    /// Its volume, its number there and when it was made.
    pub fn id(&self) -> (u32, u64, u64) {
        self.id
    }

    /// Where it is now.
    pub fn place(&self) -> std::io::Result<PathBuf> {
        final_path(&self.file)
    }
}

/// The Recycle Bin of this user on the volume of `place`, whether it is there or not.
pub fn own_bin(place: &Path) -> std::io::Result<PathBuf> {
    let wide: Vec<u16> = place.as_os_str().encode_wide().chain([0]).collect();
    let mut root = vec![0u16; wide.len().max(264)];
    // SAFETY: `wide` ends in a zero, and `root` has the length that is given.
    let found = unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if found == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let end = root.iter().position(|&unit| unit == 0);
    let root = PathBuf::from(OsString::from_wide(&root[..end.unwrap_or(root.len())]));
    let user = crate::install::private::User::current()?.text()?;
    Ok(root.join("$Recycle.Bin").join(user))
}

/// NTFS keeps the file number stable when the directory moves. Filesystems
/// such as FAT can report a different number after a rename.
pub(crate) fn keeps_id_on_rename(path: &Path) -> bool {
    open_attributes(path).is_ok_and(|file| keeps_id(&file).unwrap_or(false))
}

/// What is at `path` as it is now, and whether its number stays the same when
/// it is moved, both asked of one handle. A volume that does not answer is an
/// error, and not one that gives another number: whoever compares two answers
/// has to get them the same way.
pub(crate) fn stamp_for_rename(path: &Path) -> Result<(Stamp, bool)> {
    #[cfg(test)]
    if testing::numbers_anew(path) {
        return Ok((stamp(path)?, false));
    }
    let asked = open_attributes(path).and_then(|file| Ok((stamp_of(&file)?, keeps_id(&file)?)));
    asked.map_err(|error| failed(path, error))
}

/// Which file or folder has this stamp, by what moving it within its drive leaves
/// alone. On NTFS, which `keeps_id`, that is its number, which is not given again as it
/// was. When it was made is not: a file that gets a name which another gave up just
/// before gets the time of that one with it. Elsewhere what is moved gets another
/// number, so there a file is known by its size and when it was last written, and a
/// folder by when it was made.
pub(crate) fn thing((Stamp { id, file }, keeps_id): (Stamp, bool)) -> Identity {
    let (volume, number, made) = id;
    match file {
        _ if keeps_id => (volume, number, 0),
        Some((size, written)) => (volume, size, written),
        None => (volume, 0, made),
    }
}

/// [`thing`] of what `file` is a handle on.
pub(crate) fn thing_of(file: &File) -> std::io::Result<Identity> {
    Ok(thing((stamp_of(file)?, keeps_id(file)?)))
}

fn keeps_id(file: &File) -> std::io::Result<bool> {
    let mut name = [0u16; 32];
    // SAFETY: the handle and the writable name buffer outlive the call.
    let found = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if found == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(name[..5] == [b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0])
}

pub(crate) fn id_of(file: &File) -> std::io::Result<Identity> {
    stamp_of(file).map(|stamp| stamp.id)
}

/// Where what `file` is a handle on really is, no link on the way.
fn final_path(file: &File) -> std::io::Result<PathBuf> {
    let mut path = vec![0u16; 32_768];
    // SAFETY: the handle stays open for the call, and `path` has the length that
    // is given.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    } as usize;
    if length == 0 || length >= path.len() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&path[..length]).into())
}

pub(crate) fn stamp(path: &Path) -> Result<Stamp> {
    open_attributes(path)
        .and_then(|file| stamp_of(&file))
        .map_err(|error| failed(path, error))
}

pub(crate) fn identity(path: &Path) -> Result<Identity> {
    #[cfg(test)]
    if let Some(error) = testing::fails(path) {
        return Err(failed(path, error));
    }
    open_attributes(path)
        .and_then(|file| id_of(&file))
        .map_err(|error| failed(path, error))
}

/// Opens what is at `path`, a link itself, to compare it and then rename it
/// through this handle. Others may go on using it meanwhile.
pub(crate) fn open_to_move(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Opens what has `number` on the volume that `volume` is on, whatever its path
/// is by now. `ERROR_INVALID_PARAMETER` if nothing there has it.
pub(crate) fn open_number(volume: &File, number: u64) -> std::io::Result<File> {
    let wanted = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 {
            FileId: number as i64,
        },
    };
    // SAFETY: the handle is open, and `wanted` says how large it is.
    let handle = unsafe {
        OpenFileById(
            volume.as_raw_handle(),
            &wanted,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the handle is new and belongs to no one else.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Something that is there.
pub(super) struct Found {
    /// The long name it has, also when asked for by a short one.
    pub(super) name: String,
    /// Its path, if it is a folder and no link.
    pub(super) folder: Option<PathBuf>,
}

/// What is at `name` in `folder`, if anything.
pub(super) fn look(folder: &Path, name: &str) -> Result<Option<Found>> {
    let path = folder.join(name);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(&path, error)),
    };
    let long = long_name(&path)?;
    Ok(Some(Found {
        name: name_of(&long),
        folder: (!is_link(&meta) && meta.is_dir()).then_some(long),
    }))
}

/// Deletes what was `copied` to `path`, piece by piece, each through a handle
/// on which it is compared with how it was noted; a folder only when it is
/// empty by then. Everything else stays where it is. Returns whether nothing of
/// it is left there.
pub(super) fn take_back(path: &Path, copied: &Copied) -> bool {
    take_back_with(path, copied, |_| {})
}

/// `before_piece` runs before each piece is opened, so that a test can change
/// what is there.
pub(super) fn take_back_with(
    path: &Path,
    copied: &Copied,
    mut before_piece: impl FnMut(&Path),
) -> bool {
    // The folders being emptied, each held so that it stays the folder it is,
    // with its path below the copy and the names still in it.
    let mut open: Vec<(File, PathBuf, Vec<OsString>)> = Vec::new();
    let mut next = Some(PathBuf::new());
    loop {
        if let Some(below) = next.take() {
            // Joining an empty path would add a separator.
            let at = join_below(path, &below);
            before_piece(&at);
            // What cannot be opened, compared or deleted is left as it is.
            match open_copied(&at, copied.get(&below)) {
                Some((file, true)) => {
                    if let Ok(names) = names_in(&at) {
                        open.push((file, below, names));
                    }
                }
                Some((file, false)) => {
                    let _ = remove(file, &at);
                }
                None => {}
            }
        }
        let Some((_, below, names)) = open.last_mut() else {
            break;
        };
        if let Some(name) = names.pop() {
            next = Some(below.join(name));
        } else if let Some((file, below, _)) = open.pop() {
            // Refused when something is still in it.
            let _ = remove(file, &join_below(path, &below));
        }
    }
    // A folder goes only when empty, so whatever of the copy is left keeps
    // `path` there. What has gone, by this or by itself, is taken back.
    std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

fn join_below(path: &Path, below: &Path) -> PathBuf {
    if below.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        path.join(below)
    }
}

/// Opens what is at `path` for deleting it, if it is still what was `noted`
/// when it was copied. Also says whether it is a folder.
fn open_copied(path: &Path, noted: Option<&Stamp>) -> Option<(File, bool)> {
    let file = open_to_delete(path).ok()?;
    let meta = file.metadata().ok()?;
    // No link is ever copied.
    let same = !is_link(&meta) && stamp_of(&file).ok().as_ref() == noted;
    same.then(|| (file, meta.is_dir()))
}

fn names_in(folder: &Path) -> std::io::Result<Vec<OsString>> {
    std::fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name()))
        .collect()
}

/// Deletes a file, a link, or a folder with all in it, if what is at `path` is
/// as `expected`. Each is deleted through the handle it was checked on, so that a
/// link is removed and never followed. Without `really`, only finds out whether
/// all of it can be opened for that.
pub(crate) fn erase(path: &Path, expected: Stamp, really: bool) -> Result<()> {
    erase_from(path, expected, really, false, &[])
}

/// `erase` for a folder that was noted with its resolved path: nothing is
/// removed if `path` leads to it through a link by now, which could be turned
/// elsewhere while the folder is emptied by path.
pub(crate) fn erase_resolved(path: &Path, expected: Stamp) -> Result<()> {
    erase_from(path, expected, true, true, &[])
}

/// `erase_resolved` for all but what is at the places `kept` below `path`, and
/// the folders those are in.
pub(crate) fn erase_all_but(path: &Path, expected: Stamp, kept: &[PathBuf]) -> Result<()> {
    let kept: Vec<PathBuf> = kept.iter().map(|at| path.join(at)).collect();
    erase_from(path, expected, true, true, &kept)
}

fn erase_from(
    path: &Path,
    expected: Stamp,
    really: bool,
    resolved: bool,
    kept: &[PathBuf],
) -> Result<()> {
    // The folders being emptied, each held so that it stays the folder it is,
    // with the names still in it.
    let mut open: Vec<(File, PathBuf, Vec<OsString>)> = Vec::new();
    let mut next = Some(path.to_path_buf());
    let mut first = true;
    loop {
        if let Some(path) = next.take() {
            let file = open_to_delete(&path)?;
            if std::mem::take(&mut first) {
                let unreadable = |error| failed(&path, error);
                if stamp_of(&file).map_err(unreadable)? != expected
                    || (resolved && !is_at(&file, &path).map_err(unreadable)?)
                {
                    return Err(Error::Changed {
                        name: name_of(&path),
                    });
                }
            }
            let meta = file.metadata().map_err(|error| failed(&path, error))?;
            if !is_link(&meta) && meta.is_dir() {
                let names = names_in(&path).map_err(|error| failed(&path, error))?;
                open.push((file, path, names));
            } else if really {
                remove(file, &path)?;
            }
        }
        let Some((_, folder, names)) = open.last_mut() else {
            return Ok(());
        };
        if let Some(name) = names.pop() {
            next = Some(folder.join(name)).filter(|path| !kept.contains(path));
        } else {
            let emptied = open.pop();
            if really
                && let Some((file, path, _)) = emptied
                // Those that are kept need not be there.
                && !kept.iter().any(|at| at.starts_with(&path) && at.exists())
            {
                remove(file, &path)?;
            }
        }
    }
}

/// Opens what is at `path`, a link itself, so that nobody else can write to a
/// file, or rename or delete either, until it is closed.
pub(crate) fn open_to_delete(path: &Path) -> Result<File> {
    let meta = std::fs::symlink_metadata(path).map_err(|error| failed(path, error))?;
    // Others may make things in a folder; that only keeps it from being removed.
    let share = if meta.is_dir() {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ
    };
    // Only to take the read-only mark off: who may delete a file may still not
    // be let to change its marks.
    let marks = match meta.file_attributes() & FILE_ATTRIBUTE_READONLY {
        0 => 0,
        _ => FILE_WRITE_ATTRIBUTES,
    };
    OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE | marks)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| failed(path, error))
}

/// Deletes what `open_to_delete` opened, also when it is read-only.
pub(crate) fn remove(file: File, path: &Path) -> Result<()> {
    // Not `failed`: the handle held here would look like another's use.
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let attributes = file.metadata().map_err(io)?.file_attributes();
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        handle::clear_readonly(&file, attributes).map_err(io)?;
    }
    handle::delete(&file).map_err(io)
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::Mutex;

    use super::*;

    /// What asking for the marks of what is at a path fails with, and how often.
    static FAILS: Mutex<Vec<(PathBuf, i32, usize)>> = Mutex::new(Vec::new());

    pub(crate) fn fail_marks(path: &Path, code: i32, times: usize) {
        FAILS
            .lock()
            .unwrap()
            .push((path.to_path_buf(), code, times));
    }

    /// The files and folders on a volume that numbers anew what is moved.
    static NUMBERS_ANEW: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    pub(crate) fn number_anew(path: &Path) {
        NUMBERS_ANEW.lock().unwrap().push(path.to_path_buf());
    }

    pub(super) fn numbers_anew(path: &Path) -> bool {
        NUMBERS_ANEW.lock().unwrap().iter().any(|of| of == path)
    }

    pub(crate) fn fails(path: &Path) -> Option<std::io::Error> {
        let mut fails = FAILS.lock().unwrap();
        let (_, code, left) = fails
            .iter_mut()
            .find(|(of, _, left)| of == path && *left > 0)?;
        *left -= 1;
        Some(std::io::Error::from_raw_os_error(*code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_volume_that_does_not_answer_is_not_taken_for_one_that_gives_other_numbers() {
        // No volume is behind it.
        let nothing = File::open("NUL").unwrap();
        assert!(keeps_id(&nothing).is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(stamp_for_rename(dir.path()).is_ok());
        assert!(stamp_for_rename(&dir.path().join("none")).is_err());
    }

    #[test]
    fn a_thing_is_known_by_what_moving_it_leaves() {
        let stamp = |number, file| Stamp {
            id: (1, number, 3),
            file,
        };
        let file = Some((4, 5));
        assert!(thing((stamp(2, file), true)) != thing((stamp(9, file), true)));
        assert!(thing((stamp(2, file), true)) == thing((stamp(2, Some((6, 5))), true)));
        assert!(thing((stamp(2, file), false)) == thing((stamp(9, file), false)));
        assert!(thing((stamp(2, file), false)) != thing((stamp(2, Some((6, 5))), false)));
        assert!(thing((stamp(2, None), false)) == thing((stamp(9, None), false)));
    }

    #[test]
    fn only_a_drive_that_says_so_does_not_know_a_mark() {
        let error = std::io::Error::from_raw_os_error;
        assert!(
            [1, 50, 87, 120, 124]
                .into_iter()
                .all(|code| is_not_known(&error(code)))
        );
        assert!(
            ![5, 21, 23, 32, 59, 1117]
                .into_iter()
                .any(|code| is_not_known(&error(code)))
        );
    }

    #[test]
    fn a_file_has_the_same_marks_by_its_name_and_through_a_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("안녕.dat");
        std::fs::write(&path, b"one").unwrap();
        let by_name = |path: &Path| by_name().map(|ask| marks_by_name(ask, path));
        let one = marks_through(&path).unwrap().unwrap();
        assert!(one.size == 3 && one.number != 0 && one.changed != 0);
        assert!(by_name(&path).is_none_or(|told| told == Some(Some(one))));
        assert_eq!(marks_at(&path).unwrap(), Some(one));

        // What a handle that stays open writes is told at once.
        let mut open = OpenOptions::new().append(true).open(&path).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::io::Write::write_all(&mut open, b"two").unwrap();
        let two = marks_through(&path).unwrap().unwrap();
        assert!(two.size == 6 && two.changed > one.changed && two.number == one.number);
        assert_eq!(marks_at(&path).unwrap(), Some(two));
        assert_eq!(marks_of_any(&path).unwrap(), Some(two));

        // Neither has any of a folder, and what is not there is told as that.
        assert_eq!(marks_at(dir.path()).unwrap(), None);
        assert_eq!(marks_through(dir.path()).unwrap(), None);
        assert_eq!(marks_of_any(dir.path()).unwrap(), None);
        let gone = marks_at(&dir.path().join("gone")).unwrap_err();
        assert_eq!(gone.kind(), ErrorKind::NotFound);
    }
}

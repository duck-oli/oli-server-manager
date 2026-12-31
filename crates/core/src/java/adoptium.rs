//! Adoptium's Java: one zip, with everything in one top folder.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zip::ZipArchive;

use super::{MAX_ENTRIES, MAX_UNPACKED, Places, Stage, file_error, onward, relative};
use crate::http::{Artifact, Hash, Http, put_on_disk};
use crate::provider::{bad_answer, checksum, file_name};
use crate::{Error, Result};

pub(super) fn assets_url(api: &str, major: u32, image: &str) -> String {
    format!("{api}/v3/assets/latest/{major}/hotspot?os=windows&architecture=x64&image_type={image}")
}

#[derive(Deserialize)]
struct Asset {
    binary: Binary,
}

/// The `installer` beside the package is an `.msi`, which is not taken.
#[derive(Deserialize)]
struct Binary {
    package: ZipFile,
}

#[derive(Deserialize)]
struct ZipFile {
    checksum: String,
    link: String,
    name: String,
    size: u64,
}

/// The zip in an answer of the assets API, or `None` if it lists nothing.
pub(super) fn package(url: &str, answer: &[u8]) -> Result<Option<Artifact>> {
    let listed: Vec<Value> =
        serde_json::from_slice(answer).map_err(|error| bad_answer(url, error))?;
    if listed.is_empty() {
        return Ok(None);
    }
    let zip = listed
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<Asset>(entry).ok())
        .map(|asset| asset.binary.package)
        .find(|package| package.name.ends_with(".zip"))
        .ok_or_else(|| bad_answer(url, "no zip package"))?;
    Ok(Some(Artifact {
        url: onward(url, zip.link)?,
        file_name: file_name(url, zip.name)?,
        hash: Some(Hash::Sha256(checksum(url, zip.checksum, 64)?)),
        size: Some(zip.size),
    }))
}

/// Downloads the zip and unpacks it into the stage.
pub(super) async fn install(
    http: &Http,
    package: &Artifact,
    stage: Stage,
    on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<Stage> {
    let zip = stage.dir.path.join("package.zip");
    http.download(package, &zip, on, cancel).await?;
    // Also stops the unpacking when this future is dropped.
    let stop = cancel.child_token();
    let _stop_when_dropped = stop.clone().drop_guard();
    let url = package.url.clone();
    let home = stage.home.clone();
    let settle = http.settle.0.clone();
    // The stage goes along, so that its folder is removed only once nothing
    // writes to it.
    let unpacking = tokio::task::spawn_blocking(move || {
        let unpacked = unpack(&zip, &stage.home, &url, MAX_UNPACKED, &stop, &*settle);
        unpacked.map(|()| stage)
    });
    unpacking
        .await
        .map_err(|error| file_error(&home, io::Error::other(error)))?
}

/// Unpacks `zip` into `into`, without the one folder everything in it is in.
/// `url` is where the zip came from.
fn unpack(
    zip: &Path,
    into: &Path,
    url: &str,
    limit: u64,
    stop: &CancellationToken,
    settle: &dyn Fn(&File) -> io::Result<()>,
) -> Result<()> {
    let broken = |error: zip::result::ZipError| bad_answer(url, error);
    let file = File::open(zip).map_err(|source| file_error(zip, source))?;
    let mut archive = ZipArchive::new(file).map_err(broken)?;

    let too_large = || bad_answer(url, "unpacks to too much");
    if archive.len() > MAX_ENTRIES {
        return Err(too_large());
    }

    // Every name is checked before anything is written.
    let mut top = None;
    let mut entries = Vec::new();
    let mut names = Vec::new();
    let mut declared = 0u64;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(broken)?;
        let name = entry.name().map_err(broken)?;
        let unusable = || bad_answer(url, format!("unusable path {name:?}"));
        let (path, folder) = match name.strip_suffix('/') {
            Some(path) => (path, true),
            None => (&*name, false),
        };
        let path = relative(path).ok_or_else(unusable)?;
        let mut parts = path.components();
        let first = parts.next().map(|part| part.as_os_str().to_owned());
        if *top.get_or_insert_with(|| first.clone()) != first {
            return Err(unusable());
        }
        let rest = parts.as_path().to_path_buf();
        if rest.as_os_str().is_empty() {
            if folder {
                continue;
            }
            return Err(unusable());
        }
        names.push((rest.clone(), !folder));
        // Not made: what it points to is not checked.
        if !entry.is_symlink() {
            declared = declared.saturating_add(entry.size());
            entries.push((index, rest, folder));
        }
    }

    Places::of(names.iter().map(|(path, file)| (path.as_path(), *file)))
        .map_err(|path| bad_answer(url, format!("two entries for {}", path.display())))?;

    if declared > limit {
        return Err(too_large());
    }

    // The sizes a zip declares need not be true, so what is written counts too.
    let mut left = limit;
    let mut buffer = vec![0u8; 64 * 1024];
    for (index, path, folder) in entries {
        if stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let to = into.join(path);
        let failed = |source| file_error(&to, source);
        if folder {
            std::fs::create_dir_all(&to).map_err(failed)?;
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        let mut entry = archive.by_index(index).map_err(broken)?;
        let mut file = File::create_new(&to).map_err(failed)?;
        loop {
            let read = entry
                .read(&mut buffer)
                .map_err(|error| bad_answer(url, error))?;
            if read == 0 {
                break;
            }
            if stop.is_cancelled() {
                return Err(Error::Cancelled);
            }
            left = left.checked_sub(read as u64).ok_or_else(too_large)?;
            file.write_all(&buffer[..read]).map_err(failed)?;
        }
        // Before the folder gets its name: a Java is taken for installed once
        // its `java.exe` is there.
        put_on_disk(settle, &file).map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Mutex;

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn unpack_of(zip: &Path, into: &Path, limit: u64) -> Result<()> {
        let stop = CancellationToken::new();
        unpack(zip, into, "url", limit, &stop, &File::sync_all)
    }

    /// Its Java is taken for installed once `java.exe` is there, so its bytes
    /// have to be there before it has its name.
    #[test]
    fn each_file_of_a_java_is_on_the_disk_once_it_is_unpacked() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("java.zip");
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, size) in [("jdk/bin/java.exe", 100_000), ("jdk/release", 7)] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(&vec![1; size]).unwrap();
        }
        std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        let unpack_with = |name: &str, settle: &dyn Fn(&File) -> io::Result<()>| {
            let into = temp.path().join(name);
            std::fs::create_dir(&into).unwrap();
            let stop = CancellationToken::new();
            unpack(&path, &into, "url", 1 << 20, &stop, settle)
        };

        // How much of each was there when it was put on the disk.
        let sizes = Mutex::new(Vec::new());
        let noted = |file: &File| {
            sizes.lock().unwrap().push(file.metadata()?.len());
            Ok(())
        };
        unpack_with("out", &noted).unwrap();
        assert_eq!(*sizes.lock().unwrap(), [100_000, 7]);

        let refused = |_: &File| Err(io::ErrorKind::PermissionDenied.into());
        let result = unpack_with("refused", &refused);
        assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");

        // A drive that does not know the call keeps the Java as it did.
        let unknown = |_: &File| Err(io::Error::from_raw_os_error(1));
        unpack_with("unknown", &unknown).unwrap();
    }

    #[test]
    fn a_zip_with_two_entries_for_one_file_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("java.zip");
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["jdk/first", "jdk/lib/a", "jdk/LIB/A"] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
        }
        std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        let into = temp.path().join("out");
        std::fs::create_dir(&into).unwrap();

        let result = unpack_of(&path, &into, 1000);

        assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
        assert_eq!(std::fs::read_dir(into).unwrap().count(), 0);
    }

    #[test]
    fn a_zip_with_too_many_entries_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("java.zip");
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for number in 0..=MAX_ENTRIES {
            let name = format!("jdk/{number}");
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
        }
        std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        let into = temp.path().join("out");
        std::fs::create_dir(&into).unwrap();

        let result = unpack_of(&path, &into, 1000);

        assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
        assert_eq!(std::fs::read_dir(into).unwrap().count(), 0);
    }

    #[test]
    fn a_zip_cannot_unpack_past_the_limit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("java.zip");
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["jdk/a", "jdk/b"] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(&[0; 600]).unwrap();
        }
        std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        let unpack_to = |limit| {
            let into = temp.path().join(format!("out-{limit}"));
            std::fs::create_dir(&into).unwrap();
            let result = unpack_of(&path, &into, limit);
            (result, std::fs::read_dir(into).unwrap().count())
        };

        let (result, written) = unpack_to(1000);
        assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
        assert_eq!(written, 0);

        let (result, written) = unpack_to(1200);
        result.unwrap();
        assert_eq!(written, 2);
    }
}

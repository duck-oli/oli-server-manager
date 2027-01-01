//! Mojang's runtimes: a list of components, each with a list of its files.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{MAX_ENTRIES, MAX_UNPACKED, Places, Stage, file_error, lock, onward, relative};
use crate::http::{Artifact, Hash, Http, MAX_ANSWER, part_name};
use crate::provider::{bad_answer, checksum};
use crate::{Error, Result};

pub(super) const LIST: &str = "https://piston-meta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
/// Files downloaded at the same time.
const AT_ONCE: usize = 8;

#[derive(Deserialize)]
struct All {
    #[serde(rename = "windows-x64")]
    windows: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Release {
    manifest: Remote,
    version: Version,
}

#[derive(Deserialize)]
struct Version {
    name: String,
    released: String,
}

#[derive(Deserialize)]
struct Remote {
    url: String,
    sha1: String,
    size: u64,
}

/// The runtime of `major` for 64-bit Windows: the component's name and the
/// release it holds.
fn runtime(url: &str, all_json: &[u8], major: u32) -> Result<Option<(String, Release)>> {
    let all: All = serde_json::from_slice(all_json).map_err(|error| bad_answer(url, error))?;
    let runtimes = all
        .windows
        .into_iter()
        // The others are not Java runtimes.
        .filter(|(name, _)| name == "jre-legacy" || name.starts_with("java-runtime-"))
        .filter_map(|(name, releases)| {
            let releases: Vec<Release> = serde_json::from_value(releases).ok()?;
            Some((name, releases.into_iter().next()?))
        })
        .collect::<Vec<_>>();
    // A list that changed its shape must not read as one without the version.
    if runtimes.is_empty() {
        return Err(bad_answer(url, "no usable runtimes"));
    }
    // `8u51-…` or `17.0.21.1-1`.
    let major_of = |version: &str| -> Option<u32> {
        version
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    };
    // Of several components with one major, a finished one, then the newest.
    Ok(runtimes
        .into_iter()
        .filter(|(_, release)| major_of(&release.version.name) == Some(major))
        .max_by_key(|(name, release)| {
            (
                !name.ends_with("-snapshot"),
                release.version.released.clone(),
            )
        }))
}

/// Which of Mojang's components is Java `major`, read from its list.
pub fn mojang_component(all_json: &[u8], major: u32) -> Result<Option<String>> {
    Ok(runtime(LIST, all_json, major)?.map(|(name, _)| name))
}

/// The file list of Java `major`, as something to download.
pub(super) fn manifest(url: &str, all_json: &[u8], major: u32) -> Result<Option<Artifact>> {
    let Some((_, release)) = runtime(url, all_json, major)? else {
        return Ok(None);
    };
    // It is read into memory as a whole.
    if release.manifest.size > MAX_ANSWER {
        return Err(bad_answer(url, "the list of files is too long"));
    }
    artifact(url, release.manifest, "manifest.json".to_string()).map(Some)
}

fn artifact(from: &str, remote: Remote, file_name: String) -> Result<Artifact> {
    Ok(Artifact {
        url: onward(from, remote.url)?,
        file_name,
        hash: Some(Hash::Sha1(checksum(from, remote.sha1, 40)?)),
        size: Some(remote.size),
    })
}

#[derive(Deserialize)]
struct Manifest {
    files: HashMap<String, Entry>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Entry {
    File {
        downloads: Downloads,
    },
    Directory,
    /// Not made: what it points to is not checked.
    Link,
}

#[derive(Deserialize)]
struct Downloads {
    raw: Remote,
}

/// What a manifest asks for, every path checked.
#[derive(Clone)]
pub(super) struct Tree {
    folders: Vec<PathBuf>,
    files: Vec<(PathBuf, Artifact)>,
    pub(super) total: u64,
}

fn tree(url: &str, body: &[u8]) -> Result<Tree> {
    let manifest: Manifest =
        serde_json::from_slice(body).map_err(|error| bad_answer(url, error))?;
    if manifest.files.len() > MAX_ENTRIES {
        return Err(bad_answer(url, "too many files"));
    }
    let mut tree = Tree {
        folders: Vec::new(),
        files: Vec::new(),
        total: 0,
    };
    let mut entries = Vec::new();
    for (name, entry) in manifest.files {
        let path =
            relative(&name).ok_or_else(|| bad_answer(url, format!("unusable path {name:?}")))?;
        entries.push((path, name, entry));
    }

    // Each file has to stay what was verified: nothing else of the list may be
    // written over it, or over the file it is downloaded to first.
    let clash = |path: &Path| bad_answer(url, format!("two entries for {}", path.display()));
    let places = Places::of(
        entries
            .iter()
            .map(|(path, _, entry)| (path.as_path(), matches!(entry, Entry::File { .. }))),
    )
    .map_err(clash)?;
    for (path, _, entry) in &entries {
        if matches!(entry, Entry::File { .. }) && places.holds(&part_name(path)) {
            return Err(clash(&part_name(path)));
        }
    }

    for (path, name, entry) in entries {
        match entry {
            Entry::File { downloads } => {
                tree.total = tree.total.saturating_add(downloads.raw.size);
                tree.files.push((path, artifact(url, downloads.raw, name)?));
            }
            Entry::Directory => tree.folders.push(path),
            Entry::Link => {}
        }
    }
    if tree.total > MAX_UNPACKED {
        return Err(bad_answer(url, "the files are too large"));
    }
    Ok(tree)
}

/// Downloads `manifest` into `folder` and reads it. The whole list is checked
/// before any file of it is made: only the list itself is on disk by then, where
/// its checksum was checked.
pub(super) async fn read(
    http: &Http,
    manifest: &Artifact,
    folder: &Path,
    cancel: &CancellationToken,
) -> Result<Tree> {
    let list = folder.join("manifest.json");
    http.download(manifest, &list, &|_, _| {}, cancel).await?;
    let body = std::fs::read(&list).map_err(|source| file_error(&list, source))?;
    tree(&manifest.url, &body)
}

/// Downloads the files of `tree` into the stage.
pub(super) async fn install(
    http: &Http,
    tree: &Tree,
    stage: &Stage,
    on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    let folders = tree
        .folders
        .iter()
        .map(PathBuf::as_path)
        .chain(tree.files.iter().filter_map(|(path, _)| path.parent()));
    for folder in folders {
        let folder = stage.home.join(folder);
        std::fs::create_dir_all(&folder).map_err(|source| file_error(&folder, source))?;
    }

    let total = tree.total;
    let stop = &cancel.child_token();
    let received = &Mutex::new(0u64);
    let downloads = tree.files.clone().into_iter().map(|(path, file)| {
        let dest = stage.home.join(path);
        async move {
            // What this file adds to `received`. A retry starts it over.
            let mine = AtomicU64::new(0);
            let count = |done, _| {
                let mut received = lock(received);
                *received = *received - mine.swap(done, Ordering::Relaxed) + done;
                on(*received, Some(total));
            };
            http.download(&file, &dest, &count, stop).await
        }
    });
    // After the first that fails the others end where they stand, and are waited
    // for: one that was only let go would still be put on the disk, on a thread of
    // its own, while the folder it is in is taken away.
    let mut downloads = stream::iter(downloads).buffer_unordered(AT_ONCE);
    let mut failed = None;
    while let Some(done) = downloads.next().await {
        if let (Err(error), None) = (done, &failed) {
            stop.cancel();
            failed = Some(error);
        }
    }
    match failed {
        None => Ok(()),
        Some(Error::DiskFull { .. }) => Err(Error::DiskFull { need: Some(total) }),
        Some(other) => Err(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";

    fn list_of(sizes: impl Iterator<Item = u64>) -> Vec<u8> {
        let files: serde_json::Map<String, Value> = sizes
            .enumerate()
            .map(|(number, size)| {
                let raw = serde_json::json!({
                    "url": "https://a.net/file", "sha1": SHA1, "size": size
                });
                let file = serde_json::json!({ "type": "file", "downloads": { "raw": raw } });
                (format!("lib/{number}"), file)
            })
            .collect();
        serde_json::to_vec(&serde_json::json!({ "files": files })).unwrap()
    }

    /// What holds the folder of a Java that was stopped is the launcher's own work: the
    /// files that are still being put on the disk, each on a thread of its own.
    #[tokio::test]
    async fn what_is_on_its_way_ends_before_a_stopped_download_does() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        use super::super::{Downloads, Turn};
        use crate::http::Settling;
        use crate::paths::Paths;

        let server = MockServer::start().await;
        // One that is still awaited when the others are put on the disk: it ends as
        // soon as all is stopped.
        let late = std::time::Duration::from_secs(60);
        Mock::given(path("/0"))
            .respond_with(ResponseTemplate::new(200).set_delay(late))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"abc"))
            .mount(&server)
            .await;
        let files: serde_json::Map<String, Value> = (0..4)
            .map(|number| {
                let raw = serde_json::json!({
                    "url": format!("{}/{number}", server.uri()), "sha1": SHA1, "size": 3
                });
                let file = serde_json::json!({ "type": "file", "downloads": { "raw": raw } });
                (format!("lib/{number}"), file)
            })
            .collect();
        let list = serde_json::to_vec(&serde_json::json!({ "files": files })).unwrap();
        let tree = tree(&server.uri(), &list).unwrap();
        let root = tempfile::tempdir().unwrap();
        let Turn::Lead(lead) = Downloads::default().join("java") else {
            panic!("nothing else is downloading");
        };
        let stage = Stage::new(root.path(), root.path(), "java", std::sync::Arc::new(lead));
        let stage = stage.unwrap();
        let mut http = Http::new(&Paths::with_roots(root.path(), root.path())).unwrap();
        let cancel = CancellationToken::new();
        let stopped = cancel.clone();
        // As a disk that is busy, and it is stopped just then.
        http.settle = Settling(std::sync::Arc::new(move |file: &std::fs::File| {
            stopped.cancel();
            std::thread::sleep(std::time::Duration::from_millis(300));
            file.sync_all()
        }));

        let result = install(&http, &tree, &stage, &|_, _| {}, &cancel).await;

        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        // None is written any more: its folder can go at once.
        for (path, _) in &tree.files {
            let part = part_name(&stage.home.join(path));
            assert!(!part.exists(), "{}", path.display());
        }
    }

    #[test]
    fn a_list_that_asks_for_too_much_is_refused() {
        let read = |sizes: &[u64]| tree("https://a.net", &list_of(sizes.iter().copied()));
        assert_eq!(read(&[1 << 30, 1 << 30]).unwrap().total, 2 << 30);
        for sizes in [&[1 << 30, (1 << 30) + 1][..], &[u64::MAX, u64::MAX]] {
            let refused = read(sizes).err();
            assert!(
                matches!(refused, Some(Error::BadAnswer { .. })),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_list_with_too_many_entries_is_refused() {
        let read = |count: usize| tree("https://a.net", &list_of(std::iter::repeat_n(1, count)));
        assert_eq!(read(20_000).unwrap().files.len(), 20_000);
        let refused = read(20_001).err();
        assert!(
            matches!(refused, Some(Error::BadAnswer { .. })),
            "{refused:?}"
        );
    }

    #[test]
    fn a_list_too_long_to_be_read_is_not_downloaded() {
        let manifest = |size: u64| {
            let all = serde_json::json!({ "windows-x64": { "jre-legacy": [{
                "manifest": { "url": "https://a.net/list", "sha1": SHA1, "size": size },
                "version": { "name": "8u51", "released": "2015" }
            }] } });
            manifest("https://a.net", &serde_json::to_vec(&all).unwrap(), 8)
        };
        assert!(manifest(MAX_ANSWER).unwrap().is_some());
        let refused = manifest(MAX_ANSWER + 1);
        assert!(
            matches!(refused, Err(Error::BadAnswer { .. })),
            "{refused:?}"
        );
    }
}

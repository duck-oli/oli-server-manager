//! New versions of the app itself.
//!
//! A release on GitHub holds the exe, `update.json`, which says what it is, and a
//! signature of that file. Only the PC the app is made on can sign, so whoever
//! takes over the GitHub account still cannot give the app another program.
//!
//! The exe is replaced in three steps: [`Feed::fetch`] puts the new one beside it
//! while the app runs, [`Places::swap`] exchanges the two once the app is over,
//! and [`Places::undo`] takes that back if the new one does not come up.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, GENERIC_READ,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ,
};

use crate::http::{Artifact, Hash, Http, handle, part_name};
use crate::{APP_ID, Error, Result};

/// The page of all releases of the server manager, which people read too.
pub const RELEASES: &str = "https://github.com/duck-oli/oli-server-manager/releases";
/// That of the launcher, which has a repository of its own.
pub const LAUNCHER_RELEASES: &str = "https://github.com/duck-oli/oli-launcher/releases";
/// The setup of the newest launcher, as the page of a link has it, too.
pub const LAUNCHER_SETUP: &str =
    "https://github.com/duck-oli/oli-launcher/releases/latest/download/oli-launcher-setup.exe";
/// Belongs to the key `tools/release.py` signs with.
const KEY: [u8; 32] = *include_bytes!("../assets/update-key.pub");
/// The files of a release of the server manager.
pub const EXE: &str = "oli-server-manager.exe";
pub const MANIFEST: &str = "update.json";
pub const SIGNATURE: &str = "update.json.sig";

/// Which app a release is of: what its manifest says it is, which is signed, and
/// the names of its files among those of a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct App {
    pub id: &'static str,
    pub exe: &'static str,
    pub manifest: &'static str,
    pub signature: &'static str,
}

/// The server manager. The versions that are out ask for these very names.
pub const MANAGER: App = App {
    id: APP_ID,
    exe: EXE,
    manifest: MANIFEST,
    signature: SIGNATURE,
};

/// The launcher of the friends.
pub const LAUNCHER: App = App {
    id: "oli-launcher",
    exe: "oli-launcher.exe",
    manifest: "launcher-update.json",
    signature: "launcher-update.json.sig",
};

const MAX_MANIFEST: usize = 16 * 1024;
const MAX_SIGNATURE: usize = 64;
/// The exe is some 55 MB. More than this is no version of it.
const MAX_EXE: u64 = 1024 * 1024 * 1024;

/// `1.2.3`, and nothing else: it goes into addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    /// Of the server manager: that of the workspace. The launcher has one of its
    /// own, which this is not.
    pub fn own() -> Version {
        env!("CARGO_PKG_VERSION")
            .parse()
            .unwrap_or(Version(0, 0, 0))
    }
}

impl FromStr for Version {
    type Err = ();

    fn from_str(text: &str) -> std::result::Result<Version, ()> {
        let mut parts = text.split('.').map(|part| {
            let plain = !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            plain.then(|| part.parse().ok()).flatten().ok_or(())
        });
        let mut next = || parts.next().unwrap_or(Err(()));
        let version = Version(next()?, next()?, next()?);
        match parts.next() {
            None => Ok(version),
            Some(_) => Err(()),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// What `update.json` says.
#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    /// So that what is signed for another app of the same maker is not taken.
    app: String,
    version: String,
    size: u64,
    sha256: String,
}

/// The `update.json` of an exe of the server manager, for who makes a release.
pub fn manifest(version: Version, exe: &[u8]) -> Vec<u8> {
    manifest_of(MANAGER, version, exe)
}

/// The manifest of an exe of `app`.
pub fn manifest_of(app: App, version: Version, exe: &[u8]) -> Vec<u8> {
    use sha2::Digest as _;
    let sha256 = sha2::Sha256::digest(exe);
    let manifest = Manifest {
        app: app.id.to_string(),
        version: version.to_string(),
        size: exe.len() as u64,
        sha256: sha256.iter().map(|byte| format!("{byte:02x}")).collect(),
    };
    serde_json::to_vec_pretty(&manifest).unwrap_or_default()
}

/// Why a release cannot be signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CannotSign {
    #[error("a bad key")]
    BadKey,
    #[error("this is not the key the app knows")]
    AnotherKey,
}

/// The manifest of an exe of `app` and its signature by `key`, which is looked at
/// with `public`, the key the apps that are out believe: they would refuse another
/// one's. For who makes a release.
pub fn signed(
    app: App,
    version: Version,
    exe: &[u8],
    key: &[u8],
    public: &[u8; 32],
) -> std::result::Result<(Vec<u8>, Vec<u8>), CannotSign> {
    let pair = Ed25519KeyPair::from_pkcs8(key).map_err(|_| CannotSign::BadKey)?;
    let manifest = manifest_of(app, version, exe);
    let signature = pair.sign(&manifest).as_ref().to_vec();
    UnparsedPublicKey::new(&ED25519, public)
        .verify(&manifest, &signature)
        .map_err(|_| CannotSign::AnotherKey)?;
    Ok((manifest, signature))
}

/// A newer version, as its signed manifest tells of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub size: u64,
    sha256: String,
}

impl Release {
    /// One that is not signed by anyone, for the demo and for tests.
    pub fn made_up(version: Version, exe: &[u8]) -> Release {
        read(&manifest(version, exe), Version(0, 0, 0), MANAGER)
            .ok()
            .flatten()
            .unwrap_or(Release {
                version,
                size: 0,
                sha256: String::new(),
            })
    }

    fn hash(&self) -> Hash {
        Hash::Sha256(self.sha256.clone())
    }
}

/// `None` if it is not newer than `own`.
fn read(manifest: &[u8], own: Version, app: App) -> Result<Option<Release>> {
    let bad = |reason: &str| Error::BadAnswer {
        url: app.manifest.to_string(),
        reason: reason.to_string(),
    };
    let manifest: Manifest =
        serde_json::from_slice(manifest).map_err(|_| bad("it is not a manifest"))?;
    if manifest.app != app.id {
        return Err(bad("it is of another app"));
    }
    let version = Version::from_str(&manifest.version).map_err(|()| bad("no version"))?;
    let hash =
        manifest.sha256.len() == 64 && manifest.sha256.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !hash || manifest.size == 0 || manifest.size > MAX_EXE {
        return Err(bad("no exe"));
    }
    Ok((version > own).then_some(Release {
        version,
        size: manifest.size,
        sha256: manifest.sha256,
    }))
}

/// Where the releases are, who signs them and whose are asked for.
#[derive(Debug, Clone)]
pub struct Feed {
    releases: String,
    key: [u8; 32],
    app: App,
}

impl Feed {
    /// Of the server manager.
    pub fn official() -> Feed {
        Feed::new(RELEASES, KEY)
    }

    /// Of the launcher, by the same signer.
    pub fn launcher() -> Feed {
        Feed::new(LAUNCHER_RELEASES, KEY).for_app(LAUNCHER)
    }

    /// Another place and signer, for tests.
    pub fn new(releases: &str, key: [u8; 32]) -> Feed {
        Feed {
            releases: releases.to_string(),
            key,
            app: MANAGER,
        }
    }

    /// The releases of `app`, in the same place and by the same signer.
    pub fn for_app(self, app: App) -> Feed {
        Feed { app, ..self }
    }

    /// Whether there is a version newer than `own`. None was ever released is
    /// a no.
    pub async fn look(&self, http: &Http, own: Version) -> Result<Option<Release>> {
        let latest = format!("{}/latest/download", self.releases);
        let app = self.app;
        let manifest = match http
            .small(&format!("{latest}/{}", app.manifest), MAX_MANIFEST)
            .await
        {
            Err(Error::HttpStatus(404)) => return Ok(None),
            manifest => manifest?,
        };
        let signature = http
            .small(&format!("{latest}/{}", app.signature), MAX_SIGNATURE)
            .await?;
        // Before anything in it is read.
        UnparsedPublicKey::new(&ED25519, self.key)
            .verify(&manifest, &signature)
            .map_err(|_| Error::NotSigned)?;
        read(&manifest, own, app)
    }

    /// Where people read what is new.
    pub fn page(&self, release: &Release) -> String {
        format!("{}/tag/v{}", self.releases, release.version)
    }

    /// Puts the exe of `release` beside the one of the app. It is there only once
    /// it is whole and is the one that was signed for.
    pub async fn fetch(
        &self,
        http: &Http,
        release: &Release,
        places: &Places,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<()> {
        let exe = Artifact {
            url: format!(
                "{}/download/v{}/{}",
                self.releases, release.version, self.app.exe
            ),
            file_name: self.app.exe.to_string(),
            hash: Some(release.hash()),
            size: Some(release.size),
        };
        http.download(&exe, &places.new, on, cancel).await
    }
}

/// The exe of the app, and the names beside it that an update uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    exe: PathBuf,
    new: PathBuf,
    old: PathBuf,
    /// Says which exe is still to be taken back, by its hash.
    undo: PathBuf,
}

impl Places {
    pub fn of(exe: &Path) -> Places {
        let beside = |ending: &str| {
            let mut name = exe.as_os_str().to_owned();
            name.push(ending);
            PathBuf::from(name)
        };
        Places {
            exe: exe.to_path_buf(),
            new: beside(".update-new"),
            old: beside(".update-old"),
            undo: beside(".update-undo"),
        }
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// What an update can leave beside the exe, which setup removes with it.
    pub fn leftovers(&self) -> [PathBuf; 4] {
        [
            self.new.clone(),
            part_name(&self.new),
            self.old.clone(),
            self.undo.clone(),
        ]
    }

    /// Exchanges the exe for the new one, which is looked at once more: it may
    /// have lain there for hours. Windows lets a program that runs be renamed,
    /// but not written to. If this fails, the exe is where it was.
    pub fn swap(&self, release: &Release) -> Result<()> {
        let new = open_whole(&self.new).map_err(|source| io_error(&self.new, source))?;
        let same = new.metadata().is_ok_and(|is| is.len() == release.size)
            && release
                .hash()
                .matches(&new)
                .map_err(|source| io_error(&self.new, source))?;
        if !same {
            let file = self.exe.file_name().unwrap_or_default();
            return Err(Error::HashMismatch {
                file: file.to_string_lossy().into_owned(),
            });
        }
        if !gone(&self.old) {
            return Err(io_error(&self.old, io::ErrorKind::PermissionDenied.into()));
        }
        // With a second name the exe can be replaced in one step although it runs,
        // so that there is an app under its name whenever the PC loses its power.
        let linked = match std::fs::hard_link(&self.exe, &self.old) {
            Ok(()) => true,
            Err(error) if has_no_links(&error) => false,
            Err(source) => return Err(io_error(&self.old, source)),
        };
        if !linked {
            std::fs::rename(&self.exe, &self.old).map_err(|source| io_error(&self.exe, source))?;
        }
        // Through the handle that was read, which lets no one else write.
        handle::rename(&new, &self.exe).map_err(|source| {
            if !linked && let Err(back) = std::fs::rename(&self.old, &self.exe) {
                tracing::error!(kind = ?back.kind(), "the app could not be put back");
            }
            io_error(&self.exe, source)
        })
    }

    /// Puts the old exe back in place of the new one, also while the new one runs.
    pub fn undo(&self) -> Result<()> {
        let old = open_whole(&self.old).map_err(|source| io_error(&self.old, source))?;
        if handle::rename(&old, &self.exe).is_err() {
            // A program that runs cannot be replaced while it has one name only.
            let linked = self.set_aside()?;
            handle::rename(&old, &self.exe).map_err(|source| {
                if linked {
                    gone(&self.new);
                } else if let Err(back) = std::fs::rename(&self.new, &self.exe) {
                    tracing::error!(kind = ?back.kind(), "the app could not be put back");
                }
                io_error(&self.exe, source)
            })?;
        }
        self.keep();
        Ok(())
    }

    /// Gives the exe the name of a new version as a second one, or as its only one
    /// where there are no second names. Whether it kept its own.
    fn set_aside(&self) -> Result<bool> {
        gone(&self.new);
        match std::fs::hard_link(&self.exe, &self.new) {
            Ok(()) => Ok(true),
            Err(error) if has_no_links(&error) => std::fs::rename(&self.exe, &self.new)
                .map(|()| false)
                .map_err(|source| io_error(&self.exe, source)),
            Err(source) => Err(io_error(&self.new, source)),
        }
    }

    /// Notes that the exe of `release`, which is in place, is to be taken back.
    /// Until it is, a later start of the app can try again.
    pub fn note_undo(&self, release: &Release) -> Result<()> {
        std::fs::write(&self.undo, &release.sha256).map_err(|source| io_error(&self.undo, source))
    }

    /// Whether the exe under the name of the app is the one that is noted to be
    /// taken back. A note of another one, such as a copy that was put there by
    /// hand, is dropped.
    pub fn to_undo(&self) -> bool {
        let Ok(noted) = std::fs::read_to_string(&self.undo) else {
            return false;
        };
        // Where the exe cannot be read the note stays for another time.
        let Ok(there) = File::open(&self.exe).and_then(|exe| Hash::Sha256(noted).matches(exe))
        else {
            return false;
        };
        if !there {
            self.keep();
        }
        there
    }

    /// Gives up taking a version back: it has come up after all, or another one is
    /// in its place.
    pub fn keep(&self) {
        gone(&self.undo);
    }

    /// Removes a new version that was not put in place. Only for the start of the
    /// app, before another can be fetched.
    pub fn clean_new(&self) {
        // Without the app itself all of it stays: one of them is all there is.
        if self.exe.is_file() {
            gone(&self.new);
            gone(&part_name(&self.new));
        }
    }

    /// Removes the version before. Only once the one in its place has come up.
    /// `false` if it is still there, such as while it runs.
    pub fn clean_old(&self) -> bool {
        self.exe.is_file() && gone(&self.old)
    }
}

/// Removes a file. Whether nothing is there now.
fn gone(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// Whether a file system knows no second names, such as that of many USB sticks.
fn has_no_links(error: &io::Error) -> bool {
    let none = [
        ERROR_INVALID_FUNCTION,
        ERROR_NOT_SUPPORTED,
        ERROR_INVALID_PARAMETER,
    ];
    error
        .raw_os_error()
        .is_some_and(|code| none.contains(&code.cast_unsigned()))
}

fn io_error(path: &Path, source: io::Error) -> Error {
    Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Opens an ordinary file to read and rename it. Meanwhile no one else can write,
/// rename or delete it.
fn open_whole(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let attributes = file.metadata()?.file_attributes();
    if attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_three_plain_numbers() {
        let version = |text: &str| text.parse::<Version>();
        assert_eq!(version("0.10.2"), Ok(Version(0, 10, 2)));
        assert!(version("0.10.0") > version("0.9.9"));
        assert!(version("1.0.0") > version("0.99.99"));
        assert_eq!(Version(1, 2, 3).to_string(), "1.2.3");
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1.2.+3",
            "1.2.3-beta",
            "v1.2.3",
            "01.2.3",
            "1..3",
            "1.2.3/../x",
            "1.2.99999999999",
            " 1.2.3",
        ] {
            assert_eq!(version(bad), Err(()), "{bad}");
        }
        assert_ne!(Version::own(), Version(0, 0, 0));
    }

    #[test]
    fn a_manifest_says_what_was_put_into_it() {
        let made = manifest(Version(1, 2, 3), b"abc");
        let release = read(&made, Version(1, 2, 2), MANAGER).unwrap().unwrap();
        assert_eq!(release.version, Version(1, 2, 3));
        assert_eq!(release.size, 3);
        assert!(release.hash().matches(&b"abc"[..]).unwrap());
        // The same and an older one are no news.
        assert_eq!(read(&made, Version(1, 2, 3), MANAGER).unwrap(), None);
        assert_eq!(read(&made, Version(2, 0, 0), MANAGER).unwrap(), None);
    }

    #[test]
    fn a_manifest_that_makes_no_sense_is_refused() {
        let made = String::from_utf8(manifest(Version(1, 0, 0), b"abc")).unwrap();
        let hash = "ba7816bf";
        for (from, to) in [
            (APP_ID, "oli-launcher"),
            ("1.0.0", "../1"),
            ("\"size\": 3", "\"size\": 0"),
            ("\"size\": 3", "\"size\": 99999999999"),
            ("\"size\": 3", "\"size\": -3"),
            (hash, "zz7816bf"),
            (hash, ""),
            ("{", ""),
        ] {
            let bad = made.replacen(from, to, 1);
            assert_ne!(bad, made, "{from}");
            let refused = read(bad.as_bytes(), Version(0, 0, 0), MANAGER);
            assert!(
                matches!(refused, Err(Error::BadAnswer { .. })),
                "{from} {to}"
            );
        }
    }

    fn put(dir: &Path) -> (Places, Release) {
        let places = Places::of(&dir.join("app.exe"));
        std::fs::write(&places.exe, "old").unwrap();
        std::fs::write(&places.new, "new").unwrap();
        (places, Release::made_up(Version(9, 0, 0), b"new"))
    }

    fn text(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    #[test]
    fn the_exe_is_exchanged_and_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let (places, release) = put(dir.path());
        // Left by an earlier update.
        std::fs::write(&places.old, "older").unwrap();
        places.swap(&release).unwrap();
        assert_eq!(text(&places.exe).as_deref(), Some("new"));
        assert_eq!(text(&places.old).as_deref(), Some("old"));
        assert_eq!(text(&places.new), None);

        places.undo().unwrap();
        assert_eq!(text(&places.exe).as_deref(), Some("old"));
        assert!(places.clean_old());
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn another_file_than_the_signed_one_is_not_put_in_place() {
        for other in [Some("neu"), Some("newer"), Some(""), None] {
            let dir = tempfile::tempdir().unwrap();
            let (places, release) = put(dir.path());
            match other {
                Some(other) => std::fs::write(&places.new, other).unwrap(),
                None => std::fs::remove_file(&places.new).unwrap(),
            }
            assert!(places.swap(&release).is_err(), "{other:?}");
            assert_eq!(text(&places.exe).as_deref(), Some("old"));
            assert_eq!(text(&places.old), None);
        }
    }

    #[test]
    fn the_exe_stays_where_it_cannot_be_exchanged() {
        let dir = tempfile::tempdir().unwrap();
        let (places, release) = put(dir.path());
        // Nothing can be moved to where a folder with something in it is.
        std::fs::create_dir(&places.old).unwrap();
        std::fs::write(places.old.join("a"), "").unwrap();
        assert!(places.swap(&release).is_err());
        assert_eq!(text(&places.exe).as_deref(), Some("old"));
        places.clean_new();
        assert!(!places.clean_old());
        assert_eq!(text(&places.exe).as_deref(), Some("old"));
    }

    #[test]
    fn a_program_that_runs_is_exchanged_and_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let (places, release) = put(dir.path());
        std::fs::copy(r"C:\Windows\System32\PING.EXE", &places.exe).unwrap();
        let old = std::fs::read(&places.exe).unwrap();
        let mut runs = std::process::Command::new(&places.exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        places.swap(&release).unwrap();
        assert_eq!(text(&places.exe).as_deref(), Some("new"));
        assert!(!places.clean_old(), "it runs");
        places.undo().unwrap();
        assert_eq!(std::fs::read(&places.exe).unwrap(), old);
        assert!(runs.try_wait().unwrap().is_none());
        runs.kill().unwrap();
        runs.wait().unwrap();
    }

    /// As at the start after one that could not take it back: it is the new one
    /// that runs then.
    #[test]
    fn a_new_version_that_runs_is_taken_back_too() {
        let dir = tempfile::tempdir().unwrap();
        let (places, _) = put(dir.path());
        std::fs::copy(r"C:\Windows\System32\PING.EXE", &places.new).unwrap();
        let new = std::fs::read(&places.new).unwrap();
        places
            .swap(&Release::made_up(Version(9, 0, 0), &new))
            .unwrap();
        let mut runs = std::process::Command::new(&places.exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();

        let back = places.undo();

        let still = runs.try_wait().unwrap().is_none();
        runs.kill().unwrap();
        runs.wait().unwrap();
        back.unwrap();
        assert_eq!(text(&places.exe).as_deref(), Some("old"));
        assert!(still, "the one that runs is left running");
    }

    #[test]
    fn what_is_still_to_be_taken_back_is_noted_until_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let (places, release) = put(dir.path());
        places.swap(&release).unwrap();
        assert!(!places.to_undo());
        places.note_undo(&release).unwrap();
        assert!(places.to_undo());
        places.undo().unwrap();
        assert!(!places.to_undo());

        // Or it has come up after all.
        places.note_undo(&release).unwrap();
        places.keep();
        assert!(!places.to_undo());
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1);
    }

    /// A copy that was put there by hand, say: of the same version, but not the
    /// file that did not come up.
    #[test]
    fn another_exe_than_the_noted_one_is_not_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let (places, release) = put(dir.path());
        places.swap(&release).unwrap();
        places.note_undo(&release).unwrap();
        std::fs::write(&places.exe, "a sound one").unwrap();

        assert!(!places.to_undo());
        // And the note is gone, also for the day the noted one is back.
        std::fs::write(&places.exe, "new").unwrap();
        assert!(!places.to_undo());
    }

    #[test]
    fn nothing_is_taken_back_without_the_old_exe() {
        let dir = tempfile::tempdir().unwrap();
        let (places, _) = put(dir.path());
        assert!(places.undo().is_err());
        assert_eq!(text(&places.exe).as_deref(), Some("old"));
    }

    #[test]
    fn the_last_exe_is_not_cleaned_away() {
        let dir = tempfile::tempdir().unwrap();
        let (places, _) = put(dir.path());
        std::fs::rename(&places.exe, &places.old).unwrap();
        places.clean_new();
        assert!(!places.clean_old());
        assert_eq!(text(&places.old).as_deref(), Some("old"));
    }
}

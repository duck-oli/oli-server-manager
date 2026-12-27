//! Looking for a new version and fetching it, from a server on this computer.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use aws_lc_rs::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair as _},
};
use mcsm_core::{
    Error,
    http::Http,
    paths::Paths,
    update::{EXE, Feed, MANIFEST, Places, SIGNATURE, Version, manifest},
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NEW: &[u8] = b"the new version";

fn version(text: &str) -> Version {
    text.parse().unwrap()
}

fn key() -> Ed25519KeyPair {
    let made = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    Ed25519KeyPair::from_pkcs8(made.as_ref()).unwrap()
}

struct Site {
    server: MockServer,
    key: Ed25519KeyPair,
    dir: TempDir,
    http: Http,
}

impl Site {
    async fn new() -> Site {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        Site {
            server: MockServer::start().await,
            key: key(),
            http: Http::new(&paths)
                .unwrap()
                .with_retry_delays([Duration::ZERO; 3]),
            dir,
        }
    }

    fn feed(&self) -> Feed {
        let public = self.key.public_key().as_ref().try_into().unwrap();
        Feed::new(&self.server.uri(), public)
    }

    async fn put(&self, at: &str, body: &[u8]) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&self.server)
            .await;
    }

    /// A release as `tools/release.py` makes it.
    async fn release(&self, version: Version, exe: &[u8]) {
        let manifest = manifest(version, exe);
        let signature = self.key.sign(&manifest);
        self.offer(&manifest, signature.as_ref()).await;
        self.put(&format!("/download/v{version}/{EXE}"), exe).await;
    }

    async fn offer(&self, manifest: &[u8], signature: &[u8]) {
        self.put(&format!("/latest/download/{MANIFEST}"), manifest)
            .await;
        self.put(&format!("/latest/download/{SIGNATURE}"), signature)
            .await;
    }

    fn exe(&self) -> std::path::PathBuf {
        let exe = self.dir.path().join("app.exe");
        std::fs::write(&exe, "old").unwrap();
        exe
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_newer_version_is_found_fetched_and_put_in_place() {
    let site = Site::new().await;
    site.release(version("1.2.0"), NEW).await;
    let feed = site.feed();
    let release = feed.look(&site.http, version("1.1.9")).await.unwrap();
    let release = release.unwrap();
    assert_eq!(release.version, version("1.2.0"));
    assert!(feed.page(&release).ends_with("/tag/v1.2.0"));

    let exe = site.exe();
    let places = Places::of(&exe);
    let done = AtomicU64::new(0);
    let on = |bytes, total| {
        assert_eq!(total, Some(NEW.len() as u64));
        done.store(bytes, Ordering::SeqCst);
    };
    let cancel = CancellationToken::new();
    feed.fetch(&site.http, &release, &places, &on, &cancel)
        .await
        .unwrap();
    assert_eq!(done.load(Ordering::SeqCst), NEW.len() as u64);
    // The app that runs is still the old one.
    assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    places.swap(&release).unwrap();
    assert_eq!(std::fs::read(&exe).unwrap(), NEW);
    assert!(places.clean_old());
    assert_eq!(names(site.dir.path()), ["app.exe"]);
}

#[tokio::test]
async fn the_same_version_and_no_release_at_all_are_no_news() {
    let site = Site::new().await;
    let look = site.feed().look(&site.http, version("1.0.0")).await;
    assert_eq!(look.unwrap(), None);
    site.release(version("1.0.0"), NEW).await;
    let look = site.feed().look(&site.http, version("1.0.0")).await;
    assert_eq!(look.unwrap(), None);
}

#[tokio::test]
async fn only_what_the_maker_signed_is_believed() {
    let made = manifest(version("2.0.0"), NEW);
    let other = key();
    for (what, forge) in [
        ("by someone else", 0),
        ("no signature", 1),
        ("changed since", 2),
    ] {
        let site = Site::new().await;
        let good = site.key.sign(&made);
        match forge {
            0 => site.offer(&made, other.sign(&made).as_ref()).await,
            1 => site.offer(&made, b"").await,
            _ => {
                let text = String::from_utf8(made.clone()).unwrap();
                let changed = text.replace("2.0.0", "3.0.0");
                assert_ne!(changed, text);
                site.offer(changed.as_bytes(), good.as_ref()).await;
            }
        }
        let look = site.feed().look(&site.http, version("1.0.0")).await;
        assert!(matches!(look, Err(Error::NotSigned)), "{what}: {look:?}");
    }
}

#[tokio::test]
async fn a_missing_signature_and_a_huge_answer_are_errors() {
    let site = Site::new().await;
    site.put(
        &format!("/latest/download/{MANIFEST}"),
        &manifest(version("2.0.0"), NEW),
    )
    .await;
    let look = site.feed().look(&site.http, version("1.0.0")).await;
    assert!(matches!(look, Err(Error::HttpStatus(404))), "{look:?}");

    let site = Site::new().await;
    site.offer(&vec![b' '; 1024 * 1024], b"").await;
    let look = site.feed().look(&site.http, version("1.0.0")).await;
    assert!(matches!(look, Err(Error::BadAnswer { .. })), "{look:?}");
}

#[tokio::test]
async fn an_exe_that_is_not_the_signed_one_leaves_nothing() {
    let site = Site::new().await;
    let made = manifest(version("2.0.0"), NEW);
    site.offer(&made, site.key.sign(&made).as_ref()).await;
    site.put(&format!("/download/v2.0.0/{EXE}"), b"the bad version")
        .await;
    let feed = site.feed();
    let release = feed.look(&site.http, version("1.0.0")).await.unwrap();
    let places = Places::of(&site.exe());
    let cancel = CancellationToken::new();
    let fetched = feed
        .fetch(&site.http, &release.unwrap(), &places, &|_, _| {}, &cancel)
        .await;
    assert!(
        matches!(fetched, Err(Error::HashMismatch { .. })),
        "{fetched:?}"
    );
    assert_eq!(names(site.dir.path()), ["app.exe"]);
}

#[tokio::test]
async fn an_exe_longer_than_was_signed_is_not_written_to_the_disk() {
    let site = Site::new().await;
    let made = manifest(version("2.0.0"), NEW);
    site.offer(&made, site.key.sign(&made).as_ref()).await;
    let long = vec![b'x'; 4 * 1024 * 1024];
    site.put(&format!("/download/v2.0.0/{EXE}"), &long).await;
    let feed = site.feed();
    let release = feed.look(&site.http, version("1.0.0")).await.unwrap();
    let places = Places::of(&site.exe());
    let on = |done, _| assert!(done <= NEW.len() as u64, "{done}");
    let cancel = CancellationToken::new();
    let fetched = feed
        .fetch(&site.http, &release.unwrap(), &places, &on, &cancel)
        .await;
    assert!(
        matches!(fetched, Err(Error::HashMismatch { .. })),
        "{fetched:?}"
    );
    assert_eq!(names(site.dir.path()), ["app.exe"]);
}

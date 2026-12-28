//! The pictures of what is found on Modrinth: from where they are taken, what
//! is taken for a picture, and where they are kept, with a Modrinth that runs on
//! this computer.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use mcsm_core::content::Contents;
use mcsm_core::content::modrinth::Modrinth;
use mcsm_core::http::Http;
use mcsm_core::paths::Paths;
use mcsm_core::store::Store;
use mcsm_core::{Error, Result};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct World {
    contents: Arc<Contents>,
    kept: PathBuf,
    shop: MockServer,
    _dir: TempDir,
}

impl World {
    async fn new() -> World {
        let shop = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let store = Arc::new(Store::open(&paths).unwrap());
        let http = Arc::new(Http::new(&paths).unwrap());
        let modrinth = Modrinth::at(http.clone(), format!("{}/v2", shop.uri()));
        let contents = Contents::new(&paths, store, http, modrinth);
        World {
            contents,
            kept: paths.cache.join("icons"),
            shop,
            _dir: dir,
        }
    }

    /// The shop gives `body` at `at`, so often and no more.
    async fn gives(&self, at: &str, body: Vec<u8>, times: u64) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .expect(times)
            .mount(&self.shop)
            .await;
    }

    async fn icon(&self, at: &str) -> Result<Vec<u8>> {
        self.contents
            .icon(&format!("{}{at}", self.shop.uri()))
            .await
    }

    /// How many pictures are kept.
    fn kept(&self) -> usize {
        fs::read_dir(&self.kept).map_or(0, |files| files.count())
    }
}

/// The beginning of a PNG of this size, which is all that is read of it here,
/// made up to `length` bytes.
fn png(width: u32, height: u32, length: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.resize(length.max(bytes.len()), 0);
    bytes
}

const MB: usize = 1 << 20;

#[tokio::test]
async fn an_icon_from_elsewhere_or_too_large_is_not_fetched() {
    let world = World::new().await;
    let other = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(png(64, 64, 0)))
        .expect(0)
        .mount(&other)
        .await;

    let elsewhere = [
        format!("{}/icon.png", other.uri()),
        "https://example.invalid/icon.png".to_string(),
        "http://cdn.modrinth.com/icon.png".to_string(),
        "https://cdn.modrinth.com.example.invalid/icon.png".to_string(),
        "https://cdn.modrinth.com@example.invalid/icon.png".to_string(),
    ];
    for url in elsewhere {
        let taken = world.contents.icon(&url).await;
        assert!(matches!(taken, Err(Error::BadAddress)), "{url}: {taken:?}");
    }

    // Sent on to elsewhere is elsewhere.
    Mock::given(path("/moved.png"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{}/icon.png", other.uri())),
        )
        .mount(&world.shop)
        .await;
    assert!(world.icon("/moved.png").await.is_err());

    world.gives("/heavy.png", png(64, 64, MB + 1), 1).await;
    assert!(world.icon("/heavy.png").await.is_err());
    // A small file that says it is a huge picture.
    world.gives("/huge.png", png(60_000, 60_000, 0), 1).await;
    assert!(world.icon("/huge.png").await.is_err());
    world.gives("/page.png", b"<html>".to_vec(), 1).await;
    assert!(world.icon("/page.png").await.is_err());

    assert_eq!(world.kept(), 0);
}

#[tokio::test]
async fn an_icon_is_fetched_once_and_then_taken_from_the_cache() {
    let world = World::new().await;
    let picture = png(96, 96, MB);
    world.gives("/icon.png", picture.clone(), 1).await;

    assert_eq!(world.icon("/icon.png").await.unwrap(), picture);
    assert_eq!(world.kept(), 1);
    assert_eq!(world.icon("/icon.png").await.unwrap(), picture);
}

#[tokio::test]
async fn what_is_kept_and_no_picture_any_more_is_fetched_again() {
    let world = World::new().await;
    world.gives("/icon.png", png(96, 96, 0), 2).await;
    world.icon("/icon.png").await.unwrap();
    let file = fs::read_dir(&world.kept).unwrap().next().unwrap().unwrap();
    fs::write(file.path(), b"something else").unwrap();

    assert_eq!(world.icon("/icon.png").await.unwrap(), png(96, 96, 0));
    assert_eq!(world.kept(), 1);
}

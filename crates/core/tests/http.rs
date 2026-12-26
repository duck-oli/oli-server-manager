//! Requests and verified downloads against servers on this computer.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mcsm_core::Error;
use mcsm_core::http::{Artifact, Fetch, Hash, Http, write_error_to_error};
use mcsm_core::paths::Paths;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BODY: &[u8] = b"abc";
const MD5: &str = "900150983cd24fb0d6963f7d28e17f72";
const SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
const SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

/// An `Http` that does not wait between retries, and a folder to download into.
fn setup() -> (Http, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
    let http = Http::new(&paths)
        .unwrap()
        .with_retry_delays([Duration::ZERO; 3]);
    (http, dir)
}

fn artifact(url: String, hash: Option<Hash>) -> Artifact {
    Artifact {
        url,
        file_name: "server.jar".to_string(),
        hash,
        size: None,
    }
}

fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

async fn fetch_to(http: &Http, artifact: &Artifact, dest: &Path) -> mcsm_core::Result<()> {
    http.download(artifact, dest, &|_, _| {}, &CancellationToken::new())
        .await
}

async fn serve(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

async fn request_count(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

/// A server that announces `announced` bytes, sends `sent` and then either
/// hangs up or keeps the connection open. Returns its URL and request count.
async fn short_server(
    announced: usize,
    sent: &'static [u8],
    hang_up: bool,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/server.jar", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    let read = socket.read(&mut buffer).await.unwrap();
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {announced}\r\nConnection: close\r\n\r\n"
                );
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(sent).await.unwrap();
                socket.flush().await.unwrap();
                if !hang_up {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
                let _ = socket.shutdown().await;
            });
        }
    });
    (url, requests)
}

#[tokio::test]
async fn offline_and_status_are_different_errors() {
    let (http, _dir) = setup();
    // A port nothing listens on any more.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let offline = http.get(&format!("http://{closed}/")).await;
    assert!(matches!(offline, Err(Error::Offline)), "{offline:?}");

    let server = serve(ResponseTemplate::new(404)).await;
    let missing = http.get(&server.uri()).await;
    assert!(
        matches!(missing, Err(Error::HttpStatus(404))),
        "{missing:?}"
    );
}

#[tokio::test]
async fn user_agent_has_no_personal_data() {
    let (http, _dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    // Later tasks hold this as a trait object.
    let fetch: Arc<dyn Fetch> = Arc::new(http);

    assert_eq!(fetch.get(&server.uri()).await.unwrap(), BODY);

    let requests = server.received_requests().await.unwrap();
    let agents: Vec<_> = requests[0].headers.get_all("user-agent").iter().collect();
    assert_eq!(
        agents,
        [concat!("mc-server-manager/", env!("CARGO_PKG_VERSION"))]
    );
    assert!(!requests[0].headers.contains_key("from"));
    assert!(!requests[0].headers.contains_key("cookie"));
}

#[tokio::test]
async fn post_json_sends_the_body() {
    let (http, _dir) = setup();
    let body = serde_json::json!({ "query": "{versions}" });
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(header("content-type", "application/json"))
        .and(body_json(&body))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1)
        .mount(&server)
        .await;

    let answer = http
        .post_json(&format!("{}/graphql", server.uri()), &body)
        .await;

    assert_eq!(answer.unwrap(), BODY);
}

#[tokio::test]
async fn download_writes_a_verified_file() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let hashes = [
        None,
        Some(Hash::Md5(MD5.to_string())),
        Some(Hash::Sha1(SHA1.to_uppercase())),
        Some(Hash::Sha256(SHA256.to_string())),
    ];
    let dest = dir.path().join("server.jar");
    // An older file is replaced.
    std::fs::write(&dest, "old").unwrap();

    for hash in hashes {
        let mut wanted = artifact(server.uri(), hash);
        wanted.size = Some(3);
        let seen = Mutex::new(Vec::new());
        let on = |done, total| seen.lock().unwrap().push((done, total));

        http.download(&wanted, &dest, &on, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), BODY);
        assert!(!part_of(&dest).exists());
        assert_eq!(seen.lock().unwrap().last(), Some(&(3, Some(3))));
    }
}

#[tokio::test]
async fn download_can_run_on_another_thread() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let wanted = artifact(server.uri(), None);
    let dest = dir.path().join("server.jar");

    let task = tokio::spawn(async move { fetch_to(&http, &wanted, &dest).await });

    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn download_retries_three_times() {
    let (http, dir) = setup();
    let dest = dir.path().join("server.jar");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .with_priority(2)
        .mount(&server)
        .await;
    fetch_to(&http, &artifact(server.uri(), None), &dest)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), BODY);
    assert_eq!(request_count(&server).await, 3);

    std::fs::remove_file(&dest).unwrap();
    let broken = serve(ResponseTemplate::new(500)).await;
    let failed = fetch_to(&http, &artifact(broken.uri(), None), &dest).await;
    assert!(matches!(failed, Err(Error::HttpStatus(500))), "{failed:?}");
    assert_eq!(request_count(&broken).await, 4);
    assert!(!dest.exists() && !part_of(&dest).exists());
}

#[tokio::test]
async fn client_errors_are_not_retried() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(404)).await;
    let dest = dir.path().join("server.jar");

    let failed = fetch_to(&http, &artifact(server.uri(), None), &dest).await;

    assert!(matches!(failed, Err(Error::HttpStatus(404))), "{failed:?}");
    assert_eq!(request_count(&server).await, 1);
    assert!(!dest.exists() && !part_of(&dest).exists());
}

#[tokio::test]
async fn hash_mismatch_removes_file_and_does_not_retry() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(b"abd")).await;
    let dest = dir.path().join("server.jar");

    let wanted = artifact(server.uri(), Some(Hash::Sha1(SHA1.to_string())));
    let failed = fetch_to(&http, &wanted, &dest).await;

    assert!(
        matches!(&failed, Err(Error::HashMismatch { file }) if file == "server.jar"),
        "{failed:?}"
    );
    assert!(!dest.exists() && !part_of(&dest).exists());
    assert_eq!(request_count(&server).await, 1);
}

#[tokio::test]
async fn wrong_size_is_not_accepted() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let dest = dir.path().join("server.jar");

    let mut wanted = artifact(server.uri(), None);
    wanted.size = Some(4);
    let failed = fetch_to(&http, &wanted, &dest).await;

    assert!(
        matches!(failed, Err(Error::HashMismatch { .. })),
        "{failed:?}"
    );
    assert!(!dest.exists() && !part_of(&dest).exists());
}

#[tokio::test]
async fn truncated_body_is_not_accepted() {
    let (http, dir) = setup();
    let (url, requests) = short_server(100, BODY, true).await;
    let dest = dir.path().join("server.jar");

    let failed = fetch_to(&http, &artifact(url, None), &dest).await;

    assert!(matches!(failed, Err(Error::Offline)), "{failed:?}");
    assert!(!dest.exists() && !part_of(&dest).exists());
    assert_eq!(requests.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn retry_starts_from_an_empty_file() {
    let (http, dir) = setup();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/server.jar", listener.local_addr().unwrap());
    // The first answer breaks off, the second is whole.
    tokio::spawn(async move {
        for announced in [100, 3] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 4096];
            let _ = socket.read(&mut buffer).await.unwrap();
            let answer = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {announced}\r\nConnection: close\r\n\r\nabc"
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
        }
    });
    let dest = dir.path().join("server.jar");

    let wanted = artifact(url, Some(Hash::Sha1(SHA1.to_string())));
    fetch_to(&http, &wanted, &dest).await.unwrap();

    assert_eq!(std::fs::read(&dest).unwrap(), BODY);
}

#[tokio::test]
async fn cancel_removes_partial_file() {
    let (http, dir) = setup();
    let (url, _) = short_server(1000, BODY, false).await;
    let dest = dir.path().join("server.jar");
    let part = part_of(&dest);
    let cancel = CancellationToken::new();
    let had_part = AtomicBool::new(false);
    let on = |_, _| {
        had_part.store(part.exists(), Ordering::SeqCst);
        cancel.cancel();
    };

    let download = artifact(url, None);
    let failed = tokio::time::timeout(
        Duration::from_secs(10),
        http.download(&download, &dest, &on, &cancel),
    )
    .await
    .expect("cancel does not wait for the server");

    assert!(matches!(failed, Err(Error::Cancelled)), "{failed:?}");
    assert!(had_part.load(Ordering::SeqCst));
    assert!(!dest.exists() && !part.exists());
}

#[tokio::test]
async fn cancel_ends_the_wait_before_a_retry() {
    let (http, dir) = setup();
    let http = http.with_retry_delays([Duration::from_secs(60); 3]);
    let server = serve(ResponseTemplate::new(500)).await;
    let dest = dir.path().join("server.jar");
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        later.cancel();
    });

    let download = artifact(server.uri(), None);
    let failed = tokio::time::timeout(
        Duration::from_secs(10),
        http.download(&download, &dest, &|_, _| {}, &cancel),
    )
    .await
    .expect("cancel does not wait for the delay");

    assert!(matches!(failed, Err(Error::Cancelled)), "{failed:?}");
    assert_eq!(request_count(&server).await, 1);
}

#[test]
fn disk_full_is_reported() {
    let full = write_error_to_error(io::ErrorKind::StorageFull);
    assert!(matches!(full, Error::DiskFull { need: None }), "{full:?}");
    let other = write_error_to_error(io::ErrorKind::PermissionDenied);
    assert!(matches!(other, Error::Io { .. }), "{other:?}");
}

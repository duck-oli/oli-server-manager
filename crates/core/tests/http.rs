//! Requests and verified downloads against servers on this computer.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt, symlink_file};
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
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BODY: &[u8] = b"abc";
const MD5: &str = "900150983cd24fb0d6963f7d28e17f72";
const SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
const SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const SHA512: &str = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                      2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";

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
async fn a_file_is_checked_by_sha512() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let dest = dir.path().join("mod.jar");

    let right = artifact(server.uri(), Some(Hash::Sha512(SHA512.to_uppercase())));
    fetch_to(&http, &right, &dest).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), BODY);

    std::fs::remove_file(&dest).unwrap();
    let other = format!("0{}", &SHA512[1..]);
    let wrong = artifact(server.uri(), Some(Hash::Sha512(other)));
    let failed = fetch_to(&http, &wrong, &dest).await;
    assert!(
        matches!(&failed, Err(Error::HashMismatch { .. })),
        "{failed:?}"
    );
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

/// A server that says no size and sends without end. Counts its requests.
async fn endless_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/server.jar", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                let _ = socket.read(&mut buffer).await;
                let head = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
                let mut sent = socket.write_all(head).await;
                // Until the other side hangs up.
                while sent.is_ok() {
                    sent = socket.write_all(&[0; 4096]).await;
                }
            });
        }
    });
    (url, requests)
}

#[tokio::test]
async fn an_answer_without_end_is_given_up() {
    let (http, _dir) = setup();
    let http = http.with_limits(10_000, u64::MAX);
    let (url, requests) = endless_server().await;

    let got = http.get(&url).await;
    assert!(matches!(got, Err(Error::BadAnswer { .. })), "{got:?}");
    let posted = http.post_json(&url, &serde_json::json!({})).await;
    assert!(matches!(posted, Err(Error::BadAnswer { .. })), "{posted:?}");
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_answer_may_be_as_long_as_the_limit() {
    let (http, _dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;

    let whole = http.clone().with_limits(3, 0).get(&server.uri()).await;
    assert_eq!(whole.unwrap(), BODY);
    let longer = http.with_limits(2, 0).get(&server.uri()).await;
    assert!(matches!(longer, Err(Error::BadAnswer { .. })), "{longer:?}");
}

#[tokio::test]
async fn a_download_without_end_is_given_up_and_removed() {
    let (http, dir) = setup();
    let (url, requests) = endless_server().await;
    let dest = dir.path().join("server.jar");

    let http = http.with_limits(0, 10_000);
    let failed = fetch_to(&http, &artifact(url, None), &dest).await;

    assert!(matches!(failed, Err(Error::BadAnswer { .. })), "{failed:?}");
    assert!(!dest.exists() && !part_of(&dest).exists());
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_download_of_a_known_size_ends_at_that_size() {
    let (http, dir) = setup();
    let (url, _) = endless_server().await;
    let dest = dir.path().join("server.jar");
    let mut wanted = artifact(url, None);
    wanted.size = Some(10_000);
    let most = AtomicUsize::new(0);
    let on = |done: u64, _| {
        most.fetch_max(done as usize, Ordering::SeqCst);
    };

    // The other limit is for a file whose size no one tells.
    let http = http.with_limits(0, 1);
    let failed = http
        .download(&wanted, &dest, &on, &CancellationToken::new())
        .await;

    assert!(
        matches!(failed, Err(Error::HashMismatch { .. })),
        "{failed:?}"
    );
    assert!((1..=10_000).contains(&most.load(Ordering::SeqCst)));
    assert!(!dest.exists() && !part_of(&dest).exists());
}

#[tokio::test]
async fn ten_redirects_are_followed_and_no_more() {
    let (http, _dir) = setup();
    let server = MockServer::start().await;
    for left in 1..=11 {
        let to = format!("{}/{}", server.uri(), left - 1);
        Mock::given(path(format!("/{left}")))
            .respond_with(ResponseTemplate::new(302).insert_header("location", to))
            .mount(&server)
            .await;
    }
    Mock::given(path("/0"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .mount(&server)
        .await;

    let ten = http.get(&format!("{}/10", server.uri())).await;
    assert_eq!(ten.unwrap(), BODY);
    let eleven = http.get(&format!("{}/11", server.uri())).await;
    assert!(matches!(eleven, Err(Error::Request(_))), "{eleven:?}");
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

/// What a server is asked, one request after the other.
type Asked = Arc<Mutex<Vec<String>>>;

/// A server that gives one of these answers on each connection, which ends with it. After
/// the last one it is silent.
async fn answers(answers: Vec<String>) -> (String, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/server.jar", listener.local_addr().unwrap());
    let asked = Asked::default();
    let told = asked.clone();
    tokio::spawn(async move {
        for answer in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap().to_lowercase();
            told.lock().unwrap().push(request);
            socket.write_all(answer.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
        }
        std::future::pending::<()>().await;
        drop(listener);
    });
    (url, asked)
}

/// An answer that says it is this long, with these headers.
fn answer(status: &str, length: usize, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\n{headers}Connection: close\r\n\r\n{body}"
    )
}

/// The first answer of these tests: half of `abcdef`.
fn half() -> String {
    answer("200 OK", 6, "ETag: \"one\"\r\n", "abc")
}

/// The other half, as it follows the first.
fn rest() -> String {
    let headers = "ETag: \"one\"\r\nContent-Range: bytes 3-5/6\r\n";
    answer("206 Partial Content", 3, headers, "def")
}

fn whole() -> String {
    answer("200 OK", 6, "ETag: \"two\"\r\n", "abcdef")
}

fn six(url: String) -> Artifact {
    let digest = <sha2::Sha512 as sha2::Digest>::digest(b"abcdef");
    let hex = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    artifact(url, Some(Hash::Sha512(hex)))
}

#[tokio::test]
async fn a_download_that_broke_off_goes_on_where_it_was() {
    let date = "Last-Modified: Tue, 01 Dec 2026 12:00:00 GMT\r\n";
    let range = "Content-Range: bytes 3-5/6\r\n";
    let by_date = [
        answer("200 OK", 6, date, "abc"),
        answer("206 Partial Content", 3, &format!("{date}{range}"), "def"),
    ];
    for (given, name) in [
        (vec![half(), rest()], "\"one\""),
        (by_date.to_vec(), "tue, 01 dec 2026 12:00:00 gmt"),
    ] {
        let (http, dir) = setup();
        let (url, asked) = answers(given).await;
        let dest = dir.path().join("server.jar");
        let told = Mutex::new(Vec::new());
        let on = |done, total| told.lock().unwrap().push((done, total));

        http.download(&six(url), &dest, &on, &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"abcdef");
        assert!(!part_of(&dest).exists());
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert!(!asked[0].contains("range"), "{}", asked[0]);
        assert!(asked[1].contains("\r\nrange: bytes=3-\r\n"), "{}", asked[1]);
        let condition = format!("\r\nif-range: {name}\r\n");
        assert!(asked[1].contains(&condition), "{}", asked[1]);
        // It is told of the whole file, and never less than before.
        let told = told.into_inner().unwrap();
        assert!(told.is_sorted(), "{told:?}");
        assert_eq!(told.last(), Some(&(6, Some(6))));
    }
}

#[tokio::test]
async fn an_answer_in_between_that_brings_nothing_does_not_lose_what_came() {
    let (http, dir) = setup();
    let busy = answer("503 Service Unavailable", 0, "", "");
    let (url, asked) = answers(vec![half(), busy, rest()]).await;
    let dest = dir.path().join("server.jar");

    fetch_to(&http, &six(url), &dest).await.unwrap();

    assert_eq!(std::fs::read(&dest).unwrap(), b"abcdef");
    assert!(asked.lock().unwrap()[2].contains("range: bytes=3-"));
}

#[tokio::test]
async fn a_rest_that_is_not_that_of_the_same_file_begins_the_download_anew() {
    let partial = |headers: &str| answer("206 Partial Content", 3, headers, "xyz");
    let one = "ETag: \"one\"\r\n";
    for (second, requests) in [
        // The whole file, as from a server that knows no ranges or has another one now.
        (whole(), 2),
        // Another file.
        (
            partial("ETag: \"two\"\r\nContent-Range: bytes 3-5/6\r\n"),
            3,
        ),
        // One that does not say which.
        (partial("Content-Range: bytes 3-5/6\r\n"), 3),
        // Another part, another length, no end, and none of it told.
        (partial(&format!("{one}Content-Range: bytes 0-2/6\r\n")), 3),
        (partial(&format!("{one}Content-Range: bytes 3-5/7\r\n")), 3),
        (partial(&format!("{one}Content-Range: bytes 3-4/6\r\n")), 3),
        (partial(&format!("{one}Content-Range: bytes 3-5/*\r\n")), 3),
        (partial(one), 3),
        (answer("416 Range Not Satisfiable", 0, "", ""), 3),
    ] {
        let (http, dir) = setup();
        let (url, asked) = answers(vec![half(), second.clone(), whole()]).await;
        let dest = dir.path().join("server.jar");

        fetch_to(&http, &six(url), &dest).await.unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"abcdef", "{second}");
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), requests, "{second}");
        assert!(asked[1].contains("range: bytes=3-"), "{second}");
        let anew = asked.get(2);
        assert!(!anew.is_some_and(|it| it.contains("range")), "{second}");
    }
}

#[tokio::test]
async fn a_file_that_nothing_names_or_checks_is_never_put_together() {
    let weak = answer("200 OK", 6, "ETag: W/\"one\"\r\n", "abc");
    let unnamed = answer("200 OK", 6, "", "abc");
    for (first, checked) in [(weak, true), (unnamed, true), (half(), false)] {
        let (http, dir) = setup();
        let (url, asked) = answers(vec![first.clone(), whole()]).await;
        let dest = dir.path().join("server.jar");
        let mut wanted = six(url);
        if !checked {
            wanted.hash = None;
        }

        fetch_to(&http, &wanted, &dest).await.unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"abcdef", "{first}");
        assert!(!asked.lock().unwrap()[1].contains("range"), "{first}");
    }
}

#[tokio::test]
async fn what_was_put_together_wrongly_is_fetched_whole_once() {
    let wrong = answer("200 OK", 6, "ETag: \"one\"\r\n", "abX");
    let (http, dir) = setup();
    let (url, asked) = answers(vec![wrong.clone(), rest(), whole()]).await;
    let dest = dir.path().join("server.jar");
    fetch_to(&http, &six(url), &dest).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"abcdef");
    assert!(!asked.lock().unwrap()[2].contains("range"));

    // Once only, also where that one breaks off as well.
    let other = answer("200 OK", 6, "ETag: \"one\"\r\n", "abcdeX");
    let (http, dir) = setup();
    let (url, asked) = answers(vec![wrong.clone(), rest(), wrong, other]).await;
    let dest = dir.path().join("server.jar");
    let result = fetch_to(&http, &six(url), &dest).await;
    assert!(
        matches!(result, Err(Error::HashMismatch { .. })),
        "{result:?}"
    );
    assert!(!dest.exists() && !part_of(&dest).exists());
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 4);
    assert!(!asked[3].contains("range"));
}

#[tokio::test]
async fn a_download_that_goes_on_and_is_stopped_or_fails_leaves_nothing() {
    // The rest breaks off each time, until there is no attempt left.
    let headers = |from: usize| format!("ETag: \"one\"\r\nContent-Range: bytes {from}-5/6\r\n");
    let bit = |from: usize, body| answer("206 Partial Content", 6 - from, &headers(from), body);
    let (http, dir) = setup();
    let (url, asked) = answers(vec![half(), bit(3, "d"), bit(4, "e"), bit(5, "")]).await;
    let dest = dir.path().join("server.jar");
    let result = fetch_to(&http, &six(url), &dest).await;
    assert!(matches!(result, Err(Error::Offline)), "{result:?}");
    assert!(asked.lock().unwrap()[3].contains("range: bytes=5-"));
    assert!(!dest.exists() && !part_of(&dest).exists());

    // Stopped once the rest is on its way: the next answer never comes.
    let (http, dir) = setup();
    let (url, asked) = answers(vec![half(), bit(3, "d")]).await;
    let dest = dir.path().join("server.jar");
    let cancel = CancellationToken::new();
    let stop = async {
        while asked.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.cancel();
    };
    let wanted = six(url);
    let download = http.download(&wanted, &dest, &|_, _| {}, &cancel);
    let (result, ()) = tokio::join!(download, stop);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(!dest.exists() && !part_of(&dest).exists());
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

#[tokio::test]
async fn partial_content_is_not_published() {
    let (http, dir) = setup();
    let answer = ResponseTemplate::new(206)
        .insert_header("content-range", "bytes 0-2/10")
        .set_body_bytes(BODY);
    let server = serve(answer).await;
    let dest = dir.path().join("server.jar");

    let failed = fetch_to(&http, &artifact(server.uri(), None), &dest).await;

    assert!(matches!(failed, Err(Error::HttpStatus(206))), "{failed:?}");
    assert!(!dest.exists() && !part_of(&dest).exists());
    assert_eq!(request_count(&server).await, 1);
    // Small requests take any success.
    assert_eq!(http.get(&server.uri()).await.unwrap(), BODY);
}

/// A server that sends half of `abcdef` and the rest once `release` fires.
async fn gated_server(release: oneshot::Receiver<()>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/server.jar", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 4096];
        let _ = socket.read(&mut buffer).await.unwrap();
        let head = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc";
        socket.write_all(head.as_bytes()).await.unwrap();
        release.await.unwrap();
        socket.write_all(b"def").await.unwrap();
        let _ = socket.shutdown().await;
    });
    url
}

#[tokio::test]
async fn a_second_download_of_the_same_file_is_refused() {
    let (http, dir) = setup();
    let (release, released) = oneshot::channel();
    let first = artifact(
        gated_server(released).await,
        Some(Hash::Sha1(
            "1f8ac10f23c5b5bc1167bda84b833e5c057a77d2".to_string(),
        )),
    );
    let other = serve(ResponseTemplate::new(200).set_body_bytes(b"something else")).await;
    let second = artifact(other.uri(), None);
    let dest = dir.path().join("server.jar");
    let part = part_of(&dest);
    let started = Notify::new();
    let on = |_, _| started.notify_one();
    let cancel = CancellationToken::new();

    let overlapping = async {
        started.notified().await;
        let refused =
            tokio::time::timeout(Duration::from_secs(10), fetch_to(&http, &second, &dest))
                .await
                .expect("the second download does not wait for the first");
        assert!(
            matches!(&refused, Err(Error::Io { path, .. }) if *path == part),
            "{refused:?}"
        );
        assert_eq!(std::fs::read(&part).unwrap(), BODY);
        assert!(!dest.exists());
        release.send(()).unwrap();
    };
    let (finished, ()) = tokio::join!(http.download(&first, &dest, &on, &cancel), overlapping);

    finished.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"abcdef");
    assert!(!part.exists());
    assert_eq!(request_count(&other).await, 0);
}

#[tokio::test]
async fn a_leftover_part_is_taken_over() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let dest = dir.path().join("server.jar");
    std::fs::write(part_of(&dest), "left by a crash, longer than the body").unwrap();

    let wanted = artifact(server.uri(), Some(Hash::Sha1(SHA1.to_string())));
    fetch_to(&http, &wanted, &dest).await.unwrap();

    assert_eq!(std::fs::read(&dest).unwrap(), BODY);
    assert!(!part_of(&dest).exists());
}

const PART_LINK_TARGET_BYTES: &[u8] = b"keep these original bytes";

fn part_file_symlink(dest: &Path) -> Option<PathBuf> {
    let target = dest.with_file_name("original.jar");
    std::fs::write(&target, PART_LINK_TARGET_BYTES).unwrap();
    match symlink_file(&target, part_of(dest)) {
        Ok(()) => Some(target),
        Err(error) if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) => {
            eprintln!(
                "skipping {}: file symlink creation failed: {error}",
                std::thread::current().name().unwrap_or("test")
            );
            None
        }
        Err(error) => panic!("could not create the test file symlink: {error}"),
    }
}

fn assert_no_entry(path: &Path) {
    // A dangling link is still an entry.
    assert_eq!(
        std::fs::symlink_metadata(path).unwrap_err().kind(),
        io::ErrorKind::NotFound,
        "{}",
        path.display()
    );
}

fn assert_published_body(dest: &Path) {
    let metadata = std::fs::symlink_metadata(dest).unwrap();
    assert!(metadata.is_file());
    assert_eq!(metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT, 0);
    assert_eq!(std::fs::read(dest).unwrap(), BODY);
}

#[tokio::test]
async fn a_part_file_symlink_target_survives_a_successful_download() {
    let (http, dir) = setup();
    let dest = dir.path().join("server.jar");
    let Some(target) = part_file_symlink(&dest) else {
        return;
    };
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let wanted = artifact(server.uri(), Some(Hash::Sha1(SHA1.to_string())));

    fetch_to(&http, &wanted, &dest).await.unwrap();

    assert_eq!(std::fs::read(target).unwrap(), PART_LINK_TARGET_BYTES);
    assert_published_body(&dest);
    assert_no_entry(&part_of(&dest));
}

#[tokio::test]
async fn a_part_file_symlink_target_survives_a_hash_mismatch() {
    let (http, dir) = setup();
    let dest = dir.path().join("server.jar");
    let Some(target) = part_file_symlink(&dest) else {
        return;
    };
    let server = serve(ResponseTemplate::new(200).set_body_bytes(b"abd")).await;
    let wanted = artifact(server.uri(), Some(Hash::Sha1(SHA1.to_string())));

    let result = fetch_to(&http, &wanted, &dest).await;

    assert!(
        matches!(result, Err(Error::HashMismatch { .. })),
        "{result:?}"
    );
    assert_eq!(std::fs::read(target).unwrap(), PART_LINK_TARGET_BYTES);
    assert_no_entry(&dest);
    assert_no_entry(&part_of(&dest));
}

#[tokio::test]
async fn a_part_file_symlink_target_survives_a_cancel() {
    let (http, dir) = setup();
    let dest = dir.path().join("server.jar");
    let Some(target) = part_file_symlink(&dest) else {
        return;
    };
    let (url, _) = short_server(1000, BODY, false).await;
    let cancel = CancellationToken::new();
    let on = |_, _| cancel.cancel();
    let wanted = artifact(url, None);

    let result = tokio::time::timeout(
        Duration::from_secs(10),
        http.download(&wanted, &dest, &on, &cancel),
    )
    .await
    .expect("cancel does not wait for the server");

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(std::fs::read(target).unwrap(), PART_LINK_TARGET_BYTES);
    assert_no_entry(&dest);
    assert_no_entry(&part_of(&dest));
}

#[tokio::test]
async fn a_part_junction_is_replaced_without_touching_its_target() {
    let (http, dir) = setup();
    let dest = dir.path().join("server.jar");
    let part = part_of(&dest);
    let target = dir.path().join("original");
    std::fs::create_dir(&target).unwrap();
    let original = target.join("original.jar");
    std::fs::write(&original, PART_LINK_TARGET_BYTES).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&part, &target])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let wanted = artifact(server.uri(), Some(Hash::Sha1(SHA1.to_string())));

    let result = fetch_to(&http, &wanted, &dest).await;

    assert!(target.is_dir());
    assert_eq!(std::fs::read(original).unwrap(), PART_LINK_TARGET_BYTES);
    result.unwrap();
    assert_published_body(&dest);
    assert_no_entry(&part);
}

#[tokio::test]
async fn an_ordinary_part_directory_is_left_alone() {
    let (http, dir) = setup();
    let dest = dir.path().join("server.jar");
    let part = part_of(&dest);
    std::fs::create_dir(&part).unwrap();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;

    let result = fetch_to(&http, &artifact(server.uri(), None), &dest).await;

    assert!(
        matches!(&result, Err(Error::Io { path, .. }) if *path == part),
        "{result:?}"
    );
    assert!(part.is_dir());
    assert_no_entry(&dest);
    assert_eq!(request_count(&server).await, 0);
}

#[tokio::test]
async fn dropping_the_download_removes_the_part() {
    let (http, dir) = setup();
    let (url, _) = short_server(1000, BODY, false).await;
    let dest = dir.path().join("server.jar");
    let wanted = artifact(url, None);
    let started = Notify::new();
    let on = |_, _| started.notify_one();
    let cancel = CancellationToken::new();

    tokio::select! {
        ended = http.download(&wanted, &dest, &on, &cancel) => panic!("{ended:?}"),
        () = started.notified() => {}
    }

    assert!(!dest.exists() && !part_of(&dest).exists());
}

/// What `tracing` wrote while this was the subscriber's writer.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Everything logged on this thread while the guard lives.
fn capture_log() -> (Log, tracing::subscriber::DefaultGuard) {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (log, tracing::subscriber::set_default(subscriber))
}

/// Windows refuses to delete a read-only file, even through an open handle.
#[allow(clippy::permissions_set_readonly_false)]
fn set_readonly(path: &Path, readonly: bool) {
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(readonly);
    std::fs::set_permissions(path, permissions).unwrap();
}

/// The warning names the file and none of the folders.
fn assert_warned(log: &Log, dir: &TempDir) {
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("WARN"), "{log}");
    assert!(log.contains("server.jar.part"), "{log}");
    let folder = dir.path().file_name().unwrap().to_str().unwrap();
    assert!(!log.contains(folder), "{log}");
}

#[tokio::test]
async fn a_part_that_cannot_be_removed_keeps_the_original_error_and_is_logged() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(b"abd")).await;
    let dest = dir.path().join("server.jar");
    let part = part_of(&dest);
    let on = |_, _| set_readonly(&part, true);
    let (log, _logging) = capture_log();

    let wanted = artifact(server.uri(), Some(Hash::Sha1(SHA1.to_string())));
    let failed = http
        .download(&wanted, &dest, &on, &CancellationToken::new())
        .await;

    assert!(
        matches!(failed, Err(Error::HashMismatch { .. })),
        "{failed:?}"
    );
    assert!(part.exists() && !dest.exists());
    assert_warned(&log, &dir);
    set_readonly(&part, false);
}

#[tokio::test]
async fn a_dropped_download_logs_a_part_it_cannot_remove() {
    let (http, dir) = setup();
    let (url, _) = short_server(1000, BODY, false).await;
    let dest = dir.path().join("server.jar");
    let part = part_of(&dest);
    let wanted = artifact(url, None);
    let started = Notify::new();
    let on = |_, _| {
        set_readonly(&part, true);
        started.notify_one();
    };
    let cancel = CancellationToken::new();
    let (log, _logging) = capture_log();

    tokio::select! {
        ended = http.download(&wanted, &dest, &on, &cancel) => panic!("{ended:?}"),
        () = started.notified() => {}
    }

    assert!(part.exists() && !dest.exists());
    assert_warned(&log, &dir);
    set_readonly(&part, false);
}

#[tokio::test]
async fn a_held_part_can_be_read_but_not_changed() {
    let (http, dir) = setup();
    let (url, _) = short_server(1000, BODY, false).await;
    let dest = dir.path().join("server.jar");
    let part = part_of(&dest);
    let aside = dir.path().join("aside");
    let cancel = CancellationToken::new();
    let seen = Mutex::new(None);
    let on = |_, _| {
        seen.lock().unwrap().get_or_insert_with(|| {
            (
                std::fs::rename(&part, &aside).is_ok(),
                std::fs::remove_file(&part).is_ok(),
                std::fs::OpenOptions::new().write(true).open(&part).is_ok(),
                std::fs::read(&part).ok(),
            )
        });
        cancel.cancel();
    };

    let failed = http
        .download(&artifact(url, None), &dest, &on, &cancel)
        .await;

    assert!(matches!(failed, Err(Error::Cancelled)), "{failed:?}");
    let (renamed, removed, written, read) = seen.into_inner().unwrap().unwrap();
    assert_eq!((renamed, removed, written), (false, false, false));
    assert_eq!(read.as_deref(), Some(BODY));
    assert!(!part.exists() && !aside.exists());
}

/// Downloads `abc` while another handle reads the `.part`, opened the way a
/// scanner does: sharing reading, writing and deleting. Returns that handle.
async fn fetch_while_read(
    http: &Http,
    wanted: &Artifact,
    dest: &Path,
) -> (mcsm_core::Result<()>, std::fs::File) {
    let part = part_of(dest);
    let reader = Mutex::new(None);
    let on = |_, _| {
        reader
            .lock()
            .unwrap()
            .get_or_insert_with(|| std::fs::File::open(&part).unwrap());
    };
    let result = http
        .download(wanted, dest, &on, &CancellationToken::new())
        .await;
    (result, reader.into_inner().unwrap().unwrap())
}

#[tokio::test]
async fn a_reader_does_not_stop_publishing() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let dest = dir.path().join("server.jar");

    let (result, _reader) = fetch_while_read(&http, &artifact(server.uri(), None), &dest).await;

    result.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), BODY);
    assert!(!part_of(&dest).exists());
}

#[tokio::test]
async fn a_reader_does_not_stop_removal() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(b"abd")).await;
    let dest = dir.path().join("server.jar");
    let wanted = artifact(server.uri(), Some(Hash::Sha1(SHA1.to_string())));

    let (result, _reader) = fetch_while_read(&http, &wanted, &dest).await;

    assert!(
        matches!(result, Err(Error::HashMismatch { .. })),
        "{result:?}"
    );
    // The name is free at once, not only when the reader is done.
    std::fs::write(part_of(&dest), "new").unwrap();
}

#[tokio::test]
async fn a_dest_that_others_read_is_replaced() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let dest = dir.path().join("server.jar");
    std::fs::write(&dest, "old").unwrap();
    // Shares reading, writing and deleting, as a scanner does.
    let mut reader = std::fs::File::open(&dest).unwrap();

    fetch_to(&http, &artifact(server.uri(), None), &dest)
        .await
        .unwrap();

    assert_eq!(std::fs::read(&dest).unwrap(), BODY);
    assert!(!part_of(&dest).exists());
    // The reader still has the file it opened.
    let mut read = String::new();
    io::Read::read_to_string(&mut reader, &mut read).unwrap();
    assert_eq!(read, "old");
}

#[tokio::test]
async fn a_dest_held_without_sharing_is_left_alone() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let dest = dir.path().join("server.jar");
    std::fs::write(&dest, "old").unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&dest)
        .unwrap();

    let failed = fetch_to(&http, &artifact(server.uri(), None), &dest).await;

    assert!(
        matches!(&failed, Err(Error::Io { path, .. }) if *path == dest),
        "{failed:?}"
    );
    drop(held);
    assert_eq!(std::fs::read(&dest).unwrap(), b"old");
    assert!(!part_of(&dest).exists());
}

#[tokio::test]
async fn korean_spaced_and_long_paths_work() {
    let (http, dir) = setup();
    let good = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let bad = serve(ResponseTemplate::new(200).set_body_bytes(b"abd")).await;
    let short = dir.path().join("마인 크래프트 서버");
    let mut long = short.clone();
    for _ in 0..6 {
        long.push("아주 긴 폴더 이름 ".repeat(5).trim_end());
    }
    assert!(long.as_os_str().encode_wide().count() > 260);

    for folder in [short, long] {
        std::fs::create_dir_all(&folder).unwrap();
        let dest = folder.join("우리 서버.jar");
        std::fs::write(&dest, "old").unwrap();
        let hash = Some(Hash::Sha1(SHA1.to_string()));

        fetch_to(&http, &artifact(good.uri(), hash.clone()), &dest)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), BODY);
        assert!(!part_of(&dest).exists());

        let failed = fetch_to(&http, &artifact(bad.uri(), hash), &dest).await;
        assert!(
            matches!(failed, Err(Error::HashMismatch { .. })),
            "{failed:?}"
        );
        assert!(!part_of(&dest).exists());
    }
}

#[tokio::test]
async fn a_download_cancelled_beforehand_touches_nothing() {
    let (http, dir) = setup();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let dest = dir.path().join("server.jar");
    std::fs::write(part_of(&dest), "left over").unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let wanted = artifact(server.uri(), None);
    let failed = http.download(&wanted, &dest, &|_, _| {}, &cancel).await;

    assert!(matches!(failed, Err(Error::Cancelled)), "{failed:?}");
    assert_eq!(std::fs::read(part_of(&dest)).unwrap(), b"left over");
    assert_eq!(request_count(&server).await, 0);
}

#[tokio::test]
async fn the_size_is_learned_without_a_download() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/server.jar"))
        .respond_with(ResponseTemplate::new(200).insert_header("content-length", "1234"))
        .mount(&server)
        .await;
    let (http, _dir) = setup();
    let known = artifact(format!("{}/server.jar", server.uri()), None);
    assert_eq!(http.size(&known).await, Some(1234));
    let unknown = artifact(format!("{}/other.jar", server.uri()), None);
    assert_eq!(http.size(&unknown).await, None);

    // A size the publisher gave is not asked for.
    let asked = request_count(&server).await;
    let given = Artifact {
        size: Some(5),
        ..known
    };
    assert_eq!(http.size(&given).await, Some(5));
    assert_eq!(request_count(&server).await, asked);
}

/// The address before a redirect can hold what only its host is to know.
#[tokio::test]
async fn no_referer_goes_along_where_a_request_is_sent_on() {
    let (http, dir) = setup();
    let server = MockServer::start().await;
    Mock::given(path("/private/list"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/elsewhere"))
        .mount(&server)
        .await;
    Mock::given(path("/elsewhere"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .mount(&server)
        .await;
    let url = format!("{}/private/list?key=secret", server.uri());

    let answer = http.get(&url).await.unwrap();
    assert_eq!(answer, BODY);
    let dest = dir.path().join("server.jar");
    let cancel = CancellationToken::new();
    let artifact = artifact(url, None);
    let download = http.download(&artifact, &dest, &|_, _| {}, &cancel);
    download.await.unwrap();

    let asked = server.received_requests().await.unwrap();
    assert_eq!(asked.len(), 4);
    for request in asked {
        assert_eq!(request.headers.get("referer"), None, "{}", request.url);
    }
}

/// Whoever sends a request on can write anything into where it goes. What such
/// an address holds is not sent along, and is not in what is said of it.
#[tokio::test]
async fn a_request_is_not_sent_on_to_an_address_with_a_name_or_a_password() {
    let (http, dir) = setup();
    let server = MockServer::start().await;
    Mock::given(path("/elsewhere"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .mount(&server)
        .await;
    let cancel = CancellationToken::new();
    let dest = dir.path().join("server.jar");
    for (number, userinfo) in ["name:word@", "name@", ":word@"].into_iter().enumerate() {
        let elsewhere = format!("http://{userinfo}{}/elsewhere", server.address());
        let asked = format!("/list-{number}");
        Mock::given(path(asked.as_str()))
            .respond_with(ResponseTemplate::new(302).insert_header("location", elsewhere.as_str()))
            .mount(&server)
            .await;
        let url = format!("{}{asked}", server.uri());

        let answer = http.get(&url).await.map(drop);
        let artifact = artifact(url, None);
        let download = http.download(&artifact, &dest, &|_, _| {}, &cancel);
        for result in [answer, download.await] {
            let Err(Error::Request(said)) = result else {
                panic!("{userinfo}: {result:?}");
            };
            for part in ["word", "name@", "elsewhere", "list", "127.0.0.1"] {
                assert!(!said.contains(part), "{userinfo}: {said}");
            }
        }
        assert!(!dest.exists());
    }

    let asked = server.received_requests().await.unwrap();
    assert!(
        asked
            .iter()
            .all(|request| request.url.path() != "/elsewhere")
    );
}

//! The outside of the connection: what the two services are asked and what is
//! kept of it. They stand on this computer here: no test asks the real ones.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcsm_core::Error;
use mcsm_core::http::Http;
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::reach::{
    Answer, Checked, Kept, Outside, OwnPort, PortKey, Proto, Reach, ports, split_domain,
};
use mcsm_core::store::Store;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// An address of the public internet, which is nobody's of this project.
const HOME: &str = "93.184.216.34";
const JAVA: &str = "/v2/status/java/93.184.216.34:25565";
const BEDROCK: &str = "/v2/status/bedrock/93.184.216.34:19132";

fn paths(dir: &Path) -> Paths {
    Paths::with_roots(&dir.join("home"), &dir.join("local"))
}

/// Both services on this computer, and what asks them.
async fn services() -> (MockServer, Outside, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    let http = Arc::new(Http::new(&paths(dir.path())).unwrap());
    let outside = Outside::new(http).with_sources(&server.uri(), &server.uri());
    (server, outside, dir)
}

async fn answer_at(server: &MockServer, at: &str, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(answer)
        .mount(server)
        .await;
}

async fn asked(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.unwrap()
}

fn millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

/// What mcstatus.io answers, taken from its real answers: looked up `ago`.
fn status(online: bool, port: u16, ago: Duration) -> Value {
    let looked = millis(SystemTime::now() - ago);
    json!({
        "online": online,
        "host": HOME,
        "port": port,
        "ip_address": HOME,
        "eula_blocked": false,
        "retrieved_at": looked,
        "expires_at": looked + 60_000,
        "srv_record": null,
    })
}

/// An answer the site has just looked up itself.
fn fresh(online: bool, port: u16) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(status(online, port, Duration::ZERO))
        .insert_header("X-Cache-Hit", "false")
        .insert_header("X-Cache-Time-Remaining", "60")
}

/// One the site has had for `ago`.
fn cached(online: bool, port: u16, ago: u64) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(status(online, port, seconds(ago)))
        .insert_header("X-Cache-Hit", "true")
        .insert_header("X-Cache-Time-Remaining", (60 - ago).to_string().as_str())
}

/// Whether `at` is between the two, give or take the milliseconds that are cut.
fn between(at: SystemTime, from: SystemTime, to: SystemTime) -> bool {
    at + Duration::from_millis(2) >= from && at <= to + Duration::from_millis(2)
}

#[tokio::test]
async fn the_address_is_the_one_line_that_ipify_answers() {
    let (server, outside, _dir) = services().await;
    answer_at(
        &server,
        "/",
        ResponseTemplate::new(200).set_body_string(HOME),
    )
    .await;
    assert_eq!(
        outside.address().await.unwrap(),
        Ipv4Addr::new(93, 184, 216, 34)
    );

    let asked = asked(&server).await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].url.query(), None);
    assert!(asked[0].body.is_empty());
    let name = asked[0]
        .headers
        .get("user-agent")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(
        name,
        format!("mc-server-manager/{}", env!("CARGO_PKG_VERSION"))
    );
}

#[tokio::test]
async fn an_answer_that_is_no_public_ipv4_address_is_refused_and_not_repeated() {
    for answer in [
        "192.168.0.10",
        "10.0.0.1",
        "172.16.5.4",
        "127.0.0.1",
        "169.254.1.1",
        "100.64.0.1",
        "0.0.0.0",
        "255.255.255.255",
        "224.0.0.1",
        "240.0.0.1",
        "192.0.2.1",
        "198.18.0.1",
        "2606:2800:220:1:248:1893:25c8:1946",
        "93.184.216.34x",
        "ip=93.184.216.34",
        "93.184.216.34\n93.184.216.35",
        "<html>93.184.216.34</html>",
        "",
    ] {
        let (server, outside, _dir) = services().await;
        answer_at(
            &server,
            "/",
            ResponseTemplate::new(200).set_body_string(answer),
        )
        .await;
        let error = outside.address().await.expect_err(answer);
        assert!(
            matches!(error, Error::BadAnswer { .. }),
            "{answer}: {error:?}"
        );
        // The test server has its own address in the text.
        let told = format!("{error} {error:?}").replace(&server.uri(), "");
        assert!(answer.is_empty() || !told.contains(answer), "{told}");
    }
}

#[tokio::test]
async fn an_answer_too_long_for_an_address_is_refused() {
    let (server, outside, _dir) = services().await;
    let long = format!("{HOME}{}", " ".repeat(100));
    answer_at(
        &server,
        "/",
        ResponseTemplate::new(200).set_body_string(long),
    )
    .await;
    assert!(matches!(
        outside.address().await,
        Err(Error::BadAnswer { .. })
    ));
}

#[tokio::test]
async fn an_ipify_that_fails_or_is_not_there_gives_an_error() {
    let (server, outside, dir) = services().await;
    answer_at(&server, "/", ResponseTemplate::new(503)).await;
    assert!(matches!(
        outside.address().await,
        Err(Error::HttpStatus(503))
    ));

    let http = Arc::new(Http::new(&paths(dir.path())).unwrap());
    let nowhere = "http://127.0.0.1:1";
    let outside = Outside::new(http).with_sources(nowhere, nowhere);
    assert!(matches!(outside.address().await, Err(Error::Offline)));
    let checked = outside.check(HOME, 25565, Some(19132)).await;
    assert_eq!(checked.java, Answer::Unknown);
    assert_eq!(checked.bedrock, Some(Answer::Unknown));
    assert_eq!(checked.again_in, None);
}

#[tokio::test]
async fn a_check_sends_the_address_and_the_port_and_nothing_else() {
    let (server, outside, _dir) = services().await;
    answer_at(&server, JAVA, fresh(true, 25565)).await;
    let checked = outside.check(HOME, 25565, None).await;
    assert_eq!(checked.java, Answer::Open);
    assert_eq!(checked.bedrock, None);

    let asked = asked(&server).await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].url.path(), JAVA);
    assert_eq!(asked[0].url.query(), Some("query=false"));
    assert!(asked[0].body.is_empty());
    let sent: Vec<&str> = asked[0].headers.keys().map(|name| name.as_str()).collect();
    for name in sent {
        assert!(["accept", "host", "user-agent"].contains(&name), "{name}");
    }
}

#[tokio::test]
async fn a_server_the_site_cannot_reach_is_closed() {
    let (server, outside, _dir) = services().await;
    answer_at(&server, JAVA, fresh(false, 25565)).await;
    assert_eq!(outside.check(HOME, 25565, None).await.java, Answer::Closed);
}

#[tokio::test]
async fn bedrock_is_asked_apart_and_answers_for_itself() {
    let (server, outside, _dir) = services().await;
    answer_at(&server, JAVA, fresh(true, 25565)).await;
    answer_at(&server, BEDROCK, fresh(false, 19132)).await;
    let checked = outside.check(HOME, 25565, Some(19132)).await;
    assert_eq!(checked.java, Answer::Open);
    assert_eq!(checked.bedrock, Some(Answer::Closed));
    assert_eq!(asked(&server).await.len(), 2);
}

#[tokio::test]
async fn only_the_sites_own_word_says_that_a_server_is_not_reachable() {
    let body = |body: Value| ResponseTemplate::new(200).set_body_json(body);
    let mut no_word = status(false, 25565, Duration::ZERO);
    no_word.as_object_mut().unwrap().remove("online");
    let mut a_word = status(false, 25565, Duration::ZERO);
    a_word["online"] = json!("false");
    let mut no_time = status(false, 25565, Duration::ZERO);
    no_time.as_object_mut().unwrap().remove("retrieved_at");
    let mut huge = status(false, 25565, Duration::ZERO);
    huge["motd"] = json!("x".repeat(2 << 20));
    let answers = [
        ResponseTemplate::new(500),
        ResponseTemplate::new(502).set_body_json(status(false, 25565, Duration::ZERO)),
        ResponseTemplate::new(429),
        ResponseTemplate::new(400).set_body_string("Invalid address value"),
        ResponseTemplate::new(404),
        ResponseTemplate::new(200),
        ResponseTemplate::new(200).set_body_string("<html>offline</html>"),
        body(json!({})),
        body(json!(false)),
        body(json!([false])),
        // All that is read, in a list instead of by name.
        body(json!([false, 25565, 1, null])),
        body(no_word),
        body(a_word),
        body(no_time),
        body(huge),
        // Of another port than was asked about.
        body(status(false, 25566, Duration::ZERO)),
    ];
    for (at, answer) in answers.into_iter().enumerate() {
        let (server, outside, _dir) = services().await;
        answer_at(&server, JAVA, answer).await;
        let checked = outside.check(HOME, 25565, None).await;
        assert_eq!(checked.java, Answer::Unknown, "answer {at}");
        assert_eq!(checked.again_in, None, "answer {at}");
    }
}

#[tokio::test]
async fn a_host_that_is_no_address_or_domain_is_not_asked_about() {
    let (server, outside, _dir) = services().await;
    for host in [
        "",
        "a/b",
        "a?b",
        "a#b",
        "a b",
        "a%2e",
        "example.com:1",
        "a\nb",
        "..",
    ] {
        let checked = outside.check(host, 25565, Some(19132)).await;
        assert_eq!(checked.java, Answer::Unknown, "{host:?}");
        assert_eq!(checked.bedrock, Some(Answer::Unknown), "{host:?}");
    }
    assert!(asked(&server).await.is_empty());
}

#[tokio::test]
async fn a_fresh_answer_is_of_the_moment_it_was_asked() {
    let (server, outside, _dir) = services().await;
    answer_at(&server, JAVA, fresh(true, 25565)).await;
    let from = SystemTime::now();
    let checked = outside.check(HOME, 25565, None).await;
    assert!(between(checked.at, from, SystemTime::now()));
    assert_eq!(checked.again_in, None);
}

#[tokio::test]
async fn a_fresh_answer_is_fresh_also_when_the_clock_of_this_pc_is_ahead() {
    let (server, outside, _dir) = services().await;
    let answer = ResponseTemplate::new(200)
        .set_body_json(status(true, 25565, seconds(600)))
        .insert_header("X-Cache-Hit", "false")
        .insert_header("X-Cache-Time-Remaining", "60");
    answer_at(&server, JAVA, answer).await;
    let from = SystemTime::now();
    let checked = outside.check(HOME, 25565, None).await;
    assert!(between(checked.at, from, SystemTime::now()));
    assert_eq!(checked.again_in, None);
}

#[tokio::test]
async fn an_answer_the_site_had_already_is_of_its_time_and_is_asked_again() {
    let (server, outside, _dir) = services().await;
    answer_at(&server, JAVA, cached(false, 25565, 40)).await;
    let from = SystemTime::now();
    let checked = outside.check(HOME, 25565, None).await;
    assert_eq!(checked.java, Answer::Closed);
    assert!(between(
        checked.at,
        from - seconds(40),
        SystemTime::now() - seconds(40)
    ));
    assert_eq!(checked.again_in, Some(seconds(20)));
}

#[tokio::test]
async fn a_clock_behind_does_not_hide_that_an_answer_was_had_already() {
    let (server, outside, _dir) = services().await;
    let mut body = status(true, 25565, Duration::ZERO);
    body["retrieved_at"] = json!(millis(SystemTime::now() + seconds(600)));
    let answer = ResponseTemplate::new(200)
        .set_body_json(body)
        .insert_header("X-Cache-Hit", "true")
        .insert_header("X-Cache-Time-Remaining", "0");
    answer_at(&server, JAVA, answer).await;
    let checked = outside.check(HOME, 25565, None).await;
    // Never a time that has not been yet.
    assert!(checked.at <= SystemTime::now());
    assert_eq!(checked.again_in, Some(seconds(1)));
}

#[tokio::test]
async fn without_the_word_of_the_cache_the_time_of_the_answer_tells() {
    let (server, outside, _dir) = services().await;
    let looked = SystemTime::now() - seconds(30);
    let mut body = status(true, 25565, seconds(30));
    body["retrieved_at"] = json!(millis(looked));
    body["expires_at"] = json!(millis(looked) + 60_000);
    answer_at(
        &server,
        JAVA,
        ResponseTemplate::new(200).set_body_json(body),
    )
    .await;
    let checked = outside.check(HOME, 25565, None).await;
    assert!(between(checked.at, looked, looked));
    let again = checked.again_in.unwrap();
    assert!(again > seconds(25) && again <= seconds(30), "{again:?}");
}

#[tokio::test]
async fn what_a_cache_on_the_way_passes_on_was_had_already() {
    let (server, outside, _dir) = services().await;
    // The site's own word is of when it gave the answer to that cache.
    let answer = ResponseTemplate::new(200)
        .set_body_json(status(true, 25565, seconds(10)))
        .insert_header("X-Cache-Hit", "false")
        .insert_header("X-Cache-Time-Remaining", "60")
        .insert_header("Age", "10");
    answer_at(&server, JAVA, answer).await;
    let checked = outside.check(HOME, 25565, None).await;
    assert!(checked.at <= SystemTime::now() - seconds(10));
    assert_eq!(checked.again_in, Some(seconds(50)));
}

#[tokio::test]
async fn an_answer_never_asks_to_wait_longer_than_the_site_keeps_it() {
    let (server, outside, _dir) = services().await;
    let answer = cached(true, 25565, 5).insert_header("X-Cache-Time-Remaining", "86400");
    answer_at(&server, JAVA, answer).await;
    let checked = outside.check(HOME, 25565, None).await;
    assert_eq!(checked.again_in, Some(seconds(60)));
}

#[tokio::test]
async fn of_two_answers_the_older_time_and_the_longer_wait_count() {
    let (server, outside, _dir) = services().await;
    answer_at(&server, JAVA, cached(true, 25565, 45)).await;
    answer_at(&server, BEDROCK, cached(true, 19132, 10)).await;
    let checked = outside.check(HOME, 25565, Some(19132)).await;
    assert!(checked.at <= SystemTime::now() - seconds(45));
    assert_eq!(checked.again_in, Some(seconds(50)));
}

#[tokio::test]
async fn where_a_domain_points_is_told_by_its_ipv4_addresses() {
    let (server, outside, _dir) = services().await;
    let here = Ipv4Addr::LOCALHOST;
    assert_eq!(outside.points_to("127.0.0.1").await, Some(vec![here]));
    // Also ::1, which is left out.
    assert_eq!(outside.points_to("localhost").await, Some(vec![here]));
    assert_eq!(outside.points_to("a b").await, None);
    assert_eq!(outside.points_to("").await, None);
    assert!(asked(&server).await.is_empty());
}

#[test]
fn a_domain_is_letters_digits_dashes_and_dots_with_or_without_a_port() {
    let split = |text| split_domain(text);
    let of = |host: &str, port| Some((host.to_string(), port));
    assert_eq!(split("play.example.com"), of("play.example.com", None));
    assert_eq!(split("  my-home.ddns.net \n"), of("my-home.ddns.net", None));
    assert_eq!(split("example.com:25570"), of("example.com", Some(25570)));
    assert_eq!(split("93.184.216.34:1"), of(HOME, Some(1)));
    let longest = format!("{}.com", "a".repeat(249));
    assert_eq!(split(&longest), of(&longest, None));
    for refused in [
        "",
        " ",
        ":25565",
        "example.com:",
        "example.com:0",
        "example.com:65536",
        "example.com:+1",
        "example.com:1:2",
        "http://example.com",
        "example.com/path",
        "user@example.com",
        "under_score.com",
        "한글.com",
        "a b.com",
        "a\nb.com",
        ".example.com",
        "example..com",
        "...",
        "-",
        &format!("a{longest}"),
    ] {
        assert_eq!(split(refused), None, "{refused:?}");
    }
}

/// Everything that is kept, with a time of whole seconds, as it is written.
fn everything() -> Kept {
    Kept {
        domain: Some("play.example.com".to_string()),
        domain_port: Some(25570),
        extra: vec![OwnPort {
            name: "지도".to_string(),
            number: 8100,
            proto: Proto::Tcp,
        }],
        closed: vec![PortKey {
            number: 24454,
            proto: Proto::Udp,
        }],
        opened: vec![PortKey {
            number: 8123,
            proto: Proto::Tcp,
        }],
        last: Some(Checked {
            at: UNIX_EPOCH + seconds(1_798_000_000),
            java: Answer::Open,
            bedrock: Some(Answer::Closed),
            again_in: None,
        }),
        outside: Some(Ipv4Addr::new(93, 184, 216, 34)),
        inside: Some(Ipv4Addr::new(192, 168, 0, 10)),
        fails: 2,
    }
}

fn record(paths: &Paths, id: &str) -> PathBuf {
    paths.state.join("connection").join(format!("{id}.json"))
}

fn aside(paths: &Paths, id: &str) -> PathBuf {
    paths
        .state
        .join("connection")
        .join(format!("{id}.json.broken"))
}

fn kept() -> (Arc<Reach>, Paths, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    (Reach::open(&paths), paths, dir)
}

#[test]
fn what_is_changed_is_there_when_the_app_is_opened_again() {
    let (reach, paths, _dir) = kept();
    assert_eq!(reach.get("a"), Kept::default());
    let changed = reach.change("a", |kept| *kept = everything()).unwrap();
    assert_eq!(changed, everything());
    assert!(record(&paths, "a").is_file());
    let again = Reach::open(&paths);
    assert_eq!(again.get("a"), everything());
    assert_eq!(again.get("b"), Kept::default());
}

#[test]
fn a_web_map_that_was_opened_stays_opened() {
    let (reach, paths, dir) = kept();
    let server = dir.path().join("server");
    std::fs::create_dir_all(server.join("plugins/BlueMap")).unwrap();
    std::fs::write(
        server.join("plugins/BlueMap/webserver.conf"),
        "port: 8100\n",
    )
    .unwrap();
    let map = |kept: &Kept| ports(&server, kept)[1].open;
    assert!(!map(&reach.get("a")));
    let bluemap = PortKey {
        number: 8100,
        proto: Proto::Tcp,
    };
    reach.change("a", |kept| kept.opened.push(bluemap)).unwrap();
    assert!(map(&Reach::open(&paths).get("a")));
}

#[test]
fn how_long_to_wait_before_asking_again_is_not_kept() {
    let (reach, paths, _dir) = kept();
    let mut told = everything();
    told.last.as_mut().unwrap().again_in = Some(seconds(20));
    let changed = reach.change("a", |kept| *kept = told.clone()).unwrap();
    assert_eq!(changed, told);
    assert_eq!(Reach::open(&paths).get("a"), everything());
}

#[test]
fn a_change_that_changes_nothing_writes_nothing() {
    let (reach, paths, _dir) = kept();
    assert_eq!(reach.change("a", |_| {}).unwrap(), Kept::default());
    assert!(!record(&paths, "a").exists());
}

#[test]
fn a_record_that_cannot_be_read_is_put_aside_and_begun_anew() {
    let broken = [
        "{",
        "[]",
        r#"{"outside":"somewhere"}"#,
        r#"{"extra":[{"name":"a","number":70000,"proto":"tcp"}]}"#,
        &" ".repeat(2 << 20),
    ];
    for bytes in broken {
        let (reach, paths, _dir) = kept();
        let file = record(&paths, "a");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(reach.get("a"), Kept::default());
        assert!(!file.exists());
        assert_eq!(std::fs::read_to_string(aside(&paths, "a")).unwrap(), bytes);
        reach.change("a", |kept| kept.fails = 1).unwrap();
        assert_eq!(reach.get("a").fails, 1);
    }
}

#[test]
fn a_change_puts_a_broken_record_aside_before_it_writes() {
    let (reach, paths, _dir) = kept();
    let file = record(&paths, "a");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{").unwrap();
    reach.change("a", |kept| kept.fails = 1).unwrap();
    assert_eq!(std::fs::read_to_string(aside(&paths, "a")).unwrap(), "{");
    assert_eq!(reach.get("a").fails, 1);
}

#[test]
fn what_stands_in_the_way_of_reading_is_not_written_over() {
    let (reach, paths, _dir) = kept();
    // A folder in the place of the file: it cannot be read, and it is not broken.
    let file = record(&paths, "a");
    std::fs::create_dir_all(&file).unwrap();
    assert_eq!(reach.get("a"), Kept::default());
    assert!(matches!(
        reach.change("a", |kept| kept.fails = 1),
        Err(Error::Io { .. })
    ));
    assert!(file.is_dir());
    assert!(!aside(&paths, "a").exists());
}

#[test]
fn an_id_that_is_no_file_name_touches_nothing() {
    let (reach, paths, _dir) = kept();
    for id in ["", "..", r"..\a", "a/b", "nul"] {
        assert_eq!(reach.get(id), Kept::default());
        assert!(matches!(
            reach.change(id, |kept| kept.fails = 1),
            Err(Error::BadName(_))
        ));
        assert!(matches!(reach.forget(id), Err(Error::BadName(_))));
    }
    assert!(!paths.state.join("connection").exists());
}

#[test]
fn the_debug_text_of_what_is_kept_names_no_address_and_no_domain() {
    let told = format!("{:?}", everything());
    for private in [
        "93.184", "93, 184", "192.168", "192, 168", "example", "지도",
    ] {
        assert!(!told.contains(private), "{told}");
    }
}

#[test]
fn forgetting_takes_the_record_and_what_was_put_aside() {
    let (reach, paths, _dir) = kept();
    reach.forget("a").unwrap();
    reach.change("a", |kept| *kept = everything()).unwrap();
    reach.change("b", |kept| kept.fails = 1).unwrap();
    std::fs::write(aside(&paths, "a"), "what was").unwrap();
    reach.forget("a").unwrap();
    assert!(!record(&paths, "a").exists());
    assert!(!aside(&paths, "a").exists());
    assert_eq!(reach.get("b").fails, 1);
}

fn config(id: &str) -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: id.to_string(),
        name: format!("서버 {id}"),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".to_string(),
        build: "7".to_string(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 2048,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: false,
    }
}

#[test]
fn a_server_that_is_removed_from_the_list_takes_its_record_along() {
    let (reach, paths, _dir) = kept();
    let store = Store::open(&paths).unwrap();
    for id in ["a", "b", "c"] {
        store.add(&paths.servers.join(id), &config(id)).unwrap();
        reach.change(id, |kept| *kept = everything()).unwrap();
    }
    store.forget("a").unwrap();
    assert!(!record(&paths, "a").exists());
    // Gone already, so that nothing goes to the Recycle Bin.
    std::fs::remove_dir_all(paths.servers.join("b")).unwrap();
    store.trash("b").unwrap();
    assert!(!record(&paths, "b").exists());
    assert_eq!(reach.get("c"), everything());
}

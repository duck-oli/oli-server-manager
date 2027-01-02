//! The outside of the connection: what the two services are asked and what is
//! kept of it. They stand on this computer here: no test asks the real ones.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcsm_core::Error;
use mcsm_core::http::Http;
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::reach::{
    Answer, Astray, Checked, Found, Kept, Lookout, News, Outside, OwnPort, PortKey, Proto, Reach,
    ServerSays, Started, ports, split_domain,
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
        // Of this PC or of the home.
        "192.168.0.10",
        "127.0.0.1",
        "10.1",
        "100.64.0.1",
        "my-pc",
        "localhost",
        "play.example.com.",
        "-a.example.com",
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
async fn a_domain_of_the_user_is_asked_about() {
    let (server, outside, _dir) = services().await;
    let at = "/v2/status/java/Play.example.com:25565";
    answer_at(&server, at, fresh(true, 25565)).await;
    let checked = outside.check("Play.example.com", 25565, None).await;
    assert_eq!(checked.java, Answer::Open);
}

#[tokio::test]
async fn port_zero_is_not_asked_about() {
    let (server, outside, _dir) = services().await;
    let checked = outside.check(HOME, 0, Some(0)).await;
    assert_eq!(checked.java, Answer::Unknown);
    assert_eq!(checked.bedrock, Some(Answer::Unknown));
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

/// An answer of a site whose clock is `ahead` of this PC's by so many seconds,
/// behind it if below zero: looked up `ago` and kept `lifetime`.
fn skewed(ahead: i64, ago: u64, lifetime: u64) -> Value {
    let offset = Duration::from_secs(ahead.unsigned_abs());
    let now = SystemTime::now();
    let there = if ahead < 0 {
        now - offset
    } else {
        now + offset
    };
    let looked = millis(there - seconds(ago));
    let mut body = status(true, 25565, Duration::ZERO);
    body["retrieved_at"] = json!(looked);
    body["expires_at"] = json!(looked + lifetime * 1000);
    body
}

/// What a check finds in this answer, and when it was pressed: between the two
/// times.
async fn checked_of(answer: ResponseTemplate) -> (Checked, SystemTime, SystemTime) {
    let (server, outside, _dir) = services().await;
    answer_at(&server, JAVA, answer).await;
    let from = SystemTime::now();
    let checked = outside.check(HOME, 25565, None).await;
    (checked, from, SystemTime::now())
}

/// Whether `at` is this long before the press.
fn was_before(found: &(Checked, SystemTime, SystemTime), ago: u64) -> bool {
    let (checked, from, to) = found;
    between(checked.at, *from - seconds(ago), *to - seconds(ago))
}

/// `was_before` for a time taken from the answer's own, which was written
/// down a moment before the press.
fn was_stamped(found: &(Checked, SystemTime, SystemTime), ago: u64) -> bool {
    let (checked, from, to) = found;
    between(checked.at, *from - seconds(ago + 2), *to - seconds(ago))
}

#[tokio::test]
async fn a_wrong_clock_of_this_pc_changes_neither_the_age_nor_the_wait() {
    for ahead in [-600, 0, 600] {
        let answer = ResponseTemplate::new(200)
            .set_body_json(skewed(ahead, 40, 60))
            .insert_header("X-Cache-Hit", "true")
            .insert_header("X-Cache-Time-Remaining", "20");
        let found = checked_of(answer).await;
        assert!(was_before(&found, 40), "{ahead}: {:?}", found.0);
        assert_eq!(found.0.again_in, Some(seconds(20)), "{ahead}");
    }
}

#[tokio::test]
async fn an_answer_is_as_old_as_its_lifetime_is_used_up() {
    for (lifetime, age) in [(30, 10), (3600, 40)] {
        let answer = ResponseTemplate::new(200)
            .set_body_json(skewed(0, age, lifetime))
            .insert_header("X-Cache-Hit", "true")
            .insert_header("X-Cache-Time-Remaining", "20");
        let found = checked_of(answer).await;
        assert!(was_before(&found, age), "{lifetime}: {:?}", found.0);
        assert_eq!(found.0.again_in, Some(seconds(20)), "{lifetime}");
    }
}

#[tokio::test]
async fn without_the_time_left_the_age_is_held_to_what_it_can_be() {
    let answer = |ahead, age: Option<&str>| {
        let answer = ResponseTemplate::new(200)
            .set_body_json(skewed(ahead, 30, 60))
            .insert_header("X-Cache-Hit", "true");
        match age {
            Some(age) => answer.insert_header("Age", age),
            None => answer,
        }
    };
    // As the time of the answer says.
    let found = checked_of(answer(0, None)).await;
    assert!(was_stamped(&found, 30), "{:?}", found.0);
    assert_eq!(found.0.again_in, Some(seconds(60)));
    // Never older than the site keeps an answer.
    let found = checked_of(answer(-600, None)).await;
    assert!(was_before(&found, 60), "{:?}", found.0);
    assert_eq!(found.0.again_in, Some(seconds(60)));
    // Never newer than a cache on the way says.
    let found = checked_of(answer(600, Some("10"))).await;
    assert!(was_before(&found, 10), "{:?}", found.0);
    assert_eq!(found.0.again_in, Some(seconds(50)));
}

#[tokio::test]
async fn numbers_too_large_to_count_with_do_no_harm() {
    let most = u64::MAX.to_string();
    let mut body = status(true, 25565, Duration::ZERO);
    body["retrieved_at"] = json!(u64::MAX);
    // What the cache says still counts.
    let answer = ResponseTemplate::new(200)
        .set_body_json(&body)
        .insert_header("X-Cache-Hit", "true")
        .insert_header("X-Cache-Time-Remaining", "20");
    let found = checked_of(answer).await;
    assert!(was_before(&found, 40), "{:?}", found.0);
    assert_eq!(found.0.again_in, Some(seconds(20)));

    body["expires_at"] = json!(u64::MAX);
    let answer = ResponseTemplate::new(200)
        .set_body_json(body)
        .insert_header("X-Cache-Time-Remaining", most.as_str())
        .insert_header("Age", most.as_str());
    let found = checked_of(answer).await;
    assert!(found.0.at <= found.2);
    assert!(found.0.again_in.unwrap() <= seconds(60));
}

#[tokio::test]
async fn without_the_word_of_the_cache_the_time_of_the_answer_tells() {
    let found = checked_of(ResponseTemplate::new(200).set_body_json(skewed(0, 30, 60))).await;
    assert!(was_stamped(&found, 30), "{:?}", found.0);
    // How long is left is not told, and the clock of this PC does not tell it.
    assert_eq!(found.0.again_in, Some(seconds(60)));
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
async fn an_answer_that_takes_too_long_is_none() {
    let (server, outside, _dir) = services().await;
    let outside = outside.with_limit(Duration::from_millis(200));
    let slow = fresh(true, 25565).set_delay(seconds(5));
    answer_at(&server, JAVA, slow).await;
    let slow = ResponseTemplate::new(200).set_body_string(HOME);
    answer_at(&server, "/", slow.set_delay(seconds(5))).await;
    let from = SystemTime::now();
    assert_eq!(outside.check(HOME, 25565, None).await.java, Answer::Unknown);
    assert!(matches!(outside.address().await, Err(Error::Offline)));
    assert!(from.elapsed().unwrap() < seconds(4));
}

#[tokio::test]
async fn a_redirect_that_is_not_followed_is_no_answer_and_tells_no_address() {
    let (server, outside, _dir) = services().await;
    // To itself, until it is given up.
    for at in ["/", JAVA] {
        let again = format!("{}{at}", server.uri());
        let answer = ResponseTemplate::new(302).insert_header("Location", again.as_str());
        answer_at(&server, at, answer).await;
    }
    assert_eq!(outside.check(HOME, 25565, None).await.java, Answer::Unknown);
    let error = outside.address().await.unwrap_err();
    assert!(!format!("{error} {error:?}").contains(HOME), "{error}");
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
    let of = |host: &str, port| Some((host.to_string(), port));
    assert_eq!(
        split_domain("play.example.com"),
        of("play.example.com", None)
    );
    assert_eq!(
        split_domain("  my-home.ddns.net "),
        of("my-home.ddns.net", None)
    );
    assert_eq!(
        split_domain("example.com:25570"),
        of("example.com", Some(25570))
    );
    // As a dashboard of DNS writes it.
    assert_eq!(
        split_domain("Play.Example.COM."),
        of("play.example.com", None)
    );
    assert_eq!(split_domain("example.com.:1"), of("example.com", Some(1)));
    assert_eq!(
        split_domain("xn--bj0bj06e.xn--3e0b707e"),
        of("xn--bj0bj06e.xn--3e0b707e", None)
    );
    let long = |last: usize| {
        let label = |letter: &str| letter.repeat(63);
        let last = "d".repeat(last);
        format!("{}.{}.{}.{last}.com", label("a"), label("b"), label("c"))
    };
    assert_eq!(long(57).len(), 253);
    assert_eq!(split_domain(&long(57)), of(&long(57), None));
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
        "example.com..",
        "...",
        "-",
        "-a.com",
        "a-.com",
        &format!("{}.com", "a".repeat(64)),
        &long(58),
        // Not a name of the internet.
        "localhost",
        "my-pc",
        "my-pc.",
        "192.168.0.10",
        "127.0.0.1:25565",
        "93.184.216.34",
        "10.1",
        // A blank is taken off, a control character is not.
        "example.com\n",
        "\texample.com",
        "example.com\r",
    ] {
        assert_eq!(split_domain(refused), None, "{refused:?}");
    }
}

/// Everything that is kept, with a time of whole seconds, as it is written.
fn everything() -> Kept {
    let mut kept = Kept::default();
    kept.domain = Some("play.example.com".to_string());
    kept.domain_port = Some(25570);
    kept.extra = vec![OwnPort {
        name: "지도".to_string(),
        number: 8100,
        proto: Proto::Tcp,
    }];
    let port = |number, proto| PortKey { number, proto };
    kept.set_open(port(24454, Proto::Udp), false);
    kept.set_open(port(8123, Proto::Tcp), true);
    kept.last = Some(Checked {
        at: UNIX_EPOCH + seconds(1_798_000_000),
        java: Answer::Open,
        bedrock: Some(Answer::Closed),
        again_in: None,
    });
    kept.outside = Some(Ipv4Addr::new(93, 184, 216, 34));
    kept.inside = Some(Ipv4Addr::new(192, 168, 0, 10));
    kept.fails = 2;
    kept
}

#[test]
fn a_port_is_in_one_of_the_two_lists_at_most() {
    let port = PortKey {
        number: 8100,
        proto: Proto::Tcp,
    };
    let mut kept = Kept::default();
    for _ in 0..2 {
        kept.set_open(port, false);
        assert_eq!((kept.closed(), kept.opened()), (&[port][..], &[][..]));
    }
    for _ in 0..2 {
        kept.set_open(port, true);
        assert_eq!((kept.closed(), kept.opened()), (&[][..], &[port][..]));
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

/// The records, and a list with the servers `a` and `b` in it.
fn kept() -> (Arc<Reach>, Store, Paths, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let store = Store::open(&paths).unwrap();
    for id in ["a", "b"] {
        store.add(&paths.servers.join(id), &config(id)).unwrap();
    }
    (Reach::open(&paths), store, paths, dir)
}

#[test]
fn what_is_changed_is_there_when_the_app_is_opened_again() {
    let (reach, store, paths, _dir) = kept();
    assert_eq!(reach.get("a"), Kept::default());
    let changed = reach
        .change(&store, "a", |kept| *kept = everything())
        .unwrap();
    assert_eq!(changed, everything());
    assert!(record(&paths, "a").is_file());
    let again = Reach::open(&paths);
    assert_eq!(again.get("a"), everything());
    assert_eq!(again.get("b"), Kept::default());
}

#[test]
fn a_web_map_that_was_opened_stays_opened() {
    let (reach, store, paths, dir) = kept();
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
    reach
        .change(&store, "a", |kept| kept.set_open(bluemap, true))
        .unwrap();
    assert!(map(&Reach::open(&paths).get("a")));
}

#[test]
fn how_long_to_wait_before_asking_again_is_not_kept() {
    let (reach, store, paths, _dir) = kept();
    let mut told = everything();
    told.last.as_mut().unwrap().again_in = Some(seconds(20));
    let changed = reach
        .change(&store, "a", |kept| *kept = told.clone())
        .unwrap();
    assert_eq!(changed, told);
    assert_eq!(Reach::open(&paths).get("a"), everything());
}

#[test]
fn a_change_that_changes_nothing_writes_nothing() {
    let (reach, store, paths, _dir) = kept();
    assert_eq!(reach.change(&store, "a", |_| {}).unwrap(), Kept::default());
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
        let (reach, store, paths, _dir) = kept();
        let file = record(&paths, "a");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(reach.get("a"), Kept::default());
        assert!(!file.exists());
        assert_eq!(std::fs::read_to_string(aside(&paths, "a")).unwrap(), bytes);
        reach.change(&store, "a", |kept| kept.fails = 1).unwrap();
        assert_eq!(reach.get("a").fails, 1);
    }
}

#[test]
fn a_change_puts_a_broken_record_aside_before_it_writes() {
    let (reach, store, paths, _dir) = kept();
    let file = record(&paths, "a");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{").unwrap();
    reach.change(&store, "a", |kept| kept.fails = 1).unwrap();
    assert_eq!(std::fs::read_to_string(aside(&paths, "a")).unwrap(), "{");
    assert_eq!(reach.get("a").fails, 1);
}

#[test]
fn what_stands_in_the_way_of_reading_is_not_written_over() {
    let (reach, store, paths, _dir) = kept();
    // A folder in the place of the file: it cannot be read, and it is not broken.
    let file = record(&paths, "a");
    std::fs::create_dir_all(&file).unwrap();
    assert_eq!(reach.get("a"), Kept::default());
    assert!(matches!(
        reach.change(&store, "a", |kept| kept.fails = 1),
        Err(Error::Io { .. })
    ));
    assert!(file.is_dir());
    assert!(!aside(&paths, "a").exists());
}

#[test]
fn an_id_that_is_no_file_name_touches_nothing() {
    let (reach, store, paths, _dir) = kept();
    for id in ["", "..", r"..\a", "a/b", "nul"] {
        assert_eq!(reach.get(id), Kept::default());
        assert!(matches!(
            reach.change(&store, id, |kept| kept.fails = 1),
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
    let (reach, store, paths, _dir) = kept();
    reach.forget("a").unwrap();
    reach
        .change(&store, "a", |kept| *kept = everything())
        .unwrap();
    reach.change(&store, "b", |kept| kept.fails = 1).unwrap();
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
    let (reach, store, paths, _dir) = kept();
    store.add(&paths.servers.join("c"), &config("c")).unwrap();
    for id in ["a", "b", "c"] {
        reach
            .change(&store, id, |kept| *kept = everything())
            .unwrap();
    }
    store.forget("a").unwrap();
    assert!(!record(&paths, "a").exists());
    // Gone already, so that nothing goes to the Recycle Bin.
    std::fs::remove_dir_all(paths.servers.join("b")).unwrap();
    store.trash("b").unwrap();
    assert!(!record(&paths, "b").exists());
    assert_eq!(reach.get("c"), everything());
}

#[test]
fn a_change_that_ends_after_the_server_left_the_list_writes_nothing() {
    let (reach, store, paths, _dir) = kept();
    store.forget("a").unwrap();
    for change in [|kept: &mut Kept| *kept = everything(), |_: &mut Kept| {}] {
        let done = reach.change(&store, "a", change);
        assert!(matches!(done, Err(Error::UnknownServer(_))), "{done:?}");
    }
    assert!(!record(&paths, "a").exists());
}

#[test]
fn a_server_that_leaves_while_its_record_is_changed_leaves_none() {
    let (reach, store, paths, _dir) = kept();
    reach.change(&store, "a", |kept| kept.fails = 1).unwrap();
    let done = reach.change(&store, "a", |kept| {
        store.forget("a").unwrap();
        *kept = everything();
    });
    assert!(matches!(done, Err(Error::UnknownServer(_))), "{done:?}");
    assert!(!record(&paths, "a").exists());
}

#[test]
fn two_changes_at_once_are_both_kept() {
    let (reach, store, _paths, _dir) = kept();
    let port = |number| PortKey {
        number,
        proto: Proto::Tcp,
    };
    let (inside, entered) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        threads.spawn(|| {
            reach
                .change(&store, "a", |kept| {
                    inside.send(()).unwrap();
                    // Long enough for the other to get ahead, if it could.
                    std::thread::sleep(Duration::from_millis(200));
                    kept.set_open(port(1), false);
                })
                .unwrap();
        });
        entered.recv().unwrap();
        reach
            .change(&store, "a", |kept| kept.set_open(port(2), false))
            .unwrap();
    });
    assert_eq!(reach.get("a").closed(), [port(1), port(2)]);
}

#[test]
fn what_a_newer_version_added_is_left_out_and_the_rest_is_kept() {
    let (reach, _store, paths, _dir) = kept();
    let file = record(&paths, "a");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let written = json!({
        "domain": "play.example.com",
        "extra": [
            {"name": "new", "number": 1, "proto": "sctp"},
            {"name": "old", "number": 2, "proto": "tcp"},
        ],
        "closed": [{"number": 3, "proto": "quic"}, {"number": 4, "proto": "udp"}],
        "opened": [{"number": 5, "proto": "sctp"}],
        "last": {"at": 1_798_000_000, "java": "partly", "bedrock": "closed"},
        "fails": 2,
        "something_new": true,
    });
    std::fs::write(&file, written.to_string()).unwrap();
    let kept = reach.get("a");
    assert!(file.is_file());
    assert_eq!(kept.domain.as_deref(), Some("play.example.com"));
    assert_eq!(kept.extra.len(), 1);
    assert_eq!(kept.extra[0].name, "old");
    let four = PortKey {
        number: 4,
        proto: Proto::Udp,
    };
    assert_eq!(kept.closed(), [four]);
    assert!(kept.opened().is_empty());
    let last = kept.last.unwrap();
    assert_eq!(last.java, Answer::Unknown);
    assert_eq!(last.bedrock, Some(Answer::Closed));
    assert_eq!(kept.fails, 2);
}

// What one press of the page comes to

/// A home whose address is `HOME`, and the server `port` of it as asked.
fn found(java: Answer, port: u16) -> Found {
    Found {
        at_home: Some(HOME.parse().unwrap()),
        port,
        checked: Checked {
            at: UNIX_EPOCH + seconds(1_798_000_000),
            java,
            bedrock: None,
            again_in: None,
        },
        astray: None,
        domain: None,
        shut_here: false,
        repeat: false,
    }
}

const INSIDE: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 10);

#[test]
fn a_check_that_found_the_server_open_keeps_the_address_and_that_of_the_home() {
    let mut kept = Kept::default();
    kept.moved = Some(UNIX_EPOCH);
    kept.fails = 2;
    kept.note(&found(Answer::Open, 25565), Some(INSIDE));
    assert_eq!(kept.outside, Some(HOME.parse().unwrap()));
    assert_eq!(kept.inside, Some(INSIDE));
    assert_eq!(kept.last.as_ref().unwrap().java, Answer::Open);
    assert_eq!(kept.fails, 0);
    assert_eq!(kept.moved, None);
    assert_eq!(kept.confirmed(25565, None).as_deref(), Some(HOME));
}

#[test]
fn only_checks_that_say_not_reachable_are_counted_and_only_open_ends_the_count() {
    let mut kept = Kept::default();
    for (java, fails) in [
        (Answer::Closed, 1),
        (Answer::Closed, 2),
        // What could not be found out says nothing either way.
        (Answer::Unknown, 2),
        (Answer::Closed, 3),
        (Answer::Open, 0),
    ] {
        kept.note(&found(java, 25565), Some(INSIDE));
        assert_eq!(kept.fails, fails, "{java:?}");
    }
}

#[test]
fn the_address_at_home_is_only_taken_where_friends_could_connect() {
    let mut kept = Kept::default();
    kept.note(&found(Answer::Closed, 25565), Some(INSIDE));
    assert_eq!(kept.inside, None);
    assert_eq!(kept.confirmed(25565, None), None);
    // Nor is what was known lost when a later check cannot tell this PC's.
    kept.note(&found(Answer::Open, 25565), Some(INSIDE));
    kept.note(&found(Answer::Open, 25565), None);
    assert_eq!(kept.inside, Some(INSIDE));
}

#[test]
fn a_check_that_could_not_learn_the_address_keeps_the_one_known() {
    let mut kept = Kept::default();
    kept.note(&found(Answer::Open, 25565), None);
    let mut lost = found(Answer::Unknown, 25565);
    lost.at_home = None;
    kept.note(&lost, None);
    assert_eq!(kept.outside, Some(HOME.parse().unwrap()));
}

#[test]
fn an_address_has_its_port_only_where_it_is_not_that_of_the_game() {
    let mut kept = Kept::default();
    assert_eq!(kept.address(25565), None);
    kept.outside = Some(HOME.parse().unwrap());
    assert_eq!(kept.address(25565).as_deref(), Some(HOME));
    assert_eq!(kept.address(25570), Some(format!("{HOME}:25570")));
}

#[test]
fn a_domain_stands_for_the_address_with_the_port_written_with_it() {
    let mut kept = Kept::default();
    kept.outside = Some(HOME.parse().unwrap());
    kept.set_domain(Some(("play.example.com".to_string(), None)));
    assert_eq!(kept.address(25565).as_deref(), Some("play.example.com"));
    assert_eq!(
        kept.address(25570).as_deref(),
        Some("play.example.com:25570")
    );
    kept.set_domain(Some(("play.example.com".to_string(), Some(30000))));
    assert_eq!(
        kept.address(25565).as_deref(),
        Some("play.example.com:30000")
    );
    assert_eq!(kept.asked_port(25565), 30000);
    kept.set_domain(None);
    assert_eq!(kept.address(25565).as_deref(), Some(HOME));
}

#[test]
fn another_address_to_give_has_not_been_looked_at_yet() {
    let mut kept = Kept::default();
    kept.note(&found(Answer::Closed, 25565), None);
    kept.astray = Some(Astray::Elsewhere);
    kept.moved = Some(UNIX_EPOCH);
    for domain in [Some(("play.example.com".to_string(), None)), None] {
        kept.set_domain(domain);
        assert_eq!((kept.last.clone(), kept.fails), (None, 0));
        assert_eq!((kept.astray, kept.moved), (None, None));
        kept.note(&found(Answer::Closed, 25565), None);
        kept.astray = Some(Astray::Elsewhere);
        kept.moved = Some(UNIX_EPOCH);
    }
}

#[test]
fn what_was_found_of_another_port_is_not_shown() {
    let mut kept = Kept::default();
    kept.note(&found(Answer::Open, 25565), None);
    assert!(kept.checked(25565).is_some());
    assert!(kept.checked(25570).is_none());
    assert_eq!(kept.confirmed(25570, None), None);
}

#[test]
fn a_pc_with_another_address_at_home_has_no_confirmed_address() {
    let mut kept = Kept::default();
    kept.note(&found(Answer::Open, 25565), Some(INSIDE));
    let other = Ipv4Addr::new(192, 168, 0, 77);
    assert_eq!(kept.confirmed(25565, Some(INSIDE)).as_deref(), Some(HOME));
    assert_eq!(kept.confirmed(25565, Some(other)), None);
    // Without a network there is nothing to compare.
    assert_eq!(kept.confirmed(25565, None).as_deref(), Some(HOME));
}

/// A "no" that the firewall or the domain is reason enough for.
fn blamed(shut_here: bool, astray: Option<Astray>) -> Found {
    let mut found = found(Answer::Closed, 25565);
    found.shut_here = shut_here;
    found.astray = astray;
    found
}

#[test]
fn a_no_that_something_else_explains_is_not_counted_against_the_router() {
    let mut kept = Kept::default();
    for unsaid in [
        blamed(true, None),
        blamed(false, Some(Astray::Elsewhere)),
        blamed(false, Some(Astray::Unfound)),
    ] {
        kept.note(&unsaid, None);
        assert_eq!(kept.fails, 0, "{unsaid:?}");
    }
    kept.note(&blamed(true, None), None);
    assert!(kept.shut_here);
    kept.note(&found(Answer::Closed, 25565), None);
    assert!(!kept.shut_here);
    assert_eq!(kept.fails, 1);
}

#[test]
fn a_press_and_its_automatic_repeat_count_once() {
    let repeat = |java| {
        let mut found = found(java, 25565);
        found.repeat = true;
        found
    };
    let mut kept = Kept::default();
    kept.note(&found(Answer::Closed, 25565), None);
    kept.note(&repeat(Answer::Closed), None);
    assert_eq!(kept.fails, 1);
    // The next press is counted again.
    kept.note(&found(Answer::Closed, 25565), None);
    assert_eq!(kept.fails, 2);

    // A repeat counts where what came first did not.
    for first in [found(Answer::Unknown, 25565), blamed(true, None)] {
        let mut kept = Kept::default();
        kept.note(&first, None);
        kept.note(&repeat(Answer::Closed), None);
        assert_eq!(kept.fails, 1, "{first:?}");
    }
}

/// An answer the site had already, `after` seconds after the one `before`.
fn had_already(java: Answer, before: &Found, after: u64) -> Found {
    let mut found = found(java, 25565);
    found.checked.at = before.checked.at + seconds(after);
    found.checked.again_in = Some(seconds(40));
    found
}

#[test]
fn a_no_the_site_had_already_keeps_what_stood_in_the_way() {
    for first in [blamed(true, None), blamed(false, Some(Astray::Elsewhere))] {
        let mut kept = Kept::default();
        kept.note(&first, None);
        // Seen to since, but the answer may be from before.
        kept.note(&had_already(Answer::Closed, &first, 0), None);
        assert!(kept.explained(), "{first:?}");
        assert_eq!((kept.astray, kept.fails), (first.astray, 0));
        // The repeat decides.
        let mut repeat = found(Answer::Closed, 25565);
        repeat.repeat = true;
        kept.note(&repeat, None);
        assert!(!kept.explained(), "{first:?}");
        assert_eq!(kept.fails, 1);
    }
}

#[test]
fn what_stood_in_the_way_of_an_old_check_is_not_held_against_a_later_answer() {
    let first = blamed(true, None);
    // A fresh answer, and one the site can only have made since.
    let fresh = found(Answer::Closed, 25565);
    let later = had_already(Answer::Closed, &first, 61);
    for answer in [fresh, later] {
        let mut kept = Kept::default();
        kept.note(&first, None);
        kept.note(&answer, None);
        assert!(!kept.explained(), "{answer:?}");
        assert_eq!(kept.fails, 1);
    }
    // An "open" has nothing to explain, but for a port it did not find open.
    let astray = blamed(false, Some(Astray::Elsewhere));
    let mut kept = Kept::default();
    kept.note(&astray, None);
    kept.note(&had_already(Answer::Open, &astray, 0), None);
    assert_eq!(kept.astray, None);
    let mut kept = Kept::default();
    kept.note(&first, None);
    let mut mixed = had_already(Answer::Open, &first, 0);
    mixed.checked.bedrock = Some(Answer::Closed);
    kept.note(&mixed, None);
    assert!(kept.explained());
}

#[test]
fn a_check_that_learned_nothing_leaves_it_said_that_the_address_changed() {
    let mut kept = Kept::default();
    kept.moved = Some(UNIX_EPOCH);
    let mut lost = found(Answer::Unknown, 25565);
    lost.at_home = None;
    kept.note(&lost, None);
    assert!(kept.moved.is_some());
    kept.note(&found(Answer::Unknown, 25565), None);
    assert_eq!(kept.moved, None);
}

#[test]
fn what_was_asked_of_the_domain_before_is_not_kept_of_the_new_one() {
    let mut kept = Kept::default();
    let before = found(Answer::Open, 25565);
    kept.set_domain(Some(("play.example.com".to_string(), None)));
    kept.note(&before, Some(INSIDE));
    assert_eq!(
        (kept.last.clone(), kept.outside, kept.inside),
        (None, None, None)
    );

    let mut of_it = found(Answer::Open, 25565);
    of_it.domain = Some("play.example.com".to_string());
    kept.note(&of_it, Some(INSIDE));
    assert!(kept.last.is_some());
    kept.set_domain(None);
    kept.note(&of_it, Some(INSIDE));
    assert_eq!(kept.last, None);
}

#[test]
fn a_port_is_added_once_and_only_one_that_was_added_can_be_removed() {
    let mut kept = Kept::default();
    let own = |number, proto| OwnPort {
        name: "지도".to_string(),
        number,
        proto,
    };
    assert!(kept.add_port(own(8100, Proto::Tcp)));
    assert!(!kept.add_port(own(8100, Proto::Tcp)));
    assert!(kept.add_port(own(8100, Proto::Udp)));
    let key = PortKey {
        number: 8100,
        proto: Proto::Tcp,
    };
    kept.set_open(key, false);
    kept.remove_port(key);
    assert_eq!(kept.extra, vec![own(8100, Proto::Udp)]);
    assert!(kept.closed().is_empty());
    // The firewall may let it in still, as long as it is not one of them again.
    assert_eq!(kept.taken_out(), [key]);
    assert!(kept.add_port(own(8100, Proto::Tcp)));
    assert!(kept.taken_out().is_empty());
}

#[test]
fn a_domain_points_elsewhere_or_nowhere_or_home() {
    let home: Ipv4Addr = HOME.parse().unwrap();
    let other = Ipv4Addr::new(93, 184, 216, 35);
    assert_eq!(Astray::of(None, home), Some(Astray::Unfound));
    assert_eq!(Astray::of(Some(&[]), home), Some(Astray::Elsewhere));
    assert_eq!(Astray::of(Some(&[other]), home), Some(Astray::Elsewhere));
    assert_eq!(Astray::of(Some(&[other, home]), home), None);
}

#[test]
fn what_a_check_keeps_is_there_when_the_app_is_opened_again() {
    let (reach, store, paths, _dir) = kept();
    let mut astray = found(Answer::Closed, 30000);
    astray.astray = Some(Astray::Unfound);
    reach
        .change(&store, "a", |kept| {
            kept.note(&astray, None);
            kept.moved = Some(UNIX_EPOCH);
        })
        .unwrap();
    let again = Reach::open(&paths).get("a");
    assert_eq!(again.astray, Some(Astray::Unfound));
    assert_eq!(again.asked_port, Some(30000));
    assert!(again.moved.is_some());
}

/// The services on this computer, and a lookup of names that asks nobody.
async fn looking(names: fn(&str) -> Option<Vec<Ipv4Addr>>) -> (MockServer, Outside, TempDir) {
    let (server, outside, dir) = services().await;
    (server, outside.with_names(names), dir)
}

fn no_names(_: &str) -> Option<Vec<Ipv4Addr>> {
    None
}

fn elsewhere(_: &str) -> Option<Vec<Ipv4Addr>> {
    Some(vec![Ipv4Addr::new(93, 184, 216, 35)])
}

async fn home_is(server: &MockServer, address: &str) {
    answer_at(
        server,
        "/",
        ResponseTemplate::new(200).set_body_string(address),
    )
    .await;
}

async fn paths_asked(server: &MockServer) -> Vec<String> {
    let requests = asked(server).await;
    requests
        .iter()
        .map(|at| at.url.path().to_string())
        .collect()
}

#[tokio::test]
async fn the_address_is_learned_first_and_then_the_site_is_asked_about_it() {
    let (server, outside, _dir) = looking(no_names).await;
    home_is(&server, HOME).await;
    answer_at(&server, JAVA, fresh(true, 25565)).await;
    let found = outside.look(None, 25565, None, true).await;
    assert_eq!(found.at_home, Some(HOME.parse().unwrap()));
    assert_eq!(found.port, 25565);
    assert_eq!(found.checked.java, Answer::Open);
    assert_eq!(found.astray, None);
    assert_eq!(paths_asked(&server).await, ["/", JAVA]);
}

#[tokio::test]
async fn where_the_address_cannot_be_learned_nothing_is_asked_about_and_nothing_known() {
    let (server, outside, _dir) = looking(no_names).await;
    answer_at(&server, "/", ResponseTemplate::new(500)).await;
    let found = outside.look(None, 25565, Some(19132), true).await;
    assert_eq!(found.at_home, None);
    assert_eq!(found.checked.java, Answer::Unknown);
    assert_eq!(found.checked.bedrock, Some(Answer::Unknown));
    assert_eq!(paths_asked(&server).await, ["/"]);
}

#[tokio::test]
async fn a_domain_is_asked_about_and_compared_with_the_address_of_the_home() {
    let (server, outside, _dir) = looking(elsewhere).await;
    home_is(&server, HOME).await;
    let at = "/v2/status/java/play.example.com:30000";
    answer_at(&server, at, fresh(false, 30000)).await;
    let found = outside
        .look(Some("play.example.com"), 30000, None, true)
        .await;
    assert_eq!(found.checked.java, Answer::Closed);
    assert_eq!(found.astray, Some(Astray::Elsewhere));
    assert_eq!(found.domain.as_deref(), Some("play.example.com"));

    let (server, outside, _dir) = looking(no_names).await;
    home_is(&server, HOME).await;
    answer_at(&server, at, fresh(false, 30000)).await;
    let found = outside
        .look(Some("play.example.com"), 30000, None, true)
        .await;
    assert_eq!(found.astray, Some(Astray::Unfound));
}

#[tokio::test]
async fn where_the_address_of_the_home_is_not_known_a_domain_is_still_checked() {
    let (server, outside, _dir) = looking(elsewhere).await;
    answer_at(&server, "/", ResponseTemplate::new(500)).await;
    let at = "/v2/status/java/play.example.com:25565";
    answer_at(&server, at, fresh(true, 25565)).await;
    let found = outside
        .look(Some("play.example.com"), 25565, None, true)
        .await;
    assert_eq!(found.checked.java, Answer::Open);
    // It cannot be said that it points elsewhere.
    assert_eq!(found.astray, None);
}

#[tokio::test]
async fn a_server_that_does_not_tell_of_itself_is_not_said_to_be_unreachable() {
    let (server, outside, _dir) = looking(no_names).await;
    home_is(&server, HOME).await;
    answer_at(&server, JAVA, fresh(false, 25565)).await;
    let found = outside.look(None, 25565, None, false).await;
    assert_eq!(found.checked.java, Answer::Unknown);

    // What does answer is taken for it all the same.
    let (server, outside, _dir) = looking(no_names).await;
    home_is(&server, HOME).await;
    answer_at(&server, JAVA, fresh(true, 25565)).await;
    let found = outside.look(None, 25565, None, false).await;
    assert_eq!(found.checked.java, Answer::Open);
}

// What the settings of a server say of friends

fn says_of(properties: Option<&str>) -> ServerSays {
    let dir = tempfile::tempdir().unwrap();
    if let Some(properties) = properties {
        std::fs::write(dir.path().join("server.properties"), properties).unwrap();
    }
    ServerSays::of(dir.path())
}

#[test]
fn a_server_without_settings_is_as_the_game_begins() {
    let says = says_of(None);
    assert_eq!(
        says,
        ServerSays {
            only_here: false,
            answers: true,
            online_mode: true,
            whitelist_on: None,
        }
    );
    assert_eq!(says, says_of(Some("server-ip=\nmotd=hi\n")));
}

#[test]
fn an_address_of_this_pc_only_is_told() {
    for only_here in ["127.0.0.1", "127.0.0.5", "localhost", "\\:\\:1"] {
        let says = says_of(Some(&format!("server-ip={only_here}\n")));
        assert!(says.only_here, "{only_here}");
    }
    for elsewhere in ["192.168.0.10", "0.0.0.0", "play.example.com"] {
        let says = says_of(Some(&format!("server-ip={elsewhere}\n")));
        assert!(!says.only_here, "{elsewhere}");
    }
}

#[test]
fn the_switches_are_read_as_the_game_reads_them() {
    let says = says_of(Some(
        "enable-status=false\nonline-mode=FALSE\nwhite-list=true\n",
    ));
    assert_eq!(
        (says.answers, says.online_mode, says.whitelist_on),
        (false, false, Some(true))
    );
    let says = says_of(Some("enable-status=TRUE\nonline-mode=no\nwhite-list=yes\n"));
    assert_eq!(
        (says.answers, says.online_mode, says.whitelist_on),
        (true, false, Some(false))
    );
}

// The look at a start of a server

/// What friends were last told, and another address of the public internet.
const OLD: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 35);
const NEW: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);
const LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 10);
const OTHER_LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 24);

struct Starts {
    server: MockServer,
    lookout: Lookout,
    reach: Arc<Reach>,
    store: Arc<Store>,
    paths: Paths,
    _dirs: (TempDir, TempDir),
}

/// Where the domains of these tests point.
fn points(domain: &str) -> Option<Vec<Ipv4Addr>> {
    match domain {
        "here.example.com" => Some(vec![NEW]),
        "there.example.com" => Some(vec![OLD]),
        // A name that is there and has no address of that kind.
        "empty.example.com" => Some(Vec::new()),
        _ => None,
    }
}

impl Starts {
    /// The servers `a` and `b`, and an ipify that answers `NEW` after `delay`.
    async fn after(delay: Duration) -> Starts {
        let starts = Starts::silent().await;
        starts.answers(NEW, delay).await;
        starts
    }

    async fn new() -> Starts {
        Starts::after(Duration::ZERO).await
    }

    async fn silent() -> Starts {
        let (server, outside, dir) = services().await;
        let (reach, store, paths, more) = kept();
        Starts {
            server,
            lookout: Lookout::new(outside.with_names(points)),
            reach,
            store: Arc::new(store),
            paths,
            _dirs: (dir, more),
        }
    }

    async fn answers(&self, address: Ipv4Addr, delay: Duration) {
        let answer = ResponseTemplate::new(200)
            .set_body_string(address.to_string())
            .set_delay(delay);
        answer_at(&self.server, "/", answer).await;
    }

    /// A server that was checked when the home had `outside`, and friends could
    /// connect while this PC had `LAN`.
    fn checked(&self, id: &str, outside: Ipv4Addr) {
        self.change(id, |kept| {
            kept.outside = Some(outside);
            kept.inside = Some(LAN);
            kept.asked_port = Some(25565);
            kept.last = Some(Checked {
                at: UNIX_EPOCH + seconds(1_798_000_000),
                java: Answer::Open,
                bedrock: None,
                again_in: None,
            });
        });
    }

    fn change(&self, id: &str, change: impl FnOnce(&mut Kept)) {
        self.reach.change(&self.store, id, change).unwrap();
    }

    async fn look_at(&self, id: &str, port: u16, lan: Ipv4Addr) -> Vec<News> {
        self.look_while(id, port, lan, || true).await
    }

    async fn look(&self, id: &str) -> Vec<News> {
        self.look_at(id, 25565, LAN).await
    }

    async fn look_while(
        &self,
        id: &str,
        port: u16,
        lan: Ipv4Addr,
        goes_on: impl Fn() -> bool + Clone + Send + 'static,
    ) -> Vec<News> {
        let mut told = Vec::new();
        let started = Started {
            id,
            port,
            lan: Some(lan),
        };
        let mut tell = |news| told.push(news);
        let (lookout, reach, store) = (&self.lookout, &self.reach, &self.store);
        // The app keeps to the record as it was before it asked.
        let domain = reach.get(id).domain;
        if lookout.begins(reach, store, &started, &mut tell).await
            && let Some(home) = lookout.address(0).await
        {
            let may = move |kept: &Kept| goes_on() && kept.domain == domain;
            lookout
                .compares(reach, store, started, home, may, &mut tell)
                .await;
        }
        told
    }

    /// What was asked, of whom.
    async fn asked(&self) -> Vec<String> {
        let requests = asked(&self.server).await;
        requests
            .iter()
            .map(|request| request.url.path().to_string())
            .collect()
    }

    fn switch_off(&self) {
        switch_off(&self.store);
    }
}

fn switch_off(store: &Store) {
    let mut settings = store.settings();
    settings.look_at_address = false;
    store.save_settings(&settings).unwrap();
}

/// News of the address `NEW` that was told for no server yet.
fn moved(address: &str, astray: Option<Astray>) -> News {
    moved_to(NEW, address, astray, false)
}

/// News of the address `NEW` that another server was told of before.
fn moved_again(address: &str, astray: Option<Astray>) -> News {
    moved_to(NEW, address, astray, true)
}

fn moved_to(home: Ipv4Addr, address: &str, astray: Option<Astray>, again: bool) -> News {
    News::Moved {
        home,
        address: address.to_string(),
        astray,
        again,
    }
}

#[tokio::test]
async fn a_server_that_was_never_checked_asks_nobody_at_a_start() {
    let starts = Starts::new().await;
    assert_eq!(starts.look("a").await, []);
    // Nor one of which only a domain or a port is kept.
    starts.change("a", |kept| {
        kept.set_domain(Some(("there.example.com".into(), None)))
    });
    assert_eq!(starts.look("a").await, []);
    assert_eq!(starts.asked().await, Vec::<String>::new());
    assert!(!record(&starts.paths, "b").exists());
    assert_eq!(starts.look("b").await, []);
    assert!(
        !record(&starts.paths, "b").exists(),
        "nothing is written of it"
    );
}

#[tokio::test]
async fn with_the_switch_off_a_start_asks_nobody() {
    let starts = Starts::new().await;
    starts.checked("a", OLD);
    starts.switch_off();
    let before = starts.reach.get("a");
    assert_eq!(starts.look("a").await, []);
    assert_eq!(starts.asked().await, Vec::<String>::new());
    assert_eq!(starts.reach.get("a"), before);
}

#[tokio::test]
async fn a_new_address_at_a_start_is_kept_and_told_once() {
    let starts = Starts::new().await;
    let starts = Starts {
        lookout: starts.lookout.with_together(Duration::ZERO),
        ..starts
    };
    starts.checked("a", OLD);
    let before = SystemTime::now();
    assert_eq!(starts.look("a").await, [moved("93.184.216.34", None)]);
    let kept = starts.reach.get("a");
    assert_eq!(kept.outside, Some(NEW));
    assert!(kept.moved.is_some_and(|at| at >= before - seconds(1)));
    // What the last check found stays.
    assert_eq!(kept.last.map(|last| last.java), Some(Answer::Open));
    assert_eq!(starts.look("a").await, []);
    // Only ipify was asked, never the site that says whether it can be reached.
    assert_eq!(starts.asked().await, ["/", "/"]);
}

// The site was never asked about the new address: the router may not lead there.
#[tokio::test]
async fn an_address_found_anew_at_a_start_is_not_confirmed_until_it_is_checked() {
    let starts = Starts::new().await;
    starts.checked("a", OLD);
    let confirmed = || starts.reach.get("a").confirmed(25565, Some(LAN));
    assert_eq!(confirmed(), Some(OLD.to_string()));
    starts.look("a").await;
    assert_eq!(confirmed(), None);
    starts.change("a", |kept| {
        kept.note(
            &Found {
                at_home: Some(NEW),
                port: 25565,
                checked: Checked {
                    at: SystemTime::now(),
                    java: Answer::Open,
                    bedrock: None,
                    again_in: None,
                },
                astray: None,
                domain: None,
                shut_here: false,
                repeat: false,
            },
            Some(LAN),
        );
    });
    assert_eq!(confirmed(), Some(NEW.to_string()));
}

#[tokio::test]
async fn an_address_that_is_the_same_says_nothing() {
    let starts = Starts::new().await;
    starts.checked("a", NEW);
    let before = starts.reach.get("a");
    assert_eq!(starts.look("a").await, []);
    assert_eq!(starts.asked().await, ["/"]);
    assert_eq!(starts.reach.get("a"), before);
}

#[tokio::test]
async fn the_new_address_is_written_with_its_port_as_the_page_writes_it() {
    let starts = Starts::new().await;
    starts.checked("a", OLD);
    let told = starts.look_at("a", 25570, LAN).await;
    assert_eq!(told, [moved("93.184.216.34:25570", None)]);
    let kept = starts.reach.get("a");
    assert_eq!(kept.address(25570).as_deref(), Some("93.184.216.34:25570"));
}

#[tokio::test]
async fn no_answer_at_a_start_changes_nothing_and_the_next_start_asks_again() {
    let starts = Starts::silent().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&starts.server)
        .await;
    starts.answers(NEW, Duration::ZERO).await;
    starts.checked("a", OLD);
    let before = starts.reach.get("a");
    assert_eq!(starts.look("a").await, []);
    assert_eq!(starts.reach.get("a"), before);
    assert_eq!(starts.look("a").await, [moved("93.184.216.34", None)]);
}

#[tokio::test]
async fn servers_that_start_together_ask_once() {
    let starts = Starts::after(Duration::from_millis(200)).await;
    starts.checked("a", OLD);
    starts.checked("b", OLD);
    let (a, b) = tokio::join!(starts.look("a"), starts.look_at("b", 25570, LAN));
    // Whichever is first tells of the change.
    let first = |news: &[News]| matches!(news, [News::Moved { again: false, .. }]);
    assert_ne!(first(&a), first(&b), "{a:?} {b:?}");
    let written = |news: &[News]| match news {
        [News::Moved { address, .. }] => address.clone(),
        _ => panic!("{news:?}"),
    };
    assert_eq!(written(&a), "93.184.216.34");
    assert_eq!(written(&b), "93.184.216.34:25570");
    assert_eq!(starts.asked().await, ["/"]);
}

#[tokio::test]
async fn one_started_right_after_takes_the_same_answer() {
    let starts = Starts::new().await;
    starts.checked("a", OLD);
    starts.checked("b", OLD);
    starts.look("a").await;
    assert_eq!(starts.look("b").await, [moved_again("93.184.216.34", None)]);
    assert_eq!(starts.asked().await, ["/"]);
}

#[tokio::test]
async fn a_domain_that_leads_to_the_new_address_is_not_told_of() {
    let starts = Starts::new().await;
    starts.checked("a", OLD);
    starts.change("a", |kept| {
        kept.domain = Some("here.example.com".into());
        kept.astray = Some(Astray::Elsewhere);
    });
    assert_eq!(starts.look("a").await, []);
    let kept = starts.reach.get("a");
    // The page would say that friends need a new address beside the old domain.
    assert_eq!(
        (kept.outside, kept.moved, kept.astray),
        (Some(NEW), None, None)
    );
}

#[tokio::test]
async fn a_domain_that_does_not_lead_to_the_new_address_is_told_of() {
    for (domain, astray) in [
        ("there.example.com", Astray::Elsewhere),
        ("empty.example.com", Astray::Elsewhere),
    ] {
        let starts = Starts::new().await;
        starts.checked("a", OLD);
        starts.change("a", |kept| {
            kept.domain = Some(domain.into());
            kept.domain_port = Some(25570);
        });
        let told = starts.look("a").await;
        assert_eq!(
            told,
            [moved("93.184.216.34:25570", Some(astray))],
            "{domain}"
        );
        let kept = starts.reach.get("a");
        assert_eq!((kept.outside, kept.astray), (Some(NEW), Some(astray)));
        assert!(kept.moved.is_some());
        assert_eq!(starts.asked().await, ["/"]);
    }
}

#[tokio::test]
async fn a_lookup_without_an_answer_changes_nothing_and_says_nothing() {
    let starts = Starts::new().await;
    starts.checked("a", OLD);
    starts.change("a", |kept| kept.domain = Some("gone.example.com".into()));
    let before = starts.reach.get("a");
    assert_eq!(starts.look("a").await, []);
    // Nor the address outside: the next start is to look again.
    assert_eq!(starts.reach.get("a"), before);
}

#[tokio::test]
async fn a_domain_that_followed_later_is_not_marked_any_more() {
    for (domain, follows) in [
        ("here.example.com", true),
        ("there.example.com", false),
        ("gone.example.com", false),
    ] {
        let starts = Starts::new().await;
        starts.checked("a", NEW);
        starts.change("a", |kept| {
            kept.domain = Some(domain.into());
            kept.moved = Some(UNIX_EPOCH + seconds(1_798_000_000));
            kept.astray = Some(Astray::Elsewhere);
        });
        let before = starts.reach.get("a");
        assert_eq!(starts.look("a").await, [], "{domain}");
        let kept = starts.reach.get("a");
        if follows {
            assert_eq!((kept.moved, kept.astray), (None, None), "{domain}");
        } else {
            assert_eq!(kept, before, "{domain}");
        }
    }
}

#[tokio::test]
async fn a_late_answer_is_dropped_when_something_changed_meanwhile() {
    // What is kept, the run, the switch and the server itself.
    for what in ["nothing", "domain", "run", "switch", "server"] {
        let starts = Starts::silent().await;
        starts.checked("a", OLD);
        let on = Arc::new(AtomicBool::new(true));
        let goes_on = {
            let on = on.clone();
            move || on.load(Ordering::SeqCst)
        };
        // It changes when the question has come and has no answer yet.
        let (reach, store) = (starts.reach.clone(), starts.store.clone());
        let meanwhile = move |_: &Request| {
            match what {
                "nothing" => {}
                "domain" => reach
                    .change(&store, "a", |kept| {
                        kept.set_domain(Some(("there.example.com".into(), None)));
                    })
                    .map(|_| ())
                    .unwrap(),
                "run" => on.store(false, Ordering::SeqCst),
                "switch" => switch_off(&store),
                _ => store.forget("a").unwrap(),
            }
            ResponseTemplate::new(200).set_body_string(NEW.to_string())
        };
        Mock::given(path("/"))
            .respond_with(meanwhile)
            .mount(&starts.server)
            .await;
        let told = starts.look_while("a", 25565, LAN, goes_on).await;
        assert_eq!(starts.asked().await, ["/"], "{what}");
        if what == "nothing" {
            assert_eq!(told.len(), 1, "the answer counts");
            continue;
        }
        assert_eq!(told, [], "{what}");
        let kept = starts.reach.get("a");
        assert_eq!(kept.moved, None, "{what}");
        assert_ne!(kept.outside, Some(NEW), "{what}");
        assert_eq!(record(&starts.paths, "a").exists(), what != "server");
    }
}

#[tokio::test]
async fn another_address_of_this_pc_is_told_once_without_asking_anyone() {
    let starts = Starts::new().await;
    starts.checked("a", NEW);
    // With no address from before nobody is asked for the one of now.
    starts.change("a", |kept| kept.outside = None);
    assert_eq!(starts.look("a").await, []);
    let at = |lan| starts.look_at("a", 25565, lan);
    assert_eq!(at(OTHER_LAN).await, [News::Home]);
    assert_eq!(at(OTHER_LAN).await, []);
    // Back where the router sends friends, and away again.
    assert_eq!(at(LAN).await, []);
    assert_eq!(at(OTHER_LAN).await, [News::Home]);
    assert_eq!(starts.asked().await, Vec::<String>::new());
    // Friends never connected: there is nothing the router was told of.
    starts.change("b", |kept| kept.outside = Some(NEW));
    assert_eq!(starts.look_at("b", 25565, OTHER_LAN).await, []);
}

#[tokio::test]
async fn another_address_of_this_pc_is_told_once_for_all_servers() {
    let starts = Starts::new().await;
    for id in ["a", "b"] {
        starts.checked(id, NEW);
    }
    assert_eq!(starts.look_at("a", 25565, OTHER_LAN).await, [News::Home]);
    assert_eq!(starts.look_at("b", 25570, OTHER_LAN).await, []);
    // Also by an app that was started anew.
    let starts = Starts {
        reach: Reach::open(&starts.paths),
        ..starts
    };
    assert_eq!(starts.look_at("b", 25570, OTHER_LAN).await, []);
    // One that never connected does not take it for gone back.
    starts.change("b", |kept| kept.inside = None);
    assert_eq!(starts.look_at("b", 25570, LAN).await, []);
    assert_eq!(starts.look_at("a", 25565, OTHER_LAN).await, []);
    // Gone back, as a server that connected there shows, and away again.
    assert_eq!(starts.look_at("a", 25565, LAN).await, []);
    assert_eq!(starts.look_at("a", 25565, OTHER_LAN).await, [News::Home]);
}

#[tokio::test]
async fn with_the_switch_off_nothing_is_said_of_the_address_of_this_pc() {
    let starts = Starts::new().await;
    starts.checked("a", NEW);
    starts.switch_off();
    let before = starts.reach.get("a");
    assert_eq!(starts.look_at("a", 25565, OTHER_LAN).await, []);
    assert_eq!(starts.reach.get("a"), before);
    // It is news still when the switch is turned on.
    let mut settings = starts.store.settings();
    settings.look_at_address = true;
    starts.store.save_settings(&settings).unwrap();
    assert_eq!(starts.look_at("a", 25565, OTHER_LAN).await, [News::Home]);
}

#[tokio::test]
async fn another_address_of_this_pc_does_not_wait_for_the_one_outside() {
    let starts = Starts::silent().await;
    starts.checked("a", OLD);
    let both = starts.look_at("a", 25565, OTHER_LAN).await;
    assert_eq!(both, [News::Home], "without an answer of ipify");
    starts.answers(NEW, Duration::ZERO).await;
    // Told already: only the address outside is news now.
    let told = starts.look_at("a", 25565, OTHER_LAN).await;
    assert_eq!(told, [moved("93.184.216.34", None)]);
}

#[tokio::test]
async fn a_change_of_the_address_is_new_once_for_all_servers() {
    let starts = Starts::new().await;
    let starts = Starts {
        lookout: starts.lookout.with_together(Duration::ZERO),
        ..starts
    };
    starts.checked("a", OLD);
    starts.checked("b", OLD);
    assert_eq!(starts.look("a").await, [moved("93.184.216.34", None)]);
    // Also to an app that was started anew.
    let starts = Starts {
        reach: Reach::open(&starts.paths),
        ..starts
    };
    assert_eq!(starts.look("b").await, [moved_again("93.184.216.34", None)]);
    // A domain that does not lead there is more to tell, once.
    let elsewhere = Some(Astray::Elsewhere);
    for (id, news) in [
        ("a", moved("93.184.216.34", elsewhere)),
        ("b", moved_again("93.184.216.34", elsewhere)),
    ] {
        starts.checked(id, OLD);
        starts.change(id, |kept| kept.domain = Some("there.example.com".into()));
        assert_eq!(starts.look(id).await, [news], "{id}");
    }
    // Another change is news again.
    starts.server.reset().await;
    starts.answers(OLD, Duration::ZERO).await;
    starts.checked("a", NEW);
    starts.change("a", |kept| kept.domain = None);
    let told = starts.look("a").await;
    assert_eq!(told, [moved_to(OLD, "93.184.216.35", None, false)]);
}

#[test]
fn the_debug_text_of_what_is_told_names_no_address() {
    let told = moved("93.184.216.34:25570", Some(Astray::Elsewhere));
    let text = format!("{told:?}");
    assert!(
        !text.contains("93.184") && !text.contains("25570"),
        "{text}"
    );
    assert!(text.contains("Elsewhere"), "{text}");
}

#[test]
fn the_look_at_a_start_is_on_for_settings_from_before_there_was_its_switch() {
    let (_reach, store, paths, _dir) = kept();
    store.save_settings(&store.settings()).unwrap();
    drop(store);
    let file = paths.state.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let removed = settings.as_object_mut().unwrap().remove("look_at_address");
    assert_eq!(removed, Some(json!(true)));
    std::fs::write(&file, settings.to_string()).unwrap();
    assert!(Store::open(&paths).unwrap().settings().look_at_address);
}

/// What the app or the user found of this domain, or of the address of the home.
fn found_now(java: Answer, at_home: Ipv4Addr, domain: Option<&str>) -> Found {
    Found {
        at_home: Some(at_home),
        port: 25565,
        checked: Checked {
            at: SystemTime::now(),
            java,
            bedrock: None,
            again_in: None,
        },
        astray: None,
        domain: domain.map(str::to_string),
        shut_here: false,
        repeat: false,
    }
}

/// What the app finds by itself is on its page, and the address that friends were given by
/// the user's own check stays what it was.
#[test]
fn a_check_by_itself_takes_no_address_back_that_was_checked_by_hand() {
    let lan = Some(LAN);
    // Nobody but the app has looked: it is no address for who was never told of that.
    let mut kept = Kept::default();
    kept.note_by_itself(&found_now(Answer::Open, NEW, None), lan);
    assert_eq!(kept.confirmed_by_hand(25565, lan), None);
    assert_eq!(kept.newest().confirmed(25565, lan), Some(NEW.to_string()));
    // And no start compares anything with it.
    assert!(kept.outside.is_none() && kept.last.is_none());

    let mut kept = Kept::default();
    kept.note(&found_now(Answer::Open, NEW, None), lan);
    for java in [Answer::Unknown, Answer::Closed, Answer::Open] {
        kept.note_by_itself(&found_now(java, NEW, None), lan);
        let shown = kept.newest();
        assert_eq!(shown.checked(25565).unwrap().java, java);
        assert_eq!(shown.fails, 0, "the user has tried nothing");
        assert_eq!(kept.confirmed_by_hand(25565, lan), Some(NEW.to_string()));
        assert_eq!(shown.confirmed(25565, lan).is_some(), java == Answer::Open);
    }
    // At another address of the home only the new look counts.
    kept.note_by_itself(&found_now(Answer::Open, OLD, None), lan);
    assert_eq!(kept.confirmed_by_hand(25565, lan), None);
    assert_eq!(kept.newest().confirmed(25565, lan), Some(OLD.to_string()));
    // And the next by hand is one by hand.
    kept.note(&found_now(Answer::Open, OLD, None), lan);
    assert_eq!(kept.confirmed_by_hand(25565, lan), Some(OLD.to_string()));
    assert!(kept.itself.is_none());
}

/// A start found that the address is another one than friends were given.
#[tokio::test]
async fn a_look_by_itself_brings_no_address_back_that_a_start_found_moved() {
    let starts = Starts::new().await;
    starts.checked("a", OLD);
    assert_eq!(starts.look("a").await.len(), 1);
    let lan = Some(LAN);
    let mut kept = starts.reach.get("a");
    for java in [Answer::Unknown, Answer::Closed, Answer::Open] {
        kept.note_by_itself(&found_now(java, NEW, None), lan);
        assert_eq!(kept.confirmed_by_hand(25565, lan), None, "{java:?}");
    }
    // It is for those who know that it was no check by hand, and the user is told on
    // that friends have the other one.
    let shown = kept.newest();
    assert_eq!(shown.confirmed(25565, lan), Some(NEW.to_string()));
    assert!(shown.moved.is_some());
    kept.note(&found_now(Answer::Open, NEW, None), lan);
    assert_eq!(kept.confirmed_by_hand(25565, lan), Some(NEW.to_string()));

    // A domain leads here again, if just that was found: friends have it still.
    let domain = Some("there.example.com");
    for (by_hand, java, back) in [
        (Answer::Open, Answer::Open, true),
        (Answer::Open, Answer::Closed, false),
        (Answer::Open, Answer::Unknown, false),
        (Answer::Closed, Answer::Open, false),
    ] {
        let mut kept = Kept::default();
        kept.set_domain(domain.map(|domain| (domain.to_string(), None)));
        kept.note(&found_now(by_hand, OLD, domain), lan);
        starts.change("b", |later| *later = kept);
        assert_eq!(starts.look("b").await.len(), 1);
        let mut kept = starts.reach.get("b");
        assert!(kept.moved.is_some() && kept.confirmed_by_hand(25565, lan).is_none());
        kept.note_by_itself(&found_now(java, NEW, domain), lan);
        let given = kept.confirmed_by_hand(25565, lan);
        assert_eq!(given.as_deref(), domain.filter(|_| back));
        assert_eq!(kept.newest().moved.is_none(), java == Answer::Open);
    }
}

/// Somebody else can have the address that the name of the user still leads to, with a
/// server that answers as well.
#[tokio::test]
async fn a_moved_domain_comes_back_only_once_it_leads_home() {
    let starts = Starts::new().await;
    let domain = Some("there.example.com");
    let lan = Some(LAN);
    let mut kept = Kept::default();
    kept.set_domain(domain.map(|domain| (domain.to_string(), None)));
    kept.note(&found_now(Answer::Open, OLD, domain), lan);
    starts.change("a", |later| *later = kept);
    assert_eq!(starts.look("a").await.len(), 1);

    let mut kept = starts.reach.get("a");
    let open = |at_home, astray| Found {
        at_home,
        astray,
        ..found_now(Answer::Open, NEW, domain)
    };
    let there = |kept: &Kept| {
        let given = kept.confirmed_by_hand(25565, lan);
        assert_eq!(given, kept.offered(25565, lan), "either field");
        assert_eq!(given.is_none(), kept.newest().moved.is_some());
        given.is_some()
    };
    for found in [
        open(Some(NEW), Some(Astray::Elsewhere)),
        open(Some(NEW), Some(Astray::Unfound)),
        // The address of the home was not to be had.
        open(None, None),
    ] {
        kept.note_by_itself(&found, lan);
        assert!(!there(&kept), "{found:?}");
    }
    kept.note_by_itself(&open(Some(NEW), None), lan);
    assert!(there(&kept));
    // It was seen to lead here once, and not this time: the page alone goes by that.
    kept.note_by_itself(&open(None, None), lan);
    assert_eq!(kept.confirmed_by_hand(25565, lan), None);
    assert_eq!(kept.offered(25565, lan), None);
    assert!(kept.newest().confirmed(25565, lan).is_some());
    kept.note_by_itself(&open(Some(NEW), None), lan);
    assert!(there(&kept));
    kept.note_by_itself(&open(Some(NEW), Some(Astray::Elsewhere)), lan);
    assert!(!there(&kept));
    // Or by the button.
    kept.note(&open(Some(NEW), None), lan);
    assert!(there(&kept));
}

static LOOKED_UP: AtomicUsize = AtomicUsize::new(0);

/// It is asked of the record as it is then, right before the name of it goes out.
#[tokio::test]
async fn no_name_goes_out_that_a_start_may_not_look_up() {
    let names = |_: &str| {
        LOOKED_UP.fetch_add(1, Ordering::SeqCst);
        Some(vec![NEW])
    };
    let starts = Starts::new().await;
    let (_server, outside, _dir) = services().await;
    let lookout = Lookout::new(outside.with_names(names));
    starts.checked("a", OLD);
    starts.change("a", |kept| kept.domain = Some("other.example.com".into()));
    let looks = async |domain: &'static str| {
        let started = Started {
            id: "a",
            port: 25565,
            lan: Some(LAN),
        };
        let may = move |kept: &Kept| kept.domain.as_deref() == Some(domain);
        let (reach, store) = (&starts.reach, &starts.store);
        lookout
            .compares(reach, store, started, NEW, may, |_| {})
            .await;
        LOOKED_UP.load(Ordering::SeqCst)
    };
    // The user has written another one since the look began.
    assert_eq!(looks("mc.example.com").await, 0);
    assert_eq!(starts.reach.get("a").outside, Some(OLD));
    assert_eq!(looks("other.example.com").await, 1);
    assert_eq!(starts.reach.get("a").outside, Some(NEW));
}

/// The address that was learned on another net is not that of the home here.
#[tokio::test]
async fn the_address_that_was_learned_goes_with_the_net() {
    let starts = Starts::new().await;
    let lookout = &starts.lookout;
    assert_eq!(lookout.known(0), None);
    assert_eq!(lookout.address(0).await, Some(NEW));
    assert_eq!((lookout.known(0), lookout.known(1)), (Some(NEW), None));
    assert_eq!(starts.asked().await.len(), 1);
    assert_eq!(lookout.address(1).await, Some(NEW));
    assert_eq!((lookout.known(0), lookout.known(1)), (None, Some(NEW)));
    assert_eq!(starts.asked().await.len(), 2);
}

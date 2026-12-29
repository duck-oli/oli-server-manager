use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::fmt::MakeWriter;
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{Account, Ends, Out, Player, lock};
use crate::paths::Paths;

const TOKEN: &str = "/consumers/oauth2/v2.0/token";
const LIVE: &str = "/user/authenticate";
const XSTS: &str = "/xsts/authorize";
const GAME: &str = "/authentication/login_with_xbox";
const OWNED: &str = "/entitlements/mcstore";
const PROFILE: &str = "/minecraft/profile";
const ALL: [&str; 6] = [TOKEN, LIVE, XSTS, GAME, OWNED, PROFILE];

const CODE: &str = "M.C5_code!*of-one$$time";
const SECRETS: [&str; 7] = [
    CODE,
    "ms-access-value",
    "refresh-value-1",
    "live-value",
    "xsts-value",
    "game-value",
    "2535400000000",
];
const ID: &str = "069a79f444e94726a5befca90e38aaf5";
/// What the page says once the browser brought an answer. Whether the sign-in comes of
/// it is not known there yet.
const DONE: &str = "런처로 돌아가세요";
const WENT_WELL: &str = "로그인했습니다";

/// Microsoft, Xbox and Minecraft on 127.0.0.1, and a folder for the account.
struct Fake {
    server: MockServer,
    paths: Paths,
    _temp: TempDir,
}

fn folder() -> (TempDir, Paths) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    (temp, paths)
}

fn answer(status: u16, body: Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(body)
}

fn tokens(refresh: Option<&str>) -> ResponseTemplate {
    let mut body = json!({"token_type": "Bearer", "expires_in": 3600, "access_token": SECRETS[1]});
    if let Some(refresh) = refresh {
        body["refresh_token"] = refresh.into();
    }
    answer(200, body)
}

fn game(seconds: u64) -> ResponseTemplate {
    answer(
        200,
        json!({"username": "x", "access_token": SECRETS[5], "expires_in": seconds}),
    )
}

fn profile(name: &str) -> ResponseTemplate {
    answer(200, json!({"id": ID, "name": name, "skins": []}))
}

fn xbox(token: &str) -> ResponseTemplate {
    let claims = json!({"xui": [{"uhs": SECRETS[6]}]});
    answer(200, json!({"Token": token, "DisplayClaims": claims}))
}

impl Fake {
    async fn new() -> Fake {
        let (_temp, paths) = folder();
        let server = MockServer::start().await;
        let fake = Fake {
            server,
            paths,
            _temp,
        };
        let owned = json!({"items": [{"name": "game_minecraft"}, {"name": "product_minecraft"}]});
        for (step, good) in [
            (TOKEN, tokens(Some(SECRETS[2]))),
            (LIVE, xbox(SECRETS[3])),
            (XSTS, xbox(SECRETS[4])),
            (GAME, game(86400)),
            (OWNED, answer(200, owned)),
            (PROFILE, profile("Steve")),
        ] {
            fake.mock(step, good)
                .with_priority(9)
                .mount(&fake.server)
                .await;
        }
        fake
    }

    fn mock(&self, step: &str, says: ResponseTemplate) -> Mock {
        let verb = if [OWNED, PROFILE].contains(&step) {
            "GET"
        } else {
            "POST"
        };
        Mock::given(method(verb)).and(path(step)).respond_with(says)
    }

    /// What a step says from now on in place of what it said.
    async fn now(&self, step: &str, says: ResponseTemplate) {
        self.server.reset().await;
        let owned = json!({"items": [{"name": "game_minecraft"}]});
        for (one, good) in [
            (TOKEN, tokens(Some(SECRETS[2]))),
            (LIVE, xbox(SECRETS[3])),
            (XSTS, xbox(SECRETS[4])),
            (GAME, game(86400)),
            (OWNED, answer(200, owned)),
            (PROFILE, profile("Steve")),
        ] {
            let says = if one == step { says.clone() } else { good };
            self.mock(one, says).mount(&self.server).await;
        }
    }

    fn ends(&self) -> Ends {
        Ends::local(self.server.address().port())
    }

    fn open(&self) -> Account {
        Account::open(&self.paths.state, self.ends())
    }

    /// An account that is signed in, and nothing noted of how.
    async fn signed_in(&self) -> Account {
        let account = self.open();
        sign_in(&account).await.unwrap();
        self.server.reset().await;
        self.now("", ResponseTemplate::new(200)).await;
        account
    }

    /// The paths that were asked, in their order.
    async fn asked(&self) -> Vec<String> {
        let requests = self.requests().await;
        requests.iter().map(|one| one.url.path().into()).collect()
    }

    async fn requests(&self) -> Vec<Request> {
        self.server.received_requests().await.unwrap()
    }

    /// The refresh tokens that Microsoft was given.
    async fn refreshed_with(&self) -> Vec<String> {
        let requests = self.requests().await;
        let forms = requests.iter().filter(|one| one.url.path() == TOKEN);
        forms
            .map(|one| form(one)["refresh_token"].clone())
            .collect()
    }

    /// The names in the account's own folder.
    fn beside(&self) -> Vec<String> {
        let folder = fs::read_dir(self.file().parent().unwrap()).unwrap();
        folder
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    fn file(&self) -> std::path::PathBuf {
        self.paths.state.join("account").join("account")
    }
}

fn form(request: &Request) -> HashMap<String, String> {
    url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect()
}

fn steve() -> Player {
    Player {
        name: "Steve".into(),
        id: ID.parse().unwrap(),
    }
}

/// Where the browser is sent back to, and the `state` it brings.
fn way_back(url: &Url) -> (u16, String) {
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    let back = Url::parse(&query["redirect_uri"]).unwrap();
    assert_eq!(back.host_str(), Some("localhost"));
    (back.port().unwrap(), query["state"].clone())
}

/// What a door says to a request, or nothing if it is closed.
async fn send(host: &str, port: u16, request: &str) -> String {
    let mut said = Vec::new();
    if let Ok(mut stream) = TcpStream::connect((host, port)).await {
        let _ = stream.write_all(request.as_bytes()).await;
        let _ = stream.read_to_end(&mut said).await;
    }
    String::from_utf8(said).unwrap()
}

async fn get(port: u16, target: &str) -> String {
    let request = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nAccept: */*\r\n\r\n");
    send("127.0.0.1", port, &request).await
}

fn good(state: &str) -> String {
    format!("/?code={CODE}&state={state}&session_state=1")
}

/// A browser in which the user signs in, and what it was shown.
fn browser() -> (impl FnOnce(&Url) + Send, UnboundedReceiver<String>) {
    let (tell, shown) = unbounded_channel();
    let open = move |url: &Url| {
        let (port, state) = way_back(url);
        tokio::spawn(async move { tell.send(get(port, &good(&state)).await) });
    };
    (open, shown)
}

async fn sign_in(account: &Account) -> Result<Player, Out> {
    account
        .sign_in(browser().0, &CancellationToken::new())
        .await
}

#[tokio::test]
async fn it_signs_in_from_the_browser_to_the_game() {
    let fake = Fake::new().await;
    let account = fake.open();
    assert_eq!(account.player(), None);
    let (open, mut shown) = browser();
    let mut address = None;
    let open = |url: &Url| {
        address = Some(url.clone());
        open(url);
    };
    let player = account.sign_in(open, &CancellationToken::new()).await;
    assert_eq!(player, Ok(steve()));
    assert_eq!(account.player(), Some(steve()));

    let page = shown.recv().await.unwrap();
    assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
    assert!(page.contains(DONE) && !page.contains(WENT_WELL), "{page}");
    assert!(!page.contains("//") && !page.contains("src="), "{page}");

    let address = address.unwrap();
    let asked: HashMap<_, _> = address.query_pairs().into_owned().collect();
    assert_eq!(address.path(), "/consumers/oauth2/v2.0/authorize");
    for (name, value) in [
        ("client_id", "4c5e4a11-4fa6-430d-b3f2-0bc4661ca045"),
        ("response_type", "code"),
        ("scope", "XboxLive.signin offline_access"),
        ("code_challenge_method", "S256"),
        ("prompt", "select_account"),
    ] {
        assert_eq!(asked[name], value);
    }
    assert!(asked["state"].len() >= 43);
    for secret in [&asked["state"], &asked["code_challenge"], CODE] {
        assert!(!page.contains(secret), "{page}");
    }

    let requests = fake.requests().await;
    assert_eq!(fake.asked().await, ALL);
    let token = form(&requests[0]);
    assert_eq!(token["grant_type"], "authorization_code");
    assert_eq!(token["client_id"], asked["client_id"]);
    assert_eq!(token["code"], CODE);
    assert_eq!(token["redirect_uri"], asked["redirect_uri"]);
    let hash = Sha256::digest(token["code_verifier"].as_bytes());
    assert_eq!(BASE64_URL_SAFE_NO_PAD.encode(hash), asked["code_challenge"]);
    assert!(token["code_verifier"].len() >= 43);
    let body = |at: usize| serde_json::from_slice::<Value>(&requests[at].body).unwrap();
    assert_eq!(
        body(1),
        json!({
            "Properties": {"AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": "d=ms-access-value"},
            "RelyingParty": "http://auth.xboxlive.com", "TokenType": "JWT"})
    );
    assert_eq!(
        body(2),
        json!({
            "Properties": {"SandboxId": "RETAIL", "UserTokens": ["live-value"]},
            "RelyingParty": "rp://api.minecraftservices.com/", "TokenType": "JWT"})
    );
    assert_eq!(
        body(3),
        json!({"identityToken": "XBL3.0 x=2535400000000;xsts-value"})
    );
    for one in &requests[1..=3] {
        assert_eq!(one.headers["content-type"], "application/json");
    }
    for one in &requests[4..=5] {
        assert_eq!(one.headers["authorization"], "Bearer game-value");
    }

    // What was got is used, and asked for no second time.
    let session = account.session().await.unwrap();
    assert_eq!(session.player, steve());
    assert_eq!(session.token.expose(), "game-value");
    assert_eq!(fake.asked().await.len(), ALL.len());
    // And the next start knows who it is without asking.
    assert_eq!(fake.open().player(), Some(steve()));
    assert_eq!(fake.asked().await.len(), ALL.len());
}

#[tokio::test]
async fn every_signing_in_has_numbers_of_its_own() {
    let fake = Fake::new().await;
    let account = fake.open();
    let mut seen = Vec::new();
    for _ in 0..2 {
        let (open, _shown) = browser();
        let mut asked = HashMap::new();
        let open = |url: &Url| {
            asked = url.query_pairs().into_owned().collect();
            open(url);
        };
        let done = account.sign_in(open, &CancellationToken::new()).await;
        done.unwrap();
        seen.push((asked["state"].clone(), asked["code_challenge"].clone()));
    }
    assert_ne!(seen[0].0, seen[1].0);
    assert_ne!(seen[0].1, seen[1].1);
    assert_ne!(seen[0].0, seen[0].1);
}

#[tokio::test]
async fn whatever_is_not_the_answer_gets_a_404_and_the_answer_is_still_taken() {
    let fake = Fake::new().await;
    let account = fake.open();
    let (tell, mut shown) = unbounded_channel();
    let open = move |url: &Url| {
        let (port, state) = way_back(url);
        tokio::spawn(async move {
            let long = "a".repeat(9 << 10);
            let post = format!(
                "POST {} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
                good(&state)
            );
            tell.send(send("127.0.0.1", port, &post).await).unwrap();
            tell.send(send("127.0.0.1", port, "nonsense\r\n\r\n").await)
                .unwrap();
            for target in [
                "/".to_string(),
                "/favicon.ico".into(),
                good("another"),
                good(&state[1..]),
                format!("/?code={CODE}"),
                format!("/?state={state}"),
                format!("/?code=&state={state}"),
                format!("/x?code={CODE}&state={state}"),
                format!("{}&state={state}", good(&state)),
                format!("{}&code=other", good(&state)),
                format!("{}&more={long}", good(&state)),
            ] {
                tell.send(get(port, &target).await).unwrap();
            }
            tell.send(get(port, &good(&state)).await).unwrap();
        });
    };
    let player = account.sign_in(open, &CancellationToken::new()).await;
    assert_eq!(player, Ok(steve()));
    let mut said = Vec::new();
    while let Some(one) = shown.recv().await {
        said.push(one);
    }
    let last = said.pop().unwrap();
    assert!(last.starts_with("HTTP/1.1 200 "), "{last}");
    assert_eq!(said.len(), 13);
    for one in said {
        assert!(one.starts_with("HTTP/1.1 404 "), "{one}");
        assert!(!one.contains(CODE) && !one.contains(DONE), "{one}");
    }
}

#[tokio::test]
async fn only_one_answer_is_taken() {
    let fake = Fake::new().await;
    let account = fake.open();
    let (tell, mut shown) = unbounded_channel();
    let (tell_port, mut port) = unbounded_channel();
    let open = move |url: &Url| {
        let (port, state) = way_back(url);
        tell_port.send(port).unwrap();
        for _ in 0..4 {
            let (tell, target) = (tell.clone(), good(&state));
            tokio::spawn(async move { tell.send(get(port, &target).await) });
        }
    };
    sign_in_with(&account, open).await.unwrap();
    let mut taken = 0;
    while let Some(said) = shown.recv().await {
        taken += usize::from(said.starts_with("HTTP/1.1 200 "));
    }
    assert_eq!(taken, 1);
    assert_eq!(fake.asked().await, ALL);
    // The door is closed for good.
    let port = port.recv().await.unwrap();
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

async fn sign_in_with(account: &Account, open: impl FnOnce(&Url)) -> Result<Player, Out> {
    account.sign_in(open, &CancellationToken::new()).await
}

/// Browsers open connections ahead and leave them silent.
#[tokio::test]
async fn a_silent_connection_holds_nobody_up() {
    let fake = Fake::new().await;
    let account = fake.open();
    let open = |url: &Url| {
        let (port, state) = way_back(url);
        tokio::spawn(async move {
            let silent = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            get(port, &good(&state)).await;
            drop(silent);
        });
    };
    let begun = Instant::now();
    sign_in_with(&account, open).await.unwrap();
    assert!(begun.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn many_silent_connections_do_not_keep_the_answer_out() {
    let fake = Fake::new().await;
    let account = fake.open();
    let open = |url: &Url| {
        let (port, state) = way_back(url);
        tokio::spawn(async move {
            let mut silent = Vec::new();
            for _ in 0..40 {
                silent.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
            }
            get(port, &good(&state)).await;
        });
    };
    let begun = Instant::now();
    sign_in_with(&account, open).await.unwrap();
    // Two rounds of them at the most.
    assert!(begun.elapsed() < Duration::from_secs(8));
}

#[tokio::test]
async fn the_door_is_open_on_the_other_localhost_too() {
    if std::net::TcpListener::bind("[::1]:0").is_err() {
        return;
    }
    let fake = Fake::new().await;
    let account = fake.open();
    let (tell, mut shown) = unbounded_channel();
    let open = move |url: &Url| {
        let (port, state) = way_back(url);
        let request = format!("GET {} HTTP/1.1\r\n\r\n", good(&state));
        tokio::spawn(async move { tell.send(send("::1", port, &request).await) });
    };
    sign_in_with(&account, open).await.unwrap();
    assert!(shown.recv().await.unwrap().contains(DONE));
}

#[tokio::test]
async fn giving_up_closes_the_door_and_keeps_who_was_signed_in() {
    let fake = Fake::new().await;
    let account = fake.signed_in().await;
    let cancel = CancellationToken::new();
    let mut port = 0;
    let open = |url: &Url| {
        port = way_back(url).0;
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel.cancel();
        });
    };
    let out = account.sign_in(open, &cancel).await;
    assert_eq!(out, Err(Out::NotSignedIn));
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    // Once given up, no browser is opened.
    let out = account.sign_in(|_| panic!("opened"), &cancel).await;
    assert_eq!(out, Err(Out::NotSignedIn));
    assert_eq!(account.player(), Some(steve()));
    assert_eq!(fake.asked().await, [""; 0]);
}

/// Who has no account yet makes one there, which takes its time.
#[tokio::test(start_paused = true)]
async fn after_half_an_hour_the_door_is_closed() {
    let (_temp, paths) = folder();
    let account = Account::open(&paths.state, Ends::local(1));
    let begun = Instant::now();
    let mut port = 0;
    let out = sign_in_with(&account, |url| port = way_back(url).0).await;
    assert_eq!(out, Err(Out::NotSignedIn));
    let waited = begun.elapsed();
    assert!(waited >= Duration::from_secs(1800), "{waited:?}");
    assert!(waited < Duration::from_secs(1801), "{waited:?}");
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[tokio::test]
async fn who_says_no_to_microsoft_is_not_signed_in() {
    let fake = Fake::new().await;
    let account = fake.open();
    for (error, out) in [
        ("access_denied", Out::NotSignedIn),
        ("server_error", Out::Broken),
    ] {
        let (tell, mut shown) = unbounded_channel();
        let open = move |url: &Url| {
            let (port, state) = way_back(url);
            let target = format!("/?error={error}&error_description=no&state={state}");
            tokio::spawn(async move { tell.send(get(port, &target).await) });
        };
        assert_eq!(sign_in_with(&account, open).await, Err(out));
        let page = shown.recv().await.unwrap();
        assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
        assert!(page.contains(DONE) && !page.contains(error), "{page}");
    }
    assert_eq!(fake.asked().await, [""; 0]);
}

#[tokio::test]
async fn every_refusal_is_told_by_its_kind_and_nothing_is_kept() {
    let fake = Fake::new().await;
    let gone = || answer(404, json!({"path": PROFILE, "errorMessage": "NOT_FOUND"}));
    let refused = |number: u64| answer(401, json!({"Identity": "0", "XErr": number}));
    for (step, says, out) in [
        (XSTS, refused(2148916233), Out::NoXbox),
        (XSTS, refused(2148916235), Out::XboxRefused),
        (XSTS, refused(2148916236), Out::Age),
        (XSTS, refused(2148916229), Out::Child),
        (XSTS, refused(2148916237), Out::Child),
        (XSTS, refused(2148916238), Out::Child),
        (XSTS, refused(1), Out::XboxRefused),
        (
            XSTS,
            answer(401, json!({"XErr": "of another kind"})),
            Out::XboxRefused,
        ),
        (XSTS, answer(401, json!({})), Out::Broken),
        (LIVE, answer(400, json!({})), Out::Broken),
        (LIVE, answer(200, json!({"Token": 7})), Out::Broken),
        (LIVE, answer(200, json!({"Token": "a\"b"})), Out::Broken),
        (
            GAME,
            answer(403, json!({"errorMessage": "Invalid app"})),
            Out::Broken,
        ),
        (
            GAME,
            answer(200, json!({"access_token": "", "expires_in": 9})),
            Out::Broken,
        ),
        (OWNED, answer(401, json!({})), Out::Broken),
        (PROFILE, gone(), Out::NoName),
        (
            PROFILE,
            answer(200, json!({"id": "x", "name": "Steve"})),
            Out::Broken,
        ),
        (
            PROFILE,
            answer(200, json!({"id": ID, "name": "a\nb"})),
            Out::Broken,
        ),
        (
            TOKEN,
            answer(400, json!({"error": "invalid_client"})),
            Out::Broken,
        ),
        (TOKEN, tokens(None), Out::Broken),
        (
            TOKEN,
            ResponseTemplate::new(200).set_body_string("<p>"),
            Out::Broken,
        ),
        // Whoever has no time now is asked again later.
        (TOKEN, ResponseTemplate::new(503), Out::NotNow),
        (GAME, ResponseTemplate::new(429), Out::NotNow),
    ] {
        let told = format!("{step} {says:?}");
        fake.now(step, says).await;
        let account = fake.open();
        assert_eq!(sign_in(&account).await, Err(out), "{told}");
        assert_eq!(account.player(), None, "{told}");
        assert!(!fake.file().exists(), "{told}");
        assert_eq!(account.session().await.unwrap_err(), Out::NotSignedIn);
    }
}

#[tokio::test]
async fn the_game_is_owned_if_it_is_listed_or_there_is_a_name() {
    let bedrock = &["product_minecraft_bedrock", "game_minecraft_bedrock"][..];
    for (listed, named, out) in [
        (&[][..], false, Err(Out::NotOwned)),
        (bedrock, false, Err(Out::NotOwned)),
        (&["product_dungeons"], false, Err(Out::NotOwned)),
        (&["product_minecraft"], false, Err(Out::NoName)),
        (&["game_minecraft"], false, Err(Out::NoName)),
        // By a subscription.
        (&["product_game_pass_pc"], false, Err(Out::NoName)),
        (&["product_game_pass_ultimate"], false, Err(Out::NoName)),
        (&[], true, Ok(steve())),
        (bedrock, true, Ok(steve())),
    ] {
        let fake = Fake::new().await;
        let items: Vec<_> = listed.iter().map(|name| json!({"name": name})).collect();
        let list = answer(200, json!({"items": items}));
        fake.mock(OWNED, list)
            .with_priority(1)
            .mount(&fake.server)
            .await;
        if !named {
            let none = answer(404, json!({}));
            fake.mock(PROFILE, none)
                .with_priority(1)
                .mount(&fake.server)
                .await;
        }
        assert_eq!(sign_in(&fake.open()).await, out, "{listed:?}");
    }
}

#[tokio::test]
async fn a_service_that_does_not_answer_is_not_waited_for_without_end() {
    let fake = Fake::new().await;
    let late = xbox("live-value").set_delay(Duration::from_secs(60));
    fake.now(LIVE, late).await;
    let mut ends = fake.ends();
    ends.patience = Duration::from_millis(300);
    let account = Account::open(&fake.paths.state, ends);
    let begun = Instant::now();
    assert_eq!(sign_in(&account).await, Err(Out::NoNet));
    assert!(begun.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn an_answer_that_leads_elsewhere_is_not_followed() {
    let fake = Fake::new().await;
    for (step, status) in [(TOKEN, 307), (LIVE, 308), (PROFILE, 302)] {
        let there = format!("{}/elsewhere", fake.server.uri());
        let says = ResponseTemplate::new(status).insert_header("Location", there);
        fake.now(step, says).await;
        assert_eq!(sign_in(&fake.open()).await, Err(Out::Broken));
        let asked = fake.asked().await;
        assert!(!asked.iter().any(|one| one == "/elsewhere"), "{asked:?}");
        assert_eq!(asked.last().unwrap(), step);
    }
}

#[tokio::test]
async fn an_answer_that_is_too_long_is_not_read() {
    let fake = Fake::new().await;
    for (more, out) in [(1 << 20, Err(Out::Broken)), (1 << 19, Ok(steve()))] {
        let body = json!({"id": ID, "name": "Steve", "skins": "a".repeat(more)});
        fake.now(PROFILE, answer(200, body)).await;
        assert_eq!(sign_in(&fake.open()).await, out);
    }
}

#[tokio::test]
async fn the_next_start_signs_in_again_by_itself() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    fake.now(TOKEN, tokens(Some("refresh-value-2"))).await;
    let account = fake.open();
    let session = account.session().await.unwrap();
    assert_eq!(session.player, steve());
    assert_eq!(session.token.expose(), "game-value");
    assert_eq!(fake.asked().await, ALL);
    let sent = form(&fake.requests().await[0]);
    assert_eq!(sent["grant_type"], "refresh_token");
    assert_eq!(sent["client_id"], "4c5e4a11-4fa6-430d-b3f2-0bc4661ca045");
    assert_eq!(sent["scope"], "XboxLive.signin offline_access");
    assert_eq!(sent["refresh_token"], "refresh-value-1");
    // The new one is used from then on, also when none comes with an answer.
    fake.now(TOKEN, tokens(None)).await;
    fake.open().session().await.unwrap();
    fake.open().session().await.unwrap();
    assert_eq!(
        fake.refreshed_with().await,
        ["refresh-value-2", "refresh-value-2"]
    );
}

#[tokio::test]
async fn a_new_refresh_token_is_kept_even_if_the_next_step_fails() {
    let fake = Fake::new().await;
    let account = fake.signed_in().await;
    drop(account);
    fake.now(LIVE, ResponseTemplate::new(503)).await;
    let changed = tokens(Some("refresh-value-2"));
    fake.mock(TOKEN, changed)
        .with_priority(1)
        .mount(&fake.server)
        .await;
    let account = fake.open();
    assert_eq!(account.session().await.unwrap_err(), Out::NotNow);
    fake.now("", ResponseTemplate::new(200)).await;
    fake.open().session().await.unwrap();
    assert_eq!(fake.refreshed_with().await, ["refresh-value-2"]);
}

#[tokio::test]
async fn a_new_name_is_kept() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    fake.now(PROFILE, profile("Alex")).await;
    let account = fake.open();
    assert_eq!(account.session().await.unwrap().player.name, "Alex");
    assert_eq!(account.player().unwrap().name, "Alex");
    assert_eq!(fake.open().player().unwrap().name, "Alex");
}

#[tokio::test]
async fn without_the_internet_nothing_that_is_kept_is_lost() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let kept = fs::read(fake.file()).unwrap();
    let account = Account::open(&fake.paths.state, Ends::local(port));
    assert_eq!(account.session().await.unwrap_err(), Out::NoNet);
    assert_eq!(account.player(), Some(steve()));
    assert_eq!(fs::read(fake.file()).unwrap(), kept);
    fake.open().session().await.unwrap();
}

#[tokio::test]
async fn only_when_microsoft_says_so_has_it_expired() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    for (status, error, out) in [
        (400, "invalid_grant", Out::Expired),
        (400, "invalid_request", Out::Broken),
        (503, "invalid_grant", Out::NotNow),
    ] {
        let says = json!({"error": error, "error_description": "AADSTS"});
        fake.now(TOKEN, answer(status, says)).await;
        let account = fake.open();
        assert_eq!(account.session().await.unwrap_err(), out);
        // The name stays for the screen that asks to sign in again.
        assert_eq!(account.player(), Some(steve()));
        assert_eq!(fake.asked().await, [TOKEN]);
    }
    fake.now("", ResponseTemplate::new(200)).await;
    let account = fake.open();
    sign_in(&account).await.unwrap();
    account.session().await.unwrap();
}

#[tokio::test]
async fn a_file_that_cannot_be_read_is_nobody_signed_in() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    let whole = fs::read(fake.file()).unwrap();
    let mut changed = whole.clone();
    *changed.last_mut().unwrap() ^= 1;
    let long = [whole.clone(), vec![0; 1 << 20]].concat();
    for broken in [&b""[..], b"{}", &whole[..whole.len() / 2], &changed, &long] {
        fs::write(fake.file(), broken).unwrap();
        let account = fake.open();
        assert_eq!(account.player(), None);
        assert_eq!(account.session().await.unwrap_err(), Out::NotSignedIn);
    }
    assert_eq!(fake.asked().await, [""; 0]);
    let account = fake.open();
    sign_in(&account).await.unwrap();
    assert_eq!(fake.open().player(), Some(steve()));
}

#[tokio::test]
async fn the_file_is_closed_to_other_accounts() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    let (owner, access, user) = crate::one::tests::owner_and_access(&fake.file());
    assert_eq!(owner, user);
    assert_eq!(access.matches("(A;").count(), 3, "{access}");
    for who in [&user, "SY", "BA"] {
        assert!(access.contains(&format!(";;;{who})")), "{who}: {access}");
    }
    // And nothing is left beside it.
    assert_eq!(fake.beside(), ["account"]);
}

#[tokio::test]
async fn a_sign_in_that_cannot_be_kept_is_none() {
    let fake = Fake::new().await;
    let account = fake.open();
    fs::create_dir(fake.file()).unwrap();
    assert_eq!(sign_in(&account).await, Err(Out::Broken));
    assert_eq!(account.player(), None);
    assert!(account.sign_out().await.is_err());
}

#[tokio::test]
async fn two_at_a_time_ask_once() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    let account = Arc::new(fake.open());
    let both = [account.clone(), account].map(|account| {
        // Which also shows that it may go from thread to thread.
        tokio::spawn(async move { account.session().await })
    });
    for one in both {
        assert_eq!(one.await.unwrap().unwrap().token.expose(), "game-value");
    }
    assert_eq!(fake.asked().await, ALL);
}

#[tokio::test]
async fn a_session_with_less_than_five_minutes_left_is_renewed() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    for (seconds, times) in [(290, 2), (330, 1), (u64::MAX, 1)] {
        fake.now(GAME, game(seconds)).await;
        let account = fake.open();
        account.session().await.unwrap();
        account.session().await.unwrap();
        assert_eq!(fake.asked().await.len(), times * ALL.len(), "{seconds}");
    }
}

#[tokio::test]
async fn signing_out_leaves_nothing() {
    let fake = Fake::new().await;
    let account = fake.signed_in().await;
    account.sign_out().await.unwrap();
    assert_eq!(account.player(), None);
    assert_eq!(account.session().await.unwrap_err(), Out::NotSignedIn);
    assert_eq!(fake.beside(), [""; 0]);
    assert_eq!(fake.open().player(), None);
    // Nor is it an error if nobody was.
    account.sign_out().await.unwrap();
    assert_eq!(fake.asked().await, [""; 0]);
}

#[tokio::test]
async fn signing_out_removes_the_account_though_something_else_cannot_be_cleared() {
    let fake = Fake::new().await;
    let account = fake.signed_in().await;
    // What is left of two writes that broke off. The first cannot be removed as a file.
    let stuck = fake.file().with_file_name(".tmp1");
    let loose = fake.file().with_file_name(".tmp2");
    fs::create_dir(&stuck).unwrap();
    fs::write(&loose, "left").unwrap();
    account.sign_out().await.unwrap();
    assert_eq!(account.player(), None);
    assert_eq!(account.session().await.unwrap_err(), Out::NotSignedIn);
    assert!(!fake.file().exists() && !loose.exists());
    assert_eq!(fake.open().player(), None);
}

/// Signs in at a page that nobody answers, until it is ended. Gives where it is.
async fn waiting(account: &Arc<Account>) -> (JoinHandle<Result<Player, Out>>, u16, String) {
    let (tell, mut opened) = unbounded_channel();
    let account = account.clone();
    let signing = tokio::spawn(async move {
        let open = move |url: &Url| tell.send(way_back(url)).unwrap();
        sign_in_with(&account, open).await
    });
    let (port, state) = opened.recv().await.unwrap();
    (signing, port, state)
}

const AT_ONCE: Duration = Duration::from_secs(1);

#[tokio::test]
async fn signing_out_ends_a_page_that_is_open() {
    let fake = Fake::new().await;
    let account = Arc::new(fake.open());
    let (signing, port, state) = waiting(&account).await;
    account.sign_out().await.unwrap();
    get(port, &good(&state)).await;
    let out = timeout(AT_ONCE, signing).await.expect("it goes on");
    assert_eq!(out.unwrap(), Err(Out::NotSignedIn));
    assert_eq!(account.player(), None);
    assert_eq!(fake.beside(), [""; 0]);
    // It is not signed out for good.
    sign_in(&account).await.unwrap();
}

#[tokio::test]
async fn a_new_signing_in_ends_the_one_before() {
    let fake = Fake::new().await;
    let account = Arc::new(fake.open());
    let (first, port, state) = waiting(&account).await;
    let (second, _, _) = waiting(&account).await;
    get(port, &good(&state)).await;
    let out = timeout(AT_ONCE, first).await.expect("it goes on");
    assert_eq!(out.unwrap(), Err(Out::NotSignedIn));
    assert_eq!(fake.asked().await, [""; 0]);
    sign_in(&account).await.unwrap();
    let out = timeout(AT_ONCE, second).await.expect("it goes on");
    assert_eq!(out.unwrap(), Err(Out::NotSignedIn));
    assert_eq!(account.player(), Some(steve()));
}

#[tokio::test]
async fn signing_out_does_not_wait_for_who_is_asking() {
    let late = || xbox("live-value").set_delay(Duration::from_secs(5));
    let fake = Fake::new().await;
    fake.signed_in().await;
    fake.now(LIVE, late()).await;
    let account = fake.open();
    let mut session = Box::pin(account.session());
    tokio::select! {
        done = &mut session => panic!("{done:?}"),
        () = tokio::time::sleep(Duration::from_millis(500)) => {}
    }
    // Though nobody moves the session on meanwhile.
    let out = timeout(AT_ONCE, account.sign_out()).await;
    out.expect("it waits").unwrap();
    let out = timeout(AT_ONCE, session).await.expect("it goes on");
    assert_eq!(out.unwrap_err(), Out::NotSignedIn);
    assert_eq!(account.player(), None);
    assert_eq!(fake.beside(), [""; 0]);

    // And a signing in that has its answer already.
    fake.now(LIVE, late()).await;
    let mut signing = Box::pin(sign_in(&account));
    tokio::select! {
        done = &mut signing => panic!("{done:?}"),
        () = tokio::time::sleep(Duration::from_millis(500)) => {}
    }
    let out = timeout(AT_ONCE, account.sign_out()).await;
    out.expect("it waits").unwrap();
    let out = timeout(AT_ONCE, signing).await.expect("it goes on");
    assert_eq!(out, Err(Out::NotSignedIn));
    assert_eq!(account.player(), None);
    assert_eq!(fake.beside(), [""; 0]);
}

/// Signing out can come just between the look at whether it has and the asking.
#[tokio::test]
async fn who_asked_before_signing_out_does_not_get_the_next_account() {
    let fake = Fake::new().await;
    let account = fake.signed_in().await;
    let before = lock(&account.state).signed.clone();
    account.sign_out().await.unwrap();
    fake.now(PROFILE, profile("Alex")).await;
    sign_in(&account).await.unwrap();
    assert_eq!(account.ask(&before).await.unwrap_err(), Out::NotSignedIn);
    assert_eq!(account.session().await.unwrap().player.name, "Alex");
}

#[tokio::test]
async fn the_account_has_a_closed_folder_of_its_own() {
    let temp = tempfile::tempdir().unwrap();
    // Not closed by itself, as this one is not made by the launcher.
    let account = Account::open(temp.path(), Ends::local(1));
    let (owner, access, user) = crate::one::tests::owner_and_access(&temp.path().join("account"));
    assert_eq!(owner, user);
    assert!(access.starts_with("D:P"), "{access}");
    assert_eq!(access.matches("(A;").count(), 3, "{access}");
    drop(account);
}

#[tokio::test]
async fn a_folder_that_leads_elsewhere_is_neither_read_nor_written() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    let own = fake.file().parent().unwrap().to_path_buf();
    let elsewhere = fake.paths.root.join("elsewhere");
    fs::rename(&own, &elsewhere).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&own, &elsewhere])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let before = fs::read(elsewhere.join("account")).unwrap();
    let account = fake.open();
    assert_eq!(account.player(), None);
    assert_eq!(sign_in(&account).await, Err(Out::Broken));
    assert_eq!(account.sign_out().await, Err(Out::Broken));
    assert_eq!(fs::read(elsewhere.join("account")).unwrap(), before);
}

#[tokio::test]
async fn what_lets_everyone_in_is_closed_again() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    let own = fake.file().parent().unwrap().to_path_buf();
    let let_in = || {
        for path in [&own, &fake.file()] {
            let done = std::process::Command::new("icacls")
                .arg(path)
                .args(["/grant", "*S-1-1-0:F", "/Q"])
                .output()
                .unwrap();
            assert!(done.status.success(), "{done:?}");
        }
    };
    let is_closed = || {
        for path in [&own, &fake.file()] {
            let (_, access, _) = crate::one::tests::owner_and_access(path);
            assert!(!access.contains(";;;WD)"), "{path:?}: {access}");
        }
    };
    let_in();
    let account = fake.open();
    assert_eq!(account.player(), Some(steve()));
    is_closed();
    let_in();
    sign_in(&account).await.unwrap();
    is_closed();
}

/// Through its other name it could be read or changed from a place that is open.
#[tokio::test]
async fn a_file_with_a_second_name_is_refused() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    let other = fake.paths.root.join("other");
    fs::hard_link(fake.file(), &other).unwrap();
    let before = fs::read(&other).unwrap();
    let account = fake.open();
    assert_eq!(account.player(), None);
    assert_eq!(sign_in(&account).await, Err(Out::Broken));
    // Signing out takes the name it has here, and nothing is changed through it.
    account.sign_out().await.unwrap();
    assert!(!fake.file().exists());
    assert_eq!(fs::read(&other).unwrap(), before);
    fs::remove_file(&other).unwrap();
    assert_eq!(fake.open().player(), None);
}

#[tokio::test]
async fn what_a_broken_write_left_goes_at_the_start_and_at_signing_out() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    let left = fake.file().with_file_name(".tmpAbC123");
    fs::write(&left, "left").unwrap();
    let account = fake.open();
    assert_eq!(account.player(), Some(steve()));
    assert_eq!(fake.beside(), ["account"]);
    fs::write(&left, "left").unwrap();
    account.sign_out().await.unwrap();
    assert_eq!(fake.beside(), [""; 0]);
}

/// A folder in the place of the file stands for one that cannot be written.
#[tokio::test]
async fn a_new_refresh_token_that_cannot_be_written_is_written_later() {
    let fake = Fake::new().await;
    for at_the_end in [false, true] {
        fake.now("", ResponseTemplate::new(200)).await;
        fake.signed_in().await;
        fake.now(TOKEN, tokens(Some("refresh-value-2"))).await;
        let account = fake.open();
        fs::remove_file(fake.file()).unwrap();
        fs::create_dir(fake.file()).unwrap();
        assert!(account.session().await.unwrap().unsaved);
        // Also where nothing is asked.
        assert!(account.session().await.unwrap().unsaved);
        assert_eq!(fake.asked().await, ALL);
        fs::remove_dir(fake.file()).unwrap();
        if at_the_end {
            account.close();
        } else {
            assert!(!account.session().await.unwrap().unsaved);
            assert_eq!(fake.asked().await, ALL);
        }
        fake.now(TOKEN, tokens(None)).await;
        assert!(!fake.open().session().await.unwrap().unsaved);
        assert_eq!(fake.refreshed_with().await, ["refresh-value-2"]);
    }
}

#[tokio::test]
async fn an_unwritten_token_is_not_written_after_signing_out() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    fake.now(TOKEN, tokens(Some("refresh-value-2"))).await;
    let account = fake.open();
    fs::remove_file(fake.file()).unwrap();
    fs::create_dir(fake.file()).unwrap();
    account.session().await.unwrap();
    fs::remove_dir(fake.file()).unwrap();
    account.sign_out().await.unwrap();
    drop(account);
    assert_eq!(fake.beside(), [""; 0]);
}

#[tokio::test]
async fn a_token_that_has_run_out_is_not_handed_out() {
    let fake = Fake::new().await;
    fake.signed_in().await;
    for (seconds, good) in [(0, false), (59, false), (90, true)] {
        fake.now(GAME, game(seconds)).await;
        assert_eq!(fake.open().session().await.is_ok(), good, "{seconds}");
    }
    // The time the other steps take counts too.
    fake.now(GAME, game(61)).await;
    let slow = profile("Steve").set_delay(Duration::from_secs(2));
    fake.mock(PROFILE, slow)
        .with_priority(1)
        .mount(&fake.server)
        .await;
    assert_eq!(fake.open().session().await.unwrap_err(), Out::Broken);
    // And that of a write that has to wait for the disk.
    fake.now(GAME, game(61)).await;
    let account = fake.open();
    fs::remove_file(fake.file()).unwrap();
    fs::create_dir(fake.file()).unwrap();
    assert_eq!(account.session().await.unwrap_err(), Out::Broken);
    fs::remove_dir(fake.file()).unwrap();
    // Who it is has been seen all the same.
    fake.now(GAME, game(0)).await;
    let account = fake.open();
    assert_eq!(sign_in(&account).await, Ok(steve()));
    assert_eq!(account.session().await.unwrap_err(), Out::Broken);
}

#[tokio::test]
async fn no_debug_text_tells_where_the_file_is() {
    let fake = Fake::new().await;
    let account = fake.signed_in().await;
    let text = format!("{account:?}");
    for part in ["state", "oli-launcher", "Steve"] {
        assert!(!text.contains(part), "{text}");
    }
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Log;

    fn make_writer(&'a self) -> Log {
        self.clone()
    }
}

#[tokio::test]
async fn no_value_is_in_a_log_a_debug_text_or_readable_in_the_file() {
    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(log.clone())
        .finish();
    let _only_here = tracing::subscriber::set_default(subscriber);
    // While there is only one, a line that a test on another thread comes to first is
    // held to be wanted by nobody.
    let _another = tracing::Dispatch::new(tracing_subscriber::registry());
    let fake = Fake::new().await;
    let account = fake.open();
    let mut state = String::new();
    let open = |url: &Url| {
        state = way_back(url).1;
        browser().0(url);
    };
    sign_in_with(&account, open).await.unwrap();
    let session = account.session().await.unwrap();
    let mut texts = vec![format!("{account:?} {session:?} {:?}", fake.ends())];
    texts.push(String::from_utf8_lossy(&fs::read(fake.file()).unwrap()).into_owned());
    // Answers that hold a value where none is looked for, or are of the wrong kind.
    let echo = json!({"error": "refresh-value-1", "Token": ["live-value"], "XErr": "xsts-value",
        "access_token": {"game-value": 1}, "id": "game-value", "name": "game-value"});
    for step in ALL {
        for status in [200, 400, 503] {
            fake.now(step, answer(status, echo.clone())).await;
            // Whether the list holds a game is not told by its other words.
            if let Err(out) = fake.open().session().await {
                texts.push(format!("{out:?}"));
            }
        }
    }
    texts.push(String::from_utf8(log.0.lock().unwrap().clone()).unwrap());
    let log = texts.last().unwrap();
    assert!(log.contains("signing in"), "{log}");
    for text in &texts {
        for secret in SECRETS.iter().copied().chain([state.as_str()]) {
            assert!(!text.contains(secret), "{secret}: {text}");
        }
    }
    // The name may be in a debug text, but in no log.
    assert!(texts[1..].iter().all(|text| !text.contains("Steve")));
}

#[test]
fn the_real_services_are_asked_by_https_only() {
    let ends = Ends::real();
    let text = format!("{ends:?}");
    assert_eq!(text.matches("https://").count(), 4, "{text}");
    assert!(!text.contains("http://"), "{text}");
}

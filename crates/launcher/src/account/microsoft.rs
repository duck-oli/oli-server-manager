//! Signing in with Microsoft: the page in the user's browser, the door on this PC
//! where the browser brings the answer, and the tokens given for it. The password
//! never comes near the launcher.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aws_lc_rs::rand;
use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use reqwest::StatusCode;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;
use url::{Url, form_urlencoded};
use windows_sys::Win32::Networking::WinSock::{WSAEADDRNOTAVAIL, WSAEAFNOSUPPORT};
use zeroize::Zeroizing;

use super::{Asker, Ends, Out, Token, parse};

/// The number of the app at Microsoft. It is no secret.
const APP: &str = "4c5e4a11-4fa6-430d-b3f2-0bc4661ca045";
const SCOPE: &str = "XboxLive.signin offline_access";
/// How long the user has in the browser. Who has no account yet makes one there.
const DOOR_LIMIT: Duration = Duration::from_secs(30 * 60);
/// The longest first line of a request.
const MAX_LINE: usize = 8 << 10;
/// How many may stand at the door at a time. Browsers open connections ahead.
const MAX_GUESTS: usize = 32;
/// How long one of them has to say what it wants.
const GUEST_LIMIT: Duration = Duration::from_secs(2);
/// How long the rest of what a browser sends is read after it has its page. If it
/// were not, Windows would cut the connection, and with it perhaps the page.
const REST_LIMIT: Duration = Duration::from_secs(1);
/// How many ports are tried for one that is free on both addresses.
const TRIES: usize = 10;

/// The page of who brought an answer. Whether the sign-in comes of it is not known
/// yet, so it says only where that is told.
const PAGE: &str = "<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\">\
    <title>oli launcher</title><p>런처로 돌아가세요</p></html>";

/// What the browser brought, and what else the token is asked for with.
pub(super) struct Brought {
    code: Token,
    verifier: Token,
    back: String,
}

pub(super) struct Tokens {
    pub access: Token,
    /// The one to use the next time. Without it the one before goes on.
    pub refresh: Option<Token>,
}

#[derive(Deserialize)]
struct Given {
    access_token: Token,
    refresh_token: Option<Token>,
}

#[derive(Deserialize)]
struct Refused {
    error: String,
}

/// Opens the page and waits for the answer. The door is closed once this returns or
/// is dropped.
pub(super) async fn page(ends: &Ends, open: impl FnOnce(&Url)) -> Result<Brought, Out> {
    let door = Door::open().await.map_err(|_| {
        tracing::warn!("signing in: no port is free");
        Out::Broken
    })?;
    let state = random()?;
    let verifier = random()?;
    let back = format!("http://localhost:{}", door.port);
    let mut url = Url::parse(&format!("{}/authorize", login(ends))).map_err(|_| Out::Broken)?;
    url.query_pairs_mut()
        .append_pair("client_id", APP)
        .append_pair("response_type", "code")
        .append_pair("response_mode", "query")
        .append_pair("redirect_uri", &back)
        .append_pair("scope", SCOPE)
        .append_pair("state", state.expose())
        .append_pair("code_challenge", &challenge(&verifier))
        .append_pair("code_challenge_method", "S256")
        .append_pair("prompt", "select_account");
    open(&url);
    let answer = timeout(DOOR_LIMIT, door.answer(&state)).await;
    match answer.map_err(|_| Out::NotSignedIn)? {
        Answer::Code(code) => Ok(Brought {
            code,
            verifier,
            back,
        }),
        Answer::Declined => Err(Out::NotSignedIn),
        Answer::Failed => {
            tracing::warn!("signing in: Microsoft's page ended with an error");
            Err(Out::Broken)
        }
    }
}

/// The first tokens, for what the browser brought.
pub(super) async fn begin(asker: &Asker, brought: &Brought) -> Result<Tokens, Out> {
    let form = [
        ("client_id", APP),
        ("grant_type", "authorization_code"),
        ("code", brought.code.expose()),
        ("code_verifier", brought.verifier.expose()),
        ("redirect_uri", &brought.back),
        ("scope", SCOPE),
    ];
    tokens(asker, &form).await
}

/// New tokens without the user.
pub(super) async fn again(asker: &Asker, refresh: &Token) -> Result<Tokens, Out> {
    let form = [
        ("client_id", APP),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh.expose()),
        ("scope", SCOPE),
    ];
    tokens(asker, &form).await
}

async fn tokens(asker: &Asker, form: &[(&str, &str)]) -> Result<Tokens, Out> {
    let url = format!("{}/token", login(&asker.ends));
    let request = asker.post(url, "application/x-www-form-urlencoded", written(form));
    let said = asker.ask("Microsoft", request).await?;
    if said.status == StatusCode::BAD_REQUEST
        && parse::<Refused>(&said.body).is_ok_and(|refused| refused.error == "invalid_grant")
    {
        return Err(Out::Expired);
    }
    let given: Given = said.good()?;
    Ok(Tokens {
        access: given.access_token,
        refresh: given.refresh_token,
    })
}

fn written(form: &[(&str, &str)]) -> Zeroizing<Vec<u8>> {
    // Large enough from the start, as what a buffer leaves when it grows is not wiped.
    let most = form
        .iter()
        .map(|(name, value)| 3 * (name.len() + value.len()) + 2);
    let mut body = form_urlencoded::Serializer::new(String::with_capacity(most.sum()));
    body.extend_pairs(form);
    Zeroizing::new(body.finish().into_bytes())
}

fn login(ends: &Ends) -> String {
    format!("{}/consumers/oauth2/v2.0", ends.login)
}

/// 32 bytes that nobody can guess, in letters that an address can hold.
fn random() -> Result<Token, Out> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    rand::fill(&mut *bytes).map_err(|_| Out::Broken)?;
    Token::new(BASE64_URL_SAFE_NO_PAD.encode(*bytes)).ok_or(Out::Broken)
}

/// What the page is told of the verifier, which only the one who asks for the token
/// can show (RFC 7636).
fn challenge(verifier: &Token) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.expose()))
}

enum Answer {
    Code(Token),
    /// The user said no.
    Declined,
    Failed,
}

struct Door {
    port: u16,
    four: TcpListener,
    /// `localhost` may lead a browser here first. Not on every PC.
    six: Option<TcpListener>,
}

impl Door {
    async fn open() -> io::Result<Door> {
        Door::with(|port| std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, port)))
    }

    /// `six` opens a port of ::1.
    fn with(six: impl Fn(u16) -> io::Result<std::net::TcpListener>) -> io::Result<Door> {
        let listen = |listener: std::net::TcpListener| {
            listener.set_nonblocking(true)?;
            TcpListener::from_std(listener)
        };
        let mut tries = 0;
        loop {
            tries += 1;
            let four = listen(std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?)?;
            let port = four.local_addr()?.port();
            let six = match six(port).and_then(listen) {
                Ok(six) => Some(six),
                // The browser would bring the answer to whoever has it.
                Err(error) if tries < TRIES && is_taken(&error) => continue,
                Err(error) if is_missing(&error) => None,
                Err(error) => return Err(error),
            };
            return Ok(Door { port, four, six });
        }
    }

    /// The first answer that knows `state`. Everything else gets a 404.
    async fn answer(&self, state: &Token) -> Answer {
        let taken = Arc::new(AtomicBool::new(false));
        // Those that are left end with this.
        let mut guests = JoinSet::new();
        loop {
            let full = guests.len() >= MAX_GUESTS;
            let came = tokio::select! {
                Some(done) = guests.join_next() => match done {
                    Ok(Some(answer)) => return answer,
                    _ => continue,
                },
                came = self.next(), if !full => came,
            };
            match came {
                Ok(stream) => {
                    guests.spawn(serve(stream, state.clone(), taken.clone()));
                }
                // Such as a connection that was given up before it was taken.
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }

    async fn next(&self) -> io::Result<TcpStream> {
        let six = async {
            match &self.six {
                Some(six) => six.accept().await,
                None => std::future::pending().await,
            }
        };
        let (stream, _) = tokio::select! {
            came = self.four.accept() => came,
            came = six => came,
        }?;
        Ok(stream)
    }
}

/// Windows refuses access to a port that another program has for itself alone.
fn is_taken(error: &io::Error) -> bool {
    use io::ErrorKind::{AddrInUse, PermissionDenied};
    matches!(error.kind(), AddrInUse | PermissionDenied)
}

/// Whether the PC has no IPv6, so that `localhost` leads nowhere else.
fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(WSAEAFNOSUPPORT | WSAEADDRNOTAVAIL)
    )
}

/// Reads one request and answers it. `taken` is set by the one that is the answer.
async fn serve(mut stream: TcpStream, state: Token, taken: Arc<AtomicBool>) -> Option<Answer> {
    let line = timeout(GUEST_LIMIT, first_line(&mut stream)).await.ok()?;
    let answer = line
        .and_then(|line| read(&line, &state))
        .filter(|_| !taken.swap(true, Ordering::AcqRel));
    let (status, page) = match &answer {
        Some(_) => ("200 OK", PAGE),
        None => ("404 Not Found", ""),
    };
    let text = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nContent-Security-Policy: default-src 'none'\r\n\
         Referrer-Policy: no-referrer\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    // The answer counts even if the browser does not wait for its page.
    let _ = timeout(REST_LIMIT, async {
        stream.write_all(text.as_bytes()).await?;
        stream.shutdown().await?;
        let mut rest = Zeroizing::new([0u8; 4096]);
        while stream.read(&mut *rest).await? > 0 {}
        io::Result::Ok(())
    })
    .await;
    answer
}

/// `None` if there is none, or it is too long.
async fn first_line(stream: &mut TcpStream) -> Option<Zeroizing<Vec<u8>>> {
    let mut line = Zeroizing::new(vec![0; MAX_LINE]);
    let mut filled = 0;
    loop {
        let read = stream.read(&mut line[filled..]).await.ok()?;
        if read == 0 {
            return None;
        }
        let end = line[filled..filled + read]
            .iter()
            .position(|byte| *byte == b'\n');
        if let Some(end) = end {
            line.truncate(filled + end);
            return Some(line);
        }
        filled += read;
    }
}

/// The answer in a request, if it is the one that was asked for: with the right
/// `state` and either a code or an error, all of it once.
fn read(line: &[u8], state: &Token) -> Option<Answer> {
    let line = std::str::from_utf8(line).ok()?;
    let target = line.trim_end_matches('\r').strip_prefix("GET /?")?;
    let query = target.strip_suffix(" HTTP/1.1")?;
    let (mut states, mut results) = (Vec::new(), Vec::new());
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        // Also what is no token is counted.
        let value = Token::new(value.into_owned());
        match &*name {
            "state" => states.push(value),
            "code" => results.push(value.map(Answer::Code)),
            "error" => results.push(value.map(|error| match error.expose() {
                "access_denied" => Answer::Declined,
                _ => Answer::Failed,
            })),
            _ => {}
        }
    }
    let [Some(brought)] = &states[..] else {
        return None;
    };
    if brought != state || results.len() != 1 {
        return None;
    }
    results.pop()?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_that_of_the_standard() {
        // RFC 7636, appendix B.
        let verifier = Token::new("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
        assert_eq!(
            challenge(&verifier.unwrap()),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[tokio::test]
    async fn a_port_that_is_taken_on_the_other_localhost_opens_no_door() {
        // Address in use, access denied, and what is none of both.
        for error in [10048, 10013, 10055] {
            let door = Door::with(|_| Err(io::Error::from_raw_os_error(error)));
            assert!(door.is_err(), "{error}");
        }
        // Only the first ones are.
        let tries = std::cell::Cell::new(0);
        let door = Door::with(|port| {
            tries.set(tries.get() + 1);
            match tries.get() {
                1..=3 => Err(io::Error::from_raw_os_error(10048)),
                _ => std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, port)),
            }
        });
        assert!(door.unwrap().six.is_some());
        // A PC without IPv6.
        for error in [10047, 10049] {
            let door = Door::with(|_| Err(io::Error::from_raw_os_error(error)));
            assert!(door.unwrap().six.is_none(), "{error}");
        }
    }

    #[test]
    fn an_answer_has_one_code_or_one_error() {
        let state = Token::new("right".into()).unwrap();
        let taken = |query: &str| {
            let line = format!("GET /?{query} HTTP/1.1\r");
            read(line.as_bytes(), &state).is_some()
        };
        assert!(taken("code=a&state=right"));
        assert!(taken("error=a&state=right"));
        for query in [
            "state=right",
            "code=a&error=a&state=right",
            "code=a&code=a&state=right",
            "code=a&code=&state=right",
            "code=&error=a&state=right",
            "code=a%20b&error=a&state=right",
            "code=a&code=b&error=a&state=right",
            "error=a&error=b&code=a&state=right",
            "error=a&error=&state=right",
            "code=a&state=right&state=",
            "code=a&state=wrong",
        ] {
            assert!(!taken(query), "{query}");
        }
    }
}

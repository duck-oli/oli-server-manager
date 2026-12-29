//! Who plays: signing in with Microsoft in the user's browser, and by itself from
//! then on. Kept are only the token for that and the player; the token for the game
//! is in memory alone. No value of signing in gets into a log, an error or a debug
//! text: what goes wrong is told by its kind, see [`Out`].

use std::fmt;
use std::fs;
use std::hint::black_box;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use reqwest::header::CONTENT_TYPE;
use reqwest::{RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, de};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use self::kept::Kept;
use crate::Result;
use crate::paths::APP_ID;

mod kept;
mod microsoft;
mod minecraft;
#[cfg(test)]
mod tests;

const FILE: &str = "account";
/// How long a session has to be good for still.
const ENOUGH: Duration = Duration::from_secs(5 * 60);
/// How long a service has for its whole answer.
const PATIENCE: Duration = Duration::from_secs(30);
/// The longest answer that is read.
const MAX_ANSWER: usize = 1 << 20;
/// The longest token that is taken. They have two or three KB.
const MAX_TOKEN: usize = 16 << 10;
const MAX_PLAYER_NAME: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    pub name: String,
    pub id: Uuid,
}

impl Player {
    /// The name goes to the screen and to the game, so it is one word.
    fn new(name: String, id: &str) -> Option<Player> {
        let is_name = (1..=MAX_PLAYER_NAME).contains(&name.len())
            && name.bytes().all(|byte| byte.is_ascii_graphic());
        let id = id.parse().ok()?;
        is_name.then_some(Player { name, id })
    }
}

/// What nobody else may see. It is wiped when it is dropped and shows itself in no
/// debug text.
#[derive(Clone)]
pub struct Token(Zeroizing<String>);

impl Token {
    /// Takes letters that need no care in JSON, in a header or for a program: seen
    /// ones of ASCII without `"` and `\`.
    fn new(text: String) -> Option<Token> {
        let text = Zeroizing::new(text);
        let is_one = (1..=MAX_TOKEN).contains(&text.len())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'));
        is_one.then_some(Token(text))
    }

    /// The value itself, for the one it is meant for.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Without ending early, so that the time taken tells nothing of where two differ.
impl PartialEq for Token {
    fn eq(&self, other: &Token) -> bool {
        let mut differ = self.0.len() ^ other.0.len();
        for (one, two) in self.0.bytes().zip(other.0.bytes()) {
            differ |= usize::from(black_box(one ^ two));
        }
        black_box(differ) == 0
    }
}

impl Eq for Token {}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

impl<'de> Deserialize<'de> for Token {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Token, D::Error> {
        Token::new(String::deserialize(from)?).ok_or_else(|| de::Error::custom("no token"))
    }
}

/// What the game is started with.
#[derive(Debug, Clone)]
pub struct Session {
    pub player: Player,
    pub token: Token,
}

/// Why there is no session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Out {
    /// Nobody is, or the user gave up signing in, or took too long for it.
    NotSignedIn,
    /// Microsoft wants the user to sign in again.
    Expired,
    /// The account has no Minecraft.
    NotOwned,
    /// The account has the game, but no name in it yet.
    NoName,
    /// Xbox does not let the account in, such as that of a child.
    XboxRefused,
    /// A service cannot be reached, or has no time now. What is kept stays.
    NoNet,
    /// A service said something else than it should, or the account cannot be kept.
    Broken,
}

/// Where the services are.
#[derive(Debug, Clone)]
pub struct Ends {
    login: String,
    live: String,
    xsts: String,
    game: String,
    /// All of them are this PC, for a test.
    local: bool,
    patience: Duration,
}

impl Ends {
    pub fn real() -> Ends {
        Ends {
            login: "https://login.microsoftonline.com".into(),
            live: "https://user.auth.xboxlive.com".into(),
            xsts: "https://xsts.auth.xboxlive.com".into(),
            game: "https://api.minecraftservices.com".into(),
            local: false,
            patience: PATIENCE,
        }
    }

    /// What stands for all of them at a port of 127.0.0.1, for tests. Only there is
    /// anything asked without TLS.
    pub fn local(port: u16) -> Ends {
        let here = format!("http://127.0.0.1:{port}");
        Ends {
            login: here.clone(),
            live: here.clone(),
            xsts: here.clone(),
            game: here,
            local: true,
            patience: PATIENCE,
        }
    }
}

/// A session, and until when the game's services take its token.
#[derive(Debug)]
struct Live {
    session: Session,
    until: Instant,
}

/// The one account of the launcher.
#[derive(Debug)]
pub struct Account {
    file: PathBuf,
    ends: Ends,
    kept: Mutex<Option<Kept>>,
    /// Whoever asks for a session holds it until there is one, so that two at a time
    /// ask once.
    live: tokio::sync::Mutex<Option<Live>>,
}

impl Account {
    /// `state` is a folder that no other account of the PC gets into, as
    /// [`Paths::make`](crate::paths::Paths::make) makes it. If what is kept there
    /// cannot be read, nobody is signed in.
    pub fn open(state: &Path, ends: Ends) -> Account {
        let file = state.join(FILE);
        Account {
            kept: Mutex::new(kept::read(&file)),
            file,
            ends,
            live: tokio::sync::Mutex::default(),
        }
    }

    /// Who is signed in, as far as is known here: nobody is asked.
    pub fn player(&self) -> Option<Player> {
        self.kept().as_ref().map(|kept| kept.player.clone())
    }

    /// `open` gets the address for the user's browser. Who was signed in before is
    /// so until this has succeeded, also if it is given up by `cancel`, which is
    /// [`Out::NotSignedIn`].
    pub async fn sign_in(
        &self,
        open: impl FnOnce(&Url),
        cancel: &CancellationToken,
    ) -> Result<Player, Out> {
        if cancel.is_cancelled() {
            return Err(Out::NotSignedIn);
        }
        let work = async {
            let brought = microsoft::page(&self.ends, open).await?;
            // Only now: the user may take minutes for the page.
            let held = self.live.lock().await;
            let asker = Asker::new(&self.ends)?;
            let tokens = microsoft::begin(&asker, &brought).await?;
            // Without it the user would have to sign in every day.
            let refresh = tokens.refresh.ok_or(Out::Broken)?;
            let live = minecraft::enter(&asker, &tokens.access).await?;
            Ok((held, live, refresh))
        };
        let (mut held, live, refresh) = cancel
            .run_until_cancelled(work)
            .await
            .unwrap_or(Err(Out::NotSignedIn))?;
        let player = live.session.player.clone();
        let kept = Kept {
            refresh,
            player: player.clone(),
        };
        kept::write(&self.file, &kept)?;
        *self.kept() = Some(kept);
        *held = Some(live);
        Ok(player)
    }

    /// What the game is started with. Asks the services only if what is in memory is
    /// not good for five more minutes.
    pub async fn session(&self) -> Result<Session, Out> {
        let mut held = self.live.lock().await;
        if let Some(live) = &*held
            && live.until > Instant::now() + ENOUGH
        {
            return Ok(live.session.clone());
        }
        *held = None;
        let mut kept = self.kept().clone().ok_or(Out::NotSignedIn)?;
        let asker = Asker::new(&self.ends)?;
        let tokens = microsoft::again(&asker, &kept.refresh).await?;
        if let Some(refresh) = tokens.refresh {
            // Before anything else, as the old one may not be good any more.
            kept.refresh = refresh;
            self.keep(&kept);
        }
        let live = minecraft::enter(&asker, &tokens.access).await?;
        if live.session.player != kept.player {
            kept.player = live.session.player.clone();
            self.keep(&kept);
        }
        let session = live.session.clone();
        *held = Some(live);
        Ok(session)
    }

    /// Forgets the account. If that fails, it is signed in still.
    pub async fn sign_out(&self) -> Result<()> {
        // What signs in now would write the file again.
        let mut held = self.live.lock().await;
        match fs::remove_file(&self.file) {
            Err(source) if source.kind() != ErrorKind::NotFound => {
                let path = self.file.clone();
                return Err(mcsm_core::Error::Io { path, source }.into());
            }
            _ => {}
        }
        *held = None;
        *self.kept() = None;
        Ok(())
    }

    /// If it cannot be written, which is in the log, the game can be played all the
    /// same, and it is known until the launcher ends.
    fn keep(&self, kept: &Kept) {
        let _ = kept::write(&self.file, kept);
        *self.kept() = Some(kept.clone());
    }

    fn kept(&self) -> MutexGuard<'_, Option<Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Asks the services, for one signing in.
struct Asker {
    client: reqwest::Client,
    ends: Ends,
}

/// What a service said, whether it was what was asked for or not.
struct Said {
    step: &'static str,
    status: StatusCode,
    body: Zeroizing<Vec<u8>>,
}

impl Asker {
    fn new(ends: &Ends) -> Result<Asker, Out> {
        let client = reqwest::Client::builder()
            .user_agent(format!("{APP_ID}/{}", env!("CARGO_PKG_VERSION")))
            // What is sent is for the one it is sent to.
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .https_only(!ends.local)
            .timeout(ends.patience);
        let client = if ends.local {
            client.no_proxy()
        } else {
            client
        };
        Ok(Asker {
            client: client.build().map_err(|_| Out::Broken)?,
            ends: ends.clone(),
        })
    }

    /// `body` is wiped once it is sent.
    fn post(&self, url: String, kind: &'static str, body: Zeroizing<Vec<u8>>) -> RequestBuilder {
        self.client
            .post(url)
            .header(CONTENT_TYPE, kind)
            .body(Bytes::from_owner(body))
    }

    /// `step` is for the log. The errors of the client are not told on: they name
    /// addresses.
    async fn ask(&self, step: &'static str, request: RequestBuilder) -> Result<Said, Out> {
        let request = request.header(reqwest::header::ACCEPT, "application/json");
        let mut response = request.send().await.map_err(|error| {
            tracing::warn!(step, "signing in: no answer");
            if error.is_builder() {
                Out::Broken
            } else {
                Out::NoNet
            }
        })?;
        let status = response.status();
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            tracing::warn!(step, status = status.as_u16(), "signing in: not now");
            return Err(Out::NoNet);
        }
        // Large enough from the start, as what a buffer leaves when it grows is not
        // wiped.
        let mut body = Zeroizing::new(Vec::with_capacity(MAX_ANSWER));
        while let Some(chunk) = response.chunk().await.map_err(|_| {
            tracing::warn!(step, "signing in: the answer broke off");
            Out::NoNet
        })? {
            if body.len() + chunk.len() > MAX_ANSWER {
                tracing::warn!(step, "signing in: the answer is too long");
                return Err(Out::Broken);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Said { step, status, body })
    }
}

impl Said {
    /// What was asked for.
    fn good<T: DeserializeOwned>(&self) -> Result<T, Out> {
        let good = if self.status.is_success() {
            parse(&self.body)
        } else {
            Err(Out::Broken)
        };
        good.inspect_err(|_| {
            let (step, status) = (self.step, self.status.as_u16());
            tracing::warn!(step, status, "signing in: not what was asked for");
        })
    }
}

/// Without the reason why not: it can quote what is there.
fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Out> {
    serde_json::from_slice(body).map_err(|_| Out::Broken)
}

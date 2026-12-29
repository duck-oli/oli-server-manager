//! Who plays: signing in with Microsoft in the user's browser, and by itself from
//! then on. Kept are only the token for that and the player; the token for the game
//! is in memory alone. No value of signing in gets into a log, an error or a debug
//! text: what goes wrong is told by its kind, see [`Out`].

use std::fmt;
use std::hint::black_box;
use std::path::Path;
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

use self::kept::{Kept, Place};
use crate::Result;
use crate::paths::APP_ID;

mod kept;
mod microsoft;
mod minecraft;
#[cfg(test)]
mod tests;

/// How long a session has to be good for still.
const ENOUGH: Duration = Duration::from_secs(5 * 60);
/// How long a new one has to be: the game needs a moment to begin.
const LEAST: Duration = Duration::from_secs(60);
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
    /// The game can be played, but what signs in the next time could not be written
    /// yet: if that does not come about until the launcher ends, the user may have to
    /// sign in again. Every call of [`Account::session`] tries it.
    pub unsaved: bool,
}

/// Why there is no session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Out {
    /// Nobody is, or the user gave up signing in, took too long for it, began anew or
    /// signed out meanwhile.
    NotSignedIn,
    /// Microsoft wants the user to sign in again.
    Expired,
    /// The account has no Minecraft.
    NotOwned,
    /// The account has the game, but no name in it yet.
    NoName,
    /// The account was never used with Xbox, as any that is new.
    NoXbox,
    /// It is a child's, and a parent has to allow it.
    Child,
    /// Xbox wants to know the age first, as in Korea.
    Age,
    /// Xbox does not let the account in for another reason, such as its country.
    XboxRefused,
    /// A service cannot be reached. What is kept stays.
    NoNet,
    /// A service has no time now, or it could not be told how it stands. The same.
    NotNow,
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

impl Live {
    fn lasts(&self, time: Duration) -> bool {
        self.until > Instant::now() + time
    }
}

/// The one account of the launcher.
pub struct Account {
    place: Place,
    ends: Ends,
    /// Held while the file is written, but never while something is asked.
    state: Mutex<State>,
    /// Who is signed in, for the screen, which must not wait for a disk.
    player: Mutex<Option<Player>>,
    /// Whoever asks the services holds it, so that two at a time ask once.
    turn: tokio::sync::Mutex<()>,
}

struct State {
    kept: Option<Kept>,
    /// `kept` is newer than the file.
    unsaved: bool,
    live: Option<Live>,
    /// Cancelled by signing out. What was begun before that changes nothing any more.
    signed: CancellationToken,
    /// That of the signing in under way: cancelled by the next one, and with `signed`.
    signing: CancellationToken,
}

/// The file has a path with the user's name, and the player is nobody's business.
impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Account").finish_non_exhaustive()
    }
}

impl Account {
    /// The account has a folder of its own in `state`, which is made so that no other
    /// account of the PC gets into it. If what is kept there cannot be read, nobody is
    /// signed in.
    pub fn open(state: &Path, ends: Ends) -> Account {
        let place = Place::new(state);
        let kept = place.read();
        let signed = CancellationToken::new();
        Account {
            place,
            ends,
            player: Mutex::new(kept.as_ref().map(|kept| kept.player.clone())),
            state: Mutex::new(State {
                kept,
                unsaved: false,
                live: None,
                signing: signed.child_token(),
                signed,
            }),
            turn: tokio::sync::Mutex::default(),
        }
    }

    /// Who is signed in, as far as is known here: nobody is asked.
    pub fn player(&self) -> Option<Player> {
        lock(&self.player).clone()
    }

    /// `open` gets the address for the user's browser. Who was signed in before is
    /// so until this has succeeded. One that is under way already is ended by this.
    /// That one, and one that is given up by `cancel` or ended by signing out, is
    /// [`Out::NotSignedIn`].
    pub async fn sign_in(
        &self,
        open: impl FnOnce(&Url),
        cancel: &CancellationToken,
    ) -> Result<Player, Out> {
        if cancel.is_cancelled() {
            return Err(Out::NotSignedIn);
        }
        let mine = {
            let mut state = lock(&self.state);
            state.signing.cancel();
            state.signing = state.signed.child_token();
            state.signing.clone()
        };
        let work = async {
            let brought = microsoft::page(&self.ends, open).await?;
            // Only now: the user may take minutes for the page.
            let _turn = self.turn.lock().await;
            let asker = Asker::new(&self.ends)?;
            let tokens = microsoft::begin(&asker, &brought).await?;
            // Without it the user would have to sign in every day.
            let refresh = tokens.refresh.ok_or(Out::Broken)?;
            let live = minecraft::enter(&asker, &tokens.access).await?;
            let player = live.session.player.clone();
            let kept = Kept {
                refresh,
                player: player.clone(),
            };

            let mut state = lock(&self.state);
            if mine.is_cancelled() || cancel.is_cancelled() {
                return Err(Out::NotSignedIn);
            }
            self.place.write(&kept)?;
            *state = State {
                kept: Some(kept),
                unsaved: false,
                live: live.lasts(LEAST).then_some(live),
                signed: state.signed.clone(),
                signing: state.signing.clone(),
            };
            *lock(&self.player) = Some(player.clone());
            Ok(player)
        };
        let ended = mine.run_until_cancelled(cancel.run_until_cancelled(work));
        ended.await.flatten().unwrap_or(Err(Out::NotSignedIn))
    }

    /// What the game is started with. Asks the services only if what is in memory is
    /// not good for five more minutes. Signing out ends it with [`Out::NotSignedIn`].
    pub async fn session(&self) -> Result<Session, Out> {
        let signed = lock(&self.state).signed.clone();
        let session = signed.run_until_cancelled(self.ask(&signed)).await;
        session.unwrap_or(Err(Out::NotSignedIn))
    }

    async fn ask(&self, signed: &CancellationToken) -> Result<Session, Out> {
        let _turn = self.turn.lock().await;
        let mut kept = {
            let mut state = lock(&self.state);
            // What is in memory may be the next account's by now.
            if signed.is_cancelled() {
                return Err(Out::NotSignedIn);
            }
            self.save(&mut state);
            if let Some(live) = &state.live
                && live.lasts(ENOUGH)
            {
                return Ok(state.session(live));
            }
            state.live = None;
            state.kept.clone().ok_or(Out::NotSignedIn)?
        };
        let asker = Asker::new(&self.ends)?;
        let tokens = microsoft::again(&asker, &kept.refresh).await?;
        if let Some(refresh) = tokens.refresh {
            // Before anything else, as the old one may not be good any more.
            kept.refresh = refresh;
            self.keep(signed, &kept)?;
        }
        let live = minecraft::enter(&asker, &tokens.access).await?;
        if live.session.player != kept.player {
            kept.player = live.session.player.clone();
            self.keep(signed, &kept)?;
        }
        let mut state = lock(&self.state);
        if signed.is_cancelled() {
            return Err(Out::NotSignedIn);
        }
        self.save(&mut state);
        // Last, as a write may have waited for the disk.
        if !live.lasts(LEAST) {
            tracing::warn!("signing in: the token for the game has run out already");
            return Err(Out::Broken);
        }
        let session = state.session(&live);
        state.live = Some(live);
        Ok(session)
    }

    /// Forgets the account. What signs in or asks for a session now is ended and not
    /// waited for. If it fails, the account is signed in still.
    pub async fn sign_out(&self) -> Result<(), Out> {
        let mut state = lock(&self.state);
        state.signed.cancel();
        state.signed = CancellationToken::new();
        state.signing = state.signed.child_token();
        self.place.clear()?;
        state.kept = None;
        state.unsaved = false;
        state.live = None;
        *lock(&self.player) = None;
        Ok(())
    }

    /// Writes what could not be written before, for the end of the launcher. Dropping
    /// the account does it too.
    pub fn close(&self) {
        self.save(&mut lock(&self.state));
    }

    /// Takes what is new of the account, unless it was signed out meanwhile.
    fn keep(&self, signed: &CancellationToken, kept: &Kept) -> Result<(), Out> {
        let mut state = lock(&self.state);
        if signed.is_cancelled() {
            return Err(Out::NotSignedIn);
        }
        state.kept = Some(kept.clone());
        state.unsaved = true;
        self.save(&mut state);
        *lock(&self.player) = Some(kept.player.clone());
        Ok(())
    }

    fn save(&self, state: &mut State) {
        if let Some(kept) = &state.kept
            && state.unsaved
        {
            state.unsaved = self.place.write(kept).is_err();
        }
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        self.close();
    }
}

impl State {
    fn session(&self, live: &Live) -> Session {
        Session {
            unsaved: self.unsaved,
            ..live.session.clone()
        }
    }
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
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
            return Err(Out::NotNow);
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

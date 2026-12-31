//! Requests to the outside and verified downloads.

pub(crate) mod handle;
mod public;

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use md5::Md5;
use reqwest::Url;
use reqwest::header::{
    CONTENT_RANGE, ETAG, HeaderMap, HeaderName, HeaderValue, IF_RANGE, LAST_MODIFIED, RANGE,
};
use reqwest::redirect::Policy;
use sha1::Sha1;
use sha2::digest::DynDigest;
use sha2::{Sha256, Sha512};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
};

pub(crate) use handle::{full_name, long_path};
pub(crate) use public::may_ask;

use crate::paths::Paths;
use crate::{APP_ID, Error, Result};

/// Waits before the first, second and third retry of a download.
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
/// Longest silence accepted while connecting or reading. A whole download may
/// take any time.
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long the size of a file may take to learn: without it the progress shows
/// no full size, and nothing else is lost.
const SIZE_TIMEOUT: Duration = Duration::from_secs(10);
/// How much is written to a file in one piece, if so much is there.
const AT_ONCE: usize = 256 * 1024;
/// What an answer of somebody on the way counts as.
const BAD_GATEWAY: u16 = 502;
/// How often a request may be sent on to another address.
const MAX_REDIRECTS: usize = 10;
/// The longest answer that is read into memory. The longest list there is has a few
/// MB.
pub(crate) const MAX_ANSWER: u64 = 64 << 20;
/// The largest file that is downloaded if its publisher does not say its size.
const MAX_FILE: u64 = 2 << 30;

/// Puts what was written to a file on the disk.
pub(crate) type Settle = dyn Fn(&File) -> io::Result<()> + Send + Sync;

/// How a downloaded file is put on the disk. Tests replace it.
#[derive(Clone)]
pub(crate) struct Settling(pub(crate) Arc<Settle>);

impl fmt::Debug for Settling {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Settling")
    }
}

/// Has `settle` put `file` on the disk. A drive that does not know the call, as
/// some of the network, is gone on with as before there was one: what was written
/// is as safe there as it ever was.
pub(crate) fn put_on_disk(settle: &dyn Fn(&File) -> io::Result<()>, file: &File) -> io::Result<()> {
    let Err(error) = settle(file) else {
        return Ok(());
    };
    let unknown = [
        ERROR_INVALID_FUNCTION,
        ERROR_NOT_SUPPORTED,
        ERROR_INVALID_PARAMETER,
    ];
    match error.raw_os_error() {
        Some(code) if unknown.contains(&(code as u32)) => Ok(()),
        _ => Err(error),
    }
}

/// What the rest of the core needs for small requests, so tests can fake it.
#[async_trait]
pub trait Fetch: Send + Sync {
    async fn get(&self, url: &str) -> Result<Vec<u8>>;
    async fn post_json(&self, url: &str, body: &serde_json::Value) -> Result<Vec<u8>>;
}

/// The checksum a publisher gives for a file, as hex digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hash {
    Md5(String),
    Sha1(String),
    Sha256(String),
    Sha512(String),
}

impl Hash {
    /// Whether what `from` gives has this checksum.
    pub fn matches(&self, mut from: impl Read) -> io::Result<bool> {
        let (mut digest, wanted) = self.digest();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            match from.read(&mut buffer)? {
                0 => return Ok(is_hex_of(wanted, &digest.finalize())),
                read => digest.update(&buffer[..read]),
            }
        }
    }

    /// A new digest of this kind, and the hex text it has to produce.
    fn digest(&self) -> (Digest, &str) {
        match self {
            Hash::Md5(hex) => (Box::new(Md5::default()), hex),
            Hash::Sha1(hex) => (Box::new(Sha1::default()), hex),
            Hash::Sha256(hex) => (Box::new(Sha256::default()), hex),
            Hash::Sha512(hex) => (Box::new(Sha512::default()), hex),
        }
    }
}

/// A file to download and what is known about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub url: String,
    pub file_name: String,
    pub hash: Option<Hash>,
    pub size: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Http {
    /// What the requests say they come from: the name and version of the app.
    agent: String,
    client: reqwest::Client,
    retry_delays: [Duration; 3],
    max_answer: u64,
    max_file: u64,
    /// Set when a name was not looked up for where it leads. Only of `for_public`.
    refused: Option<Arc<AtomicBool>>,
    pub(crate) settle: Settling,
}

impl Http {
    pub fn new(paths: &Paths) -> Result<Http> {
        Http::named(paths, APP_ID, env!("CARGO_PKG_VERSION"))
    }

    /// As [`Http::new`], for another app than the server manager: `app` and its
    /// `version` are what its requests say they come from.
    pub fn named(_paths: &Paths, app: &str, version: &str) -> Result<Http> {
        // All that a request says of who asks.
        let agent = format!("{app}/{version}");
        let client = client(&agent)
            .redirect(Policy::custom(|attempt| {
                if may_follow(attempt.previous(), attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.error("an address that is not followed")
                }
            }))
            .build()
            .map_err(request_error)?;
        Ok(Http {
            agent,
            client,
            retry_delays: RETRY_DELAYS,
            max_answer: MAX_ANSWER,
            max_file: MAX_FILE,
            refused: None,
            settle: Settling(Arc::new(File::sync_all)),
        })
    }

    /// Replaces the most bytes of an answer and of a file of unknown size, so that
    /// tests need not send so many.
    pub fn with_limits(mut self, answer: u64, file: u64) -> Http {
        self.max_answer = answer;
        self.max_file = file;
        self
    }

    /// Replaces the waits between retries, so that tests need not wait.
    pub fn with_retry_delays(mut self, delays: [Duration; 3]) -> Http {
        self.retry_delays = delays;
        self
    }

    /// Replaces how a file is put on the disk, so that tests can hold that up.
    pub fn with_settle(
        mut self,
        settle: impl Fn(&File) -> io::Result<()> + Send + Sync + 'static,
    ) -> Http {
        self.settle = Settling(Arc::new(settle));
        self
    }

    /// Downloads to `dest`, which appears only once the whole file is there and
    /// matches the artifact. Data goes to `<dest>.part` until then. While one
    /// call has that file, another for the same `dest` fails with `Error::Io`.
    /// A call that does not succeed removes the file, or logs that it cannot.
    ///
    /// `on` gets the bytes written so far and the full size, if known. A download
    /// that broke goes on where it was if the publisher still has the same file and
    /// there is a hash to check the whole by. Else it is begun anew, and so is the count.
    pub async fn download(
        &self,
        a: &Artifact,
        dest: &Path,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let failed =
            |error: tokio::task::JoinError| write_error(dest, a.size, io::Error::other(error));
        let part = {
            let (dest, size) = (dest.to_path_buf(), a.size);
            let open = tokio::task::spawn_blocking(move || Part::open(&dest, size));
            Arc::new(open.await.map_err(failed)??)
        };
        let attempts = async {
            let mut delays = self.retry_delays.iter();
            let mut kept = Kept::default();
            loop {
                let result = self.attempt(a, &part, on, &mut kept).await;
                // What was put together may be of two files: it is fetched whole, once.
                if kept.joined && matches!(result, Err(Error::HashMismatch { .. })) {
                    kept = Kept {
                        never: true,
                        ..Kept::default()
                    };
                    continue;
                }
                let transient = matches!(result, Err(Error::Offline | Error::HttpStatus(500..)));
                match delays.next() {
                    Some(delay) if transient => tokio::time::sleep(*delay).await,
                    _ => return result,
                }
            }
        };
        let ended = cancel.run_until_cancelled(attempts).await;
        // What is still being written then ends first, so that the file can go.
        drop(part.writing.clone().lock_owned().await);
        ended.unwrap_or(Err(Error::Cancelled))?;
        // The name is in the journal of the file system at once, the bytes may
        // be only in memory: they go to the disk before it is given. Off the
        // threads of the network, which go on with other files meanwhile. A
        // call that is dropped here drops the part there, which removes it.
        let settle = self.settle.clone();
        let settling =
            tokio::task::spawn_blocking(move || (put_on_disk(&*settle.0, &part.file), part));
        let (settled, part) = settling.await.map_err(failed)?;
        settled.map_err(|source| write_error(dest, a.size, source))?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let part = Arc::into_inner(part)
            .ok_or_else(|| write_error(dest, a.size, io::Error::other("it is still written to")))?;
        let to = dest.to_path_buf();
        let published = tokio::task::spawn_blocking(move || part.publish(&to));
        let published = published.await.map_err(failed)?;
        published.map_err(|source| write_error(dest, a.size, source))
    }

    /// The size of a file before it is downloaded, if the publisher tells.
    pub async fn size(&self, a: &Artifact) -> Option<u64> {
        if a.size.is_some() {
            return a.size;
        }
        let request = self.client.head(&a.url).timeout(SIZE_TIMEOUT);
        let response = self.send(request).await.ok()?;
        // Not `content_length()`, which is that of the empty body.
        let length = response.headers().get(reqwest::header::CONTENT_LENGTH)?;
        length.to_str().ok()?.parse().ok()
    }

    /// Whether there is clearly nothing at an address any more: `None` where there is no
    /// answer in this time. Anything but that and that something is there is an error.
    pub(crate) async fn is_gone(&self, url: &str, limit: Duration) -> Result<Option<bool>> {
        let answer = self.send(self.client.head(url));
        match tokio::time::timeout(limit, answer).await {
            Err(_) => Ok(None),
            Ok(Ok(_)) => Ok(Some(false)),
            Ok(Err(Error::HttpStatus(404 | 410))) => Ok(Some(true)),
            Ok(Err(error)) => Err(error),
        }
    }

    /// The answer to go on `from` there: the rest, or the whole file from a publisher
    /// that has another one by now or knows no ranges. `None` for anything else.
    async fn rest(&self, a: &Artifact, from: &Onward) -> Result<Option<reqwest::Response>> {
        let request = self
            .client
            .get(&a.url)
            .header(RANGE, format!("bytes={}-", from.done))
            .header(IF_RANGE, &from.name.1);
        let response = match self.send(request).await {
            Err(error @ (Error::Offline | Error::HttpStatus(500..))) => return Err(error),
            Err(_) => return Ok(None),
            Ok(response) => response,
        };
        let is_whole = response.status() == reqwest::StatusCode::OK;
        Ok((is_whole || from.goes_on_with(&response)).then_some(response))
    }

    /// Fills `part` with one answer, or with the rest of what is `kept` of the attempt
    /// before, and checks it against the artifact.
    async fn attempt(
        &self,
        a: &Artifact,
        part: &Arc<Part>,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        kept: &mut Kept,
    ) -> Result<()> {
        let from = kept.begun.as_ref().map(|(from, _)| from.clone());
        let rest = match &from {
            Some(from) => self.rest(a, from).await?,
            None => None,
        };
        let begun = kept.begun.take();
        let mut response = match rest {
            Some(response) => response,
            None => self.send(self.client.get(&a.url)).await?,
        };
        let begun = begun.filter(|(from, _)| from.goes_on_with(&response));
        kept.joined = begun.is_some();
        // Anything else is not the whole file.
        if !kept.joined && response.status() != reqwest::StatusCode::OK {
            return Err(Error::HttpStatus(response.status().as_u16()));
        }
        let (mut digest, wanted) = a.hash.as_ref().map(Hash::digest).unzip();
        let mut done = 0u64;
        let mut total = a.size.or(response.content_length());
        let mut name = name_of(response.headers()).filter(|_| !kept.never);
        if let Some((from, of_it)) = begun {
            (done, digest) = (from.done, Some(of_it));
            (total, name) = (from.total, Some(from.name));
        }

        let failed = |source| write_error(&part.path, total, source);
        // What came and is not written yet.
        let mut came = Vec::new();
        let mut is_first = !kept.joined;
        let mut goes_on = true;
        while goes_on {
            // All that is there by now goes in one piece, for which nothing is waited.
            let chunk = tokio::select! {
                biased;
                chunk = response.chunk() => Some(chunk),
                () = std::future::ready(()), if !came.is_empty() => None,
            };
            let chunk = match chunk.transpose() {
                Ok(chunk) => chunk,
                Err(error) => {
                    // The next attempt goes on behind what came.
                    if done > 0 {
                        (_, digest) = part.write(came, digest, is_first).await.map_err(failed)?;
                        let from = name.map(|name| Onward { done, total, name });
                        kept.begun = from.zip(digest);
                    }
                    return Err(request_error(error));
                }
            };
            goes_on = !matches!(chunk, Some(None));
            let is_there = chunk.is_some();
            let chunk = chunk.flatten().unwrap_or_default();
            // More than was promised is the wrong file, and could fill the disk. So
            // could one of which nothing was promised.
            if done + chunk.len() as u64 > a.size.unwrap_or(self.max_file) {
                return Err(match a.size {
                    Some(_) => Error::HashMismatch {
                        file: a.file_name.clone(),
                    },
                    None => too_long(&a.url),
                });
            }
            done += chunk.len() as u64;
            came.extend_from_slice(&chunk);
            if goes_on && is_there && came.len() < AT_ONCE {
                continue;
            }
            let has_more = !came.is_empty();
            // Also where nothing came: what an attempt before has left goes.
            if has_more || is_first {
                (came, digest) = part.write(came, digest, is_first).await.map_err(failed)?;
                is_first = false;
            }
            if has_more {
                on(done, total);
            }
        }

        let right_size = a.size.is_none_or(|size| size == done);
        let right_hash = digest
            .zip(wanted)
            .is_none_or(|(digest, wanted)| is_hex_of(wanted, &digest.finalize()));
        if !(right_size && right_hash) {
            return Err(Error::HashMismatch {
                file: a.file_name.clone(),
            });
        }
        Ok(())
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let (client, request) = request.build_split();
        let request = request.map_err(request_error)?;
        let asked = request.url().clone();
        let response = client.execute(request).await.map_err(|error| {
            let refused = self.refused.as_ref();
            if refused.is_some_and(|refused| refused.load(Ordering::Acquire)) {
                Error::BadAddress
            } else {
                request_error(error)
            }
        })?;
        let status = response.status().as_u16();
        if response.status().is_success() {
            return Ok(response);
        }
        // Another host that was sent on to cannot say what Modrinth has.
        Err(
            match matches!(status, 404 | 410) && !is_for_it(&asked, response.url()) {
                true => Error::HttpStatus(BAD_GATEWAY),
                false => Error::HttpStatus(status),
            },
        )
    }

    /// A small answer. One of more than `max` bytes is refused, without reading on.
    pub(crate) async fn small(&self, url: &str, max: usize) -> Result<Vec<u8>> {
        Ok(self.small_with_headers(url, max).await?.1)
    }

    /// `small`, with the headers of the answer.
    pub(crate) async fn small_with_headers(
        &self,
        url: &str,
        max: usize,
    ) -> Result<(HeaderMap, Vec<u8>)> {
        // As a whole: an answer that trickles in is none.
        let request = self.client.get(url).timeout(TIMEOUT);
        self.answer(url, request, max as u64).await
    }

    /// An answer of at most `max` bytes.
    async fn body(&self, url: &str, request: reqwest::RequestBuilder, max: u64) -> Result<Vec<u8>> {
        Ok(self.answer(url, request, max).await?.1)
    }

    /// `body`, with the headers it came with.
    async fn answer(
        &self,
        url: &str,
        request: reqwest::RequestBuilder,
        max: u64,
    ) -> Result<(HeaderMap, Vec<u8>)> {
        let mut response = self.send(request).await?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(request_error)? {
            if (body.len() + chunk.len()) as u64 > max {
                return Err(too_long(url));
            }
            body.extend_from_slice(&chunk);
        }
        Ok((std::mem::take(response.headers_mut()), body))
    }
}

#[async_trait]
impl Fetch for Http {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        self.body(url, self.client.get(url), self.max_answer).await
    }

    async fn post_json(&self, url: &str, body: &serde_json::Value) -> Result<Vec<u8>> {
        let request = self.client.post(url).json(body);
        self.body(url, request, self.max_answer).await
    }
}

/// A client as every request is made, that says it comes from `agent`.
fn client(agent: &str) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(agent)
        // An address is not told to where it sends on: its path or what it asks
        // with may be for its host alone.
        .referer(false)
        .connect_timeout(TIMEOUT)
        .read_timeout(TIMEOUT)
}

/// Whether a request that came by `previous`, the first of all being what was asked
/// for, may go on to `next`. What began with https stays with it: otherwise anyone
/// on the way could answer in the place of the publisher. Nor does it go on with a
/// name or a password, which whoever sends it on would have it tell that host.
pub(crate) fn may_follow(previous: &[Url], next: &Url) -> bool {
    let secure = previous
        .first()
        .is_some_and(|first| first.scheme() == "https");
    let unnamed = next.username().is_empty() && next.password().is_none();
    unnamed && previous.len() <= MAX_REDIRECTS && (!secure || next.scheme() == "https")
}

/// Whether an answer from `answered` is one of who was asked. Only of Modrinth's files is
/// it said that they are gone, so only there it matters who says so.
fn is_for_it(asked: &Url, answered: &Url) -> bool {
    let [files, api] =
        [mcsm_link::MODRINTH_FILES, crate::content::modrinth::API].map(|url| Url::parse(url).ok());
    let is = |one: &Option<Url>, other: &Url| {
        one.as_ref()
            .is_some_and(|one| one.host_str() == other.host_str())
    };
    asked.host_str() == answered.host_str()
        || !is(&files, asked)
        || is(&files, answered)
        || is(&api, answered)
}

/// What is kept of a download from one attempt to the next.
#[derive(Default)]
struct Kept {
    /// How far the file is there, and the digest of that.
    begun: Option<(Onward, Digest)>,
    /// The attempt went on with what the one before had left.
    joined: bool,
    /// No attempt goes on any more.
    never: bool,
}

/// Where a download goes on.
#[derive(Clone)]
struct Onward {
    done: u64,
    /// How long the whole file is.
    total: Option<u64>,
    /// By which its publisher knows it again.
    name: (HeaderName, HeaderValue),
}

impl Onward {
    /// Whether this answer is the rest of the very file.
    fn goes_on_with(&self, response: &reqwest::Response) -> bool {
        let headers = response.headers();
        let range = headers.get(CONTENT_RANGE).and_then(|it| it.to_str().ok());
        let range = range.and_then(|range| {
            let (at, total) = range.strip_prefix("bytes ")?.split_once('/')?;
            let (from, to) = at.split_once('-')?;
            let number = |text: &str| text.parse::<u64>().ok();
            Some((number(from)?, number(to)?.checked_add(1)?, number(total)?))
        });
        response.status() == reqwest::StatusCode::PARTIAL_CONTENT
            && headers.get(&self.name.0) == Some(&self.name.1)
            && range.is_some_and(|(from, end, total)| {
                from == self.done && end == total && self.total.is_none_or(|it| it == total)
            })
    }
}

/// What tells this version of a file from others: a tag that stands for its very bytes,
/// or else its date.
fn name_of(headers: &HeaderMap) -> Option<(HeaderName, HeaderValue)> {
    let tag = headers.get(ETAG);
    let tag = tag.filter(|tag| tag.as_bytes().starts_with(b"\""));
    let name = |name: HeaderName| move |value: &HeaderValue| (name, value.clone());
    let date = || headers.get(LAST_MODIFIED).map(name(LAST_MODIFIED));
    tag.map(name(ETAG)).or_else(date)
}

fn too_long(url: &str) -> Error {
    Error::BadAnswer {
        url: url.to_string(),
        reason: "it is too long".to_string(),
    }
}

/// Whether `hex` spells these bytes.
fn is_hex_of(hex: &str, bytes: &[u8]) -> bool {
    self::hex(bytes).eq_ignore_ascii_case(hex)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The error for a failed write of this kind. It has no path or size: the
/// caller that knows them fills them in.
pub fn write_error_to_error(kind: io::ErrorKind) -> Error {
    match kind {
        io::ErrorKind::StorageFull => Error::DiskFull { need: None },
        kind => Error::Io {
            path: PathBuf::new(),
            source: kind.into(),
        },
    }
}

fn write_error(path: &Path, need: Option<u64>, source: io::Error) -> Error {
    match write_error_to_error(source.kind()) {
        Error::DiskFull { .. } => Error::DiskFull { need },
        _ => Error::Io {
            path: path.to_path_buf(),
            source,
        },
    }
}

fn request_error(error: reqwest::Error) -> Error {
    if error.is_builder() || error.is_redirect() {
        // Without the address, which can hold what only its host is to know.
        Error::Request(error.without_url().to_string())
    } else {
        Error::Offline
    }
}

/// The file a download to `dest` is written to until it is whole.
pub(crate) fn part_name(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// `<dest>.part`, open so that until this is dropped no one else can write,
/// rename or delete it. Dropping it unpublished deletes it.
struct Part {
    /// For messages only: what is done to the file is done through `file`.
    path: PathBuf,
    file: File,
    published: bool,
    /// Held while something is written, which goes on where nobody waits for it.
    writing: Arc<tokio::sync::Mutex<()>>,
}

type Digest = Box<dyn DynDigest + Send>;

impl Part {
    /// Creates the file, takes over an ordinary leftover file, or replaces a
    /// reparse point once. Each attempt empties the file before writing.
    fn open(dest: &Path, need: Option<u64>) -> Result<Part> {
        let path = part_name(dest);
        let io_error = |source| Error::Io {
            path: path.clone(),
            source,
        };
        let mut reopened = false;
        let file = loop {
            let file = handle::open(&path).map_err(|source| write_error(&path, need, source))?;
            if !handle::needs_replacement(&file, reopened).map_err(io_error)? {
                break file;
            }
            handle::delete(&file).map_err(io_error)?;
            drop(file);
            reopened = true;
        };
        Ok(Part {
            path,
            file,
            published: false,
            writing: Arc::default(),
        })
    }

    /// Writes `came` behind what is there, or in its place if it is the `first` of an
    /// attempt, and gives it back empty. Off the threads of the network, on which the
    /// voice and the game go on: they never wait for the disk.
    async fn write(
        self: &Arc<Part>,
        mut came: Vec<u8>,
        mut digest: Option<Digest>,
        first: bool,
    ) -> io::Result<(Vec<u8>, Option<Digest>)> {
        let writing = self.writing.clone().lock_owned().await;
        let part = self.clone();
        let write = move || {
            #[cfg(test)]
            tests::writes(&part.path);
            let mut file = &part.file;
            let written = match first {
                true => file.set_len(0).and_then(|()| file.rewind()),
                false => Ok(()),
            };
            let written = written.and_then(|()| file.write_all(&came));
            if let Some(digest) = &mut digest {
                digest.update(&came);
            }
            came.clear();
            // Whoever waits for the turn has the file for itself then.
            drop(part);
            drop(writing);
            written.map(|()| (came, digest))
        };
        let written = tokio::task::spawn_blocking(write).await;
        written.map_err(io::Error::other)?
    }

    fn publish(mut self, dest: &Path) -> io::Result<()> {
        handle::rename(&self.file, dest)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        // A file that stays is only logged: the caller has a more telling error
        // to report.
        if !self.published && handle::delete(&self.file).is_err() {
            // The name only: the folders can hold the user's name.
            let name = self.path.file_name().unwrap_or_default();
            tracing::warn!(file = %name.display(), "cannot remove a partial download");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
        ERROR_WRITE_FAULT,
    };
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    /// Which thread wrote to which file.
    static WRITERS: Mutex<Vec<(PathBuf, std::thread::ThreadId)>> = Mutex::new(Vec::new());

    pub(super) fn writes(path: &Path) {
        let mut writers = WRITERS.lock().unwrap();
        writers.push((path.to_path_buf(), std::thread::current().id()));
    }

    /// The voice and the game go through the threads of the network meanwhile: a disk
    /// that takes its time must not hold them.
    #[tokio::test]
    async fn no_thread_of_the_network_waits_for_the_disk() {
        let body = vec![7; 3 << 20];
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone()))
            .mount(&server)
            .await;
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("a.jar");
        let artifact = Artifact {
            url: server.uri(),
            file_name: "a.jar".to_string(),
            hash: None,
            size: None,
        };
        let http = Http::new(&Paths::with_roots(temp.path(), temp.path())).unwrap();
        let cancel = CancellationToken::new();
        let download = http.download(&artifact, &dest, &|_, _| {}, &cancel);
        download.await.unwrap();

        assert!(std::fs::read(&dest).unwrap() == body);
        let writers = WRITERS.lock().unwrap();
        let of_it = writers.iter().filter(|(path, _)| *path == part_name(&dest));
        let threads: Vec<_> = of_it.map(|(_, thread)| *thread).collect();
        assert!(!threads.is_empty());
        // All of this test but the disk is on one thread.
        let here = std::thread::current().id();
        assert!(!threads.contains(&here), "of {} writes", threads.len());
    }

    #[test]
    fn retries_wait_one_two_and_four_seconds() {
        let paths = Paths::with_roots(Path::new("home"), Path::new("local"));
        let delays = Http::new(&paths).unwrap().retry_delays;
        assert_eq!(delays.map(|delay| delay.as_secs()), [1, 2, 4]);
    }

    #[test]
    fn answers_end_at_64_mb_and_files_at_2_gb() {
        let paths = Paths::with_roots(Path::new("home"), Path::new("local"));
        let http = Http::new(&paths).unwrap();
        assert_eq!(http.max_answer, 64 * 1024 * 1024);
        assert_eq!(http.max_file, 2 * 1024 * 1024 * 1024);
    }

    /// The name is in the journal of the file system at once, the bytes may be
    /// only in memory: a PC that loses its power would be left with a file of
    /// the right length that holds nothing.
    #[tokio::test]
    async fn a_download_is_on_the_disk_before_it_gets_its_name() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"the jar"))
            .mount(&server)
            .await;
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("a.jar");
        let artifact = Artifact {
            url: server.uri(),
            file_name: "a.jar".to_string(),
            hash: None,
            size: None,
        };
        let mut http = Http::new(&Paths::with_roots(temp.path(), temp.path())).unwrap();
        let cancel = CancellationToken::new();
        // Whether it had its name already, and how much of it there was.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (told, named) = (seen.clone(), dest.clone());
        http.settle = Settling(Arc::new(move |file: &File| {
            let length = file.metadata()?.len();
            told.lock().unwrap().push((named.exists(), length));
            Ok(())
        }));
        let download = http.download(&artifact, &dest, &|_, _| {}, &cancel);
        download.await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [(false, 7)]);

        // What cannot be put there gets no name.
        std::fs::remove_file(&dest).unwrap();
        let refused = |_: &File| Err(io::ErrorKind::PermissionDenied.into());
        http.settle = Settling(Arc::new(refused));
        let download = http.download(&artifact, &dest, &|_, _| {}, &cancel);
        let result = download.await;
        assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
        assert!(!dest.exists() && !part_name(&dest).exists());
    }

    /// Such as some drives of the network. What was written is as safe there as
    /// it was before there was such a call, and the file is taken.
    #[tokio::test]
    async fn a_drive_that_cannot_write_through_does_not_end_a_download() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"the jar"))
            .mount(&server)
            .await;
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("a.jar");
        let artifact = Artifact {
            url: server.uri(),
            file_name: "a.jar".to_string(),
            hash: None,
            size: None,
        };
        let mut http = Http::new(&Paths::with_roots(temp.path(), temp.path())).unwrap();
        let cancel = CancellationToken::new();
        let fails_with = |code: u32| {
            let failed = move |_: &File| Err(io::Error::from_raw_os_error(code as i32));
            Settling(Arc::new(failed))
        };

        for code in [
            ERROR_INVALID_FUNCTION,
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_PARAMETER,
        ] {
            http.settle = fails_with(code);
            let download = http.download(&artifact, &dest, &|_, _| {}, &cancel);
            download
                .await
                .unwrap_or_else(|error| panic!("{code}: {error}"));
            assert_eq!(std::fs::read(&dest).unwrap(), b"the jar", "{code}");
            std::fs::remove_file(&dest).unwrap();
        }
        // A drive that knows the call and could not do it.
        for code in [ERROR_WRITE_FAULT, ERROR_ACCESS_DENIED] {
            http.settle = fails_with(code);
            let download = http.download(&artifact, &dest, &|_, _| {}, &cancel);
            let result = download.await;
            assert!(
                matches!(result, Err(Error::Io { .. })),
                "{code}: {result:?}"
            );
            assert!(!dest.exists() && !part_name(&dest).exists());
        }
    }

    #[test]
    fn a_name_or_a_password_is_not_followed() {
        let asked = ["https://a.net".parse().unwrap()];
        let follows = |next: &str| may_follow(&asked, &next.parse().unwrap());
        assert!(follows("https://b.net/a@b"));
        for next in [
            "https://name@b.net",
            "https://name:word@b.net",
            "https://:word@b.net",
        ] {
            assert!(!follows(next), "{next}");
        }
    }

    #[test]
    fn only_modrinth_says_that_a_file_of_theirs_is_gone() {
        let says = |asked: &str, answered: &str| {
            is_for_it(&asked.parse().unwrap(), &answered.parse().unwrap())
        };
        let file = "https://cdn.modrinth.com/data/a";
        assert!(says(file, file));
        assert!(says(file, "https://api.modrinth.com/a"));
        assert!(!says(file, "https://login.hotel.example/a"));
        assert!(!says(file, "https://cdn.modrinth.com.example/a"));
        // Others are taken at their word, as before.
        assert!(says("https://a.net", "https://b.net"));
    }

    #[test]
    fn what_began_with_https_stays_with_it() {
        let urls =
            |urls: &[&str]| -> Vec<Url> { urls.iter().map(|url| url.parse().unwrap()).collect() };
        let follows =
            |before: &[&str], next: &str| may_follow(&urls(before), &next.parse().unwrap());
        assert!(follows(&["https://a.net"], "https://b.net"));
        assert!(!follows(&["https://a.net"], "http://a.net"));
        assert!(!follows(&["https://a.net"], "ftp://a.net"));
        assert!(!follows(
            &["https://a.net", "https://b.net"],
            "http://b.net"
        ));
        // The servers of the tests.
        assert!(follows(&["http://a.net"], "http://b.net"));
        assert!(follows(&["http://a.net"], "https://b.net"));
        assert!(follows(&["https://a.net"; 10], "https://a.net"));
        assert!(!follows(&["https://a.net"; 11], "https://a.net"));
    }
}

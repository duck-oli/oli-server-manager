//! Requests to the outside and verified downloads.

pub(crate) mod handle;

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use md5::Md5;
use sha1::Sha1;
use sha2::Sha256;
use sha2::digest::DynDigest;
use tokio_util::sync::CancellationToken;

pub(crate) use handle::{full_name, long_path};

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
}

impl Hash {
    /// Whether what `from` gives has this checksum.
    pub(crate) fn matches(&self, mut from: impl Read) -> io::Result<bool> {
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
    fn digest(&self) -> (Box<dyn DynDigest + Send>, &str) {
        match self {
            Hash::Md5(hex) => (Box::new(Md5::default()), hex),
            Hash::Sha1(hex) => (Box::new(Sha1::default()), hex),
            Hash::Sha256(hex) => (Box::new(Sha256::default()), hex),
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
    client: reqwest::Client,
    retry_delays: [Duration; 3],
}

impl Http {
    pub fn new(_paths: &Paths) -> Result<Http> {
        let client = reqwest::Client::builder()
            .user_agent(format!("{APP_ID}/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(TIMEOUT)
            .read_timeout(TIMEOUT)
            .build()
            .map_err(request_error)?;
        Ok(Http {
            client,
            retry_delays: RETRY_DELAYS,
        })
    }

    /// Replaces the waits between retries, so that tests need not wait.
    pub fn with_retry_delays(mut self, delays: [Duration; 3]) -> Http {
        self.retry_delays = delays;
        self
    }

    /// Downloads to `dest`, which appears only once the whole file is there and
    /// matches the artifact. Data goes to `<dest>.part` until then. While one
    /// call has that file, another for the same `dest` fails with `Error::Io`.
    /// A call that does not succeed removes the file, or logs that it cannot.
    ///
    /// `on` gets the bytes written so far and the full size, if known. The
    /// count starts over when a broken download is retried.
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
        let part = Part::open(dest, a.size)?;
        let attempts = async {
            let mut delays = self.retry_delays.iter();
            loop {
                let result = self.attempt(a, &part, on).await;
                let transient = matches!(result, Err(Error::Offline | Error::HttpStatus(500..)));
                match delays.next() {
                    Some(delay) if transient => tokio::time::sleep(*delay).await,
                    _ => return result,
                }
            }
        };
        cancel
            .run_until_cancelled(attempts)
            .await
            .unwrap_or(Err(Error::Cancelled))?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        part.publish(dest)
            .map_err(|source| write_error(dest, a.size, source))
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

    /// Fills `part` with one answer and checks it against the artifact.
    async fn attempt(
        &self,
        a: &Artifact,
        part: &Part,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    ) -> Result<()> {
        let mut response = self.send(self.client.get(&a.url)).await?;
        // No range was asked for, so anything else is not the whole file.
        if response.status() != reqwest::StatusCode::OK {
            return Err(Error::HttpStatus(response.status().as_u16()));
        }
        let total = a.size.or(response.content_length());

        let failed = |source| write_error(&part.path, total, source);
        // Writes are blocking ones: nothing is left running if this future is
        // dropped, so the file can be removed at once.
        let mut file = &part.file;
        // A retry starts over.
        file.set_len(0).map_err(failed)?;
        file.rewind().map_err(failed)?;
        let mut digest = a.hash.as_ref().map(Hash::digest);
        let mut done = 0u64;
        while let Some(chunk) = response.chunk().await.map_err(request_error)? {
            // More than was promised is the wrong file, and could fill the disk.
            if a.size.is_some_and(|size| done + chunk.len() as u64 > size) {
                return Err(Error::HashMismatch {
                    file: a.file_name.clone(),
                });
            }
            file.write_all(&chunk).map_err(failed)?;
            if let Some((digest, _)) = &mut digest {
                digest.update(&chunk);
            }
            done += chunk.len() as u64;
            on(done, total);
        }

        let right_size = a.size.is_none_or(|size| size == done);
        let right_hash =
            digest.is_none_or(|(digest, wanted)| is_hex_of(wanted, &digest.finalize()));
        if !(right_size && right_hash) {
            return Err(Error::HashMismatch {
                file: a.file_name.clone(),
            });
        }
        Ok(())
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let response = request.send().await.map_err(request_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::HttpStatus(status.as_u16()));
        }
        Ok(response)
    }

    /// A small answer. One of more than `max` bytes is refused, without reading on.
    pub(crate) async fn small(&self, url: &str, max: usize) -> Result<Vec<u8>> {
        // As a whole: an answer that trickles in is none.
        let request = self.client.get(url).timeout(TIMEOUT);
        let mut response = self.send(request).await?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(request_error)? {
            if body.len() + chunk.len() > max {
                return Err(Error::BadAnswer {
                    url: url.to_string(),
                    reason: "it is too long".to_string(),
                });
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    async fn body(&self, request: reqwest::RequestBuilder) -> Result<Vec<u8>> {
        let response = self.send(request).await?;
        let body = response.bytes().await.map_err(request_error)?;
        Ok(body.to_vec())
    }
}

#[async_trait]
impl Fetch for Http {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        self.body(self.client.get(url)).await
    }

    async fn post_json(&self, url: &str, body: &serde_json::Value) -> Result<Vec<u8>> {
        self.body(self.client.post(url).json(body)).await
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
        Error::Request(error.to_string())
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
}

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
        })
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
    use super::*;

    #[test]
    fn retries_wait_one_two_and_four_seconds() {
        let paths = Paths::with_roots(Path::new("home"), Path::new("local"));
        let delays = Http::new(&paths).unwrap().retry_delays;
        assert_eq!(delays.map(|delay| delay.as_secs()), [1, 2, 4]);
    }
}

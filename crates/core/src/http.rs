//! Requests to the outside and verified downloads.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use md5::Md5;
use sha1::Sha1;
use sha2::Sha256;
use sha2::digest::DynDigest;
use tokio_util::sync::CancellationToken;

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
    /// matches the artifact. Data goes to `<dest>.part` until then.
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
        let attempts = async {
            let mut delays = self.retry_delays.iter();
            loop {
                let result = self.attempt(a, dest, on, cancel).await;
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
            .unwrap_or(Err(Error::Cancelled))
    }

    async fn attempt(
        &self,
        a: &Artifact,
        dest: &Path,
        on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut response = self.send(self.client.get(&a.url)).await?;
        let total = a.size.or(response.content_length());

        // Declared before the file, so the file is closed when this removes it.
        let part = Part::beside(dest);
        let failed = |source| write_error(&part.0, total, source);
        // Writes are blocking ones: nothing is left running if this future is
        // dropped, so the file can be removed at once.
        let mut file = File::create(&part.0).map_err(failed)?;
        let mut digest = a.hash.as_ref().map(Hash::digest);
        let mut done = 0u64;
        while let Some(chunk) = response.chunk().await.map_err(request_error)? {
            file.write_all(&chunk).map_err(failed)?;
            if let Some((digest, _)) = &mut digest {
                digest.update(&chunk);
            }
            done += chunk.len() as u64;
            on(done, total);
        }
        drop(file);

        let right_size = a.size.is_none_or(|size| size == done);
        let right_hash = digest.is_none_or(|(digest, wanted)| {
            let got: String = digest
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            got.eq_ignore_ascii_case(wanted)
        });
        if !(right_size && right_hash) {
            return Err(Error::HashMismatch {
                file: a.file_name.clone(),
            });
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        std::fs::rename(&part.0, dest).map_err(|source| write_error(dest, total, source))
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let response = request.send().await.map_err(request_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::HttpStatus(status.as_u16()));
        }
        Ok(response)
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

/// `<dest>.part`. Dropping it removes the file, which does nothing once the
/// file has been renamed to `dest`.
struct Part(PathBuf);

impl Part {
    fn beside(dest: &Path) -> Part {
        let mut name = dest.as_os_str().to_owned();
        name.push(".part");
        Part(PathBuf::from(name))
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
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

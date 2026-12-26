//! Running the Java programs that set servers up, and what they print.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};

use futures_util::future::join3;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};

use super::Progress;
use crate::job::JobChild;
use crate::{Error, Result};

/// How many of the last lines are kept for an error.
const TAIL: usize = 40;
/// Longest line that is kept, in bytes. The rest of it is dropped.
const MAX_LINE: usize = 4096;
/// What the PC's own Java is set up with, which is not for ours.
const FOREIGN: [&str; 4] = [
    "CLASSPATH",
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "_JAVA_OPTIONS",
];
const ERROR_DISK_FULL: i32 = 112;

/// Runs `java -jar <jar> <args>` in `folder` until it and all it started are
/// gone. The lines it prints go to `tx`.
pub(super) async fn run(
    java: &Path,
    jar: &str,
    args: &[OsString],
    folder: &Path,
    tx: &UnboundedSender<Progress>,
) -> Result<()> {
    let mut command = Command::new(java);
    command
        .arg("-jar")
        .arg(jar)
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in FOREIGN {
        command.env_remove(name);
    }
    match java.parent().and_then(Path::parent) {
        Some(home) => command.env("JAVA_HOME", home),
        None => command.env_remove("JAVA_HOME"),
    };

    let mut child = JobChild::spawn(command)?;
    let output = Output::new(tx);
    let (stdout, stderr) = child.output();
    // The pipes close once `wait` has ended what the tool left running.
    let (status, (), ()) = join3(child.wait(), output.read(stdout), output.read(stderr)).await;
    drop(child);
    let status = status?;
    if status.success() {
        return Ok(());
    }
    let printed = output
        .0
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    if printed.disk_full {
        return Err(Error::DiskFull { need: None });
    }
    Err(Error::InstallerFailed {
        code: status.code().unwrap_or(-1),
        tail: printed.tail.into(),
    })
}

/// What is kept of a tool's output, however much there is.
struct Output<'a>(Mutex<Printed<'a>>);

struct Printed<'a> {
    tx: &'a UnboundedSender<Progress>,
    tail: VecDeque<String>,
    disk_full: bool,
    /// How programs say that the disk is full.
    full_texts: [String; 3],
}

impl<'a> Output<'a> {
    fn new(tx: &'a UnboundedSender<Progress>) -> Output<'a> {
        // Java passes on what Windows says, in the language of Windows.
        let local = std::io::Error::from_raw_os_error(ERROR_DISK_FULL).to_string();
        let local = local.split(" (os error").next().unwrap_or(&local);
        Output(Mutex::new(Printed {
            tx,
            tail: VecDeque::new(),
            disk_full: false,
            full_texts: [
                local.trim_end_matches('.').to_string(),
                "There is not enough space on the disk".to_string(),
                "No space left on device".to_string(),
            ],
        }))
    }

    /// Reads one stream to its end.
    async fn read(&self, pipe: Option<impl AsyncRead + Unpin>) {
        let Some(mut pipe) = pipe else { return };
        let mut buffer = vec![0u8; 8 * 1024];
        let mut line = Vec::new();
        // A broken pipe just ends what there is to read.
        while let Ok(read @ 1..) = pipe.read(&mut buffer).await {
            for &byte in &buffer[..read] {
                if matches!(byte, b'\n' | b'\r') {
                    self.line(&line);
                    line.clear();
                } else if line.len() < MAX_LINE {
                    line.push(byte);
                }
            }
        }
        self.line(&line);
    }

    fn line(&self, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        let line = decode(raw);
        let mut printed = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        printed.disk_full |= printed.full_texts.iter().any(|text| line.contains(text));
        if printed.tail.len() == TAIL {
            printed.tail.pop_front();
        }
        printed.tail.push_back(line.clone());
        // No one may be listening any more.
        let _ = printed.tx.send(Progress::Log(line));
    }
}

/// UTF-8, or else the code page of this Windows, which older Java prints in.
fn decode(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(text) => text.to_string(),
        // Cut inside the last character.
        Err(error) if error.error_len().is_none() && raw.len() == MAX_LINE => {
            String::from_utf8_lossy(&raw[..error.valid_up_to()]).into_owned()
        }
        Err(_) => from_code_page(CP_ACP, raw),
    }
}

fn from_code_page(page: u32, raw: &[u8]) -> String {
    // At most as many units as there are bytes, and `raw` is one line.
    let mut wide = vec![0u16; raw.len()];
    let size = raw.len() as i32;
    // SAFETY: both buffers are as large as is said.
    let written =
        unsafe { MultiByteToWideChar(page, 0, raw.as_ptr(), size, wide.as_mut_ptr(), size) };
    match usize::try_from(written) {
        Ok(written @ 1..) => String::from_utf16_lossy(&wide[..written]),
        _ => String::from_utf8_lossy(raw).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_utf8_or_the_code_page() {
        assert_eq!(decode("가나".as_bytes()), "가나");
        assert_eq!(from_code_page(949, b"\xb0\xa1\xb3\xaa"), "가나");
        // A line cut inside a character loses only that one.
        let mut long = "가".repeat(MAX_LINE).into_bytes();
        long.truncate(MAX_LINE);
        assert_eq!(decode(&long), "가".repeat(MAX_LINE / 3));
    }
}

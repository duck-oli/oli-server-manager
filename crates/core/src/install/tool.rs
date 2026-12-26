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

use super::Progress;
use crate::java::own_environment;
use crate::job::JobChild;
use crate::output::Lines;
use crate::{Error, Result};

/// How many of the last lines are kept for an error.
const TAIL: usize = 40;
/// Longest line that is kept, in bytes. The rest of it is dropped.
const MAX_LINE: usize = 4096;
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
    own_environment(command.as_std_mut(), java);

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
        let mut lines = Lines::new(MAX_LINE);
        // A broken pipe just ends what there is to read.
        while let Ok(read @ 1..) = pipe.read(&mut buffer).await {
            lines.feed(&buffer[..read], |line| self.line(line));
        }
        lines.finish(|line| self.line(line));
    }

    fn line(&self, line: String) {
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

//! Running the Java programs that set servers up, and what they print.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::{ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::join;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

use super::stage::remove_patiently;
use super::{Progress, file_error};
use crate::config::{INSTALLER, Scratch};
use crate::java::own_environment;
use crate::job::{JobChild, Stragglers};
use crate::output::Lines;
use crate::paths::Paths;
use crate::{Error, Result};

/// How many of the last lines are kept for an error.
const TAIL: usize = 40;
/// Longest line that is kept, in bytes. The rest of it is dropped.
const MAX_LINE: usize = 4096;
const ERROR_DISK_FULL: i32 = 112;
/// How long what a tool printed is read for when a process of it may be left,
/// which could hold the pipes open for good.
const DRAIN_LIMIT: Duration = Duration::from_secs(1);

/// The folder for temporary files in the folder a program works in.
const TEMP: &str = ".temporary";
/// Longest path of it, in UTF-16 units. Windows tells programs no folder of more
/// than 260, and a library that a program unpacks there has to be loaded.
const MAX_TEMP: usize = 180;

/// Where a program puts its temporary files, in the folder it works in: installers
/// do not remove theirs. Where that is too deep it is a folder of its own among the
/// app's temporary files, and the user's only if that is too deep, too.
pub(crate) enum Temp {
    Beside(PathBuf),
    /// Removed when this is dropped.
    Own {
        _folder: Box<Scratch>,
    },
    Users,
}

impl Temp {
    /// Makes one in `folder` and tells `command` of it.
    ///
    /// By the environment alone: Java takes its `java.io.tmpdir` from there, and so
    /// do the programs it starts. An option would lose the letters of the path that
    /// the code page of Windows does not have.
    ///
    /// `stragglers` are those of the program: while it may be left, so is the folder.
    pub(crate) fn new(
        folder: &Path,
        paths: &Paths,
        stragglers: &Stragglers,
        command: &mut Command,
    ) -> Result<Temp> {
        let fits = |path: &Path| path.as_os_str().encode_wide().count() <= MAX_TEMP;
        let path = folder.join(TEMP);
        if fits(&path) {
            std::fs::create_dir_all(&path).map_err(|source| file_error(&path, source))?;
            command.env("TMP", &path).env("TEMP", &path);
            return Ok(Temp::Beside(path));
        }
        if fits(&Scratch::place(paths, INSTALLER)) {
            let own = Scratch::new(paths, INSTALLER, stragglers)?;
            command.env("TMP", own.path()).env("TEMP", own.path());
            return Ok(Temp::Own {
                _folder: Box::new(own),
            });
        }
        Ok(Temp::Users)
    }

    /// Removes it. Only once the program and all it started are gone.
    pub(crate) async fn remove(self) {
        if let Temp::Beside(path) = self
            && remove_patiently(&path).await.is_err()
        {
            tracing::warn!("cannot remove the temporary files of an installer");
        }
    }
}

/// Runs `java -jar <jar> <args>` in `folder` until it and all it started are
/// gone. The lines it prints go to `tx`. If they cannot be shown to be gone,
/// `stragglers` is marked, and an ending that was good is an error all the same.
/// With `own_temp` its temporary files go into a folder of its own, see [`Temp`], and
/// are removed.
#[expect(clippy::too_many_arguments)]
pub(super) async fn run(
    java: &Path,
    jar: &str,
    args: &[OsString],
    folder: &Path,
    own_temp: bool,
    paths: &Paths,
    tx: &UnboundedSender<Progress>,
    stragglers: &Stragglers,
) -> Result<()> {
    let mut command = command(java, folder);
    command.arg("-jar").arg(jar).args(args);
    let temp = if own_temp {
        Temp::new(folder, paths, stragglers, &mut command)?
    } else {
        Temp::Users
    };
    run_command(command, tx, stragglers).await?;
    temp.remove().await;
    Ok(())
}

/// Runs an installer until it and all it started are gone, as [`run`] does with one
/// it has made itself: an ending that is not good is an error, with the last lines it
/// printed. Dropping this kills them. Also for those outside the core who set up
/// something of their own.
pub async fn run_command(
    command: Command,
    tx: &UnboundedSender<Progress>,
    stragglers: &Stragglers,
) -> Result<()> {
    let output = Output::new(Some(tx));
    let status = execute(command, &output, stragglers).await?;
    if status.success() {
        return if stragglers.may_be_left() {
            Err(Error::StillRunning)
        } else {
            Ok(())
        };
    }
    let printed = output.into_printed();
    if printed.disk_full {
        return Err(Error::DiskFull { need: None });
    }
    Err(Error::InstallerFailed {
        code: status.code().unwrap_or(-1),
        tail: printed.tail.into(),
    })
}

/// A Java program to be run in `folder`, whose arguments are still to be given.
pub fn command(java: &Path, folder: &Path) -> Command {
    let mut command = Command::new(java);
    command
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_environment(command.as_std_mut(), java);
    command
}

/// Runs a `command` until it and all it started are gone, reading what it prints
/// into `output` all the time. Dropping this kills them. If they cannot be shown
/// to be gone, `stragglers` is marked.
pub(crate) async fn execute(
    command: Command,
    output: &Output<'_>,
    stragglers: &Stragglers,
) -> Result<ExitStatus> {
    let child = JobChild::spawn_watched(command, stragglers)?;
    finish(child, output).await
}

/// `execute` for a program that has been started.
async fn finish(mut child: JobChild, output: &Output<'_>) -> Result<ExitStatus> {
    let (stdout, stderr) = child.output();
    let mut reading = pin!(join(output.read(stdout), output.read(stderr)));
    let mut read = false;
    let status = {
        let mut waiting = pin!(child.wait());
        loop {
            tokio::select! {
                status = &mut waiting => break status,
                _ = &mut reading, if !read => read = true,
            }
        }
    };
    if !read {
        // The pipes close once `wait` has ended what the tool left running. One
        // that is left may hold them for good.
        if child.end() {
            reading.await;
        } else {
            let _ = tokio::time::timeout(DRAIN_LIMIT, reading).await;
        }
    }
    status
}

/// What is kept of a tool's output, however much there is.
pub(crate) struct Output<'a>(Mutex<Printed<'a>>);

struct Printed<'a> {
    /// Where each line goes as it comes, if anyone is to see it.
    tx: Option<&'a UnboundedSender<Progress>>,
    tail: VecDeque<String>,
    disk_full: bool,
    /// How programs say that the disk is full.
    full_texts: [String; 3],
}

impl<'a> Output<'a> {
    pub(crate) fn new(tx: Option<&'a UnboundedSender<Progress>>) -> Output<'a> {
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

    /// Whether a line said that the disk is full.
    pub(crate) fn disk_full(&self) -> bool {
        self.lock().disk_full
    }

    fn into_printed(self) -> Printed<'a> {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock(&self) -> MutexGuard<'_, Printed<'a>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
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
        let mut printed = self.lock();
        printed.disk_full |= printed.full_texts.iter().any(|text| line.contains(text));
        if printed.tail.len() == TAIL {
            printed.tail.pop_front();
        }
        printed.tail.push_back(line.clone());
        if let Some(tx) = printed.tx {
            // No one may be listening any more.
            let _ = tx.send(Progress::Log(line));
        }
    }
}

/// Builds `examples/fake_tool.rs`, which stands in for Java in tests, into
/// `folder`.
#[cfg(test)]
pub(crate) fn fake_tool(folder: &Path) -> std::path::PathBuf {
    let exe = folder.join("fake_tool.exe");
    let made = std::process::Command::new(Path::new(env!("CARGO")).with_file_name("rustc.exe"))
        .args(["--edition", "2024", "-o"])
        .arg(&exe)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fake_tool.rs"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    exe
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[tokio::test]
    async fn what_a_job_leaves_behind_does_not_hang_the_reading() {
        let mut command = command(Path::new("cmd"), &std::env::temp_dir());
        // What is left holds the pipes for half a minute.
        command.args(["/C", "echo said& start /b ping -n 30 127.0.0.1"]);
        let stragglers = Stragglers::default();
        let mut child = JobChild::spawn_watched(command, &stragglers).unwrap();
        child.cannot_be_ended();
        let output = Output::new(None);
        let start = Instant::now();

        let status = finish(child, &output).await.unwrap();

        assert!(status.success());
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
        assert!(stragglers.may_be_left());
        assert_eq!(output.into_printed().tail[0], "said");
    }
}

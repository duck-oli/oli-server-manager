//! Starting the game. The rest of the launcher does not know how that is done.
//!
//! The token of the account stands in the arguments of the game, as there is no other
//! way to hand it over. So nothing here writes the command or the environment anywhere,
//! also not into an error, and it is taken out of what the game prints.

use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mcsm_core::install::java_command;
use mcsm_core::store::{read_up_to, write_atomic};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::ERROR_FILENAME_EXCED_RANGE;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
use zeroize::Zeroizing;

use crate::account::Session;
use crate::game::{Jvm, Ready, fill};
use crate::loaders::failed;
use crate::{Error, Result};

mod pc;

use pc::Process;
pub(crate) use pc::{Id, is_gone, memory_mb, started};

/// Where is noted which game runs, among what the launcher keeps.
const NOTE: &str = "game.json";
const MAX_NOTE: u64 = 64 * 1024;
/// The file in the folder of the game that Java reads its arguments from.
const ARGUMENTS: &str = "oli-launcher.args";
/// Where a launcher up to 1.0.0 took down what every game prints, one after the other.
const OUTPUT: &str = "oli-launcher.log";
/// What the file of a single game begins and ends with, and how much goes into it.
const OUTPUTS: (&str, &str) = ("oli-launcher-", ".log");
const MAX_OUTPUT: u64 = 64 << 20;
/// What stands there for the token.
const HIDDEN: &[u8] = b"***";
/// How often the end of a game is looked for where Windows cannot be asked to tell of it,
/// and how long the last of its output is waited for: a program that the game has opened
/// may hold it.
const POLL: Duration = Duration::from_millis(250);
const DRAIN_LIMIT: Duration = Duration::from_secs(2);

/// How a game ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    Fine,
    Failed {
        /// The report it has written, if it came to that.
        report: Option<PathBuf>,
    },
}

#[async_trait]
pub trait Start: Send + Sync {
    /// Starts the game, one at a time: [`Error::GameOpen`] while there is one.
    async fn start(&self, ready: &Ready, session: &Session) -> Result<Running>;
    /// The game that runs, also one that was started before the launcher was.
    fn running(&self) -> Option<Running>;
}

/// The launcher itself starts it.
pub struct Direct(Arc<Inner>);

struct Inner {
    note: PathBuf,
    /// The last game, as it was noted. Held during a start.
    last: Mutex<Option<Note>>,
}

/// What is kept of a game that was started.
#[derive(Clone, Serialize, Deserialize)]
struct Note {
    #[serde(flatten)]
    id: Id,
    game_dir: PathBuf,
    /// The file among its logs with what it prints, `None` if none could be made.
    #[serde(default = "of_before")]
    output: Option<String>,
}

/// Where a launcher up to 1.0.0, which notes nothing of it, has taken down what the game
/// prints.
fn of_before() -> Option<String> {
    Some(OUTPUT.to_owned())
}

impl Direct {
    /// `state` is the folder of what the launcher keeps.
    pub fn new(state: &Path) -> Direct {
        Direct(Arc::new(Inner {
            note: state.join(NOTE),
            last: Mutex::default(),
        }))
    }
}

impl Inner {
    fn running_of(&self, last: &Option<Note>) -> Option<Running> {
        let note = last.clone().or_else(|| {
            let text = read_up_to(&self.note, MAX_NOTE).ok()?;
            serde_json::from_slice(&text).ok()
        })?;
        // Nothing takes down what it prints any more: there is what was taken down.
        Some(Running::new(Process::find(note.id)?, note, None, None))
    }

    fn write(&self, note: &Note) -> Result<()> {
        let text = serde_json::to_vec(note).map_err(|_| Error::NotWritten)?;
        if let Some(folder) = self.note.parent() {
            std::fs::create_dir_all(folder).map_err(failed(folder))?;
        }
        write_atomic(&self.note, &text).map_err(|error| match error {
            // Told as a disk without room, as where the files of the game did not fit.
            mcsm_core::Error::Io { path, source } => failed(&path)(source).into(),
            error => error.into(),
        })
    }

    /// Waits for the disk.
    fn start(&self, ready: &Ready, session: &Session) -> Result<Running> {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if self.running_of(&last).is_some() {
            return Err(Error::GameOpen);
        }
        let folder = &ready.game_dir;
        // A file of its own, so that what the game before has printed is never taken for
        // this one's, and stays until this one runs. The new one goes again if it does
        // not. A game is not kept from running for want of it.
        let logs = folder.join("logs");
        let made = std::fs::create_dir_all(&logs).and_then(|()| new_output(&logs));
        let made = made.inspect_err(|error| {
            tracing::warn!(kind = ?error.kind(), "what a game prints is not taken down");
        });
        let (log, mut kept) = made.ok().map(NamedTempFile::into_parts).unzip();
        let (from, to) = std::io::pipe().map_err(failed(folder))?;

        let mut command = java_command(&ready.java, folder).into_std();
        match &ready.jvm {
            Jvm::Words(words) => {
                command.args(words);
            }
            Jvm::File(text) => {
                write_atomic(&folder.join(ARGUMENTS), text)?;
                command.arg(format!("@{ARGUMENTS}"));
            }
        }
        let token = session.token.expose();
        // As the services of the game write it: 32 digits.
        let id = session.player.id.simple().to_string();
        let old_token = Zeroizing::new(format!("token:{token}:{id}"));
        let value = |name: &str| match name {
            "auth_player_name" => Some(session.player.name.as_str()),
            "auth_uuid" => Some(id.as_str()),
            "auth_access_token" => Some(token),
            "auth_session" => Some(old_token.as_str()),
            _ => ready.values.get(name).map(String::as_str),
        };
        command
            .arg(&ready.main_class)
            .args(ready.game.iter().map(|word| fill(word, value)))
            .stdout(to.try_clone().map_err(failed(folder))?)
            .stderr(to);
        // Held back until it is noted, see below.
        let flags = CREATE_NO_WINDOW | CREATE_SUSPENDED;
        std::os::windows::process::CommandExt::creation_flags(&mut command, flags);
        let child = command
            .spawn()
            .map_err(|error| match error.raw_os_error() {
                Some(code) if code == ERROR_FILENAME_EXCED_RANGE as i32 => Error::TooLong,
                _ => failed(&ready.java)(error).into(),
            })?;
        // It holds the end of the pipe that the game writes to.
        drop(command);

        let number = child.id();
        let (process, id) = Process::new(OwnedHandle::from(child), number);
        let note = Note {
            id,
            game_dir: folder.clone(),
            output: kept.as_deref().and_then(name_of),
        };
        // Should the launcher end before the game runs, it goes along: else it would be
        // held for good, and noted as the game that is played. One that cannot be tied is
        // ended here, before anything is noted.
        let tie = process.tie();
        #[cfg(test)]
        let tie = tests::tied(tie, number);
        let tie = tie.map_err(|error| {
            process.end();
            tracing::warn!(kind = ?error.kind(), "a game cannot be tied until it runs");
            failed(&ready.java)(error)
        })?;
        // Noted before it does anything: a game that the next launcher does not find
        // would be started a second time, in the same folder. One that cannot be noted,
        // as on a full disk, is ended before it ran.
        let let_go = self.write(&note).and_then(|()| {
            #[cfg(test)]
            tests::noted();
            // The last look at the server: the disk was waited for until now.
            if ready.offer.as_ref().is_some_and(|offer| !offer()) {
                return Err(Error::NoOffer);
            }
            // It is let go only once it runs, so that at no moment nothing would end it.
            let let_go = process.resume(number);
            let let_go = let_go.and_then(|()| tie.let_go());
            Ok(let_go.map_err(failed(&ready.java))?)
        });
        if let Err(error) = let_go {
            process.end();
            match error {
                Error::NoOffer => {
                    let _ = std::fs::remove_file(&self.note);
                }
                _ => tracing::warn!("cannot note that the game runs"),
            }
            return Err(error);
        }
        *last = Some(note.clone());
        if let Some(kept) = &mut kept {
            kept.disable_cleanup(true);
        }
        // Where this one has none, that of the game before is the last there is.
        if let Some(now) = &note.output {
            tidy_outputs(&logs, now);
        }
        let secret = session.token.clone();
        let (tell, printed) = watch::channel(());
        let log = Told(log, tell);
        // Not one of the runtime's threads, which would be waited for at the end.
        let output = std::thread::spawn(move || {
            copy_without(secret.expose().as_bytes(), from, log, MAX_OUTPUT);
        });
        Ok(Running::new(process, note, Some(output), Some(printed)))
    }
}

#[async_trait]
impl Start for Direct {
    async fn start(&self, ready: &Ready, session: &Session) -> Result<Running> {
        let (inner, ready, session) = (self.0.clone(), ready.clone(), session.clone());
        let started = tokio::task::spawn_blocking(move || inner.start(&ready, &session));
        started.await.map_err(|_| Error::Closed)?
    }

    fn running(&self) -> Option<Running> {
        let last = self.0.last.lock().unwrap_or_else(PoisonError::into_inner);
        self.0.running_of(&last)
    }
}

/// A game that was started. It goes on when this is let go.
pub struct Running {
    process: Process,
    note: Note,
    /// What takes down its output, for one that this launcher has started.
    output: Option<JoinHandle<()>>,
    /// Told of each time something is taken down, for the same.
    printed: Option<watch::Receiver<()>>,
    /// There is something that was not taken by [`Running::take_printed`]. What is there
    /// when the game is first looked at is such.
    unread: bool,
    /// Cancelled once it has ended, from when that is first waited for.
    over: Option<CancellationToken>,
}

/// A new file among the logs of a game for what it prints.
fn new_output(logs: &Path) -> std::io::Result<NamedTempFile> {
    let (begins, ends) = OUTPUTS;
    let mut new = tempfile::Builder::new();
    new.prefix(begins).suffix(ends);
    new.make_in(logs, |path| File::create_new(path))
}

fn name_of(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_str()?.to_owned())
}

/// Whether a file among the logs of a game is one the launcher has made.
fn is_output(name: &str) -> bool {
    let (begins, ends) = OUTPUTS;
    let own = name
        .strip_prefix(begins)
        .and_then(|it| it.strip_suffix(ends));
    // The letters that `tempfile` puts between them.
    let is_own = |own: &str| own.len() == 6 && own.chars().all(|c| c.is_ascii_alphanumeric());
    name == OUTPUT || own.is_some_and(is_own)
}

/// Removes what the games before have printed. What another program holds goes with a
/// later one.
fn tidy_outputs(logs: &Path, now: &str) {
    for entry in std::fs::read_dir(logs).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let is_old = |name: &str| is_output(name) && name != now;
        if name.to_str().is_some_and(is_old) && std::fs::remove_file(entry.path()).is_err() {
            tracing::warn!("what a game before has printed cannot be removed yet");
        }
    }
}

/// What a game prints goes through this, which tells that there is more of it.
struct Told(Option<File>, watch::Sender<()>);

impl Write for Told {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let Some(file) = &mut self.0 else {
            return Ok(bytes.len());
        };
        let written = file.write(bytes)?;
        // Nothing is written where nothing is left to write, or to tell.
        if written > 0 {
            self.1.send_replace(());
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.as_mut().map_or(Ok(()), File::flush)
    }
}

/// Comes back once the process has ended.
async fn over(process: &Process, told: &mut Option<CancellationToken>) {
    while process.ended().is_none() {
        match told {
            Some(told) if !told.is_cancelled() => told.cancelled().await,
            None => match process.watch() {
                Ok(watch) => *told = Some(watch),
                Err(_) => tokio::time::sleep(POLL).await,
            },
            // Windows does not tell, and is asked now and then.
            Some(_) => tokio::time::sleep(POLL).await,
        }
    }
}

impl Running {
    fn new(
        process: Process,
        note: Note,
        output: Option<JoinHandle<()>>,
        printed: Option<watch::Receiver<()>>,
    ) -> Running {
        Running {
            process,
            note,
            output,
            printed,
            unread: true,
            over: None,
        }
    }

    /// Comes back once it has ended, or has printed more than was taken. Until then
    /// nothing is woken for it.
    pub async fn changed(&mut self) {
        let printed = self.printed.as_mut();
        let more = async {
            // It is closed once nothing more is taken down.
            if let Some(printed) = printed
                && printed.changed().await.is_ok()
            {
                return;
            }
            std::future::pending().await
        };
        tokio::select! {
            () = over(&self.process, &mut self.over) => {}
            () = more => self.unread = true,
        }
    }

    /// Whether it has printed something that was not taken yet, which counts as taken now.
    pub fn take_printed(&mut self) -> bool {
        let printed = self.printed.as_mut();
        let more = printed.is_some_and(|printed| {
            let more = printed.has_changed().unwrap_or(false);
            printed.borrow_and_update();
            more
        });
        std::mem::take(&mut self.unread) || more
    }

    /// The number of its process.
    pub fn number(&self) -> u32 {
        self.note.id.number
    }

    /// The folder of its game.
    pub fn folder(&self) -> &Path {
        &self.note.game_dir
    }

    /// The file with what it prints, and nothing of another game. `None` if none could
    /// be made.
    pub fn output(&self) -> Option<PathBuf> {
        let name = self.note.output.as_ref()?;
        Some(self.note.game_dir.join("logs").join(name))
    }

    /// Whether it shows a window by now.
    pub fn has_window(&self) -> bool {
        pc::has_window(self.number())
    }

    /// The code it ended with, `None` while it runs.
    pub fn code(&self) -> Option<u32> {
        self.process.ended()
    }

    /// Waits for its end.
    pub async fn ended(&mut self) -> Ended {
        let code = loop {
            match self.process.ended() {
                Some(code) => break code,
                None => over(&self.process, &mut self.over).await,
            }
        };
        let began = Instant::now();
        while self.output.as_ref().is_some_and(|it| !it.is_finished())
            && began.elapsed() < DRAIN_LIMIT
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let note = self.note.clone();
        let report = tokio::task::spawn_blocking(move || note.report());
        let report = report.await.ok().flatten();
        // Some versions end well after they have written one.
        match (code, report) {
            (0, None) => Ended::Fine,
            (_, report) => Ended::Failed { report },
        }
    }
}

impl Note {
    /// The newest report of a crash that was written since the game was started.
    fn report(&self) -> Option<PathBuf> {
        let since = self.id.started?;
        std::fs::read_dir(self.game_dir.join("crash-reports"))
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let found = path.metadata().ok()?;
                let is_one = found.is_file() && path.extension().is_some_and(|it| it == "txt");
                (is_one && found.last_write_time() >= since)
                    .then(|| (found.last_write_time(), path))
            })
            .max()
            .map(|(_, path)| path)
    }
}

/// Copies what comes with something else in the place of `secret`, also where that comes
/// in pieces. Reads on once `most` was written, or cannot be: what prints would stop
/// otherwise.
fn copy_without(secret: &[u8], mut from: impl Read, mut to: impl Write, most: u64) {
    let mut left = most;
    let mut write = |bytes: &[u8]| {
        let fits = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        left -= fits as u64;
        if to.write_all(&bytes[..fits]).is_err() {
            left = 0;
        }
    };
    let mut held: Vec<u8> = Vec::new();
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        held.extend_from_slice(&buffer[..read]);
        let mut done = 0;
        while !secret.is_empty()
            && let Some(at) = held[done..]
                .windows(secret.len())
                .position(|it| it == secret)
        {
            write(&held[done..done + at]);
            write(HIDDEN);
            done += at + secret.len();
        }
        // The end of it may be the beginning of the secret.
        let begun = (1..secret.len())
            .rev()
            .find(|length| held[done..].ends_with(&secret[..*length]))
            .unwrap_or(0);
        write(&held[done..held.len() - begun]);
        held.drain(..held.len() - begun);
    }
    // What looks like the beginning of it, and nothing came after.
    if !held.is_empty() {
        write(HIDDEN);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::process::{Command, Stdio};

    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

    use super::pc::Tie;
    use super::*;
    use crate::account::Player;

    /// Tells a test that is started by another one what it is, and where it works.
    const ROLE: &str = "OLI_START_ROLE";
    const WHERE: &str = "OLI_START_WHERE";
    const PATIENCE: Duration = Duration::from_secs(20);

    fn role() -> Option<(String, PathBuf)> {
        let at = std::env::var_os(WHERE)?;
        Some((std::env::var(ROLE).ok()?, at.into()))
    }

    /// Ends this process where it stands, as the Task Manager does.
    fn end() -> ! {
        // SAFETY: the handle is that of this process and needs no closing.
        unsafe { TerminateProcess(GetCurrentProcess(), 7) };
        unreachable!("the process has ended")
    }

    thread_local! {
        /// Whether Windows ties no game of this thread, and the number of the last one.
        static UNTIED: Cell<(bool, u32)> = const { Cell::new((false, 0)) };
    }

    /// Is told how the game of this number was tied.
    pub(super) fn tied(tie: std::io::Result<Tie>, number: u32) -> std::io::Result<Tie> {
        let (fails, _) = UNTIED.get();
        UNTIED.set((fails, number));
        match fails {
            true => Err(std::io::ErrorKind::PermissionDenied.into()),
            false => tie,
        }
    }

    /// Is called between the note of a game and the moment it is let run.
    pub(super) fn noted() {
        if role().is_some_and(|(role, _)| role == "ends") {
            end();
        }
    }

    /// This very program, with the one test that plays the others.
    fn this(role: &str, at: &Path) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "start::tests::another", "--ignored"])
            .env(ROLE, role)
            .env(WHERE, at)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Ends the held game of this very test, should one be left.
    fn kill(number: u32) {
        let number = number.to_string();
        let ended = Command::new("taskkill")
            .args(["/F", "/PID", &number])
            .output();
        ended.unwrap();
    }

    fn until(what: &str, mut is_so: impl FnMut() -> bool) {
        let began = Instant::now();
        while !is_so() {
            assert!(began.elapsed() < PATIENCE, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// This very program in the place of Java.
    fn this_as_game(at: &Path) -> (Ready, Session) {
        let words = ["--exact", "--ignored"].map(str::to_owned).to_vec();
        let ready = Ready {
            left_out: Vec::new(),
            java: std::env::current_exe().unwrap(),
            game_dir: at.join("folder"),
            jvm: Jvm::Words(words),
            main_class: "start::tests::game".to_owned(),
            game: Vec::new(),
            values: Default::default(),
            offer: None,
        };
        let session = Session {
            player: Player {
                name: "Friend".to_owned(),
                id: "0123456789abcdef0123456789abcdef".parse().unwrap(),
            },
            token: serde_json::from_value("eyJhbGciOi.a-token.sig".into()).unwrap(),
            unsaved: false,
        };
        (ready, session)
    }

    /// The launcher that is ended, its game, and what the game starts.
    #[test]
    #[ignore = "is started by the other tests"]
    fn another() {
        let Some((role, at)) = role() else {
            return;
        };
        let told = |name: &str| at.join(name);
        if role == "game" || role == "of the game" {
            if role == "game" {
                // It ends by itself, as this one does.
                drop(OwnedHandle::from(this("of the game", &at).spawn().unwrap()));
            }
            std::fs::write(told(&role), std::process::id().to_string()).unwrap();
            let began = Instant::now();
            while !told("over").exists() && began.elapsed() < PATIENCE * 2 {
                std::thread::sleep(Duration::from_millis(20));
            }
            end();
        }
        let direct = Direct::new(&told("state"));
        let (ready, session) = this_as_game(&at);
        let _running = direct.0.start(&ready, &session).unwrap();
        until("the game runs", || told("of the game").exists());
        end();
    }

    /// Is run in the place of Java.
    #[test]
    #[ignore = "is started by the other tests"]
    fn game() {
        if let Some((_, at)) = role() {
            this("game", &at).spawn().unwrap().wait().unwrap();
        }
    }

    #[test]
    fn a_launcher_that_ends_before_the_game_was_let_run_leaves_none_that_plays() {
        let temp = tempfile::tempdir().unwrap();
        this("ends", temp.path()).status().unwrap();
        let state = temp.path().join("state");
        assert!(state.join(NOTE).is_file(), "it was noted");

        let next = Direct::new(&state);
        let began = Instant::now();
        while next.running().is_some() && began.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }

        let left = next.running();
        if let Some(left) = &left {
            kill(left.number());
        }
        assert!(left.is_none(), "a game that never ran is taken for one");
        assert!(!temp.path().join("game").exists(), "it did not run");
    }

    /// Should the launcher end then, it would be held for good, and taken for one that
    /// is played.
    #[test]
    fn a_game_that_cannot_be_tied_is_ended_before_it_is_noted() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let (ready, session) = this_as_game(temp.path());
        UNTIED.set((true, 0));

        let start = Direct::new(&state).0.start(&ready, &session);

        assert!(start.is_err(), "the start is told as failed");
        assert!(!state.join(NOTE).exists(), "nothing is noted");
        let (_, number) = UNTIED.get();
        assert_ne!(number, 0);
        until("it is ended", || started(number).is_none());
    }

    #[test]
    fn a_game_that_was_let_run_outlives_the_launcher_with_all_it_started() {
        let temp = tempfile::tempdir().unwrap();
        this("plays", temp.path()).status().unwrap();

        let next = Direct::new(&temp.path().join("state"));
        // What would end it does so at once.
        std::thread::sleep(Duration::from_millis(300));
        let is_there = |name: &str| {
            let number = std::fs::read_to_string(temp.path().join(name)).unwrap();
            started(number.parse().unwrap()).is_some()
        };
        let there = [is_there("game"), is_there("of the game")];
        let runs = next.running().is_some();
        std::fs::write(temp.path().join("over"), "").unwrap();

        assert_eq!((runs, there), (true, [true, true]));
        until("all of it ends", || next.running().is_none());
    }

    #[test]
    fn a_game_that_an_older_launcher_has_noted_is_read_where_that_took_it_down() {
        let output = |note: &str| serde_json::from_str::<Note>(note).unwrap().output;
        let old = r#"{"number":1,"started":1,"game_dir":"X:/x"}"#;
        assert_eq!(output(old).as_deref(), Some("oli-launcher.log"));
        let none = r#"{"number":1,"started":1,"game_dir":"X:/x","output":null}"#;
        assert_eq!(output(none), None);
    }

    /// Gives its pieces one by one.
    struct Pieces(Vec<&'static [u8]>);

    impl Read for Pieces {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let piece = self.0.remove(0);
            into[..piece.len()].copy_from_slice(piece);
            Ok(piece.len())
        }
    }

    fn copied(secret: &str, pieces: &[&'static str], most: u64) -> String {
        let mut to = Vec::new();
        let pieces = pieces.iter().map(|it| it.as_bytes()).collect();
        copy_without(secret.as_bytes(), Pieces(pieces), &mut to, most);
        String::from_utf8(to).unwrap()
    }

    #[test]
    fn the_secret_is_taken_out_wherever_it_is_cut() {
        for (pieces, expected) in [
            (&["a abab b"][..], "a *** b"),
            (&["a a", "b", "ab b"], "a *** b"),
            (&["ababab", "ab"], "******"),
            (&["aab", "ab"], "a***"),
            (&["ab", "c"], "abc"),
            // What it begins with is not told either.
            (&["x ab"], "x ***"),
            (&[], ""),
        ] {
            assert_eq!(copied("abab", pieces, 100), expected, "{pieces:?}");
        }
        assert_eq!(copied("", &["a", "b"], 100), "ab");
    }

    #[test]
    fn no_more_than_the_limit_is_written() {
        assert_eq!(copied("secret", &["12345", "67890"], 7), "1234567");
    }
}

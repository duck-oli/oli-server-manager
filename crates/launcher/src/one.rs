//! One launcher runs for a user's session. What it was started with is read here,
//! and a second start with a link hands the link to the first and ends.
//!
//! The link goes through a pipe that only this user can open. It is read by the
//! first as anything from outside: nothing but a link, and no longer than one.
//! The second one writes to it only after it has seen that the user made it, as
//! another account could have made one of that name. It says that the link was
//! handed over only once the first has answered that its manager is added, or that
//! the user is asked there. Where the first answers that it could not add it, the
//! user has read why there. Without an answer the second tries to be the first itself.

use std::{
    ffi::OsString,
    fs::OpenOptions,
    io::{self, Read as _, Write as _},
    os::windows::fs::OpenOptionsExt as _,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use mcsm_core::{
    rights::{OnlyUser, made_by_user, user_sid},
    single,
};
use mcsm_link::{Invite, Secret};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    runtime::Handle,
    sync::oneshot,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::{
    Security::SECURITY_ATTRIBUTES, Storage::FileSystem::SECURITY_IDENTIFICATION,
};

/// How long the first waits for what a client says.
const SILENT: Duration = Duration::from_secs(2);
/// How long a second start tries to hand its link over, which is longer than
/// one that says nothing can hold the pipe. The first waits as long to take it in.
const HAND_OVER: Duration = Duration::from_secs(10);
/// Between two tries of a second start that was not answered.
const AGAIN: Duration = Duration::from_millis(200);
/// What closes the link that is said to the first.
const END: u8 = 0;
/// What the first answers once the manager of a link is added, or the user is asked.
const TAKEN: u8 = 1;
/// And where it could not be.
const REFUSED: u8 = 2;

/// How the launcher was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    Real(Option<Invite>),
    /// `--demo <variant>`, which touches nothing.
    Demo(String),
}

/// Nothing, a link or `--demo <variant>`. All else is left out, and never shown
/// or written anywhere: it can hold a secret.
pub fn read_args(args: impl IntoIterator<Item = OsString>) -> Start {
    let args: Vec<OsString> = args.into_iter().collect();
    match args.as_slice() {
        [first, rest @ ..] if first == "--demo" => {
            let variant = rest.first().and_then(|one| one.to_str());
            Start::Demo(variant.unwrap_or_default().to_string())
        }
        [only] => Start::Real(only.to_str().and_then(Invite::read)),
        _ => Start::Real(None),
    }
}

/// Answers the second start that it can go. Dropped without that, the second
/// start takes it that the link was lost.
#[derive(Debug)]
pub struct Taken(oneshot::Sender<Answer>);

/// What the first says of a link that was handed to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Its manager is added, or the user is asked whether it is to be.
    Done,
    /// It could not be added, and the first has told the user why.
    Refused,
}

impl Taken {
    /// With the end that hears the answer.
    pub fn pair() -> (Taken, oneshot::Receiver<Answer>) {
        let (taken, answered) = oneshot::channel();
        (Taken(taken), answered)
    }

    pub fn answer(self) {
        let _ = self.0.send(Answer::Done);
    }

    pub fn refuse(self) {
        let _ = self.0.send(Answer::Refused);
    }
}

/// What a second start says to the first.
#[derive(Debug)]
pub enum Heard {
    /// The window is asked to the front.
    Wake,
    Link(Invite, Taken),
}

pub enum Instance {
    /// Kept as long as the launcher runs.
    First(First),
    /// Another one runs, and has been told.
    Second,
    /// Another one runs, and did not take the link in.
    Unheard,
    /// Another one is still at its end, and the link is nowhere.
    Ending,
    /// Another one runs, has told the user why it cannot add the link, and there
    /// is nothing more to do.
    Refused,
}

pub struct First {
    /// Ends the pipe, and tells when it is closed.
    stop: CancellationToken,
    closed: mpsc::Receiver<()>,
    guard: single::Guard,
}

impl First {
    /// See [`single::Ending::say`].
    pub fn ending(&self) {
        self.guard.ending().say();
    }
}

impl Drop for First {
    fn drop(&mut self) {
        self.stop.cancel();
        // Before the mutex goes, so that the next first finds the name free.
        let _ = self.closed.recv_timeout(Duration::from_secs(1));
    }
}

/// The first of the session keeps what it returns, and hears on `heard` of the
/// starts that follow. One that follows wakes the first, hands it `link` and
/// is `Second` once the first has added it or asks the user, or `Refused` once the
/// first has said that it cannot. Where the first does not answer, as when it is closing, this
/// tries for up to `HAND_OVER` to be the first in its place, and is `Unheard` if
/// that does not come either. One that says it is at its end is waited for longer, and all
/// of it together no longer than `single::ENDING`. Waits, so not for a thread that draws.
pub fn acquire(
    app: &str,
    link: Option<&Invite>,
    runtime: &Handle,
    heard: impl Fn(Heard) + Send + Sync + 'static,
) -> io::Result<Instance> {
    acquire_by(app, link, runtime, Instant::now() + single::ENDING, heard)
}

fn acquire_by(
    app: &str,
    link: Option<&Invite>,
    runtime: &Handle,
    end: Instant,
    heard: impl Fn(Heard) + Send + Sync + 'static,
) -> io::Result<Instance> {
    let heard = Arc::new(heard);
    let mut until = None;
    let guard = loop {
        let wake = heard.clone();
        // The window of the first is asked forward once.
        let ask = until.is_none();
        match single::acquire_by(app, ask, end, move || wake(Heard::Wake))? {
            single::Instance::First(guard) => break guard,
            single::Instance::Ending => return Ok(Instance::Ending),
            single::Instance::Second => {}
        }
        let Some(link) = link else {
            return Ok(Instance::Second);
        };
        let until = *until.get_or_insert_with(|| end.min(Instant::now() + HAND_OVER));
        if Instant::now() >= until {
            return Ok(Instance::Unheard);
        }
        match hand_over(app, link, until) {
            Ok(Answer::Done) => return Ok(Instance::Second),
            Ok(Answer::Refused) => return Ok(Instance::Refused),
            Err(_) => std::thread::sleep(AGAIN),
        }
    };
    let (stop, closed) = listen(app, runtime, move |link, taken| {
        heard(Heard::Link(link, taken))
    });
    Ok(Instance::First(First {
        stop,
        closed,
        guard,
    }))
}

/// Where the pipe cannot be made, as when someone else holds its name, the
/// launcher runs without being told of links.
fn listen(
    app: &str,
    runtime: &Handle,
    heard: impl Fn(Invite, Taken) + Send + 'static,
) -> (CancellationToken, mpsc::Receiver<()>) {
    let stop = CancellationToken::new();
    let (done, closed) = mpsc::channel();
    let _inside = runtime.enter();
    match pipe_name(app).and_then(|name| server(&name)) {
        Ok(server) => {
            let stopped = stop.clone();
            runtime.spawn(async move {
                stopped.run_until_cancelled(serve(server, heard)).await;
                // The pipe went with what was cancelled.
                let _ = done.send(());
            });
        }
        Err(error) => {
            tracing::warn!(kind = %error.kind(), "links of later starts are not heard");
        }
    }
    (stop, closed)
}

/// The name of the pipe by which a link is handed to the first, which carries the
/// user and the session.
fn pipe_name(app: &str) -> io::Result<String> {
    let user = user_sid()?;
    let session = single::session();
    Ok(format!(r"\\.\pipe\{app}-link-{session}-{user}"))
}

fn server(name: &str) -> io::Result<NamedPipeServer> {
    let access = OnlyUser::new()?;
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: access.descriptor(),
        bInheritHandle: 0,
    };
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .max_instances(1);
    // SAFETY: `attributes` and the descriptor they point to outlive the call.
    unsafe { options.create_with_security_attributes_raw(name, (&raw mut attributes).cast()) }
}

/// Reads one client after another, and answers each whose link was dealt with.
async fn serve(mut server: NamedPipeServer, heard: impl Fn(Invite, Taken)) {
    loop {
        if server.connect().await.is_ok() {
            if let Ok(Some(link)) = timeout(SILENT, read_link(&mut server)).await {
                let (taken, answered) = Taken::pair();
                heard(link, taken);
                if let Ok(Ok(answer)) = timeout(HAND_OVER, answered).await {
                    let said = match answer {
                        Answer::Done => TAKEN,
                        Answer::Refused => REFUSED,
                    };
                    if server.write_all(&[said]).await.is_ok() {
                        // Until it has gone: cutting the pipe would lose what it
                        // has not read yet.
                        let _ = timeout(SILENT, server.read(&mut [0])).await;
                    }
                }
            }
        } else {
            sleep(Duration::from_millis(50)).await;
        }
        let _ = server.disconnect();
    }
}

/// The link a client says, if that is all it says.
async fn read_link(server: &mut NamedPipeServer) -> Option<Invite> {
    let longest = Invite {
        host: [0; 32],
        secret: Secret::new([0; 32]),
    };
    let longest = longest.link().len();
    let mut said = Vec::new();
    let mut piece = [0; 256];
    while said.last() != Some(&END) {
        match server.read(&mut piece).await {
            // Gone before the end of what it had to say.
            Ok(0) | Err(_) => return None,
            Ok(read) => said.extend_from_slice(&piece[..read]),
        }
        // The link and what closes it.
        if said.len() > longest + 1 {
            return None;
        }
    }
    said.pop();
    Invite::read(std::str::from_utf8(&said).ok()?)
}

/// Writes the link to the first and hears its answer, on a thread of its own so
/// that one that does not read or answer holds this one no longer than `until`.
fn hand_over(app: &str, link: &Invite, until: Instant) -> io::Result<Answer> {
    let name = pipe_name(app)?;
    let text = link.link();
    let (done, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(write_to(&name, &text));
    });
    ended
        .recv_timeout(until.saturating_duration_since(Instant::now()))
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// One try: where the pipe is not made yet, or busy with another, the caller tries
/// again, after it has looked whether the first is still there.
fn write_to(name: &str, text: &str) -> io::Result<Answer> {
    let mut pipe = OpenOptions::new()
        .read(true)
        .write(true)
        // Whoever made the pipe learns who this is, and can do nothing as it.
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(name)?;
    if !made_by_user(&pipe)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    pipe.write_all(&[text.as_bytes(), &[END]].concat())?;
    let mut answer = [0];
    pipe.read_exact(&mut answer)?;
    match answer {
        [TAKEN] => Ok(Answer::Done),
        [REFUSED] => Ok(Answer::Refused),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::servers::tests::invite;
    use std::{os::windows::ffi::OsStringExt as _, path::Path};

    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
                GetNamedSecurityInfoW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
                SE_KERNEL_OBJECT,
            },
            DACL_SECURITY_INFORMATION, GetTokenInformation, OWNER_SECURITY_INFORMATION,
            TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    const LONG: Duration = Duration::from_secs(20);
    const SHORT: Duration = Duration::from_millis(300);

    fn taken(text: *mut u16) -> String {
        // SAFETY: Windows made a text that ends in a zero, which is freed once.
        unsafe {
            let length = (0..).take_while(|&at| *text.add(at) != 0).count();
            let taken = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            taken
        }
    }

    /// The SID of the user who runs the test.
    fn user_sid() -> String {
        let mut token = std::ptr::null_mut();
        // SAFETY: all buffers outlive the calls and are as large as is said.
        unsafe {
            assert!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0);
            let mut buffer = vec![0u64; 32];
            let mut size = 0;
            let size_of = (buffer.len() * 8) as u32;
            assert!(
                GetTokenInformation(
                    token,
                    TokenUser,
                    buffer.as_mut_ptr().cast(),
                    size_of,
                    &mut size
                ) != 0
            );
            let sid = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let mut text = std::ptr::null_mut();
            assert!(ConvertSidToStringSidW(sid, &mut text) != 0);
            windows_sys::Win32::Foundation::CloseHandle(token);
            taken(text)
        }
    }

    fn described(descriptor: *mut std::ffi::c_void, what: u32) -> String {
        let mut text = std::ptr::null_mut();
        // SAFETY: the descriptor is valid; the text is freed by `taken`.
        unsafe {
            assert!(
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    SDDL_REVISION_1,
                    what,
                    &mut text,
                    std::ptr::null_mut(),
                ) != 0
            );
            taken(text)
        }
    }

    /// Of a folder: who owns it, who may do what, and who runs the test.
    pub(crate) fn owner_and_access(folder: &Path) -> (String, String, String) {
        use std::os::windows::ffi::OsStrExt as _;
        let name: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: the name ends in a zero, and the descriptor is freed below.
        unsafe {
            let failed = GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            );
            assert_eq!(failed, 0);
            let owner = described(descriptor, OWNER_SECURITY_INFORMATION);
            let access = described(descriptor, DACL_SECURITY_INFORMATION);
            LocalFree(descriptor);
            let owner = owner.trim_start_matches("O:").to_string();
            (owner, access, user_sid())
        }
    }

    fn app(name: &str) -> String {
        format!("oli-launcher-test-{name}-{}", std::process::id())
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    /// What was heard, without the answering.
    #[derive(Debug, PartialEq)]
    enum Said {
        Wake,
        Link(Invite),
    }

    struct Running {
        _first: First,
        heard: mpsc::Receiver<Said>,
        app: String,
    }

    fn first(runtime: &Handle, name: &str) -> Running {
        let app = app(name);
        let (tell, heard) = mpsc::channel();
        let started = acquire(&app, None, runtime, move |said| {
            let said = match said {
                Heard::Wake => Said::Wake,
                Heard::Link(link, taken) => {
                    taken.answer();
                    Said::Link(link)
                }
            };
            let _ = tell.send(said);
        });
        let Instance::First(first) = started.unwrap() else {
            panic!("another one runs");
        };
        Running {
            _first: first,
            heard,
            app,
        }
    }

    impl Running {
        fn second(&self, runtime: &Handle, link: Option<&Invite>) {
            let second = acquire(&self.app, link, runtime, |_| {
                panic!("a second one hears nothing")
            });
            assert!(matches!(second.unwrap(), Instance::Second));
        }

        /// What is heard until nothing more comes.
        fn all_heard(&self) -> Vec<Said> {
            let mut all = vec![self.heard.recv_timeout(LONG).expect("nothing was heard")];
            while let Ok(next) = self.heard.recv_timeout(SHORT) {
                all.push(next);
            }
            all
        }

        fn client(&self) -> std::fs::File {
            let name = pipe_name(&self.app).unwrap();
            let until = std::time::Instant::now() + LONG;
            loop {
                match OpenOptions::new().write(true).open(&name) {
                    Ok(pipe) => return pipe,
                    Err(_) if std::time::Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        }
    }

    fn args(of: &[&str]) -> Start {
        read_args(of.iter().map(OsString::from))
    }

    #[test]
    fn a_link_in_the_arguments_is_read_in_both_its_forms() {
        let link = invite(1, 2);
        let page = link.link();
        let letters = page.split('#').nth(1).unwrap();
        for given in [page.clone(), format!("oli-launcher:{letters}")] {
            assert_eq!(args(&[&given]), Start::Real(Some(link.clone())), "{given}");
        }
        assert_eq!(args(&[]), Start::Real(None));
        assert_eq!(args(&["--demo"]), Start::Demo(String::new()));
        assert_eq!(args(&["--demo", "away"]), Start::Demo("away".into()));
    }

    #[test]
    fn arguments_of_any_other_kind_are_left_out() {
        let page = invite(1, 2).link();
        for given in [
            &[""][..],
            &["oli-launcher:"],
            &["oli-launcher:no"],
            &["--tray"],
            &["x", "--demo"],
            // More than the one a link is: an address with quotes in it could add them.
            &[&page, "--demo"],
            &[&page, &page],
            &["oli-launcher:", "--demo", "away"],
        ] {
            assert_eq!(args(given), Start::Real(None), "{given:?}");
        }
        let broken = OsString::from_wide(&[0xd800]);
        assert_eq!(read_args([broken]), Start::Real(None));
    }

    #[test]
    fn a_second_start_hands_its_link_to_the_first_and_ends() {
        let runtime = runtime();
        let running = first(runtime.handle(), "link");
        running.second(runtime.handle(), Some(&invite(1, 2)));
        let mut heard = running.all_heard();
        heard.sort_by_key(|said| matches!(said, Said::Link(_)));
        assert_eq!(heard, [Said::Wake, Said::Link(invite(1, 2))]);
        // And again, with the next one.
        running.second(runtime.handle(), Some(&invite(3, 4)));
        assert!(running.all_heard().contains(&Said::Link(invite(3, 4))));
    }

    #[test]
    fn a_second_start_without_a_link_only_wakes_the_first() {
        let runtime = runtime();
        let running = first(runtime.handle(), "wake");
        running.second(runtime.handle(), None);
        assert_eq!(running.all_heard(), [Said::Wake]);
    }

    #[test]
    fn once_the_first_is_gone_the_next_one_is_the_first() {
        let runtime = runtime();
        drop(first(runtime.handle(), "gone"));
        let next = first(runtime.handle(), "gone");
        next.second(runtime.handle(), Some(&invite(5, 6)));
        assert!(next.all_heard().contains(&Said::Link(invite(5, 6))));
    }

    #[test]
    fn only_a_link_and_nothing_longer_is_taken_from_the_pipe() {
        let runtime = runtime();
        let running = first(runtime.handle(), "junk");
        let link = invite(1, 2).link();
        for said in [
            "not a link".to_string(),
            format!("{link}a"),
            format!("{link}\n"),
            format!("{}{link}", " ".repeat(10)),
            "x".repeat(64 << 10),
        ] {
            let mut pipe = running.client();
            // One that is too long can be cut off while it is written.
            let _ = pipe.write_all(format!("{said}\0").as_bytes());
        }
        // A real one still gets through, and it alone.
        running.second(runtime.handle(), Some(&invite(7, 8)));
        let mut heard = running.all_heard();
        heard.retain(|said| *said != Said::Wake);
        assert_eq!(heard, [Said::Link(invite(7, 8))]);
    }

    #[test]
    fn one_that_says_nothing_does_not_hold_the_pipe_for_good() {
        let runtime = runtime();
        let running = first(runtime.handle(), "silent");
        let silent = running.client();
        running.second(runtime.handle(), Some(&invite(1, 2)));
        assert!(running.all_heard().contains(&Said::Link(invite(1, 2))));
        drop(silent);
    }

    #[test]
    fn only_this_user_gets_to_the_pipe() {
        let runtime = runtime();
        let running = first(runtime.handle(), "access");
        let pipe = running.client();
        use std::os::windows::io::AsRawHandle as _;
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: the handle is open, and the descriptor is freed below.
        let (owner, access) = unsafe {
            let failed = GetSecurityInfo(
                pipe.as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            );
            assert_eq!(failed, 0);
            let owner = described(descriptor, OWNER_SECURITY_INFORMATION);
            let access = described(descriptor, DACL_SECURITY_INFORMATION);
            LocalFree(descriptor);
            (owner, access)
        };
        let user = user_sid();
        assert_eq!(owner, format!("O:{user}"));
        assert_eq!(access.matches("(A;").count(), 1, "{access}");
        assert!(access.contains(&format!(";;;{user})")), "{access}");
        assert!(access.starts_with("D:P"), "{access}");
        assert!(pipe_name(&running.app).unwrap().contains(&user));
    }

    /// What another account made is not written to: a pipe of the name could be
    /// anybody's.
    #[test]
    fn what_another_account_made_is_not_trusted() {
        let system = std::env::var_os("SystemRoot").unwrap();
        let theirs = std::fs::File::open(Path::new(&system).join(r"System32\notepad.exe")).unwrap();
        assert!(!made_by_user(&theirs).unwrap());
        let runtime = runtime();
        let running = first(runtime.handle(), "own");
        assert!(made_by_user(&running.client()).unwrap());
    }

    /// What is heard is handed on by the thread of the runtime.
    #[test]
    fn a_link_is_heard_though_nobody_reads_the_pipe_yet() {
        let runtime = runtime();
        let running = first(runtime.handle(), "soon");
        let mut client = running.client();
        let said = format!("{}\0", invite(9, 9).link());
        client.write_all(said.as_bytes()).unwrap();
        drop(client);
        assert_eq!(
            running.heard.recv_timeout(LONG).unwrap(),
            Said::Link(invite(9, 9))
        );
    }

    /// A first that leaves the answer to the test.
    fn unanswering(runtime: &Handle, name: &str) -> (First, mpsc::Receiver<Heard>, String) {
        let app = app(name);
        let (tell, heard) = mpsc::channel();
        let started = acquire(&app, None, runtime, move |said| {
            let _ = tell.send(said);
        });
        let Instance::First(first) = started.unwrap() else {
            panic!("another one runs");
        };
        (first, heard, app)
    }

    /// A second start with a link, on a thread of its own.
    fn starting(runtime: &Handle, app: &str, link: Invite) -> std::thread::JoinHandle<Instance> {
        let (runtime, app) = (runtime.clone(), app.to_string());
        std::thread::spawn(move || acquire(&app, Some(&link), &runtime, |_| {}).unwrap())
    }

    fn the_link(heard: &mpsc::Receiver<Heard>) -> (Invite, Taken) {
        loop {
            match heard.recv_timeout(LONG).expect("no link was heard") {
                Heard::Link(link, taken) => return (link, taken),
                Heard::Wake => {}
            }
        }
    }

    #[test]
    fn a_second_start_says_it_handed_over_only_once_the_link_is_taken_in() {
        let runtime = runtime();
        let (_first, heard, app) = unanswering(runtime.handle(), "taken");
        let second = starting(runtime.handle(), &app, invite(1, 2));
        let (link, taken) = the_link(&heard);
        assert_eq!(link, invite(1, 2));
        std::thread::sleep(SHORT);
        assert!(!second.is_finished(), "it did not wait to be answered");
        taken.answer();
        assert!(matches!(second.join().unwrap(), Instance::Second));
    }

    #[test]
    fn a_link_that_the_first_refuses_ends_the_second_without_another_try() {
        let runtime = runtime();
        let (_first, heard, app) = unanswering(runtime.handle(), "refused");
        let second = starting(runtime.handle(), &app, invite(1, 2));
        the_link(&heard).1.refuse();
        assert!(matches!(second.join().unwrap(), Instance::Refused));
        let mut more = std::iter::from_fn(|| heard.recv_timeout(SHORT).ok());
        assert!(!more.any(|said| matches!(said, Heard::Link(..))));
    }

    /// The first hangs as it hears the link, for as long as the test holds it: it gives
    /// up nothing by itself and closes no pipe, so only the second can end the wait.
    #[test]
    fn a_first_that_hangs_is_given_up_within_the_time_of_a_hand_over() {
        // The best of three: a busy PC may be late with one.
        let mut all = Vec::new();
        for _ in 0..3 {
            let took = beside_a_first_that_hangs();
            assert!(took >= HAND_OVER, "{took:?}");
            if took < HAND_OVER + Duration::from_secs(3) {
                return;
            }
            all.push(took);
        }
        panic!("{all:?}");
    }

    /// How long a second start took, by its own clock from its beginning.
    fn beside_a_first_that_hangs() -> Duration {
        let runtime = runtime();
        let app = app("hangs");
        let (tell, heard) = mpsc::channel();
        let (go_on, held) = mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let first = acquire(&app, None, runtime.handle(), move |said| {
            if let Heard::Link(_, taken) = said {
                let _ = tell.send(());
                // Also let go when the test fails.
                let _ = held.lock().unwrap().recv();
                drop(taken);
            }
        });
        let Ok(Instance::First(_first)) = first else {
            panic!("another one runs");
        };
        let handle = runtime.handle().clone();
        let second = std::thread::spawn(move || {
            let began = Instant::now();
            let came = acquire(&app, Some(&invite(1, 2)), &handle, |_| {}).unwrap();
            (came, began.elapsed())
        });
        let (came, took) = ended(second);
        assert!(matches!(came, Instance::Unheard));
        heard.try_recv().expect("no link was heard");
        drop(go_on);
        took
    }

    /// A first of which nothing runs any more: its pipe is there and is never
    /// read, so only the second itself can end the wait.
    #[test]
    fn a_pipe_that_nobody_serves_is_given_up_too() {
        let runtime = runtime();
        let app = app("unserved");
        let held = single::acquire(&app, true, || {}).unwrap();
        assert!(matches!(held, single::Instance::First(_)));
        let inside = runtime.enter();
        let _pipe = server(&pipe_name(&app).unwrap()).unwrap();
        drop(inside);
        let second = starting(runtime.handle(), &app, invite(1, 2));
        assert!(matches!(ended(second), Instance::Unheard));
    }

    /// It says so only after it was asked, and its pipe is gone by then: the time that was
    /// waited before counts.
    #[test]
    fn a_link_waits_for_one_that_ends_no_longer_than_there_is_time_in_all() {
        let runtime = runtime();
        let app = app("still-ending");
        let held = single::acquire(&app, true, || {}).unwrap();
        let single::Instance::First(first) = held else {
            panic!("another one runs");
        };
        let (handle, of) = (runtime.handle().clone(), app.clone());
        let limit = Duration::from_secs(3);
        let second = std::thread::spawn(move || {
            let began = Instant::now();
            let came = acquire_by(&of, Some(&invite(1, 2)), &handle, began + limit, |_| {});
            (came.unwrap(), began.elapsed())
        });
        std::thread::sleep(Duration::from_secs(1));
        first.ending().say();
        let (came, took) = ended(second);
        assert!(matches!(came, Instance::Ending));
        // Well below what a wait of its own would add to the second there was before.
        assert!(took >= limit && took < 2 * limit, "{took:?}");
    }

    /// What it came to, which is waited for no longer than `LONG`.
    fn ended<T: Send + 'static>(second: std::thread::JoinHandle<T>) -> T {
        let (done, came) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(second.join().unwrap());
        });
        came.recv_timeout(LONG).expect("the second start hangs")
    }

    /// As when the first is stuck, or cannot take a link any more.
    #[test]
    fn a_link_that_the_first_does_not_take_is_not_said_to_be_handed_over() {
        let runtime = runtime();
        let (_first, heard, app) = unanswering(runtime.handle(), "stuck");
        let second = starting(runtime.handle(), &app, invite(1, 2));
        drop(the_link(&heard));
        assert!(matches!(second.join().unwrap(), Instance::Unheard));
    }

    #[test]
    fn a_second_start_becomes_the_first_once_one_that_is_closing_is_gone() {
        let runtime = runtime();
        let (first, heard, app) = unanswering(runtime.handle(), "closing");
        let second = starting(runtime.handle(), &app, invite(1, 2));
        drop(the_link(&heard));
        std::thread::sleep(SHORT);
        drop(first);
        assert!(matches!(second.join().unwrap(), Instance::First(_)));
    }
}

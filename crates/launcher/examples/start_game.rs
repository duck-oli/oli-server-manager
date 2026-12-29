//! Signs in at the real services and starts the real game, without a server, to see that
//! it works:
//!
//! ```sh
//! cargo run -p mcsm-launcher --example start_game -- 26.4.1
//! ```
//!
//! It fetches the game and its Java, hundreds of megabytes, and keeps all of it in
//! `target\start-trial`, which it removes before and after. It never comes near the
//! launcher's own folder or `.minecraft`. It tells only what worked: no name, no token,
//! no address and no path.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use mcsm_core::{http::Http, java::JavaStore};
use mcsm_launcher::Error;
use mcsm_launcher::account::{Account, Ends, Session};
use mcsm_launcher::game::{Home, Launch, Options, ready};
use mcsm_launcher::loaders::{Job, Web};
use mcsm_launcher::paths::Paths;
use mcsm_launcher::start::{Direct, Ended, Start as _};
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;
use url::Url;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};
use windows_sys::core::BOOL;

use trial::{browse, remove, yes};

mod trial;

const LOOK: Duration = Duration::from_millis(500);
/// How often the folder is tried to be removed, as others may look at new files.
const TRIES: u32 = 20;

#[tokio::main]
async fn main() {
    // What breaks could name a path.
    std::panic::set_hook(Box::new(|_| println!("the trial broke")));
    let Some(game) = std::env::args().nth(1) else {
        println!("which version? such as 26.4.1");
        return;
    };
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    // Java is told whole paths, without a way back in them.
    let Ok(folder) = std::path::absolute(folder) else {
        println!("the folder of the trial cannot be found");
        return;
    };
    let folder = folder.join("start-trial");
    if remove(&folder).is_err() {
        println!("the folder of an earlier trial cannot be removed: close what uses it");
        return;
    }
    let paths = Paths::under(&folder);
    if paths.make().is_ok() {
        let account = Account::open(&paths.state, Ends::real());
        // On a task of its own, so that what breaks there leaves nothing behind.
        let trial = {
            let (paths, account) = (paths.clone(), Arc::new(account));
            let mine = account.clone();
            let ended = tokio::spawn(async move { trial(&game, &paths, &mine).await }).await;
            let signed_out = account.sign_out().await.is_ok();
            println!("the account is removed: {}", yes(signed_out));
            ended
        };
        if trial.is_err() {
            println!("the trial did not come to its end");
        }
    } else {
        println!("the folder of the trial cannot be made");
    }
    let mut removed = remove(&folder).is_ok();
    for _ in 0..TRIES {
        if removed {
            break;
        }
        tokio::time::sleep(LOOK).await;
        removed = remove(&folder).is_ok();
    }
    println!("the folder of the trial is removed: {}", yes(removed));
}

async fn trial(game: &str, paths: &Paths, account: &Account) {
    println!("sign in in the browser, within five minutes");
    let cancel = CancellationToken::new();
    let open = |url: &Url| {
        if !browse(url) {
            println!("the browser cannot be opened");
            cancel.cancel();
        }
    };
    if let Err(out) = account.sign_in(open, &cancel).await {
        println!("signed in: no ({out:?})");
        return;
    }
    println!("signed in: yes");

    println!("the game and its Java are fetched, which can take minutes");
    let core = paths.core();
    let Ok(http) = Http::new(&core) else {
        println!("nothing can be fetched");
        return;
    };
    let (tx, mut told) = unbounded_channel();
    // It is not looked at: what is told can hold paths.
    tokio::spawn(async move { while told.recv().await.is_some() {} });
    let job = Job {
        minecraft: paths.minecraft.clone(),
        tmp: paths.tmp.clone(),
        notes: paths.state.join("loaders"),
        outside: Arc::new(Web {
            http: Arc::new(http),
            java: Arc::new(JavaStore::new(&core)),
        }),
        tx,
        cancel: CancellationToken::new(),
        seen: Arc::default(),
    };
    let launch = Launch {
        game: game.to_owned(),
        loader: None,
        game_dir: paths.games.join("trial"),
        address: None,
        memory_mb: 2048,
        jvm: Options::OfFriend(Vec::new()),
    };
    let ready = match ready(&launch, &Home::default(), &job).await {
        Ok(ready) => ready,
        Err(error) => {
            println!("the game is ready: no ({})", kind(&error));
            return;
        }
    };
    println!("the game is ready: yes");
    // Only now, so that it lasts.
    match account.session().await {
        Ok(session) => play(paths, &ready, &session).await,
        Err(out) => println!("a session for the game: no ({out:?})"),
    }
}

async fn play(paths: &Paths, ready: &mcsm_launcher::game::Ready, session: &Session) {
    let mut running = match Direct::new(&paths.state).start(ready, session).await {
        Ok(running) => running,
        Err(error) => {
            println!("the game was started: no ({})", kind(&error));
            return;
        }
    };
    println!("the game was started: yes. Close it once you have seen it");
    let number = running.number();
    let mut window = false;
    let ended = {
        let mut ended = std::pin::pin!(running.ended());
        loop {
            tokio::select! {
                ended = &mut ended => break ended,
                () = tokio::time::sleep(LOOK), if !window => {
                    window = has_window(number);
                    if window {
                        println!("a window came: yes");
                    }
                }
            }
        }
    };
    if !window {
        println!("a window came: no");
    }
    match running.code() {
        Some(code) => println!("it ended with the code {}", code.cast_signed()),
        None => println!("it ended with a code that is not known"),
    }
    let crashed = matches!(ended, Ended::Failed { report: Some(_) });
    println!("it wrote a report of a crash: {}", yes(crashed));
}

/// What went wrong, without what it went wrong with.
fn kind(error: &Error) -> &'static str {
    match error {
        Error::Core(error) => error.kind(),
        Error::BadVersion(why) => why,
        Error::BadFolder => "Java cannot be told the folder",
        Error::TooLong => "the command is too long",
        _ => "something else",
    }
}

/// Whether a process shows a window.
fn has_window(number: u32) -> bool {
    struct Looked {
        number: u32,
        found: bool,
    }
    unsafe extern "system" fn look(window: *mut std::ffi::c_void, to: isize) -> BOOL {
        // SAFETY: it is the `Looked` below, which outlives the call and is no one else's
        // meanwhile.
        let looked = unsafe { &mut *(to as *mut Looked) };
        let mut owner = 0;
        // SAFETY: Windows gave the window, and `owner` outlives the call.
        unsafe { GetWindowThreadProcessId(window, &mut owner) };
        // SAFETY: as above.
        looked.found |= owner == looked.number && unsafe { IsWindowVisible(window) } != 0;
        BOOL::from(!looked.found)
    }
    let mut looked = Looked {
        number,
        found: false,
    };
    // SAFETY: `look` is as Windows wants it, and gets the address of `looked`, which it
    // uses only during the call.
    unsafe { EnumWindows(Some(look), &raw mut looked as isize) };
    looked.found
}

//! Starts the launcher.
//!
//! Its setup asks it about the folder with `--setup`, see `setup.rs`, and where that
//! takes an administrator the launcher is started once more to give it, which is in the
//! core. Neither opens a window, or anything the launcher keeps.
//!
//! Its one argument is a link, `oli-launcher:...` or the page's address, which
//! adds the servers of a manager. `--demo` shows the states of the draft and
//! touches no disk, no network, no account and no server: `--demo first` is a server
//! that nothing was fetched of, `--demo 40` has forty, and so on for all that are named
//! in `demo::VARIANTS`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{io::ErrorKind, panic::Location, path::Path, rc::Rc, sync::Arc, time::Duration};

use gpui_kit::{AppContext as _, Context, QuitMode};
use mcsm_core::{
    elevated, handover, http::Http, installed::note_version, layout::LayoutStore, logfile::LogFile,
};
use mcsm_launcher::{
    Error,
    account::{Account, Ends},
    app::{Desktop, Launcher, NoDesktop, open_window},
    backend::{Backend as _, Real},
    choices::Choices,
    demo::Demo,
    desk::Desk,
    hands,
    one::{self, Heard, Instance, Start},
    paths::{APP_ID, APP_NAME, Paths},
    setup,
    tray::{Tray, TrayEvent},
    updates::{self, Came, Updater},
    win,
    work::{Updates, Work},
};
use mcsm_link::{Invite, Net};
use mcsm_ui::system::{animations_enabled, message_box};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tracing_subscriber::{filter::filter_fn, layer::SubscriberExt as _};
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};

/// How long the rest of the log, and what still runs, are waited for at the end.
const END_LIMIT: Duration = Duration::from_secs(2);
const CANNOT_START: &str = "런처를 시작하지 못했습니다. PC를 다시 시작해 주세요.";
const STILL_ENDING: &str = "아직 끝나는 중입니다. 잠시 뒤 다시 켜 주세요.";
const NOT_TAKEN: &str =
    "켜져 있는 런처에 링크를 전하지 못했습니다. 잠시 뒤 링크를 다시 눌러 주세요.";
/// The launcher makes a new one then. Its own rights it has put right by itself before.
const UNSAFE_FOLDER: &str = "이 폴더는 다른 사람이 바꿀 수 있어 런처를 시작하지 않았습니다. \
     폴더 이름을 바꾸고 다시 실행하세요.";
const NO_ROOM: &str = "디스크 공간이 모자랍니다.";

fn main() {
    // A DLL that is loaded by its name from here on comes from System32 and not
    // from beside the exe. `build.rs` sees to those loaded before.
    // SAFETY: takes a flag only. It cannot fail on a Windows the app runs on.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    // Before anything else, so that the run with rights starts this very file.
    elevated::note_app();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let asked = elevated::answer(args.iter().cloned());
    if let Some(code) = asked.or_else(|| setup::answer(args.iter().cloned())) {
        std::process::exit(code);
    }
    // How a version of the launcher started this one, if one did.
    let came = Came::of(args.iter().map(|arg| arg.to_string_lossy().into_owned()));
    match one::read_args(args) {
        Start::Demo(variant) => {
            let (_nobody, heard) = unbounded_channel();
            let demo = Arc::new(Demo::new(&variant));
            let stage = demo.clone();
            run(demo, false, heard, move |launcher, cx| {
                stage.stage(launcher, cx);
            });
        }
        Start::Real(link) => real(link, came),
    }
}

fn real(link: Option<Invite>, came: Came) {
    // A version that is watched says nothing that would keep it open: ending is what
    // brings the one before back.
    let say = |said: &str| {
        if !came.watched() {
            message_box(APP_NAME, said);
        }
    };
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        say(CANNOT_START);
        return;
    };
    let (tell, heard) = unbounded_channel();
    // Before any file is touched: a second start only hands over its link.
    let said = move |said| {
        let _ = tell.send(said);
    };
    let first = match one::acquire(APP_ID, link.as_ref(), runtime.handle(), said) {
        Ok(Instance::First(first)) => first,
        // One is up, which is all the version before wants to know.
        Ok(Instance::Second) => return came.origin.say_up(APP_ID),
        // The first one shows why.
        Ok(Instance::Refused) => std::process::exit(1),
        Ok(Instance::Ending) => {
            // It was up, as above.
            came.origin.say_up(APP_ID);
            say(STILL_ENDING);
            std::process::exit(1);
        }
        Ok(Instance::Unheard) => {
            message_box(APP_NAME, NOT_TAKEN);
            // Not as if all were well: the link is nowhere.
            std::process::exit(1);
        }
        Err(_) => {
            say(CANNOT_START);
            return;
        }
    };
    let own = updates::own_places();
    // A version that did not come up and could not be taken back then is now. Not
    // while the version before still tries this one out: that one decides.
    let back = came.passed_back();
    let back: Vec<&str> = back.iter().map(String::as_str).collect();
    let first = match &own {
        Some(places) if !came.watched() => match handover::take_back_late(places, &back, first) {
            Some(first) => first,
            None => return,
        },
        _ => first,
    };
    let mut log = None;
    let mut core = None;
    let opened = Paths::detect().and_then(|paths| {
        paths.make()?;
        log = log_to(&paths);
        core = Some(paths.core());
        let backend = Arc::new(runtime.block_on(Real::open(
            &paths,
            Net::Real {
                relay: None,
                port: 0,
            },
        ))?);
        let account = Arc::new(Account::open(&paths.state, Ends::real()));
        let hands = hands::Real::new(account.clone(), backend.friends(), &paths)?;
        let choices = Choices::open(&paths)?;
        let order = LayoutStore::open(&paths.core());
        // All that it begins runs on the runtime.
        let _within = runtime.enter();
        let (shown, hands) = (backend.clone(), Arc::new(hands));
        let updater = match &own {
            Some(places) => {
                // Before any new one can be fetched.
                places.clean_new();
                note_version(places.exe(), updates::own_version());
                updates::keep_notices(places);
                Some(Updater::new(
                    updates::feed(),
                    Http::named(&paths.core(), APP_ID, env!("CARGO_PKG_VERSION"))?,
                    places.clone(),
                    updates::own_version(),
                    came.origin,
                    runtime.handle().clone(),
                ))
            }
            None => None,
        };
        let updating = updater.clone().map(|one| one as Arc<dyn Updates>);
        let memory = win::memory_mb();
        let work = Arc::new(Work::open(shown, hands, updating, choices, order, memory));
        if let Some(updater) = &updater {
            updater.follow(updates::DAILY);
        }
        Ok((backend, account, work, updater))
    });
    // What is to be put in place once all else is over.
    let mut leaving = None;
    match opened {
        Ok((backend, account, work, updater)) => {
            let (attending, came) = (updater.clone(), came.clone());
            let behind = runtime.handle().clone();
            run(work.clone(), true, heard, move |launcher, cx| {
                if let Some(invite) = link {
                    launcher.take(invite, None, cx);
                }
                updates::attend(launcher, cx, attending, came);
                // Only now, and behind: the disk can take its time, and a link is taken
                // meanwhile.
                if let Some(core) = core {
                    behind.spawn_blocking(move || mcsm_core::java::sweep(&core));
                }
            });
            if let Some(updater) = &updater {
                updater.close();
                leaving = updater.leaving();
            }
            // A start from now on finds nobody to wake, and takes the place of this one
            // once it is over. A new version is started by this one.
            if leaving.is_none() {
                first.ending();
            }
            // What is still owed to the disk comes before the managers, who may take
            // their time: Windows can end the launcher meanwhile.
            account.close();
            runtime.block_on(work.close());
            drop(work);
            // The managers know at once that this friend is gone, and nothing is
            // written any more. Waited for however long the disk takes: only
            // then may the next one read what is kept.
            runtime.block_on(backend.close());
            // Which tries it once more, if that did not work.
            drop(account);
        }
        // The kind is enough for the log, and nothing of it has a path.
        Err(error) => {
            tracing::error!("the launcher cannot read what it keeps");
            say(&cannot_read(&error));
        }
    }
    if let Some(log) = &log {
        log.flush_at_end(END_LIMIT);
    }
    // What still runs on tokio is not waited for.
    runtime.shutdown_timeout(END_LIMIT);
    match leaving {
        // Watched until it has come up: this process stays for that, without a
        // window and with nothing of the friend's open.
        Some(leaving) => {
            let passed_on: Vec<&str> = leaving.passed_on.iter().map(String::as_str).collect();
            let (places, release) = (&leaving.places, &leaving.release);
            handover::exchange(places, release, first, APP_ID, &passed_on);
        }
        None => drop(first),
    }
}

/// What is said where the launcher cannot use what it keeps.
fn cannot_read(error: &Error) -> String {
    use mcsm_core::Error as Core;
    match error {
        Error::Core(Core::UnsafeFolder(folder)) => {
            format!("{UNSAFE_FOLDER}\n\n{}", folder.display())
        }
        Error::Core(Core::DiskFull { .. }) => NO_ROOM.into(),
        Error::Core(Core::Io { source, .. }) if source.kind() == ErrorKind::StorageFull => {
            NO_ROOM.into()
        }
        _ => "런처의 폴더를 읽거나 쓸 수 없습니다. PC를 다시 시작해 주세요.".into(),
    }
}

/// The log, without what `may_log` keeps out of it: iroh writes addresses and
/// the numbers of PCs at every level.
fn log_to(paths: &Paths) -> Option<Arc<LogFile>> {
    let log = Arc::new(LogFile::new(paths.log.clone()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.clone())
        .with_max_level(tracing::Level::INFO)
        .finish()
        .with(filter_fn(|line| mcsm_link::may_log(line.target())));
    tracing::subscriber::set_global_default(subscriber).ok()?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "the launcher starts");
    let last = log.clone();
    // Only where it happened: the message can hold a path.
    std::panic::set_hook(Box::new(move |panic| {
        let at = panic.location().map(place);
        tracing::error!(at, "the launcher broke");
        last.flush_within(END_LIMIT);
    }));
    Some(log)
}

/// Where the program broke, by the name of the file alone: the whole path of one
/// from a crate holds the name of whoever built the launcher.
fn place(at: &Location) -> String {
    let file = Path::new(at.file()).file_name().unwrap_or_default();
    format!("{}:{}:{}", file.to_string_lossy(), at.line(), at.column())
}

/// The launcher, until it is quit. `heard` is what later starts say, and `first` what is
/// done once it is there. Only with an `icon` it stays without a window.
fn run(
    desk: Arc<dyn Desk>,
    icon: bool,
    mut heard: UnboundedReceiver<Heard>,
    first: impl FnOnce(&mut Launcher, &mut Context<Launcher>) + 'static,
) {
    let app = gpui_kit::application()
        .with_assets(mcsm_ui::assets())
        .with_quit_mode(QuitMode::Explicit);
    app.run(move |cx| {
        mcsm_ui::init(cx);
        cx.set_reduce_motion(!animations_enabled());
        let (events, mut asked) = unbounded_channel();
        let tray = icon.then(|| Tray::new(events).ok()).flatten();
        let desktop: Rc<dyn Desktop> = match tray {
            Some(tray) => Rc::new(tray),
            None => Rc::new(NoDesktop { goes_on: icon }),
        };
        let leaving = desktop.clone();
        cx.on_app_quit(move |_| {
            leaving.leave();
            async {}
        })
        .detach();
        let launcher = cx.new(|cx| Launcher::new(desk, desktop, cx));
        open_window(&launcher, cx);
        launcher.update(cx, first);
        let of = launcher.clone();
        cx.spawn(async move |cx| {
            while let Some(event) = asked.recv().await {
                cx.update(|cx| {
                    if event == TrayEvent::SettingsChanged {
                        cx.set_reduce_motion(!animations_enabled());
                        return;
                    }
                    of.update(cx, |launcher, cx| launcher.tray_said(event, cx));
                });
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Some(said) = heard.recv().await {
                cx.update(|cx| {
                    launcher.update(cx, |launcher, cx| match said {
                        Heard::Link(invite, taken) => {
                            launcher.take(invite, Some(taken), cx);
                            launcher.show(cx);
                        }
                        Heard::Wake => launcher.come_back(cx),
                    });
                });
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_that_fails_says_what_helps() {
        let folder = Path::new("X:/local/oli-launcher");
        let at_fault = |error: mcsm_core::Error| cannot_read(&error.into());
        let said = at_fault(mcsm_core::Error::UnsafeFolder(folder.into()));
        assert!(
            said.contains("폴더 이름을 바꾸고 다시 실행하세요"),
            "{said}"
        );
        assert!(said.ends_with("X:/local/oli-launcher"), "{said}");
        let io = |kind: ErrorKind| mcsm_core::Error::Io {
            path: folder.into(),
            source: kind.into(),
        };
        let full = "디스크 공간이 모자랍니다.";
        assert_eq!(at_fault(io(ErrorKind::StorageFull)), full);
        assert_eq!(at_fault(mcsm_core::Error::DiskFull { need: None }), full);
        let other = at_fault(io(ErrorKind::PermissionDenied));
        assert!(other.contains("PC를 다시 시작해 주세요"), "{other}");
    }

    #[test]
    fn the_log_says_where_it_broke_without_a_path() {
        let here = Location::caller();
        let said = place(here);
        assert_eq!(said, format!("main.rs:{}:{}", here.line(), here.column()));
    }
}

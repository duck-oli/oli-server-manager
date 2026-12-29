//! Starts the launcher.
//!
//! Its one argument is a link, `oli-launcher:...` or the page's address, which
//! adds the servers of a manager. `--demo` shows the states of the draft and
//! touches no disk, no network and no server: `--demo empty` has no manager,
//! `relayed`, `connecting`, `away`, `refused` and `outdated` show how it stands
//! with the manager, and `set-aside` a list that could not be read.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{panic::Location, path::Path, sync::Arc, time::Duration};

use gpui_kit::{AppContext as _, QuitMode};
use mcsm_core::logfile::LogFile;
use mcsm_launcher::{
    Error,
    account::{Account, Ends},
    app::{Launcher, open_window},
    backend::{Backend, Real},
    demo::Demo,
    one::{self, Heard, Instance, Start},
    paths::{APP_ID, APP_NAME, Paths},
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
const NOT_TAKEN: &str =
    "켜져 있는 런처에 링크를 전하지 못했습니다. 잠시 뒤 링크를 다시 눌러 주세요.";
const UNSAFE_FOLDER: &str =
    "런처의 폴더를 다른 계정이 바꿀 수 있거나 다른 곳으로 이어져 있어 시작하지 않았습니다.";

fn main() {
    // A DLL that is loaded by its name from here on comes from System32 and not
    // from beside the exe. `build.rs` sees to those loaded before.
    // SAFETY: takes a flag only. It cannot fail on a Windows the app runs on.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    match one::read_args(std::env::args_os().skip(1)) {
        Start::Demo(variant) => {
            let (_nobody, heard) = unbounded_channel();
            run(Arc::new(Demo::new(&variant)), None, heard);
        }
        Start::Real(link) => real(link),
    }
}

fn real(link: Option<Invite>) {
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        message_box(APP_NAME, CANNOT_START);
        return;
    };
    let (tell, heard) = unbounded_channel();
    // Before any file is touched: a second start only hands over its link.
    let said = move |said| {
        let _ = tell.send(said);
    };
    let first = match one::acquire(APP_ID, link.as_ref(), runtime.handle(), said) {
        Ok(Instance::First(first)) => first,
        Ok(Instance::Second) => return,
        // The first one shows why.
        Ok(Instance::Refused) => std::process::exit(1),
        Ok(Instance::Unheard) => {
            message_box(APP_NAME, NOT_TAKEN);
            // Not as if all were well: the link is nowhere.
            std::process::exit(1);
        }
        Err(_) => {
            message_box(APP_NAME, CANNOT_START);
            return;
        }
    };
    let mut log = None;
    let opened = Paths::detect().and_then(|paths| {
        paths.make()?;
        log = log_to(&paths);
        let backend = runtime.block_on(Real::open(&paths, Net::Real { relay: None }))?;
        Ok((backend, Account::open(&paths.state, Ends::real())))
    });
    match opened {
        Ok((backend, account)) => {
            let backend = Arc::new(backend);
            run(backend.clone(), link, heard);
            // What is still owed to the disk comes before the managers, who may take
            // their time: Windows can end the launcher meanwhile.
            account.close();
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
            let said = match error {
                Error::Core(mcsm_core::Error::UnsafeFolder(_)) => UNSAFE_FOLDER,
                _ => "런처의 폴더를 읽거나 쓸 수 없습니다. PC를 다시 시작해 주세요.",
            };
            message_box(APP_NAME, said);
        }
    }
    if let Some(log) = &log {
        log.flush_at_end(END_LIMIT);
    }
    drop(first);
    // What still runs on tokio is not waited for.
    runtime.shutdown_timeout(END_LIMIT);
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

/// The window, until it is closed. `link` is what it was started with, and
/// `heard` what later starts say.
fn run(backend: Arc<dyn Backend>, link: Option<Invite>, mut heard: UnboundedReceiver<Heard>) {
    let app = gpui_kit::application()
        .with_assets(mcsm_ui::assets())
        .with_quit_mode(QuitMode::LastWindowClosed);
    app.run(move |cx| {
        mcsm_ui::init(cx);
        cx.set_reduce_motion(!animations_enabled());
        let launcher = cx.new(|cx| Launcher::new(backend, cx));
        open_window(&launcher, cx);
        if let Some(invite) = link {
            launcher.update(cx, |launcher, cx| launcher.add(invite, cx));
        }
        cx.spawn(async move |cx| {
            while let Some(said) = heard.recv().await {
                cx.update(|cx| {
                    launcher.update(cx, |launcher, cx| {
                        if let Heard::Link(invite, taken) = said {
                            launcher.take(invite, taken, cx);
                        }
                        launcher.show(cx);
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
    fn the_log_says_where_it_broke_without_a_path() {
        let here = Location::caller();
        let said = place(here);
        assert_eq!(said, format!("main.rs:{}:{}", here.line(), here.column()));
    }
}

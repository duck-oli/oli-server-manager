//! Starts the launcher.
//!
//! Its one argument is a link, `oli-launcher:...` or the page's address, which
//! adds the servers of a manager. `--demo` shows the states of the draft and
//! touches no disk, no network and no server: `--demo empty` has no manager,
//! `relayed`, `connecting`, `away`, `refused` and `outdated` show how it stands
//! with the manager, and `set-aside` a list that could not be read.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{sync::Arc, time::Duration};

use gpui_kit::{AppContext as _, QuitMode};
use mcsm_core::logfile::LogFile;
use mcsm_launcher::{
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

/// How long leave of the managers and the rest of the log are waited for at the
/// end.
const END_LIMIT: Duration = Duration::from_secs(2);
const CANNOT_START: &str = "런처를 시작하지 못했습니다. PC를 다시 시작해 주세요.";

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
        Err(_) => {
            message_box(APP_NAME, CANNOT_START);
            return;
        }
    };
    let mut log = None;
    let opened = Paths::detect().and_then(|paths| {
        paths.make()?;
        log = log_to(&paths);
        runtime.block_on(Real::open(&paths, Net::Real { relay: None }))
    });
    match opened {
        Ok(backend) => {
            let backend = Arc::new(backend);
            run(backend.clone(), link, heard);
            // The managers know at once that this friend is gone.
            runtime.block_on(async {
                let _ = tokio::time::timeout(END_LIMIT, backend.close()).await;
            });
        }
        // The kind is enough for the log, and nothing of it has a path.
        Err(_) => {
            tracing::error!("the launcher cannot read what it keeps");
            message_box(
                APP_NAME,
                "런처의 폴더를 읽거나 쓸 수 없습니다. PC를 다시 시작해 주세요.",
            );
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
        let at = panic.location().map(ToString::to_string);
        tracing::error!(at, "the launcher broke");
        last.flush_within(END_LIMIT);
    }));
    Some(log)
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
                        if let Heard::Link(invite) = said {
                            launcher.add(invite, cx);
                        }
                        launcher.show(cx);
                    });
                });
            }
        })
        .detach();
    });
}

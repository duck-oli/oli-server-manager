//! Starts the server manager.
//!
//! `--demo` shows the data of the mockup and touches no disk, no network and no
//! server. `--demo empty` has no server, and with `--demo overdue` a server
//! does not end when it is told to.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{rc::Rc, time::Duration};

use gpui_kit::{App, QuitMode, block_on};
use mcsm_core::{APP_ID, APP_NAME, paths::Paths};
use mcsm_manager::{
    AppModel, Backend, CoreBackend, Desktop, Notification,
    demo::DemoBackend,
    explain,
    logfile::LogFile,
    open_main_window,
    single::{self, Instance},
    tray::{Tray, TrayEvent},
    win,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// How long the servers are waited for when the session ends.
const END_LIMIT: Duration = Duration::from_secs(120);

struct Windows {
    tray: Option<Rc<Tray>>,
}

impl Desktop for Windows {
    fn quit(&self, cx: &mut App) {
        cx.quit();
    }

    fn notify(&self, notice: Notification) {
        let text = match notice {
            Notification::StillRunning => {
                "서버는 계속 켜져 있습니다. 알림 영역의 아이콘으로 다시 엽니다."
            }
            Notification::DownloadFailed => "받지 못한 것이 있습니다. 구동기를 열어 확인해 주세요.",
        };
        if let Some(tray) = &self.tray {
            tray.notify(text);
        }
    }

    fn set_live(&self, servers: usize) {
        if let Some(tray) = &self.tray {
            tray.set_live(servers);
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let demo = (args.next().as_deref() == Some("--demo")).then(|| args.next().unwrap_or_default());
    let (events, heard) = unbounded_channel();

    // The demo has no servers to guard.
    let _instance = if demo.is_none() {
        let wake = events.clone();
        match single::acquire(APP_ID, move || {
            let _ = wake.send(TrayEvent::Open);
        }) {
            Ok(Instance::Second) => return,
            Ok(Instance::First(guard)) => Some(guard),
            Err(_) => {
                win::message_box(
                    APP_NAME,
                    "구동기를 시작하지 못했습니다. PC를 다시 시작해 주세요.",
                );
                return;
            }
        }
    } else {
        None
    };

    match demo.as_deref() {
        Some("empty") => run(Rc::new(DemoBackend::empty_mockup()), events, heard),
        Some("overdue") => run(Rc::new(DemoBackend::overdue_mockup()), events, heard),
        Some(_) => run(Rc::new(DemoBackend::mockup()), events, heard),
        None => real(events, heard),
    }
}

fn real(events: UnboundedSender<TrayEvent>, heard: UnboundedReceiver<TrayEvent>) {
    let failed = |error: &mcsm_core::Error| {
        let notice = explain(error);
        win::message_box(APP_NAME, &format!("{}\n\n{}", notice.what, notice.fix));
    };
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        win::message_box(
            APP_NAME,
            "구동기를 시작하지 못했습니다. PC를 다시 시작해 주세요.",
        );
        return;
    };
    let backend = Paths::detect().and_then(|paths| {
        log_to(&paths);
        CoreBackend::open(&paths, runtime.handle().clone())
    });
    match backend {
        Ok(backend) => run(Rc::new(backend), events, heard),
        Err(error) => failed(&error),
    }
    // What still runs on tokio, such as a download, is not waited for.
    runtime.shutdown_timeout(Duration::from_secs(2));
}

fn log_to(paths: &Paths) {
    let subscriber = tracing_subscriber::fmt()
        .with_writer(LogFile::new(paths.logs.clone()))
        .with_max_level(tracing::Level::INFO)
        .finish();
    if tracing::subscriber::set_global_default(subscriber).is_ok() {
        tracing::info!(version = env!("CARGO_PKG_VERSION"), "the app starts");
        // Only where it happened: the message can hold a path.
        std::panic::set_hook(Box::new(|panic| {
            let at = panic.location().map(ToString::to_string);
            tracing::error!(at, "the app broke");
        }));
    }
}

fn run(
    backend: Rc<dyn Backend>,
    events: UnboundedSender<TrayEvent>,
    mut heard: UnboundedReceiver<TrayEvent>,
) {
    let app = gpui_kit::application()
        .with_assets(mcsm_ui::assets())
        .with_quit_mode(QuitMode::Explicit);
    app.run(move |cx| {
        mcsm_ui::init(cx);
        cx.set_reduce_motion(!win::animations_enabled());

        let stopping = backend.clone();
        let tray = Tray::new(events, move || block_on(stopping.stop_all(END_LIMIT)));
        let tray = tray.ok().map(Rc::new);
        if let Some(tray) = &tray
            && tray.show().is_err()
        {
            tracing::warn!("cannot show the icon in the notification area");
        }
        let desktop = Rc::new(Windows { tray: tray.clone() });
        let model = AppModel::launch(backend.clone(), desktop, cx);
        open_main_window(&model, cx);

        let of = model.clone();
        cx.spawn(async move |cx| {
            while let Some(event) = heard.recv().await {
                cx.update(|cx| {
                    if event == TrayEvent::SettingsChanged {
                        cx.set_reduce_motion(!win::animations_enabled());
                        return;
                    }
                    of.update(cx, |model, cx| match event {
                        TrayEvent::Open => model.show_window(cx),
                        TrayEvent::Quit => model.quit_from_tray(cx),
                        TrayEvent::SessionEnding => model.session_ending(cx),
                        TrayEvent::SessionCancelled => model.session_cancelled(cx),
                        TrayEvent::SettingsChanged => {}
                    });
                });
            }
        })
        .detach();

        cx.on_app_quit(move |cx| {
            // Also run by GPUI when the session ends. The app ends otherwise
            // only when no server runs.
            if !model.read(cx).live().is_empty() {
                block_on(backend.stop_all(END_LIMIT));
            }
            if let Some(tray) = &tray {
                tray.remove();
            }
            async {}
        })
        .detach();
    });
}

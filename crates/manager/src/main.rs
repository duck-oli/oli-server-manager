//! Starts the server manager.
//!
//! `--demo` shows the data of the mockup and touches no disk, no network and no
//! server. `--demo empty` has no server, with `--demo overdue` a server does
//! not end when it is told to, and in `--demo stopped` and `--demo crashed` the
//! first server is off or gone by itself. With `--demo left` an earlier run left
//! it running. In `--demo unsupported` its Java
//! cannot measure the network. `--demo settings` has the settings files of the
//! first server, and in `--demo settings-stopped` that server is off.
//! `--demo settings-common` opens the settings page there, `-more` at its last
//! section, `-search` with a search, `-run` at the start of the server,
//! `-wrong` with a value that cannot be saved, `-paper` at a file of Paper and
//! `-folded` with the menu folded.
//!
//! These are on the page of performance: `--demo started`, whose server was
//! started half a minute ago; `--demo pointed`, where the mouse is on the curve of
//! the CPU; and `--demo live-0.5s`, `-1s`, `-2s` and `-5s`, whose server has been
//! read at that pace for half an hour and goes on to be, and `--demo live-mixed`,
//! where the pace was changed twice in that time. `--demo live-overview-1s` and so on
//! are the same on the overview.
//!
//! `--demo many` has thirty servers in folders, and `--demo many-menu`,
//! `many-rail-menu`, `many-rename`, `many-rail-rename` and `many-delete` show
//! the menu of one of them, its name being changed and the window for deleting.
//! `many-rail-folder` has the open folder of the row of servers in view,
//! `many-folder-rename` changes the name of a folder there, and `many-drag-bar`
//! and `many-drag-folder` show the two marks of a drag.
//!
//! These start on the page for adding a server: `--demo add`; `--demo
//! installing` and `--demo failed`, where the new server is halfway or cannot
//! be made; `--demo folder`, which has looked into a folder; and `--demo
//! saved`, into one the app added before, where the first start is refused
//! until the EULA is accepted.
//!
//! With `--demo update` there is a newer version of the app. `--updated` and
//! `--update-failed` are for the app itself, see `update.rs`.
//!
//! In `--demo places` the user has Java and the cache kept elsewhere, with `--demo
//! away` their drive is not there, and in `--demo moving` they are being moved.
//! `--demo users` is the page of players, `--demo users-w` and `--demo users-ban`
//! its tabs of the whitelist and the bans, `--demo users-menu` the menu of a
//! line, `--demo users-notice` what is said after a change, `--demo users-busy`
//! a change under way, `--demo users-overview` the menu on the overview, and
//! `--demo users-off`, `-starting`, `-many` and `-unread` how the page looks
//! then. `--demo users-add`, `-add-wrong`, `-ban-add`, `-ban-ask`, `-op-ask`
//! and `-w-ask` are the windows of the page.
//! `--demo reach` is the page of the connection before anything was asked,
//! `--demo reach-ok`, `-bad`, `-moved`, `-unknown`, `-cached`, `-lan`, `-off`,
//! `-anyone` and `-allowing` how it looks then, and `--demo reach-ask`,
//! `-guide`, `-domain`, `-add`, `-menu`, `-web` and `-block` its windows and
//! menu. In `--demo reach-left` the firewall lets in two ports that are not to be
//! open any more.
//! `--demo reach-news`, `-news-domain` and `-news-home` show what a start found
//! of the address, `--demo reach-taken` the question before a start whose ports
//! are taken, and `--demo reach-switch` the switch of that look in the app's
//! settings.
//! `--demo motion-kind`, `-mode`, `-page`, `-server` and `-folder` choose one of
//! two and the other again every two seconds, to look at how it moves.
//!
//! `--demo schedule` opens the schedules page, `--demo schedule-running` shows
//! schedules in progress, and `--demo schedule-open`, `--demo schedule-add`,
//! `--demo schedule-when`, `--demo schedule-menu` show the opened row, templates
//! dialog, time dialog, and step menu.
//! `--demo backup`, `--demo backup-manual`, `--demo backup-running`,
//! `--demo backup-empty`, and `--demo backup-restore` show the backup page states,
//! `--demo backup-settings` its settings, and `--demo backup-folder` the question
//! about a new folder for the backups.
//! `--demo copy` opens the window for copying a server, `--demo copy-world` with
//! the world left out, and `--demo copy-eula` shows the question of the EULA.
//! `--demo copy-running` and `--demo copy-done` show a copy among the
//! downloads, `--demo copy-refused` a server that cannot be copied, and
//! `--demo copy-menu` the menu of a server.
//!
//! `--demo launcher` is the page of the launcher, `--demo launcher-hidden`,
//! `-open`, `-off`, `-curse`, `-wait`, `-proxy`, `-voice`, `-none` and
//! `-loading` how it looks then, `-copied` what is said of a copied link,
//! `-friends` with three friends on, `-quit` the question before the app ends
//! then and `-unsent` two chosen files, some of the server's and some options that are
//! not sent.
//! `-web` is the finding with CurseForge chosen, waited at, and `-came` the
//! same once a file has been downloaded. `--demo launcher-asked` is the page of
//! players with two who came to be let in.
//!
//! `--demo core` shows the line of the core in a server's settings with a change
//! that can be taken back, and `core-plain` without one. `core-dialog` opens its
//! window, `core-dialog-plugins`, `core-dialog-older`, `core-dialog-java` and
//! `core-dialog-refused` with something to say in it, `core-players` the question
//! about those who are on the server, `core-changing` a change under way and
//! `core-undo` the question of the undo. `--demo kept-cores` shows the kept cores
//! in the app's settings.
//!
//! These are about the rights for a folder, where only an administrator may
//! write: `--demo rights-declined`, a new server after a no to Windows;
//! `rights-turning`, while Windows is asked; `rights-never`, a folder that is
//! never given; and `rights-notice`, an automatic backup that failed for them.
//! `--demo total` shows the limit of all backups in the app's settings, and
//! `--demo total-question` what is asked before a limit that deletes some.
//! `--setup` and `--remove-data` are for the installer, see `installer.rs`.
//!
//! `--allow-in-firewall` is for the app itself, see `reach/firewall.rs` of the
//! core, and so is `--gave-up-rights`, see `elevated/desktop.rs` there.
//!
//! `--tray` is how Windows starts the app if the user wants that: without a window,
//! in the notification area.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    cell::Cell,
    ffi::OsString,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, PoisonError},
    time::SystemTime,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, Entity, Modifiers, MouseMoveEvent, PlatformInput, QuitMode, Window, point, px,
};
use mcsm_core::{
    APP_ID, APP_NAME, Error,
    backup::{BackupJob, Stage, Work},
    core_change::{CanChange, Concern, Why},
    elevated::{self, Before, Begun},
    friends::{Asked, InTheWay, NotSent, OfWhat},
    jobs::JobState,
    layout::LayoutChange,
    model::ServerKind,
    packs::PackChanged,
    paths::Paths,
    people::lists::List,
    places::{self, Kind},
    reach::{Answer, Astray, Held, Holder, News, OwnPort, PortKey, Proto, Wall},
    rights::{Need, Never, Use},
    run::RunState,
    store::Pace,
    update::Places,
    web_files::WebFile,
};
use mcsm_link::Place;
use mcsm_manager::{
    AppModel, Backend, BackupDemo, ContentDemo, CoreBackend, CoreDemo, CoreSeen, Desktop,
    FriendsDemo, HomeDemo, Notification, PackDemo, Page, ParentFolder, Part, PeopleDemo, ReachDemo,
    ScheduleDemo, autostart,
    awake::Awake,
    demo::{DEMO_FOLDER, DemoBackend, RightsAnswer, demo_server_file, draft_server_files},
    explain, installer,
    logfile::LogFile,
    messages::kind_of,
    open_main_window_then,
    pages::{
        add_server::Mode,
        settings::{CopyDemo, SettingsDemo, show_copy_demo},
    },
    session::SessionStop,
    single::{self, Ending, Instance},
    tray::{Tray, TrayEvent},
    update::{self, After, Origin},
    win,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing_subscriber::{filter::filter_fn, layer::SubscriberExt as _};
use uuid::Uuid;
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};

/// How long the servers are waited for when the session ends.
const END_LIMIT: Duration = Duration::from_secs(120);
/// How long what waits for the log's disk is given at the end.
const LOG_LIMIT: Duration = Duration::from_millis(1500);
/// How long a new version may take to open its window. Well below what the version
/// before waits.
const WINDOW_LIMIT: Duration = Duration::from_secs(30);

struct Windows {
    tray: Option<Rc<Tray>>,
    awake: Awake,
    /// Says to later starts that nothing is left here to be woken.
    ending: Rc<dyn Fn()>,
}

impl Desktop for Windows {
    fn quit(&self, cx: &mut App) {
        // Before the windows go: a start from then on is to open one.
        (self.ending)();
        mcsm_ui::quit(cx);
    }

    fn notify(&self, notice: Notification) {
        let text = match notice {
            Notification::StillRunning => {
                "서버는 계속 켜져 있습니다. 알림 영역의 아이콘으로 다시 엽니다."
            }
            Notification::DownloadFailed => "받지 못한 것이 있습니다. 매니저를 열어 확인해 주세요.",
            Notification::StaysForSchedules => {
                "예약이 있어 매니저는 계속 켜져 있습니다. 알림 영역의 아이콘으로 다시 엽니다."
            }
            Notification::ScheduleFailed => "예약이 실패했습니다. 매니저를 열어 확인해 주세요.",
            Notification::CrashLoop => {
                "서버가 계속 비정상 종료됩니다. 매니저를 열어 확인해 주세요."
            }
            Notification::NotRevived => {
                "꺼진 서버를 다시 켜지 못했습니다. 매니저를 열어 확인해 주세요."
            }
            Notification::BackupFailed => "백업에 문제가 생겼습니다. 매니저를 열어 확인해 주세요.",
            Notification::ContentLeft => {
                "콘텐츠 일부를 바꾸지 않았습니다. 매니저를 열어 확인해 주세요."
            }
            Notification::World => "월드에 알릴 것이 있습니다. 매니저를 열어 확인해 주세요.",
            // No address: Windows keeps a notice after the app.
            Notification::AddressMoved => "접속 주소가 바뀌었습니다. 매니저를 열어 확인해 주세요.",
            Notification::HomeMoved => "이 PC의 주소가 바뀌었습니다. 매니저를 열어 확인해 주세요.",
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

    fn keep_awake(&self, on: bool) -> bool {
        self.awake.set(on)
    }

    fn has_tray(&self) -> bool {
        self.tray.as_ref().is_some_and(|tray| tray.has_icon())
    }

    fn minimize(&self, window: &mut Window) {
        window.minimize_window();
    }
}

fn main() {
    // Before all else: should another file take the place of this one, that one is
    // never started with administrator rights.
    elevated::note_app();
    // Then: a DLL that is loaded by its name from here on comes from System32
    // and not from beside the exe. `build.rs` sees to those loaded before.
    // SAFETY: takes a flag only. It cannot fail on a Windows the app runs on.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    // The app itself, started with administrator rights for one of its uses of them.
    // Nothing else of the app may begin in there.
    if let Some(code) = elevated::answer(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    // Asked by the installer, which waits for the exit code. No window is opened.
    if let Some(code) = installer::answer(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    // Started as an administrator, it starts again as the user, so that no server
    // has those rights. Nothing was opened by now. A new version is watched by the
    // one before, which would take its end for a failure: it goes on, and the next
    // start is as the user. The one before waits until this one is up, and goes on
    // itself if this one ends without having said so.
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let watched = matches!(Origin::of(texts(&args)), Origin::Updated(_));
    let busy = || single::runs(APP_ID);
    let (args, with_rights, before) = match elevated::begin(args, watched, busy) {
        Begun::Elsewhere => return,
        Begun::Here {
            args,
            with_rights,
            before,
        } => (args, with_rights, before.map(Rc::new)),
    };
    let mut first = texts(&args);
    let demo =
        (first.next().as_deref() == Some("--demo")).then(|| first.next().unwrap_or_default());
    let origin = Origin::of(texts(&args));
    let in_tray = autostart::in_tray(texts(&args));
    let (events, heard) = unbounded_channel();

    // The demo has no servers to guard.
    let instance = if demo.is_none() {
        let wake = events.clone();
        // Windows started this one: the user did not ask for a window, also not
        // for that of the app that is up already.
        match single::acquire(APP_ID, !in_tray, move || {
            let _ = wake.send(TrayEvent::Open);
        }) {
            Ok(Instance::Second) => {
                // One is up, which is all the version before wants to know.
                origin.say_up(APP_ID);
                if let Some(before) = &before {
                    before.say_up();
                }
                return;
            }
            Ok(Instance::First(guard)) => Some(guard),
            Ok(Instance::Ending) => {
                // It was up, as above.
                origin.say_up(APP_ID);
                if let Some(before) = &before {
                    before.say_up();
                }
                // Only to a user who has asked for it.
                if !in_tray && !watched {
                    win::message_box(APP_NAME, "아직 끝나는 중입니다. 잠시 뒤 다시 켜 주세요.");
                }
                return;
            }
            // The one before goes on, and says what is wrong if it cannot either.
            Err(_) if waited_for(&before) => return,
            Err(_) => {
                win::message_box(
                    APP_NAME,
                    "매니저를 시작하지 못했습니다. PC를 다시 시작해 주세요.",
                );
                return;
            }
        }
    } else {
        None
    };
    // A version that did not come up and could not be taken back then is now.
    // Not while the version before still tries this one out: that one decides.
    let instance = match (instance, std::env::current_exe()) {
        (Some(guard), Ok(exe)) if !matches!(origin, Origin::Updated(_)) => {
            match update::take_back_late(&Places::of(&exe), in_tray, guard) {
                Some(guard) => Some(guard),
                None => return,
            }
        }
        (instance, _) => instance,
    };

    match demo.as_deref() {
        Some(variant) => {
            if let Some(before) = &before {
                before.say_up();
            }
            try_out(variant, events, heard);
        }
        None => {
            let ending = instance.as_ref().map(|guard| guard.ending());
            let before = before.clone();
            let after = real(origin, in_tray, with_rights, before, events, heard, ending);
            if let (Some(after), Some(guard)) = (after, instance) {
                after.go(guard);
            }
        }
    }
}

/// Whether the one that started this one goes on if this one ends.
fn waited_for(before: &Option<Rc<Before>>) -> bool {
    before.as_ref().is_some_and(|before| before.waits())
}

/// The arguments as text: those of the app are nothing else.
fn texts(args: &[OsString]) -> impl Iterator<Item = String> {
    args.iter().map(|arg| arg.to_string_lossy().into_owned())
}

fn try_out(variant: &str, events: UnboundedSender<TrayEvent>, heard: UnboundedReceiver<TrayEvent>) {
    let backend = match variant {
        "rights-declined" | "rights-turning" | "rights-never" | "rights-notice" => {
            rights_demo(variant)
        }
        "empty" => DemoBackend::empty_mockup(),
        "overdue" => DemoBackend::overdue_mockup(),
        "stopped" => DemoBackend::stopped_mockup(),
        "started" => DemoBackend::started_mockup(),
        _ if variant.starts_with("live-") => DemoBackend::read_mockup(&live_paces(variant)),
        "crashed" => DemoBackend::crashed_mockup(),
        "left" => DemoBackend::left_mockup(),
        "unsupported" => DemoBackend::unsupported_mockup(),
        // The settings page of the first server, see the variants below.
        page if page.starts_with("settings-") && page != "settings-stopped" => {
            DemoBackend::settings_mockup()
        }
        "settings" => DemoBackend::settings_mockup(),
        "settings-stopped" => DemoBackend::stopped_settings_mockup(),
        "installing" => DemoBackend::downloading_mockup(),
        "failed" => DemoBackend::failing_mockup(),
        "folder" => DemoBackend::folder_mockup(),
        "saved" => DemoBackend::saved_mockup(),
        "update" => DemoBackend::update_mockup(),
        "arrived" => DemoBackend::arrived_mockup(),
        "places" => DemoBackend::places_mockup(),
        "away" => DemoBackend::away_mockup(),
        "moving" => DemoBackend::moving_mockup(),
        "schedule" | "schedule-open" | "schedule-add" | "schedule-when" | "schedule-menu" => {
            DemoBackend::mockup()
        }
        "schedule-running" => DemoBackend::running_schedule_mockup(),
        "many" | "home" | "home-find" | "home-running" | "many-menu" | "many-rail-menu"
        | "many-rename" | "many-rail-rename" | "many-delete" | "many-rail-folder"
        | "many-folder-rename" | "many-drag-bar" | "many-drag-folder" | "motion-server"
        | "motion-folder" => DemoBackend::many(),
        "backup" | "backup-manual" | "backup-restore" | "backup-settings" | "backup-folder" => {
            DemoBackend::mockup()
        }
        "backup-running" => DemoBackend::running_backup_mockup(),
        "backup-empty" => DemoBackend::empty_backup_mockup(),
        "total" => DemoBackend::total_mockup(),
        "total-question" => DemoBackend::total_question_mockup(),
        "copy" | "copy-world" | "copy-eula" => DemoBackend::copy_mockup(),
        "copy-running" => DemoBackend::copy_running_mockup(),
        "copy-done" => DemoBackend::copy_done_mockup(),
        "copy-refused" => DemoBackend::copy_refused_mockup(),
        "copy-menu" => DemoBackend::many(),
        "core-plain"
        | "core-dialog"
        | "core-dialog-plugins"
        | "core-dialog-older"
        | "core-dialog-java"
        | "core-dialog-refused"
        | "core-players"
        | "core-dialog-left"
        | "core-changing"
        | "kept-cores" => DemoBackend::core_mockup(),
        "core" | "core-undo" | "core-left" => DemoBackend::changed_core_mockup(),
        "content"
        | "content-waiting"
        | "content-need"
        | "content-put"
        | "content-worlds"
        | "content-world-use"
        | "content-find"
        | "content-versions"
        | "content-web-waiting" => DemoBackend::content_mockup(),
        "content-web" => DemoBackend::content_web_mockup(),
        // More versions than the window shows at once.
        "content-versions-many" => {
            let demo = DemoBackend::content_mockup();
            demo.set_content_older_versions(6);
            demo
        }
        "content-find-offline" => {
            let demo = DemoBackend::content_mockup();
            demo.set_content_offline(true);
            demo
        }
        "content-menu" => DemoBackend::content_menu_mockup(),
        "content-empty" => DemoBackend::content_empty_mockup(),
        "pack-find" | "pack-form" | "pack-update" | "pack-web-waiting" => {
            DemoBackend::pack_mockup()
        }
        "pack-web" => DemoBackend::pack_web_mockup(),
        // A newer version that is for another mod loader and another Java.
        "pack-loader" => {
            let demo = DemoBackend::pack_mockup();
            demo.set_pack_concerns(Ok(vec![Concern::ContentStops, Concern::JavaDoesNotFit]));
            demo
        }
        // What two updates kept of the user's files.
        "pack-kept" => {
            let demo = DemoBackend::pack_mockup();
            demo.set_pack_kept(
                "cobble",
                &[
                    "1.8.2/config/cobblemon/main.json",
                    "1.8.3/config/cobblemon/main.json",
                    "1.8.3/config/waystones-common.toml",
                    "1.8.3/mods/waystones-mine.jar",
                ],
            );
            demo
        }
        // As the mockup has it: the server of the pack is off.
        "pack-row" | "pack-open" | "pack-settings" => {
            let demo = DemoBackend::pack_mockup();
            demo.set_state("cobble", RunState::Stopped);
            if variant == "pack-settings" {
                demo.set_pack_update(Ok(PackChanged {
                    settings_kept: vec![
                        "config/cobblemon/main.json".to_string(),
                        "config/waystones-common.toml".to_string(),
                    ],
                    mods_kept: Vec::new(),
                    mods_off: Vec::new(),
                }));
            }
            demo
        }
        players if players.starts_with("users") => players_demo(players),
        reach if reach.starts_with("reach") => reach_demo(reach),
        launcher if launcher.starts_with("launcher") => launcher_demo(launcher),
        _ => DemoBackend::mockup(),
    };
    let core_demo = core_demo(variant, &backend);
    let home_demo = match variant {
        "home-find" => Some(HomeDemo::Search("생존")),
        "home-running" => Some(HomeDemo::Running),
        "many-menu" => Some(HomeDemo::Menu),
        "many-rail-menu" | "copy-menu" => Some(HomeDemo::RailMenu),
        "many-rename" => Some(HomeDemo::Rename),
        "many-rail-rename" => Some(HomeDemo::RailRename),
        "many-delete" => Some(HomeDemo::Delete),
        "many-rail-folder" => Some(HomeDemo::FolderOpen),
        "many-folder-rename" => Some(HomeDemo::FolderRename),
        "many-drag-bar" => Some(HomeDemo::DragBar),
        "many-drag-folder" => Some(HomeDemo::DragFolder),
        _ => None,
    };
    let home = home_demo.is_some() || variant == "home";
    let adding = matches!(
        variant,
        "add" | "installing" | "failed" | "folder" | "saved"
    );
    let folder = matches!(variant, "folder" | "saved");
    let total = matches!(variant, "total" | "total-question");
    // The part of the app's settings, for those whose card does not choose it.
    let part = match variant {
        "app-general" => Some(Part::General),
        "app-server" | "reach-switch" => Some(Part::Server),
        "app-backup" => Some(Part::Backup),
        "app-java" | "places" | "moving" => Some(Part::Java),
        "app-about" | "update" => Some(Part::About),
        _ => None,
    };
    let settings = total || part.is_some() || variant == "kept-cores";
    let core = variant.starts_with("core");
    let content = variant.starts_with("content");
    let content_demo = match variant {
        "content-waiting" => Some(ContentDemo::Updated),
        "content-need" => Some(ContentDemo::Need),
        "content-menu" => Some(ContentDemo::Menu),
        "content-put" => Some(ContentDemo::Put),
        "content-worlds" => Some(ContentDemo::Worlds),
        "content-world-use" => Some(ContentDemo::WorldUse),
        "content-find" | "content-find-offline" => Some(ContentDemo::Find),
        "content-versions" | "content-versions-many" => Some(ContentDemo::Versions),
        "content-web" | "content-web-waiting" => Some(ContentDemo::Web),
        _ => None,
    };
    let pack_demo = match variant {
        "pack-find" => Some(PackDemo::Find),
        "pack-form" => Some(PackDemo::Form),
        "pack-open" => Some(PackDemo::Open),
        "pack-update" | "pack-loader" => Some(PackDemo::Update),
        "pack-kept" => Some(PackDemo::Kept),
        "pack-settings" => Some(PackDemo::Settings),
        "pack-web" | "pack-web-waiting" => Some(PackDemo::Web),
        _ => None,
    };
    let pack = variant.starts_with("pack");
    // Those of a start that are seen elsewhere than on that page.
    let taken = variant == "reach-taken";
    let look_switch = variant == "reach-switch";
    let reach = variant.starts_with("reach") && !taken && !look_switch;
    let launcher = variant.starts_with("launcher");
    let asked_of = variant == "launcher-asked";
    let quit_with_friends = variant == "launcher-quit";
    let copied = variant == "launcher-copied";
    let web = matches!(variant, "launcher-web" | "launcher-came");
    let news = address_news_demo(variant);
    let connection_demo = match variant {
        "reach-ask" => Some(ReachDemo::Ask),
        "reach-guide" => Some(ReachDemo::Guide),
        "reach-domain" => Some(ReachDemo::Domain),
        "reach-add" => Some(ReachDemo::AddPort),
        "reach-menu" => Some(ReachDemo::Menu),
        "reach-web" => Some(ReachDemo::WebMap),
        "reach-block" => Some(ReachDemo::Block),
        "reach-allowing" => Some(ReachDemo::Allowing),
        _ => None,
    };
    let players = variant.starts_with("users");
    let players_demo = match variant {
        "users-w" => Some(PeopleDemo::Whitelist),
        "users-ban" => Some(PeopleDemo::Banned),
        "users-unread" => Some(PeopleDemo::Ops),
        "users-menu" => Some(PeopleDemo::Menu),
        "users-notice" | "users-busy" => Some(PeopleDemo::Deopped),
        "users-overview" => Some(PeopleDemo::Overview),
        "users-add" => Some(PeopleDemo::Add),
        "users-add-wrong" => Some(PeopleDemo::AddWrong),
        "users-ban-add" => Some(PeopleDemo::AddBan),
        "users-ban-ask" => Some(PeopleDemo::Ban),
        "users-op-ask" => Some(PeopleDemo::OpQuestion),
        "users-w-ask" => Some(PeopleDemo::WhitelistQuestion),
        _ => None,
    };
    let schedule_demo = match variant {
        "schedule-open" => Some(ScheduleDemo::Open),
        "schedule-add" => Some(ScheduleDemo::Add),
        "schedule-when" => Some(ScheduleDemo::When),
        "schedule-menu" => Some(ScheduleDemo::Menu),
        _ => None,
    };
    let schedule = schedule_demo.is_some() || matches!(variant, "schedule" | "schedule-running");
    let backup_demo = match variant {
        "backup-manual" => Some(BackupDemo::Manual),
        "backup-restore" => Some(BackupDemo::Restore),
        "backup-settings" => Some(BackupDemo::Settings),
        "backup-folder" => Some(BackupDemo::Folder),
        _ => None,
    };
    let backup =
        backup_demo.is_some() || matches!(variant, "backup" | "backup-running" | "backup-empty");
    let moving = variant == "moving";
    let rights = variant.starts_with("rights-").then(|| variant.to_string());
    let server_settings = variant.starts_with("settings-") && variant != "settings-stopped";
    let settings_demo = match variant {
        "settings-more" => Some(SettingsDemo::More),
        "settings-search" => Some(SettingsDemo::Search),
        "settings-run" => Some(SettingsDemo::Run),
        "settings-wrong" => Some(SettingsDemo::Wrong),
        "settings-paper" => Some(SettingsDemo::Paper),
        // What these show is of the start of the server.
        _ if variant.starts_with("core") || variant.starts_with("copy") => Some(SettingsDemo::Run),
        _ => None,
    };
    let folded = variant == "settings-folded";
    let copy = variant == "copy-refused";
    let copy_demo = match variant {
        "copy" => Some(CopyDemo::Open),
        "copy-world" => Some(CopyDemo::WorldOut),
        "copy-eula" => Some(CopyDemo::Eula),
        "copy-running" | "copy-done" => Some(CopyDemo::Downloads),
        _ => None,
    };
    let backend = Rc::new(backend);
    // How long there is between two readings of a server that is read anew.
    let pace = live_paces(variant).last().map(|pace| pace.interval());
    let pointed = variant == "pointed";
    let performance =
        (pace.is_some() && !variant.contains("overview")) || pointed || variant == "started";
    let moves = match variant {
        "motion-kind" => Some(Moves::Kind),
        "motion-mode" => Some(Moves::Mode),
        "motion-page" => Some(Moves::Page),
        "motion-server" => Some(Moves::Server),
        "motion-folder" => Some(Moves::Folder),
        _ => None,
    };
    let read = backend.clone();
    let spoken = backend.clone();
    let first = move |model: &Entity<AppModel>, cx: &mut App| {
        // Most of them show a server, as the user has gone to it.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
        if performance {
            model.update(cx, |model, cx| model.open(Page::Performance, cx));
        }
        if let Some(pace) = pace {
            cx.spawn(async move |cx| {
                let mut reading = 10_000u32;
                loop {
                    let is_seen = read.seen().as_deref() == Some("oak");
                    let pace = if is_seen {
                        pace
                    } else {
                        Pace::UNSEEN.interval()
                    };
                    cx.background_executor().timer(pace).await;
                    reading = reading.wrapping_add(1);
                    read.read_again("oak", reading, pace);
                }
            })
            .detach();
        }
        if pointed {
            point_at_the_cpu_curve(model, cx);
        }
        if let Some(moves) = moves {
            keep_moving(moves, model, cx);
        }
        if let Some(demo) = settings_demo {
            model.update(cx, |model, _| model.set_settings_demo(demo));
        }
        if server_settings {
            model.update(cx, |model, cx| model.open(Page::Settings, cx));
        }
        if folded {
            let model = model.clone();
            // Once the app's settings are read, which say how the menu was.
            cx.spawn(async move |cx| {
                let short = Duration::from_millis(500);
                cx.background_executor().timer(short).await;
                cx.update(|cx| model.update(cx, |model, cx| model.toggle_fold(cx)));
            })
            .detach();
        }
        if copy || copy_demo.is_some() {
            model.update(cx, |model, cx| model.open(Page::Settings, cx));
        }
        if let Some(demo) = copy_demo {
            let model = model.clone();
            // Once the lists are read.
            cx.spawn(async move |cx| {
                let short = Duration::from_millis(500);
                cx.background_executor().timer(short).await;
                cx.update(|cx| {
                    let Some(window) = model.read(cx).window() else {
                        return;
                    };
                    let _ = window.update(cx, |_, window, cx| {
                        show_copy_demo(&model, demo, window, cx);
                    });
                });
            })
            .detach();
        }
        if home {
            model.update(cx, |model, cx| {
                if let Some(demo) = home_demo {
                    model.set_home_demo(demo, cx);
                }
                model.open(Page::Home, cx);
            });
        }
        if settings {
            model.update(cx, |model, cx| {
                model.open(Page::AppSettings, cx);
                if let Some(part) = part {
                    model.show_part(part, cx);
                }
            });
        }
        if total {
            model.update(cx, |model, cx| model.set_total_demo(cx));
        }
        if let Some(demo) = core_demo {
            model.update(cx, |model, cx| model.set_core_demo(demo, cx));
        }
        if core {
            model.update(cx, |model, cx| model.open(Page::Settings, cx));
        }
        if pack {
            model.update(cx, |model, cx| {
                if !matches!(
                    pack_demo,
                    Some(PackDemo::Find | PackDemo::Form | PackDemo::Web)
                ) {
                    model.select("cobble", cx);
                }
                match pack_demo {
                    Some(demo) => model.show_pack_demo(demo, cx),
                    None => model.open(Page::Content, cx),
                }
            });
        }
        if content {
            model.update(cx, |model, cx| {
                if let Some(demo) = content_demo {
                    model.set_content_demo(demo);
                }
                model.open(Page::Content, cx);
            });
        }
        if players {
            model.update(cx, |model, cx| {
                if let Some(demo) = players_demo {
                    model.set_people_demo(demo);
                }
                let page = match players_demo {
                    Some(PeopleDemo::Overview) => Page::Overview,
                    _ => Page::Users,
                };
                model.open(page, cx);
            });
        }
        if reach {
            model.update(cx, |model, cx| {
                if let Some(demo) = connection_demo {
                    model.set_reach_demo(demo);
                }
                model.open(Page::Connection, cx);
            });
        }
        if launcher {
            model.update(cx, |model, cx| {
                model.select("lab", cx);
                if copied {
                    model.set_friends_demo(FriendsDemo::Copied);
                }
                if web {
                    model.set_friends_demo(FriendsDemo::Web);
                }
                let page = match asked_of {
                    true => Page::Users,
                    false => Page::Friends,
                };
                model.open(page, cx);
            });
        }
        if quit_with_friends {
            let model = model.clone();
            // Once the window is drawn.
            cx.spawn(async move |cx| {
                let short = Duration::from_millis(300);
                cx.background_executor().timer(short).await;
                cx.update(|cx| model.update(cx, |model, cx| model.quit_from_tray(cx)));
            })
            .detach();
        }
        if taken || news.is_some() {
            let (model, backend) = (model.clone(), spoken.clone());
            // Once the lists are read.
            cx.spawn(async move |cx| {
                let short = Duration::from_millis(500);
                cx.background_executor().timer(short).await;
                match news {
                    Some(news) => backend.tell_address("oak", news),
                    None => cx.update(|cx| {
                        model.update(cx, |model, cx| model.press_start("oak", cx));
                    }),
                }
            })
            .detach();
        }
        if schedule {
            model.update(cx, |model, cx| {
                if let Some(demo) = schedule_demo {
                    model.set_schedule_demo(demo, cx);
                }
                model.open(Page::Schedule, cx);
            });
        }
        if backup {
            model.update(cx, |model, cx| {
                if let Some(demo) = backup_demo {
                    model.set_backup_demo(demo, cx);
                }
                model.open(Page::Backup, cx);
            });
        }
        if moving {
            let model = model.clone();
            // Once the lists are read.
            cx.spawn(async move |cx| {
                let short = Duration::from_millis(300);
                cx.background_executor().timer(short).await;
                cx.update(|cx| {
                    model.update(cx, |model, cx| {
                        model.move_place(Kind::Java, DEMO_FOLDER.into(), cx);
                    });
                });
            })
            .detach();
        }
        if let Some(variant) = rights {
            show_rights_demo(variant, model, spoken.clone(), cx);
        }
        if !adding {
            return;
        }
        model.update(cx, |model, cx| {
            model.open(Page::AddServer, cx);
            if folder {
                let form = model.add_form().clone();
                form.update(cx, |form, cx| form.choose_folder(DEMO_FOLDER.into(), cx));
            }
        });
    };
    let end = (|| {}, Rc::new(|| {}) as Rc<dyn Fn()>);
    run(backend, false, events, heard, end, first, |_, _| {});
}

/// The demo of a `--demo launcher*` variant: the page of the launcher, and who
/// came to be let in.
fn launcher_demo(variant: &str) -> DemoBackend {
    let demo = DemoBackend::launcher_mockup();
    let way = |open_to_all, refuses_proxies, voice_host| InTheWay {
        open_to_all,
        refuses_proxies,
        voice_host,
    };
    match variant {
        "launcher-hidden" => demo.set_friends_shown("lab", false),
        "launcher-open" => demo.set_in_the_way("lab", way(true, false, false)),
        "launcher-proxy" => demo.set_in_the_way("lab", way(false, true, false)),
        "launcher-voice" => demo.set_in_the_way("lab", way(false, false, true)),
        "launcher-off" => demo.set_state("lab", RunState::Stopped),
        "launcher-curse" => {
            let mut files = draft_server_files();
            files.insert(
                0,
                demo_server_file("bossarena.jar", "BossArena", "3.2", 3, "web"),
            );
            demo.set_server_files("lab", files, &[]);
        }
        "launcher-wait" => {
            demo.set_server_files("lab", draft_server_files(), &["create.jar"]);
        }
        "launcher-none" => {
            let own = demo.own_for_friends("lab").into_iter();
            let own = own.filter(|one| one.place != Place::Shader).collect();
            demo.set_own_for_friends("lab", own);
        }
        "launcher-loading" => demo.hold_friends_lists(),
        "launcher-unsent" => {
            demo.set_friends_unsent("lab", "sodium.jar", NotSent::Gone);
            demo.set_friends_unsent("lab", "modmenu.jar", NotSent::OnServer);
            let lacks = |of, name: &str, title: &str, why| {
                demo.add_friends_lacking("lab", of, name, title, why);
            };
            lacks(OfWhat::Modpack, "Cobblemon", "Cobblemon", NotSent::Gone);
            lacks(OfWhat::Server, "map.jar", "Big Map", NotSent::TooLarge);
            lacks(
                OfWhat::Server,
                "create.jar",
                "Create",
                NotSent::LeftModrinth,
            );
            let mut defaults = demo.friends_defaults("lab");
            defaults.jvm =
                "-XX:+UseZGC -javaagent:agent.jar -Xss1M -Xbootclasspath/a:extra-loader.jar \
                            -agentlib:hprof=heap=sites"
                    .to_string();
            drop(demo.set_friends_defaults("lab", defaults));
        }
        "launcher-friends" | "launcher-quit" => demo.set_playing(3),
        "launcher-came" => demo.set_came(vec![WebFile {
            path: PathBuf::from(r"C:\Downloads\BossArena-3.2.jar"),
            name: "BossArena-3.2.jar".to_string(),
            size: 3 << 20,
            page: None,
        }]),
        "launcher-asked" => {
            let now = SystemTime::now();
            let came = |name: &str, number, at| Asked {
                name: name.to_string(),
                claimed: Uuid::from_u128(number),
                at,
            };
            let before = now - Duration::from_secs(26 * 60 * 60);
            demo.set_asked(
                "lab",
                vec![came("oli_friend", 1, now), came("dal_dal", 2, before)],
            );
        }
        _ => {}
    }
    demo
}

/// The folder of `--demo rights-never`.
const NEVER_GIVEN: &str = r"C:\Windows\minecraft";

/// The backups of the server of `--demo rights-notice`.
const LOCKED_BACKUPS: &str = r"D:\backups";

/// What the demo of a `--demo rights-*` variant makes of the rights.
fn rights_demo(variant: &str) -> DemoBackend {
    let demo = DemoBackend::mockup();
    match variant {
        "rights-never" => demo.set_parent(
            NEVER_GIVEN,
            ParentFolder {
                writable: false,
                one_drive: false,
                own: false,
                rights: Need::Never(Never::System),
            },
        ),
        "rights-notice" => demo.need_rights(LOCKED_BACKUPS, Use::Backups),
        _ => {
            demo.need_rights(demo.settings_now().servers_dir, Use::Servers);
            if variant == "rights-turning" {
                demo.hold_rights();
            } else {
                demo.answer_rights(RightsAnswer::Declined);
            }
        }
    }
    demo
}

/// Does in the window what a `--demo rights-*` variant shows, once the lists
/// are read.
fn show_rights_demo(
    variant: String,
    model: &Entity<AppModel>,
    demo: Rc<DemoBackend>,
    cx: &mut App,
) {
    let model = model.clone();
    cx.spawn(async move |cx| {
        let short = Duration::from_millis(500);
        cx.background_executor().timer(short).await;
        if variant == "rights-notice" {
            demo.set_backup_jobs(vec![BackupJob {
                id: 1,
                server_id: "oak".to_string(),
                work: Work::Auto,
                stage: Stage::Waiting,
                done: 0,
                total: None,
                state: JobState::Failed(Arc::new(Error::NeedsRights {
                    folder: LOCKED_BACKUPS.into(),
                    what: Use::Backups,
                })),
            }]);
            return;
        }
        cx.update(|cx| {
            model.update(cx, |model, cx| {
                model.open(Page::AddServer, cx);
                let form = model.add_form().clone();
                form.update(cx, |form, cx| {
                    form.set_name("겨울 서버", cx);
                    if variant == "rights-never" {
                        form.set_parent(NEVER_GIVEN.into(), None, cx);
                    }
                });
            });
        });
        if variant == "rights-never" {
            return;
        }
        cx.background_executor().timer(short).await;
        cx.update(|cx| model.update(cx, |model, cx| model.make_demo_server(cx)));
    })
    .detach();
}

/// What `--demo motion-*` does again and again, to look at how it moves.
#[derive(Clone, Copy)]
enum Moves {
    Kind,
    Mode,
    Page,
    Server,
    Folder,
}

/// How long it stands in between.
const MOVES_EVERY: Duration = Duration::from_secs(2);

/// Goes from one of two to the other and back, as if the user chose them.
fn keep_moving(moves: Moves, model: &Entity<AppModel>, cx: &mut App) {
    if matches!(moves, Moves::Kind | Moves::Mode) {
        model.update(cx, |model, cx| model.open(Page::AddServer, cx));
    }
    let model = model.clone();
    cx.spawn(async move |cx| {
        let mut on = false;
        loop {
            cx.background_executor().timer(MOVES_EVERY).await;
            on = !on;
            cx.update(|cx| {
                model.update(cx, |model, cx| match moves {
                    Moves::Kind => {
                        let kind = match on {
                            true => ServerKind::Arclight,
                            false => ServerKind::Paper,
                        };
                        let form = model.add_form().clone();
                        form.update(cx, |form, cx| form.set_kind(kind, cx));
                    }
                    Moves::Mode => {
                        let mode = match on {
                            true => Mode::Existing,
                            false => Mode::New,
                        };
                        let form = model.add_form().clone();
                        form.update(cx, |form, cx| form.set_mode(mode, cx));
                    }
                    Moves::Page => {
                        let page = match on {
                            true => Page::Backup,
                            false => Page::Overview,
                        };
                        model.open(page, cx);
                    }
                    Moves::Server => {
                        let at = if on { 2 } else { 0 };
                        let server = model.servers().get(at).map(|server| server.id.clone());
                        if let Some(server) = server {
                            model.select(&server, cx);
                        }
                    }
                    Moves::Folder => {
                        let change = LayoutChange::Open {
                            group: "group-past".to_string(),
                            open: !on,
                        };
                        model.change_layout(change, cx);
                    }
                });
            });
        }
    })
    .detach();
}

/// How long there is between two readings of a `--demo live-*` variant, one after the
/// other where that was changed.
fn live_paces(variant: &str) -> Vec<Pace> {
    let named = |pace: &str| {
        let mut paces = Pace::ALL.into_iter();
        paces.find(|of| format!("{}s", of.interval().as_secs_f32()) == pace)
    };
    match variant.strip_prefix("live-") {
        Some("mixed") => ["5s", "0.5s", "1s"].into_iter().filter_map(named).collect(),
        Some(pace) => {
            let pace = pace.strip_prefix("overview-").unwrap_or(pace);
            named(pace).into_iter().collect()
        }
        None => Vec::new(),
    }
}

/// Moves the pointer of the window, not that of the PC, onto the curve of the
/// CPU some three minutes back, once the page is drawn. For a window of the size
/// the app opens with.
fn point_at_the_cpu_curve(model: &Entity<AppModel>, cx: &mut App) {
    let model = model.clone();
    cx.spawn(async move |cx| {
        let short = Duration::from_millis(1500);
        cx.background_executor().timer(short).await;
        cx.update(|cx| {
            let Some(window) = model.read(cx).window() else {
                return;
            };
            let moved = MouseMoveEvent {
                position: point(px(552.), px(230.)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            };
            let _ = window.update(cx, |_, window, cx| {
                window.dispatch_event(PlatformInput::MouseMove(moved), cx);
            });
        });
    })
    .detach();
}

/// What a `--demo reach-news*` variant says a start found.
fn address_news_demo(variant: &str) -> Option<News> {
    let moved = |astray| News::Moved {
        home: std::net::Ipv4Addr::new(203, 0, 113, 9),
        address: "203.0.113.9".to_string(),
        astray,
        again: false,
    };
    match variant {
        "reach-news" => Some(moved(None)),
        "reach-news-domain" => Some(moved(Some(Astray::Elsewhere))),
        "reach-news-home" => Some(News::Home),
        _ => None,
    }
}

/// The server of a `--demo reach*` variant.
fn reach_demo(variant: &str) -> DemoBackend {
    let backend = DemoBackend::reach_mockup();
    let moment = Duration::from_secs(5);
    // Else the question comes, or nothing was asked yet.
    if !matches!(variant, "reach" | "reach-ask") {
        let mut settings = backend.settings_now();
        settings.asked_outside = true;
        settings.looks_itself = true;
        backend.set_settings(settings);
    }
    match variant {
        "reach-ok" | "reach-domain" => backend.found_before("oak", Answer::Open, moment),
        "reach-bad" | "reach-guide" | "reach-allowing" => {
            backend.found_before("oak", Answer::Closed, moment);
            backend.change_kept("oak", |kept| {
                kept.fails = if variant == "reach-guide" { 3 } else { 1 };
            });
            if variant == "reach-allowing" {
                backend.hold_allows();
            }
        }
        "reach-block" => {
            backend.set_wall("oak", Wall::Blocked { by_rule: true });
            backend.found_before("oak", Answer::Closed, moment);
        }
        "reach-left" => {
            backend.found_before("oak", Answer::Open, moment);
            let key = |number, proto| PortKey { number, proto };
            let (voice, own) = (key(24454, Proto::Udp), key(8123, Proto::Tcp));
            backend.set_ours("oak", vec![voice, own]);
            backend.change_kept("oak", |kept| {
                kept.add_port(OwnPort {
                    name: "지도".to_string(),
                    number: own.number,
                    proto: own.proto,
                });
                kept.remove_port(own);
                kept.set_open(voice, false);
            });
        }
        "reach-moved" => {
            backend.found_before("oak", Answer::Open, moment);
            backend.change_kept("oak", |kept| kept.moved = Some(SystemTime::now()));
        }
        "reach-news" => {
            backend.found_before("oak", Answer::Open, moment);
            backend.change_kept("oak", |kept| {
                kept.outside = Some([203, 0, 113, 9].into());
                kept.moved = Some(SystemTime::now());
            });
        }
        "reach-news-domain" => {
            backend.change_kept("oak", |kept| {
                kept.set_domain(Some(("play.example.com".to_string(), None)));
            });
            backend.found_before("oak", Answer::Open, moment);
            backend.change_kept("oak", |kept| {
                kept.astray = Some(Astray::Elsewhere);
                kept.moved = Some(SystemTime::now());
            });
        }
        "reach-news-home" => {
            backend.found_before("oak", Answer::Open, moment);
            backend.set_lan("oak", Some([192, 168, 0, 24].into()));
        }
        "reach-taken" => {
            backend.set_state("oak", RunState::Stopped);
            let held = |number, proto, by| Held { number, proto, by };
            let program = Holder::Program(Some("example.exe".to_string()));
            backend.set_held(
                "oak",
                vec![
                    held(19132, Proto::Udp, Holder::Server("야생 서버".to_string())),
                    held(8100, Proto::Tcp, program),
                ],
            );
        }
        "reach-unknown" => backend.found_before("oak", Answer::Unknown, moment),
        "reach-cached" => {
            backend.found_before("oak", Answer::Closed, Duration::from_secs(20));
        }
        "reach-lan" => {
            backend.found_before("oak", Answer::Open, moment);
            backend.set_lan("oak", Some([192, 168, 0, 24].into()));
        }
        "reach-off" => {
            backend.found_before("oak", Answer::Open, Duration::from_secs(3600 * 5));
            backend.set_state("oak", RunState::Stopped);
        }
        "reach-anyone" => {
            backend.found_before("oak", Answer::Open, moment);
            backend.set_says("oak", |says| {
                says.whitelist_on = Some(false);
                says.online_mode = false;
            });
        }
        _ => {}
    }
    backend
}

/// The server of a `--demo users*` variant.
fn players_demo(variant: &str) -> DemoBackend {
    let backend = DemoBackend::users_mockup();
    match variant {
        "users-off" => backend.set_state("oak", RunState::Stopped),
        "users-starting" => {
            let since = SystemTime::now();
            backend.set_state("oak", RunState::Starting { since });
        }
        "users-many" => backend.add_many_players("oak", 30),
        "users-unread" => backend.set_people_unread("oak", vec![List::Ops]),
        // The change that is asked for never ends.
        "users-busy" => backend.hold_people_changes(),
        _ => {}
    }
    backend
}

/// What a `--demo core*` or `kept-cores` variant shows on top of the page, with
/// what the backend says for it.
fn core_demo(variant: &str, backend: &DemoBackend) -> Option<CoreDemo> {
    let concern = |concern| {
        backend.set_core_answers(move |_| CanChange::Yes {
            concerns: vec![concern],
            may_exceed: false,
            // The demo puts its own in.
            seen: CoreSeen::stand_in(0),
        });
    };
    match variant {
        "core-dialog" => Some(CoreDemo::Window(None, None)),
        "core-dialog-plugins" => {
            concern(Concern::ContentStops);
            Some(CoreDemo::Window(Some(ServerKind::Vanilla), None))
        }
        "core-dialog-older" => {
            concern(Concern::OlderVersion);
            Some(CoreDemo::Window(None, Some("1.21.11".to_string())))
        }
        "core-dialog-java" => {
            concern(Concern::JavaDoesNotFit);
            Some(CoreDemo::Window(None, None))
        }
        "core-dialog-refused" => {
            let kinds = [ServerKind::Spigot, ServerKind::Arclight];
            backend.set_refused_kinds(kinds.map(|kind| (kind, Why::NotTried)).to_vec());
            backend.set_core_answers(|_| CanChange::No(Error::RunsElsewhere("oak".into())));
            Some(CoreDemo::Window(None, None))
        }
        "core-players" => Some(CoreDemo::Players),
        "core-undo" => Some(CoreDemo::Undo),
        "core-changing" => {
            backend.hold_core_change();
            backend.set_backup_jobs(vec![BackupJob {
                id: 1,
                server_id: "oak".to_string(),
                work: Work::Core,
                stage: Stage::Fetching,
                done: 0,
                total: None,
                state: JobState::Active,
            }]);
            Some(CoreDemo::Change)
        }
        "kept-cores" => {
            backend.set_kept_cores(4, 640 * 1024 * 1024);
            Some(CoreDemo::Kept)
        }
        // A server that the app cannot stop, with the window over it.
        "core-left" | "core-dialog-left" => {
            let since = SystemTime::now();
            backend.set_state("oak", RunState::Left { since });
            (variant == "core-dialog-left").then_some(CoreDemo::Window(None, None))
        }
        _ => None,
    }
}

/// Gives back what is to be done once the app is over, if anything.
fn real(
    origin: Origin,
    in_tray: bool,
    // As an administrator, which could not be given up.
    with_rights: bool,
    // The one that started this one, without those rights.
    before: Option<Rc<Before>>,
    events: UnboundedSender<TrayEvent>,
    heard: UnboundedReceiver<TrayEvent>,
    ending: Option<Ending>,
) -> Option<After> {
    let failed = |error: &mcsm_core::Error| {
        if matches!(origin, Origin::Updated(_)) {
            // The version before takes over, and it could wait for no answer.
            tracing::error!(kind = kind_of(error), "this new version cannot start");
            return;
        }
        if waited_for(&before) {
            tracing::error!(kind = kind_of(error), "the app cannot start as the user");
            return;
        }
        let notice = explain(error);
        win::message_box(APP_NAME, &format!("{}\n\n{}", notice.what, notice.fix));
    };
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        if waited_for(&before) {
            return None;
        }
        win::message_box(
            APP_NAME,
            "매니저를 시작하지 못했습니다. PC를 다시 시작해 주세요.",
        );
        return None;
    };
    // A few small files are read before the window opens, on this thread: what
    // goes wrong with them needs its message box, and there is nothing to draw
    // yet. The log says how long it took.
    let started = Instant::now();
    let mut log = None;
    let backend = Paths::detect().and_then(|paths| {
        log = log_to(&paths);
        if with_rights {
            tracing::warn!("the app goes on with administrator rights, and its servers too");
        }
        let paths = places::open(&paths)?;
        CoreBackend::open(&paths, runtime.handle().clone())
    });
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::info!(ms, "what is kept was read");
    // Every handler of the end calls this; together they wait once.
    let written = move || {
        if let Some(log) = &log {
            log.flush_at_end(LOG_LIMIT);
        }
    };
    let mut armed = None;
    match backend {
        Ok(backend) => {
            let told = backend.armed();
            // Waited for once the window is gone.
            let leave = backend.close_link();
            let before = before.clone();
            let stands = move |stands: bool, cx: &mut App| match &before {
                Some(before) if stands => before.say_up(),
                // Of no use to anyone: the other one goes on.
                Some(before) if before.waits() => {
                    tracing::error!("the app has no window as the user");
                    cx.quit();
                }
                _ => {}
            };
            // What takes the place of this one is started by it.
            let armed_for = told.clone();
            let ending: Rc<dyn Fn()> = Rc::new(move || {
                let armed = armed_for.lock().unwrap_or_else(PoisonError::into_inner);
                if let (None, Some(ending)) = (&*armed, &ending) {
                    ending.say();
                }
            });
            let first = move |model: &Entity<AppModel>, cx: &mut App| came_up(origin, model, cx);
            let backend = Rc::new(backend);
            let log = written.clone();
            let end = (log, ending.clone());
            run(backend, in_tray, events, heard, end, first, stands);
            // However it came to its end.
            ending();
            armed = told.lock().unwrap_or_else(PoisonError::into_inner).take();
            // So that friends who are on know at once.
            runtime.block_on(leave);
        }
        Err(error) => failed(&error),
    }
    written();
    // What still runs on tokio, such as a download, is not waited for.
    runtime.shutdown_timeout(Duration::from_secs(2));
    armed
}

/// Once this one has come up, see [`update::has_come_up`], the version before is
/// told so where it waits, and goes.
fn came_up(origin: Origin, model: &Entity<AppModel>, cx: &mut App) {
    model.update(cx, |model, cx| model.started_as(origin, cx));
    let said = Rc::new(Cell::new(false));
    let heard = said.clone();
    let up = move |model: &AppModel| {
        if update::has_come_up(model) && !said.replace(true) {
            origin.say_up(APP_ID);
            // Also where the process that made the exchange is gone by now.
            if let Ok(exe) = std::env::current_exe() {
                std::thread::spawn(move || update::came_up_well(&Places::of(&exe)));
            }
        }
    };
    up(model.read(cx));
    cx.observe(model, move |model, cx| up(model.read(cx)))
        .detach();
    if !matches!(origin, Origin::Updated(_)) {
        return;
    }
    // Without a window it is of no use, and ends so that the version before comes
    // back. That one would take a silence for slowness.
    let model = model.clone();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(WINDOW_LIMIT).await;
        cx.update(|cx| {
            if !heard.get() && model.read(cx).window().is_none() {
                tracing::error!("this new version has no window");
                cx.quit();
            }
        });
    })
    .detach();
}

/// The log, without what `may_log` keeps out of it: iroh writes addresses and
/// the numbers of PCs at every level.
fn subscriber(log: Arc<LogFile>) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_writer(log)
        .with_max_level(tracing::Level::INFO)
        .finish()
        .with(filter_fn(|line| mcsm_link::may_log(line.target())))
}

fn log_to(paths: &Paths) -> Option<Arc<LogFile>> {
    let log = Arc::new(LogFile::new(paths.logs.clone()));
    tracing::subscriber::set_global_default(subscriber(log.clone())).ok()?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "the app starts");
    let last = log.clone();
    // Only where it happened: the message can hold a path.
    std::panic::set_hook(Box::new(move |panic| {
        let at = panic.location().map(ToString::to_string);
        tracing::error!(at, "the app broke");
        last.flush_within(LOG_LIMIT);
    }));
    Some(log)
}

fn run(
    backend: Rc<dyn Backend>,
    // Without a window, as long as there is an icon to open one with.
    in_tray: bool,
    events: UnboundedSender<TrayEvent>,
    mut heard: UnboundedReceiver<TrayEvent>,
    // Writes the rest of the log, before the process may be gone, and see
    // [`Windows::ending`].
    (written, ending): (impl Fn() + Clone + 'static, Rc<dyn Fn()>),
    // What to do once the model is there. The window opens later.
    first: impl FnOnce(&Entity<AppModel>, &mut App) + 'static,
    // Told whether there is a window, or an icon to open one with, once that is known.
    stands: impl FnOnce(bool, &mut App) + 'static,
) {
    let app = gpui_kit::application()
        .with_assets(mcsm_ui::assets())
        .with_quit_mode(QuitMode::Explicit);
    app.run(move |cx| {
        mcsm_ui::init(cx);
        cx.set_reduce_motion(!win::animations_enabled());

        let session = SessionStop::new(backend.clone(), END_LIMIT).then(written.clone());
        let session = Rc::new(session);
        // Without its hidden window the end of a Windows session is only heard by
        // GPUI's observer below, which then waits on this thread.
        let tray = Tray::new(events, session.clone());
        let tray = tray.ok().map(Rc::new);
        if let Some(tray) = &tray
            && tray.show().is_err()
        {
            tracing::warn!("cannot show the icon in the notification area");
        }
        let desktop = Rc::new(Windows {
            tray: tray.clone(),
            awake: Awake::new(),
            ending,
        });
        let hidden = in_tray && desktop.has_tray();
        let model = AppModel::launch(backend.clone(), desktop, cx);
        if hidden {
            model.update(cx, |model, cx| model.started_hidden(cx));
            stands(true, cx);
        } else {
            open_main_window_then(&model, cx, stands);
        }
        first(&model, cx);

        let of = model.clone();
        cx.spawn(async move |cx| {
            while let Some(event) = heard.recv().await {
                cx.update(|cx| {
                    if event == TrayEvent::SettingsChanged {
                        cx.set_reduce_motion(!win::animations_enabled());
                        return;
                    }
                    of.update(cx, |model, cx| match event {
                        TrayEvent::Open => model.open_again(cx),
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
            // Also run by GPUI when the session ends, which then ends the
            // process: it waits for the stop that began, and starts no other.
            // The app ends otherwise only when no server runs.
            session.before_exit(model.read(cx).any_runs());
            if let Some(tray) = &tray {
                tray.remove();
            }
            written();
            async {}
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// A start from the moment on that no window is there would wake nobody.
    #[gpui_kit::test]
    fn that_the_app_ends_is_said_before_its_window_goes(cx: &mut gpui_kit::TestAppContext) {
        cx.add_window(|_, _| gpui_kit::Empty);
        let said = Rc::new(Cell::new(false));
        let says = said.clone();
        let desktop = Windows {
            tray: None,
            awake: Awake::new(),
            ending: Rc::new(move || says.set(true)),
        };
        cx.update(|cx| desktop.quit(cx));
        assert!(said.get());
        assert_eq!(cx.windows().len(), 1);
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 0);
    }

    /// iroh writes addresses and the numbers of PCs at every level.
    #[test]
    fn what_the_connection_writes_of_others_stays_out_of_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(LogFile::new(dir.path().to_path_buf()));
        tracing::subscriber::with_default(subscriber(log.clone()), || {
            tracing::info!(target: "iroh::socket", "203.0.113.7");
            tracing::warn!(target: "noq_udp", "203.0.113.8");
            tracing::info!("a friend is connected");
        });
        log.flush_within(Duration::from_secs(5));
        let written = std::fs::read_to_string(dir.path().join("app.log")).unwrap();
        assert!(written.contains("a friend is connected"), "{written}");
        assert!(!written.contains("203.0.113"), "{written}");
    }
}

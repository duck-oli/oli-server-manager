//! The states of the draft, for `--demo` and tests: no disk, no network, no account, no
//! server and no game. What the friend asks for is shown as if it had begun, and goes no
//! further.

use std::{
    future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use gpui_kit::Context;
use mcsm_core::{
    Error as CoreError,
    content::modrinth::{Found, Page as Results, Query},
    layout::{Group, Item, Layout, LayoutChange},
    web_files::WebFile,
};
use mcsm_link::{
    File, Invite, Kind, Loader, LoaderKind, Pack, Place, Secret, ServerCard, Source, State, Who,
};
use mcsm_ui::{
    RowState,
    find::{Finds, Fut},
    web::Downloads,
};
use tokio::sync::watch;

use crate::{
    Result,
    account::{Out, Player},
    app::{Find, Launcher, Page, ShowsMenu, ShowsOrder, Tab},
    backend::{Manager, Reach, Server},
    desk::{Desk, Moved, OnDisk, Seen},
    fit::{Ask, Lacks, Plan, Web},
    hands::lock,
    line::{Act, Big, with},
    own::{At, Bad, Doubt, List, Mine, Project},
    shown::{
        Bytes, Consent, Doing, Failed, Files, Goto, Hand, Id, Known, Login, Notice, Of, Playing,
        Shown, Stage, Step, Update,
    },
};

const MB: u64 = 1 << 20;
const HOST: [u8; 32] = [1; 32];
const OPEN_FOLDER: &str = "group-mods";

pub struct Demo {
    shown: watch::Sender<Shown>,
    variant: String,
    number: AtomicU64,
    /// What there was of a server before the last change, by its number.
    before: Mutex<Option<(u64, Id, Arc<List>)>>,
    /// The folder of downloads, which has nothing new but in one variant.
    came: watch::Sender<Vec<WebFile>>,
}

/// A file of the friend's own.
fn mine(title: &str, number: &str, slug: Option<&str>, on: bool, bad: Option<Bad>) -> Mine {
    let name = match title.ends_with(".jar") {
        true => title.into(),
        false => format!("{title}.jar"),
    };
    Mine {
        at: At::new(Place::Mod, &name),
        place: Place::Mod,
        name,
        title: title.into(),
        number: Some(number.into()),
        project: slug.map(|slug| Project {
            id: slug.into(),
            slug: slug.into(),
            version: None,
        }),
        on,
        bad,
        doubt: None,
    }
}

/// What the friend of the draft put in.
fn my_mods() -> List {
    let unsure = Mine {
        doubt: Some(Doubt::Game("1.21.4".into())),
        ..mine("Mouse Tweaks", "2.27", Some("mouse-tweaks"), true, None)
    };
    List {
        number: 1,
        files: vec![
            mine("미니맵.jar", "25.2", None, true, None),
            mine("인벤토리 정리.jar", "2.1", None, true, None),
            mine("AppleSkin", "3.0.6", Some("appleskin"), false, None),
            unsure,
            mine(
                "옛날 지도.jar",
                "1.4",
                None,
                true,
                Some(Bad::Loader("Forge")),
            ),
            mine("Sodium", "0.8.0", Some("sodium"), true, Some(Bad::Server)),
        ],
        all_off: Vec::new(),
    }
}

/// What the draft finds.
fn found() -> Vec<Found> {
    let day = |days: u64| SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
    let one =
        |title: &str, slug: &str, author: &str, does: &str, tags: &[&str], many, days| Found {
            project: slug.into(),
            slug: slug.into(),
            title: title.into(),
            author: author.into(),
            description: does.into(),
            categories: tags.iter().map(|tag| tag.to_string()).collect(),
            loaders: vec!["fabric".into()],
            games: vec!["26.4.1".into()],
            downloads: many,
            modified: day(days),
            icon: None,
        };
    let map = "화면 구석에 지도를 보여줍니다";
    let food = "음식이 채워 주는 양을 보여줍니다";
    let moves = "인벤토리를 더 편하게 옮깁니다";
    vec![
        one(
            "Xaero’s Minimap",
            "xaeros-minimap",
            "xaero96",
            map,
            &["adventure", "utility"],
            120_000_000,
            3,
        ),
        one(
            "Sodium",
            "sodium",
            "jellysquid3",
            "화면이 더 부드러워집니다",
            &["optimization"],
            98_000_000,
            8,
        ),
        one(
            "AppleSkin",
            "appleskin",
            "squeek502",
            food,
            &["food", "utility"],
            74_000_000,
            15,
        ),
        one(
            "Mouse Tweaks",
            "mouse-tweaks",
            "YaLTeR",
            moves,
            &["utility"],
            61_000_000,
            35,
        ),
    ]
}

fn id(server: &str) -> Id {
    Id {
        host: HOST,
        server: server.into(),
    }
}

fn file(title: &str, number: &str, mb: u64, place: Place, from: Source, must: bool) -> File {
    let mut sha512 = [0; 64];
    for (at, byte) in title.bytes().enumerate() {
        sha512[at % 64] ^= byte;
    }
    File {
        place,
        name: match place {
            Place::Mod => format!("{}.jar", title.trim_end_matches(".jar")),
            _ => format!("{title}.zip"),
        },
        title: title.into(),
        number: Some(number.into()),
        size: mb * MB,
        sha512,
        must,
        from,
    }
}

fn modrinth() -> Source {
    Source::Modrinth {
        url: String::new(),
        project: String::new(),
        version: String::new(),
    }
}

fn lab_files() -> Vec<File> {
    let mods = |title, number, mb, must| file(title, number, mb, Place::Mod, modrinth(), must);
    vec![
        mods("Fabric API", "0.141.0", 2, true),
        mods("Create", "6.2.1", 18, true),
        mods("Simple Voice Chat", "2.6.6", 4, true),
        mods("Sodium", "0.8.2", 1, true),
        mods("Mod Menu", "15.0.0", 1, false),
        file("겨울도우미.jar", "1.2", 2, Place::Mod, Source::Host, true),
        file(
            "Fresh Animations",
            "1.10",
            142,
            Place::ResourcePack,
            modrinth(),
            false,
        ),
        file("Complementary", "5.5", 14, Place::Shader, modrinth(), false),
    ]
}

fn oak_files() -> Vec<File> {
    let sign = "마을 간판";
    vec![file(
        sign,
        "1.2",
        3,
        Place::ResourcePack,
        Source::Host,
        true,
    )]
}

/// The file of the draft that only comes from a page.
fn boss() -> File {
    let from = Source::Web {
        page: "https://www.curseforge.com/minecraft/mc-mods/bossarena".into(),
    };
    file("BossArena", "3.2", 3, Place::Mod, from, true)
}

fn pack(files: Vec<File>, memory_mb: u32) -> Arc<Pack> {
    Arc::new(Pack {
        list: 1,
        memory_mb,
        jvm: vec!["-XX:+UseZGC".into()],
        modpack: None,
        files,
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    })
}

fn plan(ask: Ask, fetch: Vec<File>) -> Files {
    let from_host = fetch.iter().filter(|file| file.from == Source::Host);
    Files::Known(Known {
        game_bytes: Some(428 * MB),
        plan: Arc::new(Plan {
            bytes: fetch.iter().map(|file| file.size).sum(),
            gone: Vec::new(),
            by_hand: Vec::new(),
            from_host: from_host.map(|file| file.sha512).collect(),
            settled: false,
            ask,
            lacking: Lacks::Nothing,
            more: false,
            fetch,
        }),
    })
}

fn server(id: &str, name: &str, kind: Kind, colour: u8, state: State, online: u32) -> Server {
    let loader = (kind == Kind::Fabric).then_some(Loader {
        kind: LoaderKind::Fabric,
        version: None,
    });
    let card = ServerCard {
        id: id.into(),
        name: name.into(),
        kind,
        game: "26.4.1".into(),
        loader,
        state,
        online,
        address: None,
        forward: None,
        ports: Vec::new(),
        list: 1,
        let_in: Some(true),
        max: 20,
    };
    Server {
        id: card.id.clone(),
        name: card.name.clone(),
        kind,
        game: card.game.clone(),
        color: Some(colour),
        card: Some(card),
    }
}

/// The servers of the draft, of which nothing is lacking.
fn ready() -> Shown {
    let servers = vec![
        server("lab", "모드 실험실", Kind::Fabric, 1, State::On, 3),
        server("oak", "참나무 마을", Kind::Paper, 0, State::Off, 0),
    ];
    let of = |files, memory_mb, folder: &str| Of {
        fitted: true,
        pack: Some(pack(files, memory_mb)),
        files: plan(Ask::Nothing, Vec::new()),
        folder: PathBuf::from("games").join(folder),
        ..Of::default()
    };
    Shown {
        managers: vec![Manager {
            host: HOST,
            reach: Reach::There { relayed: false },
            servers,
            told_for: None,
            unsaved: false,
        }],
        player: Some(Player {
            name: "oli_friend".into(),
            id: uuid::Uuid::from_u128(1),
        }),
        login: Login::In,
        update: Update::Newest,
        place: PathBuf::from(r"%LOCALAPPDATA%\oli-launcher"),
        of: [
            (id("lab"), of(lab_files(), 6144, "01010101-lab")),
            (id("oak"), of(oak_files(), 4096, "01010101-oak")),
        ]
        .into(),
        last: Some(id("lab")),
        memory_mb: 16384,
        ..Shown::default()
    }
}

/// 38 more, as the draft has them.
fn many(shown: &mut Shown) {
    let names = [
        "생존",
        "건축",
        "겨울 서버",
        "하늘섬",
        "미니게임",
        "마을",
        "탐험",
        "모드 연습",
    ];
    let kinds = [
        (Kind::Paper, "26.4.1"),
        (Kind::Fabric, "26.4.1"),
        (Kind::NeoForge, "1.21.1"),
        (Kind::Paper, "1.20.1"),
    ];
    for at in 0..38 {
        let state = match at {
            7 => State::Starting,
            _ if at % 5 == 1 => State::On,
            _ => State::Off,
        };
        let online = if state == State::On {
            1 + at as u32 % 7
        } else {
            0
        };
        let (kind, game) = kinds[at % 4];
        let name = format!("{} {}기", names[at % 8], 1 + at / 8);
        let place = format!("s{at}");
        let colour = ((at + 2) % 5) as u8;
        let mut one = server(&place, &name, kind, colour, state, online);
        one.game = game.into();
        one.card.as_mut().expect("it has one").game = game.into();
        shown.managers[0].servers.push(one);
        let mut of = shown.of[&id("oak")].clone();
        if at % 3 == 0 {
            (of.fitted, of.files) = (false, plan(Ask::First, oak_files()));
        }
        shown.of.insert(id(&place), of);
    }
}

/// Three folders among the forty, one of them open.
fn folders(shown: &mut Shown) {
    many(shown);
    let place = |at: usize| id(&format!("s{at}")).key();
    let alone = |from: std::ops::Range<usize>| from.map(move |at| Item::Server(place(at)));
    let folder = |id: &str, name: &str, open, servers: std::ops::Range<usize>| {
        Item::Group(Group {
            id: id.into(),
            name: name.into(),
            open,
            servers: servers.map(place).collect(),
        })
    };
    let mut items = vec![Item::Server(id("lab").key()), Item::Server(id("oak").key())];
    items.push(folder("group-past", "지난 시즌", false, 0..5));
    items.extend(alone(5..7));
    items.push(folder(OPEN_FOLDER, "모드팩", true, 7..12));
    items.extend(alone(12..16));
    items.push(folder("group-test", "시험", false, 16..20));
    items.extend(alone(20..38));
    shown.order = Layout { items };
}

/// What of the rail is shown once it is drawn.
fn shows_order(variant: &str) -> Option<ShowsOrder> {
    let drags = |row: &mut RowState, into| {
        let (held, over) = (id("s5").key(), id("oak").key());
        row.show_drag(&held, &over, into)
    };
    Some(match variant {
        "folder-open" => Box::new(|row| row.show_folder(OPEN_FOLDER)),
        "folder-drag" => Box::new(move |row| drags(row, false)),
        "folder-make" => Box::new(move |row| drags(row, true)),
        _ => return None,
    })
}

fn long_names(shown: &mut Shown) {
    let servers = &mut shown.managers[0].servers;
    let names = [
        "우리 동네 친구들이 주말마다 모여서 천천히 짓는 아주 커다란 모드 실험실 서버",
        "참나무마을참나무마을참나무마을참나무마을참나무마을참나무마을",
    ];
    for (server, name) in servers.iter_mut().zip(names) {
        server.name = name.into();
        server.card.as_mut().expect("it has one").name = name.into();
    }
    let mut files = lab_files();
    files[0].title = "Fabric API and a very long name of a mod that nobody has ever seen in one \
                      line of any list before, not even in the widest of all windows"
        .into();
    of(shown).pack = Some(pack(files, 6144));
}

/// What is known of the first server.
fn of(shown: &mut Shown) -> &mut Of {
    shown.of.get_mut(&id("lab")).expect("it is there")
}

fn state(shown: &mut Shown, state: State) {
    let card = shown.managers[0].servers[0].card.as_mut();
    let card = card.expect("it has one");
    (card.state, card.online) = (state, 0);
}

fn reach(shown: &mut Shown, reach: Reach) {
    shown.managers[0].reach = reach;
    if !matches!(reach, Reach::There { .. }) {
        for server in &mut shown.managers[0].servers {
            server.card = None;
        }
    }
}

/// As before anything of the first server was fetched.
fn not_fetched(shown: &mut Shown) {
    let of = of(shown);
    of.fitted = false;
    of.there = Some(false);
    of.files = plan(Ask::First, lab_files());
}

fn out(shown: &mut Shown, login: Login) {
    not_fetched(shown);
    shown.player = None;
    shown.login = login;
}

fn doing(shown: &mut Shown, server: &str, step: Step) {
    shown.doing = Some(Doing {
        id: id(server),
        step,
        plays: true,
        by_door: false,
        slow: false,
    });
}

fn playing<'a>(shown: &'a mut Shown, server: &str) -> &'a mut Playing {
    shown.playing.insert(Playing {
        id: Some(id(server)),
        by_door: true,
        ..Playing::default()
    })
}

fn so_much() -> Bytes {
    Bytes {
        done: 228 * MB,
        total: 598 * MB,
        left: Some(Duration::from_secs(110)),
    }
}

fn part_of_update() -> Bytes {
    Bytes {
        done: 22 * MB,
        total: 55 * MB,
        left: None,
    }
}

fn by_hand(shown: &mut Shown, stage: Option<Stage>) {
    not_fetched(shown);
    let boss = boss();
    let mut files = lab_files();
    files.insert(0, boss.clone());
    let of = of(shown);
    of.pack = Some(pack(files, 6144));
    of.hand = stage.map(|stage| Hand {
        sha512: boss.sha512,
        stage,
    });
    if let Files::Known(known) = &mut of.files {
        Arc::make_mut(&mut known.plan).by_hand.push(Web {
            title: boss.title,
            page: String::new(),
            sha512: boss.sha512,
            size: boss.size,
            must: true,
        });
    }
}

fn new_mod(shown: &mut Shown) {
    let new = file("눈싸움.jar", "1.0", 3, Place::Mod, Source::Host, true);
    let mut files = lab_files();
    files.insert(0, new.clone());
    let of = of(shown);
    of.pack = Some(pack(files, 6144));
    of.files = plan(Ask::NewFromHost(vec![new.title.clone()]), vec![new]);
    let Files::Known(known) = &mut of.files else {
        unreachable!()
    };
    // The game itself is there.
    known.game_bytes = Some(0);
}

/// Something needed does not come.
fn lacks(shown: &mut Shown, lacks: Lacks) {
    if let Files::Known(known) = &mut of(shown).files {
        Arc::make_mut(&mut known.plan).lacking = lacks;
    }
}

fn failed(shown: &mut Shown, failed: Failed) {
    of(shown).failed = Some(failed);
}

/// All variants of `--demo`, beside those that only open another page.
pub const VARIANTS: &[&str] = &[
    "home",
    "invited",
    "ready",
    "set",
    "set-long",
    "app",
    "login",
    "browser",
    "loginfail",
    "notowned",
    "noname",
    "xbox",
    "nonet",
    "notnow",
    "asking",
    "gamepass",
    "noxbox",
    "child",
    "age",
    "first",
    "size",
    "unchecked",
    "down",
    "broken",
    "disk",
    "web",
    "waiting",
    "came",
    "missing",
    "wrong",
    "notstored",
    "differs",
    "folder",
    "username",
    "foldertaken",
    "blocked",
    "badfiles",
    "gone",
    "lacking",
    "lacking-first",
    "lacking-update",
    "oldloader",
    "toolong",
    "gameopen",
    "new",
    "check",
    "start",
    "starts",
    "slow",
    "play",
    "relayed",
    "voice",
    "voice-unnamed",
    "quit",
    "crash",
    "crash-off",
    "graphics",
    "memory",
    "shutout",
    "stopped",
    "off",
    "early",
    "starting",
    "away",
    "offline",
    "connecting",
    "link",
    "white",
    "update",
    "updating",
    "updatefail",
    "updatewaits",
    "restarts",
    "updated",
    "cannotupdate",
    "oldhost",
    "elsewhere-play",
    "elsewhere-down",
    "elsewhere-check",
    "elsewhere-start",
    "fetched",
    "0",
    "1",
    "40",
    "long",
    "long-home",
    "long-line",
    "set-aside",
    "none-visible",
    "none-away",
    "none-offline",
    "none-oldhost",
    "none-update",
    "none-updating",
    "none-updatefail",
    "none-cannotupdate",
    "app-out",
    "app-browser",
    "app-loginfail",
    "app-notowned",
    "app-noname",
    "app-xbox",
    "app-nonet",
    "app-unknown",
    "app-looking",
    "app-notfound",
    "app-update",
    "app-updating",
    "app-restarts",
    "app-updatefail",
    "app-cannotupdate",
    "mine",
    "mine-off",
    "mine-only",
    "mine-many",
    "mine-crash",
    "listing",
    "unlisted",
    "find",
    "find-adding",
    "find-none",
    "find-fail",
    "find-down",
    "find-web",
    "find-waiting",
    "find-came",
    "find-missing",
    "menu",
    "menu-home",
    "menu-play",
    "menu-new",
    "delete",
    "delete-bin",
];

fn of_variant(variant: &str) -> Shown {
    // The same state, seen in the settings, or at home while no server is known.
    if let Some(state) = variant.strip_prefix("app-") {
        return of_variant(if state == "out" { "login" } else { state });
    }
    if let Some(state) = variant
        .strip_prefix("none-")
        .filter(|one| *one != "visible")
    {
        let mut shown = of_variant(state);
        shown.managers[0].servers.clear();
        return shown;
    }
    let mut shown = ready();
    let it = &mut shown;
    match variant {
        "login" => out(it, Login::Out(None)),
        "browser" => out(it, Login::Asking),
        "loginfail" => out(it, Login::Out(Some(Out::NotSignedIn))),
        "notowned" => out(it, Login::Out(Some(Out::NotOwned))),
        "noname" => out(it, Login::Out(Some(Out::NoName))),
        "xbox" => out(it, Login::Out(Some(Out::XboxRefused))),
        "nonet" => it.login = Login::Out(Some(Out::NoNet)),
        "notnow" => it.login = Login::Out(Some(Out::NotNow)),
        "asking" => it.login = Login::Checking,
        "gamepass" => {
            out(it, Login::Out(Some(Out::NotOwned)));
            it.helped = true;
        }
        "noxbox" => out(it, Login::Out(Some(Out::NoXbox))),
        "child" => out(it, Login::Out(Some(Out::Child))),
        "age" => out(it, Login::Out(Some(Out::Age))),
        "first" | "menu-new" => not_fetched(it),
        "size" => {
            not_fetched(it);
            if let Files::Known(known) = &mut of(it).files {
                known.game_bytes = None;
            }
        }
        "unchecked" => {
            not_fetched(it);
            of(it).files = Files::Failed;
        }
        "down" => {
            not_fetched(it);
            doing(it, "lab", Step::Fetching(so_much()));
        }
        "broken" => {
            not_fetched(it);
            failed(it, Failed::Broken(so_much()));
        }
        "disk" => {
            not_fetched(it);
            failed(it, Failed::Disk(Some(1_288_490_189)));
        }
        "web" => by_hand(it, None),
        "waiting" => by_hand(it, Some(Stage::Waiting)),
        "came" => by_hand(it, Some(Stage::Came("BossArena-26.4.1-3.2.jar".into()))),
        "missing" => by_hand(it, Some(Stage::Missing)),
        "wrong" => by_hand(it, Some(Stage::Wrong)),
        "notstored" => {
            let file = "BossArena-26.4.1-3.2.jar".into();
            by_hand(it, Some(Stage::NotStored(file)));
        }
        "differs" => failed(it, Failed::Differs("fabric-loader-0.19.2.jar".into())),
        "folder" => failed(it, Failed::Folder),
        "username" => failed(it, Failed::UserName),
        "foldertaken" => failed(it, Failed::FolderTaken),
        "blocked" => failed(it, Failed::Blocked),
        "badfiles" => failed(it, Failed::Files),
        "gone" => {
            not_fetched(it);
            failed(it, Failed::Gone("sodium-0.8.2.jar".into(), 1));
        }
        "lacking" => lacks(it, Lacks::Owner(Some(3))),
        "lacking-first" => {
            not_fetched(it);
            lacks(it, Lacks::Owner(Some(3)));
        }
        "lacking-update" => {
            lacks(it, Lacks::Newer);
            it.update = Update::New("1.1.0".into());
        }
        "oldloader" => failed(it, Failed::LoaderTooOld),
        "toolong" => failed(it, Failed::TooLong),
        "gameopen" => failed(it, Failed::GameOpen),
        "new" => new_mod(it),
        "check" => doing(it, "lab", Step::Checking),
        "start" => doing(it, "lab", Step::Preparing),
        "starts" => doing(it, "lab", Step::Starting),
        "slow" => {
            doing(it, "lab", Step::Starting);
            it.doing.as_mut().expect("it is there").slow = true;
        }
        "play" | "quit" | "menu-play" => _ = playing(it, "lab"),
        "relayed" => {
            reach(it, Reach::There { relayed: true });
            playing(it, "lab");
        }
        "voice" => playing(it, "lab").taken = Some(Some("discord.exe".into())),
        "voice-unnamed" => playing(it, "lab").taken = Some(None),
        "crash" => failed(it, Failed::Crash),
        "graphics" => failed(it, Failed::Graphics),
        "memory" => failed(it, Failed::Memory),
        "crash-off" => {
            state(it, State::Off);
            failed(it, Failed::Crash);
        }
        "shutout" => failed(it, Failed::ShutOut),
        "stopped" => {
            state(it, State::Off);
            playing(it, "lab");
        }
        "off" => state(it, State::Off),
        "early" => {
            state(it, State::Off);
            not_fetched(it);
        }
        "starting" => state(it, State::Starting),
        "away" => reach(it, Reach::Away),
        "offline" => {
            reach(it, Reach::Away);
            it.offline = true;
        }
        "connecting" => reach(it, Reach::Connecting),
        "link" => reach(it, Reach::Refused),
        "white" => {
            not_fetched(it);
            let card = it.managers[0].servers[0].card.as_mut();
            card.expect("it has one").let_in = Some(false);
        }
        "unknown" => it.update = Update::Unknown,
        "looking" => it.update = Update::Looking,
        "notfound" => it.update = Update::NotFound,
        "update" | "updating" | "updatefail" | "cannotupdate" | "updatewaits" | "restarts" => {
            reach(it, Reach::Outdated(Who::Launcher));
            let new = "0.4.0".to_string();
            it.update = match variant {
                "update" => Update::New(new),
                "updating" => Update::Fetching(new, part_of_update()),
                "updatewaits" | "restarts" => Update::Fetched(new),
                "updatefail" => Update::Failed(new),
                _ => Update::Never,
            };
            if variant == "updatewaits" {
                playing(it, "oak");
            }
        }
        "updated" => it.update = Update::Done("0.4.0".into()),
        "oldhost" => reach(it, Reach::Outdated(Who::Manager)),
        "elsewhere-play" => _ = playing(it, "oak"),
        "elsewhere-down" => doing(it, "oak", Step::Fetching(so_much())),
        "elsewhere-check" => doing(it, "oak", Step::Checking),
        "elsewhere-start" => doing(it, "oak", Step::Preparing),
        "fetched" => it.fetched = vec![id("lab")],
        "mine" | "find" | "find-none" | "find-fail" => of(it).mine = my_mods().into(),
        "find-web" | "find-waiting" | "find-came" | "find-missing" => {
            of(it).mine = my_mods().into();
        }
        "mine-off" => {
            of(it).mine = my_mods().into();
            Arc::make_mut(&mut of(it).mine).all_off = vec![Place::Mod];
        }
        "mine-only" => {
            of(it).mine = my_mods().into();
            of(it).pack = Some(pack(Vec::new(), 4096));
        }
        "mine-many" => {
            let server = |at: usize| {
                let title = format!("Mod {at}");
                file(&title, "1.0", 1, Place::Mod, modrinth(), at % 3 > 0)
            };
            let own = |at: usize| mine(&format!("내 모드 {at}.jar"), "1.0", None, at % 4 > 0, None);
            of(it).pack = Some(pack((1..=300).map(server).collect(), 6144));
            Arc::make_mut(&mut of(it).mine).files = (1..=200).map(own).collect();
        }
        "mine-crash" => {
            of(it).mine = my_mods().into();
            failed(it, Failed::Crash);
        }
        "set-long" => {
            let folder = r"D:\게임\마인크래프트\오래된 것과 새 것 모두\친구들과 함께 하는 서버\2026년 겨울에 새로 시작한 것\모드 실험실의 게임 폴더";
            of(it).own.folder = Some(folder.into());
        }
        // The list of the server is still to come.
        "listing" => (of(it).pack, of(it).files) = (None, Files::Unknown),
        "unlisted" => {
            (of(it).pack, of(it).files) = (None, Files::Unknown);
            reach(it, Reach::Away);
        }
        "find-adding" => {
            of(it).mine = my_mods().into();
            of(it).adding = Some("xaeros-minimap".into());
        }
        "find-down" => {
            of(it).mine = my_mods().into();
            doing(it, "lab", Step::Fetching(so_much()));
        }
        "0" => *it = nobody(),
        "set-aside" => {
            *it = nobody();
            it.set_aside = true;
        }
        "none-visible" => it.managers[0].servers.clear(),
        "1" => it.managers[0].servers.truncate(1),
        "40" => many(it),
        "folders" | "folder-open" | "folder-drag" | "folder-make" => folders(it),
        "long" | "long-home" => long_names(it),
        "long-line" => {
            long_names(it);
            let oak = &mut it.managers[0].servers[1];
            oak.name = oak.name.repeat(4);
            playing(it, "oak");
        }
        _ => {}
    }
    shown
}

/// The launcher as it is started for the first time.
fn nobody() -> Shown {
    Shown {
        memory_mb: 16384,
        update: Update::Newest,
        place: PathBuf::from(r"%LOCALAPPDATA%\oli-launcher"),
        ..Shown::default()
    }
}

impl Demo {
    pub fn new(variant: &str) -> Demo {
        Demo {
            shown: watch::Sender::new(of_variant(variant)),
            variant: variant.into(),
            number: AtomicU64::new(1),
            before: Mutex::default(),
            came: watch::Sender::new(match variant {
                "find-came" => vec![WebFile {
                    path: "BossArena-26.4.1-3.2.jar".into(),
                    name: "BossArena-26.4.1-3.2.jar".into(),
                    size: 3 * MB,
                    page: None,
                }],
                _ => Vec::new(),
            }),
        }
    }

    /// Opens the page that the variant is about.
    pub fn stage(&self, launcher: &mut Launcher, cx: &mut Context<Launcher>) {
        let shows = match self.variant.as_str() {
            "menu" | "menu-play" | "menu-new" => Some(ShowsMenu::Rail),
            "menu-home" => Some(ShowsMenu::Home),
            "delete" => Some(ShowsMenu::Delete { bin: false }),
            "delete-bin" => Some(ShowsMenu::Delete { bin: true }),
            _ => None,
        };
        launcher.shows_menu = shows.map(|shows| (id("lab"), shows));
        launcher.show_order(shows_order(&self.variant));
        // Most of them show a server, as the friend has gone to it.
        let last = self.shown.borrow().last.clone();
        if let Some(last) = last.filter(|last| launcher.shown().find(last).is_some()) {
            launcher.open(Page::Server(last), cx);
        }
        match self.variant.as_str() {
            _ if shows.is_some() => launcher.open(Page::Home, cx),
            "home" | "0" | "1" | "40" | "folders" | "folder-open" | "folder-drag"
            | "folder-make" | "long-home" | "set-aside" => {
                launcher.open(Page::Home, cx);
            }
            none if none.starts_with("none-") => launcher.open(Page::Home, cx),
            "invited" => {
                launcher.open(Page::Home, cx);
                let invite = Invite {
                    host: [7; 32],
                    secret: Secret::new([7; 32]),
                };
                launcher.take(invite, None, cx);
            }
            "app" | "updated" => launcher.open(Page::Settings, cx),
            app if app.starts_with("app-") => launcher.open(Page::Settings, cx),
            "set" | "set-long" => launcher.choose(Tab::Settings, cx),
            "quit" => launcher.quit_requested(cx),
            "find" | "find-adding" | "find-none" | "find-fail" | "find-down" => {
                launcher.ask_to_find(Find::Modrinth);
            }
            "find-web" => launcher.ask_to_find(Find::CurseForge),
            "find-waiting" | "find-came" | "find-missing" => {
                launcher.ask_to_find(Find::Watching);
            }
            _ => {}
        }
    }

    /// Changes what is shown, as something from outside would.
    pub fn change(&self, change: impl FnOnce(&mut Shown)) {
        self.shown.send_modify(change);
    }

    /// Tells something once.
    pub fn tell(&self, text: &str, front: bool, open: Option<Goto>) {
        self.tell_with(text, front, open, None);
    }

    fn tell_with(&self, text: &str, front: bool, open: Option<Goto>, back: Option<u64>) {
        self.change(|shown| {
            let number = shown.notices.last().map_or(1, |last| last.number + 1);
            shown.notices.push(Notice {
                number,
                text: text.into(),
                front,
                open,
                back,
            });
        });
    }

    /// Changes what the friend has of their own, tells it, and keeps how it was.
    fn change_mine(&self, id: &Id, said: &str, change: impl FnOnce(&mut Vec<Mine>)) -> u64 {
        let number = self.number.fetch_add(1, Ordering::SeqCst);
        self.of(id, |of| {
            *lock(&self.before) = Some((number, id.clone(), of.mine.clone()));
            change(&mut Arc::make_mut(&mut of.mine).files);
        });
        self.tell_with(said, false, None, Some(number));
        number
    }

    fn of(&self, id: &Id, change: impl FnOnce(&mut Of)) {
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                change(of);
            }
        });
    }
}

#[async_trait]
impl Desk for Demo {
    fn shown(&self) -> watch::Receiver<Shown> {
        self.shown.subscribe()
    }

    fn look(&self, _: &Id) {}

    fn leave(&self, _: bool) {}

    fn press(&self, id: &Id, big: Big, _: Option<&Consent>) {
        self.change(|shown| match big {
            Big::SignIn => shown.login = Login::Asking,
            Big::Get { .. } => doing(shown, &id.server, Step::Fetching(so_much())),
            Big::Play => doing(shown, &id.server, Step::Checking),
            Big::Sizing { .. } | Big::Busy(_) | Big::Dead => {}
        });
    }

    fn act(&self, id: &Id, act: &Act) {
        match act {
            Act::Cancel => self.cancel(),
            Act::Update | Act::UpdateAgain => self.update(),
            Act::StopUpdate => self.stop_update(),
            Act::StopSignIn
            | Act::OtherAccount
            | Act::OpenProfile
            | Act::OpenXbox
            | Act::OpenFamily
            | Act::GamePass => self.act_on_account(act),
            Act::OpenPage => self.change(|shown| by_hand(shown, Some(Stage::Waiting))),
            Act::PutIn => self.put_in(id, None),
            Act::Again => self.reach_again(id.host),
            _ => {}
        }
    }

    fn act_on_account(&self, act: &Act) {
        match act {
            Act::StopSignIn => self.stop_sign_in(),
            Act::OtherAccount => self.sign_in(),
            Act::OpenProfile | Act::OpenXbox | Act::OpenFamily | Act::GamePass => {
                self.change(|shown| shown.helped = true)
            }
            _ => {}
        }
    }

    fn reach_again(&self, host: [u8; 32]) {
        self.change(|shown| {
            for one in &mut shown.managers {
                if one.host == host && one.reach == Reach::Away {
                    one.reach = Reach::Connecting;
                }
            }
        });
    }

    fn cancel(&self) {
        self.change(|shown| shown.doing = None);
    }

    fn put_in(&self, id: &Id, _: Option<PathBuf>) {
        self.of(id, |of| {
            of.hand = None;
            if let Files::Known(known) = &mut of.files {
                Arc::make_mut(&mut known.plan).by_hand.clear();
            }
        });
    }

    fn turn(&self, id: &Id, place: Place, name: &str, on: bool) {
        self.of(id, |of| {
            of.own.off.retain(|(at, off)| *at != place || off != name);
            if !on {
                of.own.off.push((place, name.into()));
            }
        });
    }

    fn turn_mine(&self, id: &Id, at: &At, on: bool) {
        self.of(id, |of| {
            let mut files = Arc::make_mut(&mut of.mine).files.iter_mut();
            if let Some(one) = files.find(|one| one.at == *at) {
                one.on = on;
            }
        });
    }

    fn turn_all(&self, id: &Id, place: Place, on: bool) {
        self.of(id, |of| {
            let mine = Arc::make_mut(&mut of.mine);
            mine.all_off.retain(|one| *one != place);
            if !on {
                mine.all_off.push(place);
            }
        });
    }

    async fn put_mine(
        &self,
        id: &Id,
        place: Place,
        files: Vec<PathBuf>,
    ) -> (Vec<PathBuf>, Option<u64>) {
        let name = |file: &PathBuf| {
            let name = file.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned()
        };
        let names: Vec<String> = files.iter().map(name).collect();
        let said = format!("{} 넣었습니다", with(&names.join(", "), "을", "를"));
        let number = self.change_mine(id, &said, |mine| {
            mine.extend(names.iter().map(|name| Mine {
                at: At::new(place, name),
                place,
                name: name.clone(),
                number: None,
                ..self::mine(name, "", None, true, None)
            }));
        });
        (files, Some(number))
    }

    fn put_found(&self, id: &Id, place: Place, hit: &Found) {
        let said = format!("{} 넣었습니다", with(&hit.title, "을", "를"));
        self.change_mine(id, &said, |mine| {
            mine.push(Mine {
                place,
                ..self::mine(&hit.title, "1.0", Some(&hit.slug), true, None)
            });
        });
    }

    fn take_out_mine(&self, id: &Id, at: &At) {
        let title = {
            let shown = self.shown.borrow();
            let mut files = shown.of.get(id).into_iter().flat_map(|of| &of.mine.files);
            files.find(|one| one.at == *at).map(|one| one.title.clone())
        };
        let said = format!("{} 뺐습니다", with(&title.unwrap_or_default(), "을", "를"));
        self.change_mine(id, &said, |mine| {
            mine.retain(|one| one.at != *at);
        });
    }

    async fn take_back(&self, number: u64) -> bool {
        let before = lock(&self.before).take_if(|(of, ..)| *of == number);
        let Some((_, id, list)) = before else {
            return false;
        };
        self.of(&id, |of| of.mine = list);
        true
    }

    fn set_memory(&self, id: &Id, mb: Option<u32>) {
        self.of(id, |of| of.own.memory_mb = mb);
    }

    fn set_jvm(&self, id: &Id, options: Option<String>) {
        self.of(id, |of| of.own.jvm = options);
    }

    async fn set_folder(&self, id: &Id, folder: PathBuf) -> Moved {
        self.of(id, |of| of.own.folder = Some(folder));
        Moved::LeftSome
    }

    fn open_folder(&self, _: &Id, _: &Path) {}

    async fn see_folder(&self, id: &Id) -> Seen {
        let shown = self.shown.borrow();
        let of = shown.of.get(id);
        let folder = of.map(|of| of.own.folder.clone().unwrap_or(of.folder.clone()));
        let is_there = of.is_some_and(|of| of.there != Some(false));
        Seen {
            folder: folder.unwrap_or_default(),
            chosen: of.is_some_and(|of| of.own.folder.is_some()),
            there: match is_there {
                true => OnDisk::Folder((1, 1, 1)),
                false => OnDisk::Nothing,
            },
        }
    }

    fn look_for_folder(&self, _: &Id) {}

    fn take_out(&self, id: &Id, bin: Option<Seen>) -> bool {
        self.change(|shown| {
            let servers = &mut shown.managers[0].servers;
            servers.retain(|server| server.id != id.server);
        });
        if bin.is_some() {
            self.tell("게임 폴더를 휴지통으로 보냈습니다", false, None);
        }
        true
    }

    fn change_order(&self, change: LayoutChange) {
        self.change(|shown| {
            let mut order = shown.layout();
            order.apply(&change);
            shown.order = order;
        });
    }

    fn put_back(&self, _: &Id) {
        let servers = of_variant(&self.variant).managers[0].servers.clone();
        self.change(|shown| shown.managers[0].servers = servers);
    }

    async fn add_known(&self, invite: Invite) -> Result<bool> {
        let is_there = |shown: &Shown| shown.managers.iter().any(|one| one.host == invite.host);
        Ok(is_there(&self.shown.borrow()))
    }

    async fn add(&self, _: Invite) -> Result<()> {
        self.change(|shown| {
            if shown.managers.is_empty() {
                (shown.managers, shown.of) = (ready().managers, ready().of);
            }
        });
        Ok(())
    }

    async fn log_to_send(&self, id: &Id) -> String {
        self.log(id).await
    }

    async fn log(&self, _: &Id) -> String {
        "20:14:07 Loading 9 mods\n20:14:12 java.lang.NoSuchMethodError: 인벤토리 정리.jar".into()
    }

    fn sign_in(&self) {
        self.change(|shown| shown.login = Login::Asking);
    }

    fn stop_sign_in(&self) {
        self.change(|shown| shown.login = Login::Out(None));
    }

    fn sign_out(&self) {
        self.change(|shown| {
            shown.player = None;
            shown.login = Login::Out(None);
        });
    }

    fn look_for_update(&self) {
        self.change(|shown| shown.update = Update::Looking);
    }

    fn update(&self) {
        self.change(|shown| shown.update = Update::Fetching("0.4.0".into(), part_of_update()));
    }

    fn stop_update(&self) {
        self.change(|shown| shown.update = Update::New("0.4.0".into()));
    }

    fn saw_fetched(&self) {
        self.change(|shown| shown.fetched.clear());
    }

    fn told_tray(&self) {
        self.change(|shown| shown.told_tray = true);
    }
}

impl Finds for Demo {
    fn search(&self, query: Query) -> Fut<mcsm_core::Result<Results>> {
        let text = query.text.to_lowercase();
        let mut hits = found();
        hits.retain(|hit| hit.title.to_lowercase().contains(&text));
        if self.variant == "find-none" {
            hits.clear();
        }
        Box::pin(future::ready(match self.variant.as_str() {
            "find-fail" => Err(CoreError::Offline),
            _ => Ok(Results {
                total: hits.len() as u32,
                hits,
            }),
        }))
    }

    fn picture(&self, _: String) -> Fut<mcsm_core::Result<Vec<u8>>> {
        Box::pin(future::ready(Err(CoreError::Offline)))
    }
}

impl Downloads for Demo {
    fn watch(&self) -> watch::Receiver<Vec<WebFile>> {
        match self.variant.as_str() {
            // The folder cannot be watched.
            "find-missing" => watch::channel(Vec::new()).1,
            _ => self.came.subscribe(),
        }
    }

    fn gone(&self, _: Vec<PathBuf>) -> Fut<Vec<PathBuf>> {
        Box::pin(future::ready(Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::line::line;

    /// So that none is missing in the list the pictures are taken by.
    #[test]
    fn no_two_states_of_a_server_look_the_same() {
        let own_page = |variant: &&&str| {
            let elsewhere = [
                "home",
                "invited",
                "set",
                "set-long",
                "app",
                "quit",
                "0",
                "1",
                "40",
                "long",
                "long-home",
                "set-aside",
                "updated",
                "fetched",
                "relayed",
                "mine",
                "mine-off",
                "mine-only",
                "mine-many",
                "listing",
                "unlisted",
            ];
            let begins = ["find", "app-", "none-", "menu", "delete"];
            !elsewhere.contains(variant) && !begins.iter().any(|one| variant.starts_with(one))
        };
        let mut seen: Vec<(crate::line::Line, &str)> = Vec::new();
        for variant in VARIANTS.iter().filter(own_page) {
            let now = line(&of_variant(variant), &id("lab"));
            if let Some((_, other)) = seen.iter().find(|(one, _)| *one == now) {
                panic!("{variant} looks as {other}");
            }
            seen.push((now, variant));
        }
    }

    #[test]
    fn the_size_that_the_draft_tells_is_the_sum_of_what_is_fetched() {
        let now = line(&of_variant("first"), &id("lab"));
        assert_eq!(now.big, Big::Get { early: false });
        assert!(
            now.aside.starts_with("1개는 서버 주인이 보냄, 모두 "),
            "{}",
            now.aside
        );
    }
}

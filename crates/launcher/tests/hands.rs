//! The parts of the launcher as the work uses them, in a temporary folder and against
//! a manager of the test's own within this PC.

mod common;

use std::os::windows::fs::FileTimesExt;
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use common::*;
use mcsm_core::{
    http::{Fetch as _, Http},
    java::JavaStore,
};
use mcsm_launcher::{
    account::{Account, Ends},
    backend::{Backend, Reach, Real as Managers},
    desk::Moved,
    fit::Had,
    game::Home,
    hands::{Hands, Real, Site, overlap},
    loaders::Web,
    paths::Paths,
    play::Play,
    shown::{Id, Own},
};
use mcsm_link::{File, Invite, Net, NetError, Pack, Place, Port, Proto, Source, State};
use sha2::{Digest, Sha512};
use tokio::{net::TcpListener, time::timeout};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

struct World {
    hands: Real,
    managers: Managers,
    id: Id,
    temp: tempfile::TempDir,
    host: mcsm_link::Host,
}

async fn world() -> World {
    let mut server = card("lab", "모드 실험실", State::On);
    server.ports = vec![Port {
        number: 25565,
        proto: Proto::Tcp,
    }];
    let (door, host, key) = manager(vec![server]).await;
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    let net = Net::Here { host: host.port() };
    let managers = Managers::open(&paths, net).await.unwrap();
    let invite = Invite {
        host: key.id(),
        secret: *door.secret.lock().unwrap(),
    };
    managers.add(invite).await.unwrap();
    let mut list = managers.managers();
    let there = list.wait_for(|list| matches!(list[0].reach, Reach::There { .. }));
    timeout(LONG, there).await.unwrap().unwrap();
    let core = paths.core();
    let web = Web {
        http: Arc::new(Http::new(&core).unwrap()),
        java: Arc::new(JavaStore::new(&core)),
    };
    World {
        hands: Real {
            // Nobody is at that port.
            account: Arc::new(Account::open(&paths.state, Ends::local(1))),
            friends: managers.friends(),
            http: web.http.clone(),
            play: Arc::new(Play::with(&paths, Arc::new(web), Home::default())),
            paths,
            minecraft: None,
        },
        managers,
        id: Id {
            host: key.id(),
            server: "lab".into(),
        },
        temp,
        host,
    }
}

impl World {
    fn site(&self, folder: Option<PathBuf>) -> Site {
        Site {
            id: self.id.clone(),
            own: Own {
                folder,
                ..Own::default()
            },
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_way_is_the_address_if_it_answers_and_else_a_door() {
    let world = world().await;
    let list = world.managers.managers().borrow().clone();
    let mut card = list[0].servers[0].card.clone().unwrap();
    // A port that takes nobody in.
    let nobody = {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        socket.local_addr().unwrap()
    };
    card.address = Some(nobody.to_string());
    let way = world.hands.way(&world.id, &card).await.unwrap();
    assert!(way.address.ip().is_loopback() && way.address != nobody);
    assert!(way.door.is_some() && way.taken.is_none());

    // One that answers as a server does.
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let there = socket.local_addr().unwrap();
    let answers = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt as _;
        let (mut friend, _) = socket.accept().await.unwrap();
        let status = br#"{"players":{"online":3,"max":20}}"#;
        let mut packet = vec![status.len() as u8 + 2, 0, status.len() as u8];
        packet.extend_from_slice(status);
        friend.write_all(&packet).await.unwrap();
        friend
    });
    card.address = Some(there.to_string());
    let way = world.hands.way(&world.id, &card).await.unwrap();
    assert_eq!(way.address, there);
    assert!(way.door.is_none());
    answers.await.unwrap();
    world.managers.close().await;
    in_house(&world.host, 0).await;
    let away = world.hands.way(&world.id, &card).await;
    assert!(matches!(away.map(|_| ()), Err(NetError::Away)));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_empty_folder_can_hold_a_game() {
    let world = world().await;
    let empty = world.temp.path().join("empty");
    fs::create_dir(&empty).unwrap();
    assert_eq!(world.hands.can_hold(&empty).await, Moved::Done);
    assert!(!world.hands.holds_something(&empty).await);
    assert_eq!(fs::read_dir(&empty).unwrap().count(), 0, "nothing is left");
    fs::write(empty.join("world"), "").unwrap();
    assert_eq!(world.hands.can_hold(&empty).await, Moved::No);
    assert!(world.hands.holds_something(&empty).await);
    for none in [world.temp.path().join("none"), "relative".into()] {
        assert_eq!(world.hands.can_hold(&none).await, Moved::No);
    }
    world.managers.close().await;
}

/// The removal of the launcher would take it with what can be fetched again.
#[tokio::test(flavor = "multi_thread")]
async fn a_game_is_not_put_into_the_launchers_own_folder_but_under_games() {
    let world = world().await;
    let paths = Paths::under(world.temp.path());
    let empty = |folder: PathBuf| {
        fs::create_dir_all(&folder).unwrap();
        folder
    };
    for own in [
        empty(paths.cache.join("mine")),
        empty(paths.tmp.join("mine")),
        empty(paths.java.join("mine")),
        empty(paths.minecraft.join("saves")),
        empty(paths.state.join("mine")),
        empty(paths.root.join("MINE")),
        // Also by way of a place outside that leads there.
        {
            let link = world.temp.path().join("linked");
            junction(&link, &paths.cache);
            empty(link.join("by-link"))
        },
    ] {
        assert_eq!(world.hands.can_hold(&own).await, Moved::No, "{own:?}");
    }
    let games = empty(paths.games.join("elsewhere"));
    assert_eq!(world.hands.can_hold(&games).await, Moved::Done);
    let beside = empty(world.temp.path().join("oli-launcher-worlds"));
    assert_eq!(world.hands.can_hold(&beside).await, Moved::Done);
    world.managers.close().await;
}

#[cfg(windows)]
fn junction(link: &std::path::Path, to: &std::path::Path) {
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// Who serves a file is told that the launcher asks, not the manager.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_launcher_fetches_is_asked_for_by_its_own_name() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    let managers = Managers::open(&paths, Net::Here { host: 1 }).await.unwrap();
    let account = Arc::new(Account::open(&paths.state, Ends::local(1)));
    let hands = Real::new(account, managers.friends(), &paths).unwrap();
    let server = MockServer::start().await;
    let answer = ResponseTemplate::new(200);
    Mock::given(method("GET"))
        .respond_with(answer)
        .mount(&server)
        .await;
    hands.http.get(&server.uri()).await.unwrap();
    let asked = server.received_requests().await.unwrap();
    let agent = asked[0].headers.get("user-agent").unwrap();
    let want = concat!("oli-launcher/", env!("CARGO_PKG_VERSION"));
    assert_eq!(agent.to_str().unwrap(), want);
    managers.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_server_has_its_folder_or_that_of_the_friend() {
    let world = world().await;
    let own = world.hands.folder(&world.site(None));
    assert!(own.starts_with(world.temp.path()));
    assert!(own.to_string_lossy().ends_with("-lab"));
    let picked = world.temp.path().join("picked");
    let site = world.site(Some(picked.clone()));
    assert_eq!(world.hands.folder(&site), picked);
    assert!(!world.hands.was_fitted(&site).await);
    assert!(world.hands.running().is_none());
    // The manager has no list for it.
    let pack = world.hands.pack(&world.id).await;
    assert!(matches!(pack.map(|_| ()), Err(NetError::NotThere)));
    assert!(world.hands.kept_pack(&world.id).await.is_none());
    world.managers.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_is_kept_is_only_that_of_its_manager() {
    let world = world().await;
    let pack = Pack {
        list: 7,
        memory_mb: 4096,
        jvm: Vec::new(),
        modpack: None,
        files: Vec::new(),
        left_out: 0,
        left_out_needed: false,
    };
    world.hands.keep_pack(&world.id, &pack);
    assert_eq!(world.hands.kept_pack(&world.id).await, Some(pack));
    // Its number begins alike, and so its file has the same name.
    let mut other = world.id.clone();
    other.host[31] ^= 1;
    assert!(world.hands.kept_pack(&other).await.is_none());
    world.managers.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_kept_list_names_stays_in_the_store() {
    let world = world().await;
    let store = world.temp.path().join("oli-launcher/cache/files");
    fs::create_dir_all(&store).unwrap();
    let old = |bytes: &[u8]| {
        let sha512: [u8; 64] = Sha512::digest(bytes).into();
        let name: String = sha512.iter().map(|byte| format!("{byte:02x}")).collect();
        let file = store.join(name);
        fs::write(&file, bytes).unwrap();
        let then = SystemTime::now() - Duration::from_secs(100 * 24 * 60 * 60);
        let times = fs::FileTimes::new().set_modified(then).set_created(then);
        let open = fs::OpenOptions::new().write(true).open(&file).unwrap();
        open.set_times(times).unwrap();
        (sha512, file)
    };
    let ((named, listed), (_, other)) = (old(b"mod a"), old(b"nobody's"));
    let pack = Pack {
        list: 7,
        memory_mb: 4096,
        jvm: Vec::new(),
        modpack: None,
        files: vec![File {
            place: Place::Mod,
            name: "a.jar".to_string(),
            title: "a".to_string(),
            number: None,
            size: 5,
            sha512: named,
            must: true,
            from: Source::Host,
        }],
        left_out: 0,
        left_out_needed: false,
    };
    world.hands.keep_pack(&world.id, &pack);
    let had = Had {
        kept: vec![(world.id.host, world.id.server.clone())],
        folders: Vec::new(),
    };

    world.hands.tidy(had, Box::new(|| false)).await;

    assert!(listed.exists());
    assert!(!other.exists());
    world.managers.close().await;
}

#[test]
fn a_folder_is_the_same_however_it_is_written() {
    let temp = tempfile::tempdir().unwrap();
    let games = temp.path().join("games");
    fs::create_dir_all(games.join("lab")).unwrap();
    let lab = games.join("lab");
    for one in [
        games.join("LAB"),
        games.join("lab").join("mods"),
        games.join("none").join("..").join("lab"),
        // Its game would come into it.
        games.clone(),
    ] {
        assert!(overlap(&one, &lab) && overlap(&lab, &one), "{one:?}");
    }
    // One that is not made yet.
    assert!(overlap(&games, &games.join("oak")));
    assert!(!overlap(&lab, &games.join("oak")));
    assert!(!overlap(&lab, &games.join("lab2")));
}

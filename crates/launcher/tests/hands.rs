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
    content::modrinth::Modrinth,
    http::{Fetch as _, Http},
    java::JavaStore,
};
use mcsm_launcher::{
    account::{Account, Ends},
    backend::{Backend, Reach, Real as Managers},
    desk::Moved,
    fit::{Had, Job},
    game::Home,
    hands::{Hands, Real, Site, minecraft_in, overlap},
    loaders::Web,
    paths::Paths,
    play::Play,
    shown::{Id, Own},
};
use mcsm_link::{
    File, Host, Invite, Key, Linked, Net, NetError, Pack, Place, Port, Proto, ServerCard, Source,
    State,
};
use sha2::{Digest, Sha512};
use tokio::{net::TcpListener, time::timeout};
use tokio_util::sync::CancellationToken;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

struct World {
    key: Key,
    hands: Real,
    managers: Managers,
    id: Id,
    temp: tempfile::TempDir,
    host: mcsm_link::Host,
    door: Arc<Manage>,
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
    let http = Arc::new(Http::new(&core).unwrap());
    let web = Web::new(http.clone(), Arc::new(JavaStore::new(&core)));
    World {
        hands: Real {
            // Nobody is at that port.
            account: Arc::new(Account::open(&paths.state, Ends::local(1))),
            friends: managers.friends(),
            http: http.clone(),
            modrinth: Arc::new(Modrinth::at(http.clone(), "http://127.0.0.1:1".into())),
            icons: Arc::default(),
            play: Arc::new(Play::with(&paths, Arc::new(web), Home::default())),
            paths,
            minecraft: None,
            language: None,
        },
        managers,
        id: Id {
            host: key.id(),
            server: "lab".into(),
        },
        temp,
        host,
        door,
        key,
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
            others: Vec::new(),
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
    let way = world
        .hands
        .way(&world.id, &card, false)
        .await
        .unwrap()
        .unwrap();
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
    let way = world
        .hands
        .way(&world.id, &card, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(way.address, there);
    assert!(way.door.is_none());
    answers.await.unwrap();
    world.managers.close().await;
    in_house(&world.host, 0).await;
    let away = world.hands.way(&world.id, &card, false).await;
    assert!(matches!(away.map(|_| ()), Err(NetError::Away)));
}

/// Answers each who comes as a server does, and holds the line.
async fn answers() -> std::net::SocketAddr {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let there = socket.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt as _;
        let status = br#"{"players":{"online":3,"max":20}}"#;
        let mut packet = vec![status.len() as u8 + 2, 0, status.len() as u8];
        packet.extend_from_slice(status);
        let mut held = Vec::new();
        while let Ok((mut friend, _)) = socket.accept().await {
            friend.write_all(&packet).await.ok();
            held.push(friend);
        }
    });
    there
}

/// A server that answers can be somebody else's: the manager says whether anybody came.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_where_nobody_comes_to_the_server_is_not_gone_to() {
    let world = world().await;
    let there = answers().await;
    let list = world.managers.managers().borrow().clone();
    let card = list[0].servers[0].card.clone().unwrap();
    let by_hand = ServerCard {
        address: Some(there.to_string()),
        ..card.clone()
    };
    let by_itself = ServerCard {
        forward: Some(there.to_string()),
        ..card.clone()
    };
    let far = |last| std::net::SocketAddr::from(([203, 0, 113, last], 50000));
    let direct = async |card: &ServerCard| {
        let now = card.clone();
        world.door.told.send_modify(|told| told.servers[0] = now);
        let way = world
            .hands
            .way(&world.id, card, false)
            .await
            .unwrap()
            .unwrap();
        way.door.is_none().then_some(way.address)
    };
    // A manager of before says nothing of it: the address holds as it did, and what the
    // manager has found by itself it does not even tell.
    assert_eq!(direct(&by_hand).await, Some(there));
    assert_eq!(direct(&by_itself).await, None);

    let mut told = world.managers.managers();
    told.mark_unchanged();
    world.door.told.send_modify(|told| told.sees = true);
    let friend = world.hands.friends.of(&world.id.host).unwrap();
    let mut servers = friend.servers();
    let sees = servers.wait_for(|told| told.as_ref().is_some_and(|told| told.sees));
    timeout(LONG, sees).await.unwrap().unwrap();

    let came = |looks: Vec<Vec<std::net::SocketAddr>>| *world.door.came.lock().unwrap() = looks;
    for card in [&by_hand, &by_itself] {
        // One who was there before is nobody new.
        came(vec![vec![far(1)], vec![far(1)], vec![far(1)]]);
        assert_eq!(direct(card).await, None);
        came(vec![vec![far(1)], vec![far(1)], vec![far(1), far(2)]]);
        assert_eq!(direct(card).await, Some(there));
        // Windows does not tell: as it ever was.
        came(Vec::new());
        assert_eq!(direct(card).await, Some(there));
    }

    // Voice would not go along to what nobody but the manager has looked at.
    let voice = Port {
        number: 24454,
        proto: Proto::Udp,
    };
    for (card, goes) in [(by_hand, Some(there)), (by_itself, None)] {
        let mut card = card;
        card.ports.push(voice);
        assert_eq!(direct(&card).await, goes);
    }
    world.managers.close().await;
}

/// Who is connected to a server.
type Connected = Arc<std::sync::Mutex<Vec<std::net::SocketAddr>>>;

/// A name that leads to two servers. The first answers after so long, or hangs up.
async fn two_of_a_name(
    first_after: Option<Duration>,
) -> (String, Vec<(std::net::SocketAddr, Connected)>) {
    use tokio::io::AsyncWriteExt as _;
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let name = format!("localhost:{}", first.local_addr().unwrap().port());
    let other = TcpListener::bind(("::1", first.local_addr().unwrap().port()));
    let sockets = [first, other.await.unwrap()];
    let all: Vec<_> = tokio::net::lookup_host(&name).await.unwrap().collect();
    assert_eq!(all.len(), 2, "{all:?}");
    let mut two = Vec::new();
    for socket in sockets {
        let at = socket.local_addr().unwrap();
        let wait = match all[0] == at {
            true => first_after,
            false => Some(Duration::ZERO),
        };
        let connected = Connected::default();
        two.push((at, connected.clone()));
        tokio::spawn(async move {
            let status = br#"{"players":{"online":3,"max":20}}"#;
            let mut packet = vec![status.len() as u8 + 2, 0, status.len() as u8];
            packet.extend_from_slice(status);
            let mut held = Vec::new();
            while let Ok((mut friend, from)) = socket.accept().await {
                connected.lock().unwrap().push(from);
                let Some(wait) = wait else {
                    continue;
                };
                tokio::time::sleep(wait).await;
                friend.write_all(&packet).await.ok();
                held.push(friend);
            }
        });
    }
    two.sort_by_key(|(at, _)| *at != all[0]);
    (name, two)
}

/// The first in the order of the name that answers is the one that is looked at and gone to,
/// however much sooner another one answers, and where that is denied no other is.
#[tokio::test(flavor = "multi_thread")]
async fn of_two_addresses_of_a_name_the_game_goes_to_the_first_that_answers() {
    let world = world().await;
    world.door.told.send_modify(|told| told.sees = true);
    let friend = world.hands.friends.of(&world.id.host).unwrap();
    let mut servers = friend.servers();
    let sees = servers.wait_for(|told| told.as_ref().is_some_and(|told| told.sees));
    timeout(LONG, sees).await.unwrap().unwrap();
    let list = world.managers.managers().borrow().clone();
    let mut card = list[0].servers[0].card.clone().unwrap();
    let slow = Some(Duration::from_millis(1000));
    // How the first answers, which of them is the server, and which is gone to.
    for (first_after, is_it, goes) in [
        (slow, 0, Some(0)),
        (slow, 1, None),
        (None, 1, Some(1)),
        (None, 0, None),
    ] {
        let (name, two) = two_of_a_name(first_after).await;
        card.address = Some(name);
        world
            .door
            .told
            .send_modify(|told| told.servers[0] = card.clone());
        *world.door.connected.lock().unwrap() = Some(two[is_it].1.clone());
        let way = world
            .hands
            .way(&world.id, &card, false)
            .await
            .unwrap()
            .unwrap();
        let direct = way.door.is_none().then_some(way.address);
        assert_eq!(direct, goes.map(|one: usize| two[one].0), "{first_after:?}");
    }
    // The manager tells friends of another way by now.
    let (name, two) = two_of_a_name(None).await;
    *world.door.connected.lock().unwrap() = Some(two[1].1.clone());
    card.address = Some(name);
    let way = world.hands.way(&world.id, &card, false).await.unwrap();
    assert!(way.is_none());
    // And by the link it is not even asked.
    let (name, two) = two_of_a_name(slow).await;
    card.address = Some(name);
    let way = world
        .hands
        .way(&world.id, &card, true)
        .await
        .unwrap()
        .unwrap();
    assert!(way.door.is_some());
    assert!(two.iter().all(|(_, one)| one.lock().unwrap().is_empty()));
    world.managers.close().await;
}

/// The net was gone for a moment as the game was to begin.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_is_back_when_the_address_fails_is_gone_by() {
    let world = world().await;
    let list = world.managers.managers().borrow().clone();
    let mut card = list[0].servers[0].card.clone().unwrap();
    // It takes who comes, and never answers.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    card.address = Some(silent.local_addr().unwrap().to_string());
    let port = world.host.port();
    world.host.close().await;
    let friend = world.hands.friends.of(&world.id.host).unwrap();
    let mut state = friend.state();
    let away = state.wait_for(|state| *state == Linked::Away);
    timeout(LONG, away).await.unwrap().unwrap();
    let comes_back = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let net = Net::Here { host: port };
        let host = Host::open(world.key.clone(), world.door.clone(), net).await;
        friend.hurry();
        host.unwrap()
    };
    let (way, _host) = tokio::join!(world.hands.way(&world.id, &card, false), comes_back);
    assert!(way.unwrap().unwrap().door.is_some());
    world.managers.close().await;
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

/// Who chose another drive as the usual one is full must not be told that there is no room.
#[tokio::test(flavor = "multi_thread")]
async fn the_room_is_that_of_the_drive_the_files_go_to() {
    let mut world = world().await;
    // A drive that is not there stands for the full one.
    let none = ('D'..='Z').find(|letter| !std::path::Path::new(&format!(r"{letter}:\")).exists());
    let local = PathBuf::from(format!(r"{}:\local", none.unwrap()));
    world.hands.paths = Paths::placed(&local, Some(&world.temp.path().join("one")));
    assert!(world.hands.free().await.is_some());
    world.managers.close().await;
}

/// So it is in the one folder of the setup, wherever that is.
#[tokio::test(flavor = "multi_thread")]
async fn nor_into_the_one_folder_of_the_setup_but_under_games() {
    let mut world = world().await;
    let one = world.temp.path().join("one");
    let paths = Paths::placed(world.temp.path(), Some(&one));
    paths.make().unwrap();
    world.hands.paths = paths.clone();
    let empty = |folder: PathBuf| {
        fs::create_dir_all(&folder).unwrap();
        folder
    };
    for own in [
        empty(paths.cache.join("mine")),
        empty(paths.minecraft.join("saves")),
        empty(one.join("app")),
        empty(one.join("MINE")),
        empty(paths.state.join("mine")),
        empty(paths.root.join("mine")),
    ] {
        assert_eq!(world.hands.can_hold(&own).await, Moved::No, "{own:?}");
    }
    let games = empty(paths.games.join("elsewhere"));
    assert_eq!(world.hands.can_hold(&games).await, Moved::Done);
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
    let mut hands = Real::new(account, managers.friends(), &paths).unwrap();
    let server = MockServer::start().await;
    let answer = ResponseTemplate::new(200);
    Mock::given(method("GET"))
        .respond_with(answer)
        .mount(&server)
        .await;
    hands.http.get(&server.uri()).await.unwrap();
    // So are Modrinth and its pictures.
    hands.modrinth = Arc::new(Modrinth::at(hands.http.clone(), server.uri()));
    let some = mcsm_core::content::Sha512([1; 64]);
    assert!(hands.modrinth.by_hashes(&[some]).await.is_err());
    let picture = format!("{}/icon.png", server.uri());
    assert!(hands.picture(&picture).await.is_err(), "it is none");
    let asked = server.received_requests().await.unwrap();
    assert_eq!(asked.len(), 3);
    let want = concat!("oli-launcher/", env!("CARGO_PKG_VERSION"));
    for one in &asked {
        let agent = one.headers.get("user-agent").unwrap();
        assert_eq!(agent.to_str().unwrap(), want, "{}", one.url.path());
    }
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
        needed_out: 0,
        unread_out: 0,
    };
    world.hands.keep_pack(&world.id, &pack);
    assert_eq!(world.hands.kept_pack(&world.id).await, Some(pack.clone()));
    // The same again is not written once more, and another is.
    let kept = fs::read_dir(world.temp.path().join("oli-launcher/state/lists")).unwrap();
    let file = kept.map(|one| one.unwrap().path()).next().unwrap();
    let then = SystemTime::now() - Duration::from_secs(100);
    let open = fs::OpenOptions::new().write(true).open(&file).unwrap();
    open.set_modified(then).unwrap();
    drop(open);
    let written = || fs::metadata(&file).unwrap().modified().unwrap();
    let before = written();
    world.hands.keep_pack(&world.id, &pack);
    assert_eq!(written(), before);
    let next = Pack { list: 8, ..pack };
    world.hands.keep_pack(&world.id, &next);
    assert_eq!(world.hands.kept_pack(&world.id).await, Some(next.clone()));
    // One that another version has read, or one of before that did not say so, is asked
    // for again: it may have passed over what this one knows.
    let bytes = fs::read(&file).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let [whose, version, list] = text.splitn(3, '\n').collect::<Vec<_>>()[..] else {
        panic!("{text}");
    };
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    let anew = Pack { list: 0, ..next };
    for other in [
        format!("{whose}\n{list}"),
        format!("{whose}\n0.9.0\n{list}"),
    ] {
        fs::write(&file, other).unwrap();
        assert_eq!(world.hands.kept_pack(&world.id).await, Some(anew.clone()));
    }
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
        needed_out: 0,
        unread_out: 0,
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

/// Modrinth and the manager of a test's own: a mod is fetched, put in and known again.
#[tokio::test]
async fn what_was_found_is_fetched_and_put_into_the_folder_of_its_server() {
    use mcsm_core::content::Sha512;
    use mcsm_launcher::{
        hands::{Got, Wanted},
        own::Change,
    };
    use sha2::Digest as _;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    let mut world = world().await;
    let server = MockServer::start().await;
    let http = world.hands.http.clone();
    world.hands.modrinth = Arc::new(Modrinth::at(http, format!("{}/v2", server.uri())));
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("fabric.mod.json", options).unwrap();
    let says = br#"{"schemaVersion":1,"id":"map","version":"1"}"#;
    std::io::Write::write_all(&mut zip, says).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let hash = Sha512(sha2::Sha512::digest(&bytes).into());
    let version = serde_json::json!([{
        "game_versions": ["1.21.1"], "loaders": ["fabric"], "environment": "client_only",
        "id": "vmap0001", "project_id": "map00000", "name": "1", "version_number": "1.0",
        "date_published": "2026-01-01T00:00:00Z", "downloads": 1, "version_type": "release",
        "status": "listed", "dependencies": [],
        "files": [{
            "hashes": { "sha512": hash.hex(), "sha1": "" },
            "url": format!("{}/map.jar", server.uri()), "filename": "map.jar",
            "primary": true, "size": bytes.len(), "file_type": null
        }]
    }]);
    for (at, answer) in [
        (
            "/v2/project/map00000/version",
            ResponseTemplate::new(200).set_body_json(version),
        ),
        (
            "/map.jar",
            ResponseTemplate::new(200).set_body_bytes(bytes.clone()),
        ),
    ] {
        let mock = Mock::given(method("GET")).and(path(at));
        mock.respond_with(answer).mount(&server).await;
    }
    let wanted = Wanted {
        project: "map00000".into(),
        slug: "the-map".into(),
        title: "The Map".into(),
    };
    let base = ("1.21.1".to_string(), None);
    let none = std::collections::HashMap::new();
    let got = world.hands.fetch(&base, Place::Mod, &wanted, &none).await;
    let Ok(Got::Files(files, folder)) = got else {
        panic!("it is not fetched");
    };
    let site = world.site(None);
    let put = Change::Put(Place::Mod, files);
    let done = world
        .hands
        .mine(&site, Some(base), None, put, &CancellationToken::new())
        .await;
    let done = done.unwrap();
    assert_eq!(done.said().unwrap(), "The Map를 넣었습니다");
    let there = world.hands.folder(&site).join("mods/map.jar");
    assert_eq!(fs::read(there).unwrap(), bytes);
    let project = done.list.files[0].project.as_ref().unwrap();
    assert_eq!((&*project.id, &*project.slug), ("map00000", "the-map"));
    drop(folder);
    let left = fs::read_dir(&world.hands.paths.tmp).unwrap().count();
    assert_eq!(left, 0, "nothing stays of the download");
}

/// Has `link` lead to the folder `to`, as the friend does it in Windows.
#[tokio::test(flavor = "multi_thread")]
async fn no_folder_that_ends_in_minecraft_or_in_another_servers_is_used() {
    use mcsm_launcher::{Error, own::Change};
    let mut world = world().await;
    let at = |name: &str| world.temp.path().join(name);
    let (minecraft, others, elsewhere) = (at("minecraft"), at("others"), at("elsewhere"));
    for folder in [&minecraft, &others, &elsewhere] {
        fs::create_dir_all(folder.join("empty/mods")).unwrap();
        fs::write(folder.join("empty/mods/a.jar"), "theirs").unwrap();
        fs::create_dir(folder.join("free")).unwrap();
    }
    world.hands.minecraft = Some(minecraft.clone());
    let links = world.temp.path().join("links");
    fs::create_dir(&links).unwrap();
    let mut results = Vec::new();
    for (name, to) in [("m", &minecraft), ("o", &others), ("e", &elsewhere)] {
        let link = links.join(name);
        junction(&link, to);
        let mut site = world.site(Some(link.join("empty")));
        site.others = vec![others.clone(), PathBuf::new()];
        let looked = world
            .hands
            .mine(&site, None, None, Change::Look, &CancellationToken::new())
            .await;
        results.push(match looked {
            Ok(done) => done.list.files.len(),
            Err(Error::FolderTaken) => 0,
            Err(error) => panic!("{error}"),
        });
    }
    // A link of the friend's to a place of their own is theirs to make.
    assert_eq!(results, [0, 0, 1]);
    // Nor is it chosen. What is another server's is asked before, see `overlap`.
    let free = |name: &str| links.join(name).join("free");
    assert_eq!(world.hands.can_hold(&free("m")).await, Moved::Closed);
    assert!(overlap(&free("o"), &others));
    assert_eq!(world.hands.can_hold(&free("e")).await, Moved::Done);
    world.managers.close().await;
}

/// What is no mod is not asked about, and what is put in is what was looked at.
#[tokio::test]
async fn a_file_is_looked_at_before_anyone_is_asked_about_it() {
    use mcsm_launcher::own::{Change, New};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
    let mut world = world().await;
    let server = MockServer::start().await;
    let http = world.hands.http.clone();
    world.hands.modrinth = Arc::new(Modrinth::at(http, format!("{}/v2", server.uri())));
    let from = world.temp.path().join("from");
    fs::create_dir(&from).unwrap();
    // As the answer is waited for the file becomes another.
    let other = from.join("map.jar");
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            fs::write(&other, "another").unwrap();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({}))
        })
        .mount(&server)
        .await;
    let new = |name: &str, bytes: &[u8]| {
        fs::write(from.join(name), bytes).unwrap();
        New {
            file: from.join(name),
            name: name.into(),
            known: None,
            along: false,
        }
    };
    let site = world.site(None);
    let base = Some(("1.21.1".to_string(), None));
    let none = Change::Put(
        Place::Mod,
        vec![new("bill.jar", b"private"), new("a.txt", b"x")],
    );
    let done = world
        .hands
        .mine(&site, base.clone(), None, none, &CancellationToken::new())
        .await;
    assert_eq!(done.unwrap().refused.len(), 2);
    assert!(server.received_requests().await.unwrap().is_empty());

    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("fabric.mod.json", options).unwrap();
    let says = br#"{"schemaVersion":1,"id":"map","version":"1"}"#;
    std::io::Write::write_all(&mut zip, says).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let put = Change::Put(Place::Mod, vec![new("map.jar", &bytes)]);
    let done = world
        .hands
        .mine(&site, base, None, put, &CancellationToken::new())
        .await
        .unwrap();
    assert!(done.refused.is_empty(), "{:?}", done.refused);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let there = world.hands.folder(&site).join("mods/map.jar");
    assert_eq!(fs::read(there).unwrap(), bytes);
    assert_eq!(fs::read_dir(&world.hands.paths.tmp).unwrap().count(), 0);
}

/// While files are fitted, or a game is about to start, nothing comes into the folder.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_put_in_waits_for_the_turn_of_the_folder() {
    let never = CancellationToken::new();
    use mcsm_launcher::{
        fit,
        own::{Change, New},
    };
    let world = world().await;
    let site = world.site(None);
    let folder = world.hands.folder(&site);
    let file = world.temp.path().join("odd.jar");
    let mut zip = zip::ZipWriter::new(fs::File::create(&file).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("a.class", options).unwrap();
    zip.finish().unwrap();
    let new = New {
        file,
        name: "odd.jar".into(),
        known: None,
        along: false,
    };
    let turn = fit::turn(&folder).await;
    let put = world.hands.mine(
        &site,
        None,
        None,
        Change::Put(Place::Mod, vec![new]),
        &never,
    );
    tokio::pin!(put);
    let waits = timeout(std::time::Duration::from_secs(2), &mut put).await;
    assert!(waits.is_err() && !folder.join("mods").exists());
    drop(turn);
    let done = put.await.unwrap();
    assert!(folder.join("mods/odd.jar").exists());
    let back = world
        .hands
        .mine(&site, None, None, Change::Back(done.undo.unwrap()), &never);
    let turn = fit::turn(&folder).await;
    tokio::pin!(back);
    let waits = timeout(std::time::Duration::from_secs(1), &mut back).await;
    assert!(waits.is_err() && folder.join("mods/odd.jar").exists());
    drop(turn);
    world.managers.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn minecraft_is_known_before_it_is_there() {
    let mut world = world().await;
    let settings = world.temp.path().join("settings");
    fs::create_dir(&settings).unwrap();
    world.hands.minecraft = minecraft_in(Some(settings.clone()));
    // The official launcher comes after this one has begun.
    let folder = settings.join(".minecraft").join("empty");
    fs::create_dir_all(&folder).unwrap();
    assert_eq!(world.hands.can_hold(&folder).await, Moved::Closed);
    assert_eq!(minecraft_in(Some("relative".into())), None);
    world.managers.close().await;
}

/// Who waits for the turn of a folder looks at it again once it is theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_became_minecraft_while_the_turn_was_waited_for_is_left_alone() {
    use mcsm_launcher::{Error, fit, own::Change};
    let mut world = world().await;
    let minecraft = world.temp.path().join("minecraft");
    fs::create_dir_all(minecraft.join("game/mods")).unwrap();
    fs::write(minecraft.join("game/mods/a.jar"), "theirs").unwrap();
    world.hands.minecraft = Some(minecraft.clone());
    let above = world.temp.path().join("above");
    fs::create_dir(&above).unwrap();
    let site = world.site(Some(above.join("game")));
    let pack = Pack {
        list: 1,
        memory_mb: 4096,
        jvm: Vec::new(),
        modpack: None,
        files: Vec::new(),
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    };
    let turn = fit::turn(&above.join("game")).await;
    let never = CancellationToken::new();
    let all = async {
        tokio::join!(
            world.hands.mine(&site, None, None, Change::Follow, &never),
            world.hands.plan(&site, &pack, &never),
            world.hands.to_bin(&site, (0, 0, 0), Box::new(|| true)),
        )
    };
    tokio::pin!(all);
    let waits = timeout(std::time::Duration::from_secs(1), &mut all).await;
    assert!(waits.is_err());
    fs::remove_dir(&above).unwrap();
    junction(&above, &minecraft);
    drop(turn);
    let (mine, plan, to_bin) = all.await;
    assert!(minecraft.join("game/mods/a.jar").exists());
    assert!(matches!(mine.map(drop), Err(Error::FolderTaken)));
    assert!(matches!(plan.map(drop), Err(Error::FolderTaken)));
    assert!(matches!(to_bin, Err(Error::FolderTaken)));
    world.managers.close().await;
}

/// The settings of a game are no more written through a link than its files are.
#[tokio::test(flavor = "multi_thread")]
async fn no_settings_are_written_into_a_folder_that_is_anothers() {
    let mut world = world().await;
    let minecraft = world.temp.path().join("minecraft");
    let options = minecraft.join("game/options.txt");
    fs::create_dir_all(minecraft.join("game/resourcepacks")).unwrap();
    fs::write(&options, "version:3955\nresourcePacks:[]\n").unwrap();
    fs::write(minecraft.join("game/resourcepacks/a.zip"), "look").unwrap();
    world.hands.minecraft = Some(minecraft.clone());
    let link = world.temp.path().join("link");
    junction(&link, &minecraft);
    let site = world.site(Some(link.join("game")));
    let pack = Pack {
        list: 1,
        memory_mb: 4096,
        jvm: Vec::new(),
        modpack: None,
        files: vec![File {
            place: Place::ResourcePack,
            name: "a.zip".to_string(),
            title: "a".to_string(),
            number: None,
            size: 4,
            sha512: Sha512::digest("look").into(),
            must: true,
            from: Source::Host,
        }],
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    };
    let turn = mcsm_launcher::fit::turn(&link.join("game")).await;
    let server = card("lab", "lab", State::On);
    world.hands.before_start(&site, &server, &pack, &turn).await;
    let text = fs::read_to_string(&options).unwrap();
    assert_eq!(text, "version:3955\nresourcePacks:[]\n");
    world.managers.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_game_reads_of_the_friends_options_what_its_manager_says_it_can() {
    let mut world = world().await;
    let theirs = world.temp.path().join(".minecraft");
    fs::create_dir_all(&theirs).unwrap();
    // The one of numbers is of a version that this server's does not read.
    let options = "version:1343\nlang:ko_kr\nkey_key.jump:45\n";
    fs::write(theirs.join("options.txt"), options).unwrap();
    world.hands.minecraft = Some(theirs);
    let pack = Pack {
        list: 1,
        memory_mb: 4096,
        jvm: Vec::new(),
        modpack: None,
        files: Vec::new(),
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    };
    let site = world.site(None);
    let job = Job {
        on: Arc::new(|_, _| {}),
        cancel: CancellationToken::new(),
    };
    let plan = world.hands.plan(&site, &pack, &job.cancel).await.unwrap();
    world.hands.fit(&site, &pack, plan, &job).await.unwrap();
    let made = fs::read_to_string(world.hands.folder(&site).join("options.txt")).unwrap();
    assert!(made.contains("lang:ko_kr"), "{made}");
    assert!(!made.contains("key_key"), "{made}");
    world.managers.close().await;
}

//! How much a server sends and receives. In place of Java runs
//! `examples/fake_server.rs`, and the tests send what the agent would. The ignored
//! ones run a small server with a real Java.

mod net {
    pub mod real;
    pub mod world;
}

use std::collections::BTreeSet;
use std::io::Read;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mcsm_core::metrics::Net;
use mcsm_core::model::JavaChoice;
use mcsm_core::net_agent::{AgentReport, NetAgent, NetState, NoNet, parse_packet};
use mcsm_core::paths::Paths;
use mcsm_core::run::RunState;
use net::world::{PATIENCE, World, config, java_exe};

const JAR: &[u8] = include_bytes!("../assets/net-agent.jar");

#[test]
fn packets_need_the_token() {
    assert_eq!(
        parse_packet("t0k", b"t0k 1500 320"),
        Some(AgentReport::Total {
            total: Net {
                up: 1500,
                down: 320
            },
            gaps: 0
        })
    );
    let partial = parse_packet("t0k", b"t0k 1500 320 partial 2");
    assert!(matches!(partial, Some(AgentReport::Total { gaps: 2, .. })));
    assert_eq!(parse_packet("t0k", b"other 1500 320"), None);
    assert_eq!(parse_packet("t0k", b"t0k -1 x"), None);
    for (word, why) in [
        ("java", NoNet::Java),
        ("options", NoNet::Options),
        ("failed", NoNet::Failed),
    ] {
        assert_eq!(
            parse_packet("t0k", format!("t0k unsupported {word}").as_bytes()),
            Some(AgentReport::Unsupported(why))
        );
    }
}

#[test]
fn packets_are_exact() {
    let token = "a".repeat(32);
    let most = format!("{token} {0} {0} partial {0}", u64::MAX);
    assert!(parse_packet(&token, most.as_bytes()).is_some());
    for bad in [
        "",
        "t0k",
        "t0k ",
        "t0k 1",
        "t0k 1 ",
        "t0k 1 2 ",
        "t0k 1 2 3",
        "t0k 1 2 partial",
        "t0k 1 2 partial ",
        "t0k 1 2 partial 0",
        "t0k 1 2 partial x",
        "t0k 1 2 partial 1 ",
        "t0k 1 2 partial 1 partial 1",
        "t0k 1 partial 1",
        "t0k unsupported failed partial 1",
        "t0k 1 2\n",
        "t0k  1 2",
        "t0k +1 2",
        "t0k 1 18446744073709551616",
        "t0k unsupported",
        "t0k unsupported ",
        "t0k unsupported 1",
        "t0k unsupported Java",
        "t0k1 2",
        "T0K 1 2",
    ] {
        assert_eq!(parse_packet("t0k", bad.as_bytes()), None, "{bad:?}");
    }
    let long = format!("t0k {}1 2", "0".repeat(100));
    assert_eq!(parse_packet("t0k", long.as_bytes()), None);
    assert_eq!(parse_packet("t0k", b"t0k \xff 2"), None);
}

/// The option for a server where the app makes them.
fn option(agent: &NetAgent, paths: &Paths) -> Option<String> {
    agent.jvm_arg(paths, &paths.servers.join("a"), None)
}

/// The port and the token in an `-javaagent` option.
fn told(option: &str) -> (u16, String) {
    let (jar, argument) = option.split_once(".jar=").unwrap();
    assert!(jar.starts_with("-javaagent:"), "{option}");
    let mut parts = argument.split(',');
    let port = parts.next().unwrap().parse().unwrap();
    (port, parts.next().unwrap().to_string())
}

fn send(port: u16, text: &str) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .send_to(text.as_bytes(), ("127.0.0.1", port))
        .unwrap();
}

async fn measured(agent: &NetAgent, done: impl FnMut(&NetState) -> bool) -> NetState {
    let mut state = agent.state();
    let waited = tokio::time::timeout(PATIENCE, state.wait_for(done)).await;
    *waited.unwrap().unwrap()
}

fn paths(root: &Path) -> Paths {
    Paths::with_roots(&root.join("home"), &root.join("local"))
}

#[tokio::test]
async fn an_agent_is_heard_with_its_token_only() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let [one, other] = [(); 2].map(|()| NetAgent::listen().unwrap());
    let [(port, token), (other_port, other_token)] =
        [&one, &other].map(|agent| told(&option(agent, &paths).unwrap()));
    assert_ne!(port, other_port);
    assert_ne!(token, other_token);
    assert_eq!(token.len(), 32);
    assert_eq!(*one.state().borrow(), NetState::Waiting);

    send(port, &format!("{other_token} 9 9"));
    send(port, &"x".repeat(5000));
    send(port, "");
    send(port, &format!("{token} 100 50"));
    let first = measured(&one, |state| *state != NetState::Waiting).await;
    let total = Net { up: 100, down: 50 };
    let whole = NetState::Measuring {
        rate: Some(Net::default()),
        total,
        complete: true,
    };
    assert_eq!(first, whole);

    // Lower than before in one of the two, which no agent says.
    send(port, &format!("{token} 99 1000"));
    send(port, &format!("{token} 1000 49"));
    send(port, &format!("{token} 101 50"));
    let next = measured(&one, |state| *state != first).await;
    assert!(
        matches!(next, NetState::Measuring { total, .. } if total == Net { up: 101, down: 50 }),
        "{next:?}"
    );
    // From then on something is missing.
    send(port, &format!("{token} 102 50 partial 1"));
    let last = measured(&one, |state| *state != next).await;
    let total = Net { up: 102, down: 50 };
    let partial = NetState::Measuring {
        rate: None,
        total,
        complete: false,
    };
    assert_eq!(last, partial);
    // One that gives up and goes on.
    send(port, &format!("{token} unsupported failed"));
    measured(&one, |state| *state == NetState::Unsupported(NoNet::Failed)).await;
    send(port, &format!("{token} 103 50 partial 2"));
    measured(&one, |state| matches!(state, NetState::Measuring { .. })).await;
    assert_eq!(*other.state().borrow(), NetState::Waiting);

    send(other_port, &format!("{other_token} unsupported java"));
    measured(&other, |state| *state == NetState::Unsupported(NoNet::Java)).await;
}

#[tokio::test]
async fn letting_go_of_an_agent_frees_its_port() {
    let dir = tempfile::tempdir().unwrap();
    let agent = NetAgent::listen().unwrap();
    let (port, _) = told(&option(&agent, &paths(dir.path())).unwrap());
    assert!(UdpSocket::bind(("127.0.0.1", port)).is_err());
    let mut state = agent.state();
    drop(agent);
    // The thread that listens has the other end of this.
    let gone = async { while state.changed().await.is_ok() {} };
    tokio::time::timeout(PATIENCE, gone).await.unwrap();
    let start = Instant::now();
    while UdpSocket::bind(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[test]
fn the_jar_is_written_anew_when_it_differs() {
    let dir = tempfile::tempdir().unwrap();
    // As it can be on a Korean PC.
    let paths = paths(&dir.path().join("홍 길동"));
    let jar = || -> std::path::PathBuf {
        let option = option(&NetAgent::listen().unwrap(), &paths);
        // Only where Java 8 can read it.
        let Some(option) = option else {
            return std::path::PathBuf::new();
        };
        let (jar, _) = option.split_once("=").unwrap();
        jar.strip_prefix("-javaagent:").unwrap().into()
    };
    let file = jar();
    if file.as_os_str().is_empty() {
        eprintln!("this Windows has no Korean code page");
        return;
    }
    let name = file.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("net-agent-") && name.ends_with(".jar"));
    assert_eq!(std::fs::read(&file).unwrap(), JAR);
    for damaged in [&b""[..], &JAR[1..], &[JAR, b"x"].concat()] {
        std::fs::write(&file, damaged).unwrap();
        assert_eq!(jar(), file);
        assert_eq!(std::fs::read(&file).unwrap(), JAR);
    }
    std::fs::remove_file(&file).unwrap();
    jar();
    assert_eq!(std::fs::read(&file).unwrap(), JAR);

    // While an agent is to use it, no one takes it away.
    let agent = NetAgent::listen().unwrap();
    option(&agent, &paths).unwrap();
    assert!(std::fs::remove_file(&file).is_err());
    assert!(std::fs::write(&file, "x").is_err());
    drop(agent);
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn a_path_some_java_cannot_open_gets_no_agent() {
    let dir = tempfile::tempdir().unwrap();
    let agent = NetAgent::listen().unwrap();
    // One of many that only UTF-8 has, unless this Windows uses that everywhere.
    // SAFETY: takes nothing.
    let is_utf8 = unsafe { windows_sys::Win32::Globalization::GetACP() } == 65001;
    let rare = if is_utf8 { "c;d" } else { "하나 ᚠᛇᚻ" };
    for name in ["a=b", "a;b", rare] {
        assert_eq!(
            option(&agent, &paths(&dir.path().join(name))),
            None,
            "{name}"
        );
    }
    let long = dir.path().join("a".repeat(150)).join("b".repeat(100));
    assert_eq!(option(&agent, &paths(&long)), None);
    // Nothing can be written there.
    let taken = paths(dir.path());
    std::fs::create_dir_all(dir.path().join("local").join(mcsm_core::APP_ID)).unwrap();
    std::fs::write(&taken.agent, "").unwrap();
    assert_eq!(option(&agent, &taken), None);
}

/// Whoever changes the sources has to build the jar again: the names tell the most
/// common way to forget it.
#[test]
fn the_jar_is_built_from_the_sources() {
    let mut jar = zip::ZipArchive::new(std::io::Cursor::new(JAR)).unwrap();
    let names: BTreeSet<String> = jar
        .file_names()
        .map(|name| name.unwrap().into_owned())
        .collect();
    let mut expected: BTreeSet<String> = ["META-INF/", "META-INF/MANIFEST.MF"]
        .map(String::from)
        .into();
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("agent/src");
    for source in std::fs::read_dir(sources).unwrap() {
        let source = source.unwrap().path();
        let outer = source.file_stem().unwrap().to_str().unwrap();
        let text = std::fs::read_to_string(&source).unwrap();
        for line in text
            .lines()
            .filter(|line| !line.trim_start().starts_with('*'))
        {
            let words: Vec<&str> = line.split_whitespace().collect();
            let named = words
                .iter()
                .position(|word| ["class", "interface", "enum"].contains(word));
            if let Some(at) = named
                && line.ends_with('{')
            {
                let name = words[at + 1];
                expected.insert(if name == outer {
                    format!("{name}.class")
                } else {
                    format!("{outer}${name}.class")
                });
            }
        }
    }
    assert_eq!(names, expected);

    let mut manifest = String::new();
    let mut file = jar.by_name("META-INF/MANIFEST.MF").unwrap();
    file.read_to_string(&mut manifest).unwrap();
    assert!(manifest.contains("Premain-Class: NetAgent\r\n"));
}

// ---- With a server

/// The port and the token the agent of a running server was given.
async fn agent_of(world: &World, id: &str) -> (u16, String) {
    let args = world.args(id).await;
    told(
        args.iter()
            .find(|arg| arg.starts_with("-javaagent:"))
            .unwrap(),
    )
}

#[tokio::test]
async fn agent_flag_comes_before_the_jar() {
    let world = World::new();
    world.add("a", "-Dmine=1");
    world.run("a").await;
    let args = world.args("a").await;
    let at = |what: &str| args.iter().position(|arg| arg.starts_with(what)).unwrap();
    assert!(at("-javaagent:") < at("-Dmine=1"));
    assert!(at("-Dmine=1") < at("-jar"));
    let seen = world.seen("a", |_| true).await;
    assert_eq!(seen.net, NetState::Waiting);
}

#[tokio::test]
async fn missing_jar_still_starts() {
    let world = World::new();
    std::fs::write(&world.paths.agent, "").unwrap();
    world.add("a", "");
    world.run("a").await;
    let args = world.args("a").await;
    assert!(!args.iter().any(|arg| arg.starts_with("-javaagent")));
    let seen = world.seen("a", |now| now.usage.is_some()).await;
    assert_eq!(seen.net, NetState::Unsupported(NoNet::Failed));
    assert_eq!(seen.usage.unwrap().net, None);
}

#[tokio::test]
async fn options_that_do_not_go_with_an_agent_get_none() {
    let world = World::new();
    for (n, own) in [
        "-XX:AOTCache=a.aot",
        "-Xshare:auto",
        "--limit-modules java.base",
        "@mine.txt",
    ]
    .iter()
    .enumerate()
    {
        let id = format!("s{n}");
        let dir = world.add(&id, own);
        std::fs::write(dir.join("mine.txt"), "-Da=1\n-XX:SharedArchiveFile=b.jsa").unwrap();
        world.run(&id).await;
        let args = world.args(&id).await;
        assert!(
            !args.iter().any(|arg| arg.starts_with("-javaagent")),
            "{own}"
        );
        let seen = world.seen(&id, |_| true).await;
        assert_eq!(seen.net, NetState::Unsupported(NoNet::Options));
    }
}

#[tokio::test]
async fn a_chosen_java_that_fails_with_the_agent_gets_none() {
    let world = World::new();
    for (id, refuses) in [("a", false), ("b", true)] {
        let mut server = config(id, "");
        server.java = JavaChoice::Custom {
            path: java_exe(&world.paths),
        };
        let marker = java_exe(&world.paths).with_file_name("refuses-agents");
        if refuses {
            std::fs::write(marker, "").unwrap();
        }
        world.add_config(&server);
        world.run(id).await;
        let args = world.args(id).await;
        let has = args.iter().any(|arg| arg.starts_with("-javaagent"));
        assert_eq!(has, !refuses);
        let net = world.seen(id, |_| true).await.net;
        let expected = if refuses {
            NetState::Unsupported(NoNet::Java)
        } else {
            NetState::Waiting
        };
        assert_eq!(net, expected);
    }
}

#[tokio::test]
async fn what_a_server_sends_is_shown_while_it_runs() {
    let world = World::new();
    world.add("a", "");
    world.run("a").await;
    let (port, token) = agent_of(&world, "a").await;
    let feeding = tokio::spawn(async move {
        for n in 1u64..100_000 {
            send(port, &format!("{token} {} {}", n * 1000, n * 10));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let seen = world
        .seen("a", |now| {
            matches!(now.net, NetState::Measuring { rate: Some(rate), .. } if rate.up > 0)
                && now
                    .usage
                    .is_some_and(|usage| usage.net.is_some_and(|net| net.up > 0))
        })
        .await;
    let net = seen.usage.unwrap().net.unwrap();
    // About 10,000 and 100. A PC that is busy sends less.
    assert!((1000..=13_000).contains(&net.up), "{net:?}");
    assert!((10..=130).contains(&net.down), "{net:?}");

    // Nothing of it is there for the next run, whoever still sends: its history
    // begins anew too.
    let sent = |now: &mcsm_core::metrics::Overview| {
        let mut nets = now.history.iter().filter_map(|of| of.usage.net);
        nets.any(|net| net.up > 0)
    };
    assert!(sent(&seen));
    world.supervisor.stop("a").await.unwrap();
    let stopped = world.supervisor.overview("a").borrow().clone();
    assert_eq!((stopped.usage, stopped.net), (None, NetState::Waiting));
    world.run("a").await;
    let (next_port, _) = agent_of(&world, "a").await;
    let again = world.seen("a", |now| now.usage.is_some()).await;
    assert_ne!(port, next_port);
    assert_eq!(again.net, NetState::Waiting);
    assert_eq!(again.usage.unwrap().net, None);
    assert!(!sent(&again));
    feeding.abort();
}

#[tokio::test]
async fn nothing_listens_without_a_server_or_the_supervisor() {
    let mut world = World::new();
    let mut ports = Vec::new();
    for id in ["a", "b"] {
        world.add(id, "");
        world.run(id).await;
        ports.push(agent_of(&world, id).await.0);
    }
    let is_free = |port: u16| UdpSocket::bind(("127.0.0.1", port)).is_ok();
    assert!(!is_free(ports[0]) && !is_free(ports[1]));
    world.supervisor.stop("a").await.unwrap();
    until(|| is_free(ports[0])).await;
    assert!(!is_free(ports[1]));
    // The server `b` goes on.
    world.renew();
    until(|| is_free(ports[1])).await;
    assert!(world.is_running());
}

#[tokio::test]
async fn a_server_that_hangs_is_ended_before_its_folders_go() {
    let mut world = World::new();
    world.add("a", "");
    world.run("a").await;
    let state = world.supervisor.state("a");
    let dir = world.dir.path().to_path_buf();
    world.do_not_tell();
    drop(world);
    let state = state.borrow().state.clone();
    assert!(!matches!(state, RunState::Running { .. }), "{state:?}");
    assert!(!dir.exists());
}

/// The folder the agent of a running server was given.
async fn folder_of(world: &World, id: &str) -> String {
    let args = world.args(id).await;
    let option = args.iter().find(|arg| arg.starts_with("-javaagent:"));
    let (_, argument) = option.unwrap().split_once(".jar=").unwrap();
    argument.splitn(3, ',').nth(2).unwrap().to_string()
}

/// The recorder of Java writes only where the path it is given is all ASCII.
#[tokio::test]
async fn the_recorder_gets_a_folder_it_can_write_to() {
    let folder = |world: &World| world.paths.tmp.join("net-agent");
    let world = World::new();
    world.add("a", "");
    world.run("a").await;
    let own = PathBuf::from(folder_of(&world, "a").await);
    assert_eq!(own.parent().unwrap(), folder(&world));
    // It says whose it is.
    let mark = || -> serde_json::Value {
        let text = std::fs::read(own.join("mc-server-manager.json")).unwrap();
        serde_json::from_slice(&text).unwrap()
    };
    let server = std::fs::read_to_string(world.paths.servers.join("a/runs.txt")).unwrap();
    let server: u32 = server.split_whitespace().last().unwrap().parse().unwrap();
    assert_eq!(mark()["app"]["pid"], std::process::id());
    assert_eq!(mark()["server"]["pid"], server);
    assert_eq!(std::fs::read_dir(&world.program_data).unwrap().count(), 0);
    drop(world);

    if !has_korean_paths() {
        eprintln!("this Windows has no Korean code page");
        return;
    }
    let world = World::fake_in("홍 길동");
    let dir = world.add("a", "");
    world.run("a").await;
    let relative = folder_of(&world, "a").await;
    assert!(relative.is_ascii(), "{relative}");
    let reached = std::fs::canonicalize(dir.join(&relative)).unwrap();
    let own = std::fs::canonicalize(folder(&world)).unwrap();
    assert_eq!(reached.parent().unwrap(), own);
    assert_eq!(std::fs::read_dir(&world.program_data).unwrap().count(), 0);

    // Outside of the user's folder no path to it is all ASCII.
    let elsewhere = world.dir.path().join("elsewhere");
    world.add_in(&elsewhere, &config("b", ""));
    world.run("b").await;
    let shared = world.program_data.join(mcsm_core::APP_ID).join("net-agent");
    let own = PathBuf::from(folder_of(&world, "b").await);
    assert_eq!(own.parent().unwrap(), shared);
    // It is held until the server has ended.
    let moved = world.program_data.join("moved");
    assert!(std::fs::rename(&shared, &moved).is_err());
    world.supervisor.stop("b").await.unwrap();
    std::fs::rename(&shared, &moved).unwrap();
    std::fs::rename(&moved, &shared).unwrap();

    // It is cleaned with the next start, whichever server that is of.
    let (mark, _ended) = ended();
    let left = put(&shared, NAME, Some(&mark));
    world.supervisor.stop("a").await.unwrap();
    world.run("a").await;
    assert!(!left.exists());
}

#[tokio::test]
async fn a_shared_folder_that_is_not_private_is_not_used() {
    if !has_korean_paths() {
        return;
    }
    let world = World::fake_in("홍 길동");
    // As anyone could make it: it takes over what others may do from above.
    let shared = world.program_data.join(mcsm_core::APP_ID).join("net-agent");
    let (mark, _ended) = ended();
    let left = put(&shared, NAME, Some(&mark));
    let everyone = std::process::Command::new("icacls")
        .arg(world.program_data.join(mcsm_core::APP_ID))
        .args(["/grant", "*S-1-1-0:(OI)(CI)F"])
        .output()
        .unwrap();
    assert!(everyone.status.success());
    world.add_in(&world.dir.path().join("elsewhere"), &config("b", ""));
    world.run("b").await;
    let seen = world.seen("b", |now| now.usage.is_some()).await;
    assert_eq!(seen.net, NetState::Unsupported(NoNet::Failed));
    // Nothing in it is touched either.
    assert!(left.exists());
}

fn has_korean_paths() -> bool {
    // SAFETY: takes nothing.
    [949, 65001].contains(&unsafe { windows_sys::Win32::Globalization::GetACP() })
}

/// Puts a folder of a start there, with what the app writes into it, or without.
fn put(parent: &Path, name: &str, mark: Option<&str>) -> PathBuf {
    let dir = parent.join(name);
    std::fs::create_dir_all(dir.join("inside")).unwrap();
    std::fs::write(dir.join("inside/a.jfr"), "x").unwrap();
    if let Some(mark) = mark {
        std::fs::write(dir.join("mc-server-manager.json"), mark).unwrap();
    }
    dir
}

/// What the app writes into the folder of a start whose process has ended, and that process:
/// no other gets its number while this is kept. One that is made up will not do: Windows takes
/// 4001 for 4000, and of a process of another account it does not tell whether it is that one.
fn ended() -> (String, std::process::Child) {
    let mut child = std::process::Command::new("cmd")
        .args(["/C", "exit"])
        .spawn()
        .unwrap();
    child.wait().unwrap();
    let owner = format!(r#"{{"pid":{},"started":1}}"#, child.id());
    (format!(r#"{{"app":{owner},"server":{owner}}}"#), child)
}

const NAME: &str = "0123456789abcdef0123456789abcdef";

fn junction(link: &Path, to: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[tokio::test]
async fn only_what_the_app_made_is_removed() {
    let world = World::new();
    let folder = world.paths.tmp.join("net-agent");
    let (mark, _ended) = ended();
    let left = put(&folder, NAME, Some(&mark));
    let old_kind = put(&folder, "2026_12_27_01_02_03_4001", None);
    let unmarked = put(&folder, &NAME.replace('0', "1"), None);
    world.add("a", "");
    world.run("a").await;
    assert!(!left.exists());
    assert!(old_kind.join("inside/a.jfr").exists() && unmarked.join("inside/a.jfr").exists());
}

#[tokio::test]
async fn nothing_is_removed_through_a_link() {
    for above in [false, true] {
        let world = World::new();
        let elsewhere = world.dir.path().join("elsewhere");
        let (link, parent) = if above {
            (world.paths.tmp.clone(), elsewhere.join("net-agent"))
        } else {
            (world.paths.tmp.join("net-agent"), elsewhere.clone())
        };
        let (mark, _ended) = ended();
        let marked = put(&parent, NAME, Some(&mark));
        let old_kind = put(&parent, "2026_12_27_01_02_03_4001", None);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        let _ = std::fs::remove_dir(&link);
        junction(&link, &elsewhere);
        world.add("a", "");
        world.run("a").await;
        assert!(marked.exists() && old_kind.exists(), "above: {above}");
        // What could not be cleaned is not to pile up there either.
        let seen = world.seen("a", |_| true).await;
        assert_eq!(seen.net, NetState::Unsupported(NoNet::Failed));
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 2);
    }
}

#[tokio::test]
async fn an_agent_that_makes_the_command_line_too_long_is_left_out() {
    let world = World::new();
    // Windows takes 32,767 units. All but the agent fit.
    world.add("a", &format!("-Dlong={}", "x".repeat(32_250)));
    world.run("a").await;
    let seen = world.seen("a", |_| true).await;
    assert_eq!(seen.net, NetState::Unsupported(NoNet::Options));
    // Nothing is left of what was made for it.
    let folder = world.paths.tmp.join("net-agent");
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);

    // One that is too long by itself fails as ever.
    world.add("b", &format!("-Dlong={}", "x".repeat(33_000)));
    assert!(world.supervisor.start("b", true).await.is_err());
}

async fn until(mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

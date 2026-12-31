//! The lists of a server that runs, changed by its own commands. The server is
//! the fake one of the tests of running, which only says what it is asked to and
//! writes no list: each test reads what was typed into its console and writes the
//! files a real server would have written for it.

mod fake;

use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mcsm_core::catalog::Catalog;
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::model::ServerKind;
use mcsm_core::paths::Paths;
use mcsm_core::people::lists::{Edit, Undo};
use mcsm_core::people::live::Told;
use mcsm_core::people::{Account, offline_uuid};
use mcsm_core::plans::PlanStore;
use mcsm_core::run::{Level, Options, RunState, Step, Supervisor};
use mcsm_core::store::Store;
use mcsm_core::{CoreCtx, Error, Result};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use uuid::Uuid;

use fake::{config, fake_server, free_port, java_exe};

const PROPERTIES: &str = "server.properties";
const OPS: &str = "ops.json";
const WHITELIST: &str = "whitelist.json";
const BANNED: &str = "banned-players.json";
const BANNED_IPS: &str = "banned-ips.json";

const STEVE: &str = "00000000-0000-0000-0000-0000000000a1";
const OTHER: &str = "00000000-0000-0000-0000-0000000000b2";

/// How long a test waits for what has to happen.
const PATIENCE: Duration = Duration::from_secs(30);
/// A limit for commands that a test never reaches.
const LONG: Duration = Duration::from_secs(20);
/// One that a test waits out.
const SHORT: Duration = Duration::from_secs(1);

struct World {
    supervisor: Arc<Supervisor>,
    folder: PathBuf,
    port: u16,
    _dir: TempDir,
}

impl Drop for World {
    fn drop(&mut self) {
        // The fake server ends when it sees this.
        let _ = fs::write(self.folder.join("end-of-test"), "");
    }
}

impl World {
    /// A server that is listed and off, of this kind, with these arguments for
    /// the fake server.
    fn new(kind: ServerKind, args: &str, limit: Duration) -> World {
        World::build(kind, args, limit, LONG)
    }

    /// `{port}` in the arguments stands for the port of the server.
    fn build(kind: ServerKind, args: &str, limit: Duration, late: Duration) -> World {
        World::build_with(kind, args, limit, late, Options::default())
    }

    fn build_with(
        kind: ServerKind,
        args: &str,
        limit: Duration,
        late: Duration,
        options: Options,
    ) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let http = Arc::new(Http::new(&paths).unwrap());
        let java = JavaStore::new(&paths)
            .with_sources("http://127.0.0.1:9/all.json", "http://127.0.0.1:9/adoptium");
        let store = Arc::new(Store::open(&paths).unwrap());
        let modrinth =
            mcsm_core::content::modrinth::Modrinth::at(http.clone(), "http://127.0.0.1:9".into());
        let contents =
            mcsm_core::content::Contents::new(&paths, store.clone(), http.clone(), modrinth);
        let ctx = CoreCtx {
            paths: paths.clone(),
            contents,
            store,
            java: Arc::new(java),
            catalog: Catalog::open(&paths, http.clone()),
            jobs: Arc::new(Jobs::new()),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: mcsm_core::cores::Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            http,
        };
        let exe = java_exe(&paths);
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, fake_server()).unwrap();
        let options = Options {
            free_memory_mb: Arc::new(|| Some(64_000)),
            program_data: None,
            command_limit: limit,
            late_limit: late,
            // Often enough for a test that waits for an answer to be heard.
            look_interval: match args.contains("--answer-when") {
                true => Duration::from_millis(100),
                false => Options::default().look_interval,
            },
            ..options
        };
        let supervisor = Supervisor::with_options(ctx.clone(), options);
        let folder = paths.servers.join("a");
        let port = free_port();
        let mut server = config("a", &args.replace("{port}", &port.to_string()));
        server.kind = kind;
        ctx.store.add(&folder, &server).unwrap();
        fs::write(folder.join("server.jar"), "").unwrap();
        // For the fake server, which is all that reads it.
        fs::write(folder.join("eula.txt"), "eula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={port}\n");
        fs::write(folder.join(PROPERTIES), settings).unwrap();
        World {
            supervisor,
            port,
            folder,
            _dir: dir,
        }
    }

    /// A Paper server that runs, with all its lists empty.
    async fn running(limit: Duration) -> World {
        World::new(ServerKind::Paper, "", limit).with_lists().await
    }

    /// One that is watched this long for what comes late.
    async fn late(limit: Duration, late: Duration) -> World {
        let world = World::build(ServerKind::Paper, "", limit, late);
        world.with_lists().await
    }

    /// One that says who is there when it is asked: what the file `answers`
    /// holds, nobody if it is empty.
    async fn answering(limit: Duration) -> World {
        let args = "--port {port} --answer-when answers";
        let world = World::new(ServerKind::Paper, args, limit);
        world.with_lists().await
    }

    /// The same, where Windows never says in time whose the answer is.
    async fn answering_unknown(limit: Duration) -> World {
        let on_step = |step| {
            if step == Step::Answered {
                std::thread::sleep(Duration::from_millis(400));
            }
        };
        let options = Options {
            answer_limit: Duration::from_millis(200),
            on_step: Arc::new(on_step),
            ..Options::default()
        };
        let args = "--port {port} --answer-when answers";
        let world = World::build_with(ServerKind::Paper, args, limit, LONG, options);
        world.with_lists().await
    }

    /// One that does not read its console until there is a file `go`.
    async fn not_reading(limit: Duration) -> World {
        let world = World::new(ServerKind::Paper, "--read-when go", limit);
        world.with_lists().await
    }

    async fn with_lists(self) -> World {
        for file in [OPS, WHITELIST, BANNED, BANNED_IPS] {
            self.write(file, "[]");
        }
        self.start().await;
        self
    }

    /// Lets so much wait for a server that does not read that of two commands
    /// only one of `room` bytes finds place.
    async fn fill(&self, room: usize) {
        // Written at once, and never read: the writer hangs on it.
        self.server(&format!("echo {}", "x".repeat(60_000)));
        tokio::time::sleep(Duration::from_millis(300)).await;
        // The most that waits is 64 KB.
        self.server(&format!("echo {}", "y".repeat(65_536 - 5 - room)));
    }

    /// Waits until the server has printed a line that ends like this.
    async fn log_line_seen(&self, end: &str) {
        let start = Instant::now();
        while !self
            .supervisor
            .console("a")
            .0
            .iter()
            .any(|line| line.text.ends_with(end))
        {
            assert!(start.elapsed() < PATIENCE);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Has a kick hold the turn of this server, which does not listen itself,
    /// for as long as a server is given to answer: what it asks there is this
    /// test, which never does. The kick is "Nobody"'s.
    async fn hold_the_turn(&self) -> (JoinHandle<Result<Told>>, Vec<TcpStream>) {
        let listener = TcpListener::bind(("127.0.0.1", self.port)).await.unwrap();
        let kick = self.kick("Nobody", None);
        let mut held = Vec::new();
        let quiet = Duration::from_millis(100);
        while let Ok(Ok((stream, _))) = tokio::time::timeout(quiet, listener.accept()).await {
            held.push(stream);
        }
        assert!(!held.is_empty());
        (kick, held)
    }

    /// What was typed besides the kicks that only hold the turn.
    fn typed_for_lists(&self) -> Vec<String> {
        let mut typed = self.typed();
        typed.retain(|command| command != "minecraft:kick Nobody");
        typed
    }

    /// Waits until the file holds this.
    async fn comes(&self, file: &str, text: &str) {
        let start = Instant::now();
        while self.text(file) != text {
            assert!(start.elapsed() < PATIENCE, "{}", self.text(file));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn start(&self) {
        self.supervisor.start("a", false).await.unwrap();
        self.until(|state| matches!(state, RunState::Running { .. }))
            .await;
    }

    async fn until(&self, mut done: impl FnMut(&RunState) -> bool) {
        let mut state = self.supervisor.state("a");
        let found = state.wait_for(|snapshot| done(&snapshot.state));
        tokio::time::timeout(PATIENCE, found)
            .await
            .unwrap()
            .unwrap();
    }

    async fn off(&self) {
        self.until(RunState::is_off).await;
    }

    fn write(&self, file: &str, text: &str) {
        fs::write(self.folder.join(file), text).unwrap();
    }

    fn text(&self, file: &str) -> String {
        fs::read_to_string(self.folder.join(file)).unwrap()
    }

    /// Sets a line of `server.properties`, as the server does it.
    fn set(&self, line: &str) {
        let text = self.text(PROPERTIES);
        self.write(PROPERTIES, &format!("{text}{line}\n"));
    }

    /// Has the fake server do something, past the app's commands.
    fn server(&self, command: &str) {
        self.supervisor.send("a", command).unwrap();
    }

    /// Has the fake server print this as a line of its log.
    fn log(&self, message: &str) {
        self.server(&format!("echo [12:00:00] [Server thread/INFO]: {message}"));
    }

    /// What the app has typed into the console.
    fn typed(&self) -> Vec<String> {
        let (lines, _) = self.supervisor.console("a");
        let own = |text: &str| {
            ["echo ", "lines ", "exit "]
                .iter()
                .any(|command| text.starts_with(command))
        };
        lines
            .into_iter()
            .filter(|line| line.level == Level::Input && !own(&line.text))
            .map(|line| line.text)
            .collect()
    }

    /// Waits until the app has typed `count` commands, and gives them all.
    async fn sent(&self, count: usize) -> Vec<String> {
        let start = Instant::now();
        loop {
            let typed = self.typed();
            if typed.len() >= count {
                assert_eq!(typed.len(), count, "{typed:?}");
                return typed;
            }
            assert!(start.elapsed() < PATIENCE, "only {typed:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Waits until the app sees these on the server.
    async fn there(&self, names: &[&str]) {
        let mut overview = self.supervisor.overview("a");
        let found = overview.wait_for(|overview| {
            overview.players.names.len() == names.len()
                && names
                    .iter()
                    .all(|name| overview.players.names.iter().any(|n| n == name))
        });
        tokio::time::timeout(PATIENCE, found)
            .await
            .unwrap()
            .unwrap();
    }

    fn tell(&self, edit: Edit) -> JoinHandle<Result<Told>> {
        let supervisor = self.supervisor.clone();
        tokio::spawn(async move { supervisor.tell_lists("a", &edit).await })
    }

    fn tell_undo(&self, undo: &Undo) -> JoinHandle<Result<Told>> {
        let (supervisor, undo) = (self.supervisor.clone(), undo.clone());
        tokio::spawn(async move { supervisor.tell_undo("a", &undo).await })
    }

    fn kick(&self, name: &str, reason: Option<&str>) -> JoinHandle<Result<Told>> {
        let supervisor = self.supervisor.clone();
        let (name, reason) = (name.to_string(), reason.map(String::from));
        tokio::spawn(async move { supervisor.kick("a", &name, reason.as_deref()).await })
    }

    fn ban_with_ip(&self, who: Account, reason: Option<&str>) -> JoinHandle<Result<Told>> {
        let supervisor = self.supervisor.clone();
        let reason = reason.map(String::from);
        tokio::spawn(async move { supervisor.ban_with_ip("a", &who, reason.as_deref()).await })
    }
}

async fn answer(asked: JoinHandle<Result<Told>>) -> Told {
    let answer = tokio::time::timeout(PATIENCE, asked).await;
    answer.unwrap().unwrap().unwrap()
}

/// The way back of a change that was done.
async fn done(asked: JoinHandle<Result<Told>>) -> Undo {
    match answer(asked).await {
        Told::Done(Some(undo)) => undo,
        other => panic!("{other:?}"),
    }
}

async fn not_taken(asked: JoinHandle<Result<Told>>) -> Vec<String> {
    match answer(asked).await {
        Told::NotTaken { said, .. } => said,
        other => panic!("{other:?}"),
    }
}

fn account(name: &str, uuid: &str) -> Account {
    Account {
        name: name.to_string(),
        uuid: Uuid::parse_str(uuid).unwrap(),
    }
}

fn steve() -> Account {
    account("Steve", STEVE)
}

fn ip(address: &str) -> IpAddr {
    address.parse().unwrap()
}

/// A list with Steve, or one of that name, and these further fields.
fn listed(uuid: &str, fields: &str) -> String {
    format!(r#"[{{"uuid":"{uuid}","name":"Steve"{fields}}}]"#)
}

fn op(level: u8, bypasses: bool) -> String {
    listed(
        STEVE,
        &format!(r#","level":{level},"bypassesPlayerLimit":{bypasses}"#),
    )
}

fn ban(uuid: &str, expires: &str, reason: &str) -> String {
    listed(
        uuid,
        &format!(r#","source":"Server","expires":"{expires}","reason":"{reason}""#),
    )
}

fn ip_ban(address: &str, reason: &str) -> String {
    format!(r#"[{{"ip":"{address}","expires":"forever","reason":"{reason}"}}]"#)
}

#[tokio::test]
async fn each_asking_is_sent_as_its_command_and_done_when_the_file_says_so() {
    let world = World::running(LONG).await;
    let reason = || Some("spam it".to_string());
    // What is asked, what is typed for it and what the server then writes.
    let rows: [(Edit, &str, &str, String); 10] = [
        (Edit::Op(steve()), "op Steve", OPS, op(4, false)),
        (Edit::Deop(steve()), "deop Steve", OPS, "[]".into()),
        (
            Edit::Allow(steve()),
            "whitelist add Steve",
            WHITELIST,
            listed(STEVE, ""),
        ),
        (
            Edit::Disallow(steve()),
            "whitelist remove Steve",
            WHITELIST,
            "[]".into(),
        ),
        (
            Edit::WhitelistOn(true),
            "whitelist on",
            PROPERTIES,
            "white-list=true\n".into(),
        ),
        (
            Edit::WhitelistOn(false),
            "whitelist off",
            PROPERTIES,
            "white-list=false\n".into(),
        ),
        (
            Edit::Ban {
                who: steve(),
                reason: reason(),
            },
            "ban Steve spam it",
            BANNED,
            ban(STEVE, "forever", "spam it"),
        ),
        (Edit::Pardon(steve()), "pardon Steve", BANNED, "[]".into()),
        (
            Edit::BanIp {
                ip: ip("1.2.3.4"),
                reason: None,
            },
            "ban-ip 1.2.3.4",
            BANNED_IPS,
            ip_ban("1.2.3.4", "Banned by an operator."),
        ),
        (
            Edit::PardonIp("1.2.3.4".into()),
            "pardon-ip 1.2.3.4",
            BANNED_IPS,
            "[]".into(),
        ),
    ];
    for (count, (edit, command, file, after)) in rows.into_iter().enumerate() {
        let asked = world.tell(edit);
        let typed = world.sent(count + 1).await;
        assert_eq!(typed[count], format!("minecraft:{command}"));
        // Nothing the server has not written is done.
        assert!(!asked.is_finished());
        world.write(file, &after);
        done(asked).await;
    }
}

#[tokio::test]
async fn a_server_that_is_not_of_bukkit_gets_no_prefix() {
    let world = World::new(ServerKind::Vanilla, "", LONG);
    world.write(OPS, "[]");
    world.start().await;
    let asked = world.tell(Edit::Op(steve()));
    assert_eq!(world.sent(1).await, ["op Steve"]);
    world.write(OPS, &op(4, false));
    done(asked).await;
}

#[tokio::test]
async fn what_is_so_already_is_not_sent() {
    let world = World::running(LONG).await;
    world.write(OPS, &op(4, false));
    // As a server that runs has it: what the settings do not name is not so yet.
    world.set("white-list=false");
    for edit in [
        Edit::Op(steve()),
        Edit::Disallow(steve()),
        Edit::WhitelistOn(false),
        Edit::Pardon(steve()),
        Edit::PardonIp("1.2.3.4".into()),
    ] {
        assert_eq!(answer(world.tell(edit)).await, Told::Done(None));
    }
    assert_eq!(world.typed(), Vec::<String>::new());
}

#[tokio::test]
async fn what_the_files_do_not_show_in_time_is_not_taken_and_the_console_is_told() {
    let world = World::running(SHORT).await;
    let started = Instant::now();
    let asked = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    // What a plugin says, and what it takes for done: neither counts.
    world.log("Made Steve a server operator");
    let said = not_taken(asked).await;
    assert!(started.elapsed() >= SHORT);
    assert!(
        said.iter().any(|line| line.ends_with("Unknown command"))
            && said.iter().any(|line| line.ends_with("server operator")),
        "{said:?}"
    );
    // What was typed is no answer to it.
    assert!(
        !said.iter().any(|line| line.contains("op Steve")),
        "{said:?}"
    );
}

#[tokio::test]
async fn a_console_that_says_much_gives_five_lines() {
    let world = World::running(SHORT).await;
    let asked = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    world.server("lines 3000");
    let said = not_taken(asked).await;
    assert_eq!(said.len(), 5, "{said:?}");

    // Nor does it keep what was done from being seen.
    let world = World::running(LONG).await;
    let asked = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    world.server("lines 3000");
    world.write(OPS, &op(4, false));
    done(asked).await;
}

#[tokio::test]
async fn a_list_that_is_being_written_is_looked_at_again() {
    let world = World::running(LONG).await;
    world.write(OPS, "[{\"uu");
    let asked = world.tell(Edit::Op(steve()));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(world.typed(), Vec::<String>::new());
    world.write(OPS, "[]");
    world.sent(1).await;
    world.write(OPS, "[{\"uu");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!asked.is_finished());
    world.write(OPS, &op(4, false));
    done(asked).await;
}

#[tokio::test]
async fn a_list_that_cannot_be_read_is_not_touched_by_a_command() {
    let world = World::running(SHORT).await;
    world.write(OPS, "not a list");
    let refused = world.tell(Edit::Op(steve())).await.unwrap();
    assert!(
        matches!(refused, Err(Error::ListUnreadable { file: "ops.json" })),
        "{refused:?}"
    );
    assert_eq!(world.typed(), Vec::<String>::new());
}

#[tokio::test]
async fn what_could_end_a_line_is_refused_before_anything_is_sent() {
    let world = World::running(LONG).await;
    let bad = "x\nop Mallory";
    let reason = || Some(bad.to_string());
    let who = account(bad, STEVE);
    let asked = [
        world.tell(Edit::Op(who.clone())),
        world.tell(Edit::Deop(who.clone())),
        world.tell(Edit::Disallow(who.clone())),
        world.tell(Edit::Ban {
            who: steve(),
            reason: reason(),
        }),
        world.tell(Edit::BanIp {
            ip: ip("1.2.3.4"),
            reason: reason(),
        }),
        world.tell(Edit::PardonIp(bad.to_string())),
        world.kick(bad, None),
        world.kick("Steve", Some(bad)),
        world.ban_with_ip(who, None),
        world.ban_with_ip(steve(), Some(bad)),
    ];
    for asked in asked {
        let refused = asked.await.unwrap();
        assert!(
            matches!(refused, Err(Error::BadValue { .. })),
            "{refused:?}"
        );
        // What may be logged does not repeat it.
        assert!(!refused.unwrap_err().to_string().contains("Mallory"));
    }
    assert_eq!(world.typed(), Vec::<String>::new());
}

#[tokio::test]
async fn what_a_command_would_not_take_for_that_one_is_not_sent() {
    let world = World::running(LONG).await;
    // Written by hand: each would be taken out of the file, but not by a command.
    let odd = |name: &str| account(name, STEVE);
    for file in [OPS, WHITELIST, BANNED] {
        world.write(file, &listed(STEVE, r#","level":4"#));
    }
    let addresses = r#"[{"ip":"@a"},{"ip":"example"},{"ip":"::1"}]"#;
    world.write(BANNED_IPS, addresses);
    let asked = [
        world.tell(Edit::Deop(odd("@a"))),
        world.tell(Edit::Disallow(odd("@p"))),
        world.tell(Edit::Pardon(odd("a b"))),
        world.tell(Edit::Deop(odd("\"Steve\""))),
        world.tell(Edit::Deop(odd(""))),
        world.tell(Edit::PardonIp("@a".into())),
        world.tell(Edit::PardonIp("example".into())),
        // A command takes no address with colons.
        world.tell(Edit::PardonIp("::1".into())),
        world.tell(Edit::BanIp {
            ip: ip("2001:db8::1"),
            reason: None,
        }),
        world.kick("@a", None),
        // The longest name the game looks for is 16.
        world.kick(".abcdefghijklmnop", None),
    ];
    for asked in asked {
        assert_eq!(
            answer(asked).await,
            Told::NotTaken {
                said: Vec::new(),
                sent: false
            }
        );
    }
    // Nobody is put on a list under such a name, by command as by file.
    for asked in [
        world.tell(Edit::Op(odd("@a"))),
        world.ban_with_ip(odd("@e"), None),
    ] {
        let refused = asked.await.unwrap();
        assert!(
            matches!(refused, Err(Error::BadValue { .. })),
            "{refused:?}"
        );
    }
    assert_eq!(world.typed(), Vec::<String>::new());
}

#[tokio::test]
async fn a_bedrock_name_is_sent_as_it_is() {
    let world = World::running(LONG).await;
    let asked = world.tell(Edit::Allow(account(".Steve", STEVE)));
    assert_eq!(world.sent(1).await, ["minecraft:whitelist add .Steve"]);
    let entry = format!(r#"[{{"uuid":"{STEVE}","name":".Steve"}}]"#);
    world.write(WHITELIST, &entry);
    done(asked).await;
}

#[tokio::test]
async fn a_name_that_two_numbers_have_on_a_list_is_not_taken_off_by_command() {
    let world = World::running(LONG).await;
    // The command goes by the name, and could take the other one.
    let both = format!(
        r#"[{{"uuid":"{STEVE}","name":"Steve","level":4}},{{"uuid":"{OTHER}","name":"steve","level":4}}]"#
    );
    world.write(OPS, &both);
    let asked = world.tell(Edit::Deop(steve()));
    assert_eq!(
        answer(asked).await,
        Told::NotTaken {
            said: Vec::new(),
            sent: false
        }
    );
    assert_eq!(world.typed(), Vec::<String>::new());
}

#[tokio::test]
async fn what_another_number_got_is_taken_back() {
    let world = World::running(LONG).await;
    let rows: [(Edit, &str, &str, &str, String); 3] = [
        (
            Edit::Op(steve()),
            "op Steve",
            "deop Steve",
            OPS,
            listed(OTHER, r#","level":4"#),
        ),
        (
            Edit::Allow(steve()),
            "whitelist add Steve",
            "whitelist remove Steve",
            WHITELIST,
            listed(OTHER, ""),
        ),
        (
            Edit::Ban {
                who: steve(),
                reason: None,
            },
            "ban Steve",
            "pardon Steve",
            BANNED,
            ban(OTHER, "forever", "Banned by an operator."),
        ),
    ];
    for (row, (edit, command, back, file, after)) in rows.into_iter().enumerate() {
        let asked = world.tell(edit);
        let typed = world.sent(2 * row + 1).await;
        assert_eq!(typed[2 * row], format!("minecraft:{command}"));
        world.write(file, &after);
        let typed = world.sent(2 * row + 2).await;
        assert_eq!(typed[2 * row + 1], format!("minecraft:{back}"));
        // Not before it is gone again.
        assert!(!asked.is_finished());
        world.write(file, "[]");
        not_taken(asked).await;
    }
}

#[tokio::test]
async fn one_of_that_name_who_was_on_the_list_before_stays() {
    let world = World::running(SHORT).await;
    let theirs = listed(OTHER, r#","level":4"#);
    world.write(OPS, &theirs);
    // The server finds the one who is one already, and writes nothing.
    not_taken(world.tell(Edit::Op(steve()))).await;
    assert_eq!(world.typed(), ["minecraft:op Steve"]);
    assert_eq!(world.text(OPS), theirs);
}

#[tokio::test]
async fn what_another_number_got_is_taken_out_of_the_files_of_a_server_that_ended() {
    let world = World::running(LONG).await;
    let asked = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    world.write(OPS, &listed(OTHER, r#","level":4"#));
    // It ends before it can be told to take it back.
    world.server("exit 0");
    not_taken(asked).await;
    assert_eq!(world.text(OPS), "[]");
}

#[tokio::test]
async fn a_server_that_ends_meanwhile_is_answered_by_its_files() {
    let world = World::running(LONG).await;
    let asked = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    world.write(OPS, &op(4, false));
    world.server("exit 0");
    done(asked).await;
    world.off().await;

    world.start().await;
    let started = Instant::now();
    let asked = world.tell(Edit::Allow(steve()));
    world.sent(2).await;
    world.supervisor.stop("a").await.unwrap();
    not_taken(asked).await;
    assert!(started.elapsed() < LONG);
}

#[tokio::test]
async fn what_was_asked_of_one_run_is_not_sent_to_the_next() {
    let world = World::running(LONG).await;
    let first = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    // Waits its turn.
    let second = world.tell(Edit::Allow(steve()));
    let third = world.kick("Steve", None);
    let fourth = world.ban_with_ip(steve(), None);
    tokio::time::sleep(Duration::from_millis(50)).await;
    world.supervisor.restart("a").await.unwrap();
    not_taken(first).await;
    for asked in [second, third, fourth] {
        let refused = asked.await.unwrap();
        assert!(matches!(refused, Err(Error::NotRunning(_))), "{refused:?}");
    }
    world
        .until(|state| matches!(state, RunState::Running { .. }))
        .await;
    // Only the first was ever typed.
    assert_eq!(world.typed(), ["minecraft:op Steve"]);
}

#[tokio::test]
async fn askings_for_one_server_take_turns() {
    let world = World::running(LONG).await;
    let first = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    let second = world.tell(Edit::Allow(steve()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    world.sent(1).await;
    world.write(OPS, &op(4, false));
    done(first).await;
    assert_eq!(world.sent(2).await[1], "minecraft:whitelist add Steve");
    world.write(WHITELIST, &listed(STEVE, ""));
    done(second).await;
}

#[tokio::test]
async fn only_a_server_that_is_online_is_told() {
    async fn refused(world: &World) {
        let asked = [
            world.tell(Edit::Op(steve())),
            world.kick("Steve", None),
            world.ban_with_ip(steve(), None),
        ];
        for asked in asked {
            let refused = asked.await.unwrap();
            assert!(matches!(refused, Err(Error::NotRunning(_))), "{refused:?}");
        }
    }
    let world = World::new(ServerKind::Paper, "--ready-when ready --ignore-stop", LONG);
    refused(&world).await;
    world.supervisor.start("a", false).await.unwrap();
    refused(&world).await;
    world.write("ready", "");
    world
        .until(|state| matches!(state, RunState::Running { .. }))
        .await;
    let supervisor = world.supervisor.clone();
    let stop = tokio::spawn(async move { supervisor.stop("a").await });
    world
        .until(|state| matches!(state, RunState::Stopping { .. }))
        .await;
    refused(&world).await;
    // The stop of the app is no line that was typed.
    assert_eq!(world.typed(), Vec::<String>::new());
    stop.abort();
    world.supervisor.kill("a").unwrap();
    world.off().await;
}

#[tokio::test]
async fn what_was_done_is_taken_back_by_the_opposite_command() {
    let world = World::running(LONG).await;
    let asked = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    world.write(OPS, &op(4, false));
    let undo = done(asked).await;
    assert!(undo.can_be_told());
    let asked = world.tell_undo(&undo);
    assert_eq!(world.sent(2).await[1], "minecraft:deop Steve");
    world.write(OPS, "[]");
    assert_eq!(answer(asked).await, Told::Done(None));
    // A second time there is nothing of ours to take back.
    assert_eq!(answer(world.tell_undo(&undo)).await, Told::Done(None));

    let asked = world.tell(Edit::WhitelistOn(true));
    world.sent(3).await;
    world.set("white-list=true");
    let undo = done(asked).await;
    assert!(undo.can_be_told());
    let asked = world.tell_undo(&undo);
    assert_eq!(world.sent(4).await[3], "minecraft:whitelist off");
    world.set("white-list=false");
    assert_eq!(answer(asked).await, Told::Done(None));
}

#[tokio::test]
async fn a_ban_that_was_written_anew_since_is_not_taken_back() {
    let world = World::running(LONG).await;
    let asked = world.tell(Edit::Ban {
        who: steve(),
        reason: None,
    });
    world.sent(1).await;
    world.write(BANNED, &ban(STEVE, "forever", "Banned by an operator."));
    let undo = done(asked).await;
    world.write(BANNED, &ban(STEVE, "forever", "by somebody else"));
    assert_eq!(answer(world.tell_undo(&undo)).await, Told::Done(None));
    assert_eq!(world.typed(), ["minecraft:ban Steve"]);
}

#[tokio::test]
async fn what_was_taken_out_comes_back_by_command_where_a_command_can_make_it() {
    let world = World::running(LONG).await;
    let rows: [(Edit, &str, String, &str); 4] = [
        (Edit::Deop(steve()), OPS, op(4, false), "op Steve"),
        (
            Edit::Disallow(steve()),
            WHITELIST,
            listed(STEVE, ""),
            "whitelist add Steve",
        ),
        (
            Edit::Pardon(steve()),
            BANNED,
            ban(STEVE, "forever", "spam it"),
            "ban Steve spam it",
        ),
        (
            Edit::PardonIp("1.2.3.4".into()),
            BANNED_IPS,
            ip_ban("1.2.3.4", "Banned by an operator."),
            "ban-ip 1.2.3.4",
        ),
    ];
    for (row, (edit, file, before, command)) in rows.into_iter().enumerate() {
        world.write(file, &before);
        let asked = world.tell(edit);
        world.sent(2 * row + 1).await;
        world.write(file, "[]");
        let undo = done(asked).await;
        assert!(undo.can_be_told(), "{command}");
        let asked = world.tell_undo(&undo);
        let typed = world.sent(2 * row + 2).await;
        assert_eq!(typed[2 * row + 1], format!("minecraft:{command}"));
        world.write(file, &before);
        assert_eq!(answer(asked).await, Told::Done(None));
    }
}

#[tokio::test]
async fn what_a_command_cannot_make_again_is_only_brought_back_in_the_files() {
    let world = World::running(LONG).await;
    let temporary = "2999-01-01 00:00:00 +0000";
    let rows: [(Edit, &str, String); 6] = [
        (Edit::Deop(steve()), OPS, op(2, false)),
        (Edit::Deop(steve()), OPS, op(4, true)),
        (Edit::Pardon(steve()), BANNED, ban(STEVE, temporary, "a")),
        // A command would put names in the place of it.
        (Edit::Pardon(steve()), BANNED, ban(STEVE, "forever", "@a")),
        (
            Edit::Pardon(steve()),
            BANNED,
            ban(STEVE, "forever", "two\\nlines"),
        ),
        (Edit::PardonIp("::1".into()), BANNED_IPS, ip_ban("::1", "a")),
    ];
    let mut undos = Vec::new();
    for (row, (edit, file, before)) in rows.into_iter().enumerate() {
        world.write(file, &before);
        // The last cannot even be taken out by command.
        if matches!(&edit, Edit::PardonIp(_)) {
            not_taken(world.tell(edit)).await;
            continue;
        }
        let asked = world.tell(edit);
        world.sent(row + 1).await;
        world.write(file, "[]");
        let undo = done(asked).await;
        assert!(!undo.can_be_told(), "{before}");
        undos.push((undo, file, before));
    }
    let typed = world.typed();
    for (undo, ..) in &undos {
        let asked = world.tell_undo(undo);
        assert_eq!(
            answer(asked).await,
            Told::NotTaken {
                said: Vec::new(),
                sent: false
            }
        );
    }
    assert_eq!(world.typed(), typed);
    // With the server off the file gets back what it had.
    world.supervisor.stop("a").await.unwrap();
    let (undo, file, before) = &undos[0];
    world.write(file, "[]");
    world.supervisor.undo_lists("a", undo).unwrap();
    let entry = |text: &str| text.trim_matches(['[', ']', ' ', '\n']).to_string();
    assert_eq!(entry(&world.text(file)), entry(before));
}

#[tokio::test]
async fn a_level_the_server_does_not_give_is_not_brought_back_by_command() {
    let world = World::running(LONG).await;
    world.set("op-permission-level=2");
    world.write(OPS, &op(4, false));
    let asked = world.tell(Edit::Deop(steve()));
    world.sent(1).await;
    world.write(OPS, "[]");
    let undo = done(asked).await;
    assert!(!undo.can_be_told());
}

#[tokio::test]
async fn a_kick_is_done_when_the_player_is_gone() {
    let world = World::running(LONG).await;
    world.log("Steve joined the game");
    world.log("Alex joined the game");
    world.there(&["Steve", "Alex"]).await;
    let asked = world.kick("Steve", Some(" be right back "));
    assert_eq!(world.sent(1).await, ["minecraft:kick Steve be right back"]);
    assert!(!asked.is_finished());
    world.log("Steve left the game");
    assert_eq!(answer(asked).await, Told::Done(None));
}

#[tokio::test]
async fn a_kick_that_nobody_leaves_by_is_not_taken() {
    let world = World::running(SHORT).await;
    world.log("Steve joined the game");
    world.there(&["Steve"]).await;
    let said = not_taken(world.kick("Steve", None)).await;
    assert!(
        said.iter().any(|line| line.ends_with("Unknown command")),
        "{said:?}"
    );
}

#[tokio::test]
async fn a_kick_takes_no_other_one_by_mistake() {
    let world = World::running(LONG).await;
    world.log("Steve joined the game");
    world.there(&["Steve"]).await;
    // A command finds a name in any spelling: this one is not the one there.
    let asked = world.kick("steve", None);
    assert_eq!(
        answer(asked).await,
        Told::NotTaken {
            said: Vec::new(),
            sent: false
        }
    );
    // Nor is it their address that a ban of that name is to take.
    let asked = world.ban_with_ip(account("steve", STEVE), None);
    assert_eq!(
        answer(asked).await,
        Told::NotTaken {
            said: Vec::new(),
            sent: false
        }
    );
    world.log("steve joined the game");
    world.there(&["Steve", "steve"]).await;
    let asked = world.kick("steve", None);
    assert_eq!(
        answer(asked).await,
        Told::NotTaken {
            said: Vec::new(),
            sent: false
        }
    );
    let asked = world.ban_with_ip(steve(), None);
    assert_eq!(
        answer(asked).await,
        Told::NotTaken {
            said: Vec::new(),
            sent: false
        }
    );
    assert_eq!(world.typed(), Vec::<String>::new());
}

#[tokio::test]
async fn a_kick_of_a_server_that_ends_is_done() {
    let world = World::running(LONG).await;
    world.log("Steve joined the game");
    world.there(&["Steve"]).await;
    let asked = world.kick("Steve", None);
    world.sent(1).await;
    world.server("exit 0");
    assert_eq!(answer(asked).await, Told::Done(None));
}

#[tokio::test]
async fn a_ban_with_the_address_needs_both_entries() {
    let world = World::running(LONG).await;
    let asked = world.ban_with_ip(steve(), Some("spam it"));
    // The address first: whoever is banned is gone, and nothing tells theirs then.
    assert_eq!(
        world.sent(2).await,
        [
            "minecraft:ban-ip Steve spam it",
            "minecraft:ban Steve spam it"
        ]
    );
    world.write(BANNED, &ban(STEVE, "forever", "spam it"));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!asked.is_finished());
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "spam it"));
    let undo = done(asked).await;
    assert!(undo.can_be_told());
    let asked = world.tell_undo(&undo);
    let typed = world.sent(3).await;
    let first = typed[2].clone();
    let file = if first.starts_with("minecraft:pardon-ip") {
        BANNED_IPS
    } else {
        BANNED
    };
    world.write(file, "[]");
    let typed = world.sent(4).await;
    let mut both = typed[2..].to_vec();
    both.sort();
    assert_eq!(
        both,
        ["minecraft:pardon Steve", "minecraft:pardon-ip 10.0.0.7"]
    );
    world.write(if file == BANNED { BANNED_IPS } else { BANNED }, "[]");
    assert_eq!(answer(asked).await, Told::Done(None));
}

#[tokio::test]
async fn a_banned_one_gets_only_the_address_banned_and_only_that_taken_back() {
    let world = World::running(LONG).await;
    let banned = ban(STEVE, "forever", "before");
    world.write(BANNED, &banned);
    let asked = world.ban_with_ip(steve(), None);
    assert_eq!(world.sent(1).await, ["minecraft:ban-ip Steve"]);
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "Banned by an operator."));
    let undo = done(asked).await;
    let asked = world.tell_undo(&undo);
    assert_eq!(world.sent(2).await[1], "minecraft:pardon-ip 10.0.0.7");
    world.write(BANNED_IPS, "[]");
    assert_eq!(answer(asked).await, Told::Done(None));
    assert_eq!(world.text(BANNED), banned);
}

#[tokio::test]
async fn half_a_ban_with_the_address_is_not_taken_and_stays() {
    let world = World::running(SHORT).await;
    // An address that was banned before is not the one that was asked for.
    let old = ip_ban("10.0.0.1", "before");
    world.write(BANNED_IPS, &old);
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    let banned = ban(STEVE, "forever", "Banned by an operator.");
    world.write(BANNED, &banned);
    not_taken(asked).await;
    assert_eq!(world.text(BANNED), banned);
    assert_eq!(world.text(BANNED_IPS), old);
    assert_eq!(world.typed().len(), 2);
}

#[tokio::test]
async fn a_ban_with_the_address_that_went_to_another_number_is_taken_back() {
    let world = World::running(LONG).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    world.write(BANNED, &ban(OTHER, "forever", "Banned by an operator."));
    assert_eq!(world.sent(3).await[2], "minecraft:pardon Steve");
    world.write(BANNED, "[]");
    not_taken(asked).await;
}

#[tokio::test]
async fn a_server_that_is_not_listed_is_not_told() {
    let world = World::new(ServerKind::Paper, "", SHORT);
    let refused = world.supervisor.tell_lists("b", &Edit::Op(steve())).await;
    assert!(refused.is_err());
}

#[tokio::test]
async fn whoever_stops_waiting_leaves_nothing_with_another_number() {
    let world = World::running(LONG).await;
    let asked = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    asked.abort();
    assert!(asked.await.unwrap_err().is_cancelled());
    world.write(OPS, &listed(OTHER, r#","level":4"#));
    assert_eq!(world.sent(2).await[1], "minecraft:deop Steve");
    world.write(OPS, "[]");
}

#[tokio::test]
async fn what_is_said_of_an_undo_is_of_the_command_that_was_not_taken() {
    let world = World::running(Duration::from_secs(3)).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    world.write(BANNED, &ban(STEVE, "forever", "Banned by an operator."));
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "Banned by an operator."));
    let undo = done(asked).await;
    let asked = world.tell_undo(&undo);
    world.sent(3).await;
    for number in 0..5 {
        world.log(&format!("first {number}"));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let first = world.typed()[2].clone();
    let file = match first.starts_with("minecraft:pardon-ip") {
        true => BANNED_IPS,
        false => BANNED,
    };
    world.write(file, "[]");
    world.sent(4).await;
    world.log("second");
    let said = not_taken(asked).await;
    assert!(
        said.iter().any(|line| line.ends_with("second"))
            && !said.iter().any(|line| line.contains("first")),
        "{said:?}"
    );
}

/// Entries of one list, which are given as lists of one each.
fn both(first: &str, second: &str) -> String {
    let inner = |list: &str| list.trim_matches(['[', ']']).to_string();
    format!("[{},{}]", inner(first), inner(second))
}

// An address is only this ban's where nothing else can have brought it.

#[tokio::test]
async fn of_two_new_addresses_none_is_taken_for_the_players() {
    let world = World::running(SHORT).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    let two = both(&ip_ban("10.0.0.7", "a"), &ip_ban("10.0.0.8", "a"));
    world.write(BANNED_IPS, &two);
    world.write(BANNED, &ban(STEVE, "forever", "Banned by an operator."));
    not_taken(asked).await;
    assert_eq!(world.text(BANNED_IPS), two);
    assert_eq!(world.typed().len(), 2);
}

#[tokio::test]
async fn the_address_that_came_with_the_wrong_account_is_pardoned_with_it() {
    let world = World::running(LONG).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "a"));
    world.write(BANNED, &ban(OTHER, "forever", "a"));
    assert_eq!(world.sent(3).await[2], "minecraft:pardon Steve");
    world.write(BANNED, "[]");
    assert_eq!(world.sent(4).await[3], "minecraft:pardon-ip 10.0.0.7");
    assert!(!asked.is_finished());
    world.write(BANNED_IPS, "[]");
    not_taken(asked).await;
}

#[tokio::test]
async fn of_several_new_addresses_none_is_pardoned_with_the_wrong_account() {
    let world = World::running(LONG).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    let two = both(&ip_ban("10.0.0.7", "a"), &ip_ban("10.0.0.8", "a"));
    world.write(BANNED_IPS, &two);
    world.write(BANNED, &ban(OTHER, "forever", "a"));
    assert_eq!(world.sent(3).await[2], "minecraft:pardon Steve");
    world.write(BANNED, "[]");
    not_taken(asked).await;
    assert_eq!(world.typed().len(), 3);
    assert_eq!(world.text(BANNED_IPS), two);
}

// What was sent is looked at to the end, whatever comes of what follows it.

#[tokio::test]
async fn a_second_command_that_cannot_be_sent_leaves_the_files_to_tell() {
    for both_there in [false, true] {
        let world = World::not_reading(SHORT).await;
        world.fill("minecraft:ban-ip Steve".len()).await;
        let asked = world.ban_with_ip(steve(), None);
        assert_eq!(world.sent(1).await, ["minecraft:ban-ip Steve"]);
        world.write(BANNED_IPS, &ip_ban("10.0.0.7", "a"));
        if both_there {
            world.write(BANNED, &ban(STEVE, "forever", "a"));
            done(asked).await;
        } else {
            not_taken(asked).await;
        }
    }
}

#[tokio::test]
async fn an_undo_of_which_the_second_command_cannot_be_sent_is_not_taken() {
    let world = World::not_reading(LONG).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "a"));
    world.write(BANNED, &ban(STEVE, "forever", "a"));
    let undo = done(asked).await;
    world.fill("minecraft:pardon-ip 10.0.0.7".len()).await;
    let asked = world.tell_undo(&undo);
    assert_eq!(world.sent(3).await[2], "minecraft:pardon-ip 10.0.0.7");
    world.write(BANNED_IPS, "[]");
    not_taken(asked).await;
    assert_eq!(world.typed().len(), 3);
}

// A way back by command goes by the entry the server goes by.

#[tokio::test]
async fn what_had_several_entries_is_only_brought_back_in_the_files() {
    let world = World::running(LONG).await;
    // The later one is none the server reads.
    let odd = r#"[{"uuid":"000000000000000000000000000000a1","name":"Steve","level":4}]"#;
    let rows: [(Edit, &str, String); 2] = [
        (Edit::Deop(steve()), OPS, both(&op(2, false), odd)),
        (
            Edit::Pardon(steve()),
            BANNED,
            both(
                &ban(STEVE, "forever", "first"),
                &ban(STEVE, "forever", "last"),
            ),
        ),
    ];
    for (row, (edit, file, before)) in rows.into_iter().enumerate() {
        world.write(file, &before);
        let asked = world.tell(edit);
        world.sent(row + 1).await;
        world.write(file, "[]");
        let undo = done(asked).await;
        assert!(!undo.can_be_told(), "{before}");
        let asked = world.tell_undo(&undo);
        assert_eq!(
            answer(asked).await,
            Told::NotTaken {
                said: Vec::new(),
                sent: false
            }
        );
    }
    assert_eq!(world.typed().len(), 2);
}

#[tokio::test]
async fn an_entry_that_is_not_the_one_the_server_goes_by_now_is_not_undone() {
    let world = World::running(SHORT).await;
    let written = ban(STEVE, "forever", "Banned by an operator.");
    let asked = world.tell(Edit::Ban {
        who: steve(),
        reason: None,
    });
    world.sent(1).await;
    world.write(BANNED, &written);
    let undo = done(asked).await;
    // A newer one beside it, which the server takes.
    let newer = both(&written, &ban(STEVE, "forever", "by somebody else"));
    world.write(BANNED, &newer);
    assert_eq!(answer(world.tell_undo(&undo)).await, Told::Done(None));
    assert_eq!(world.typed(), ["minecraft:ban Steve"]);
}

// Only a server that is running is told anything.

#[tokio::test]
async fn nothing_is_sent_to_a_server_that_began_to_stop_meanwhile() {
    let world = World::new(ServerKind::Paper, "--ignore-stop", LONG)
        .with_lists()
        .await;
    world.write(OPS, "[{\"uu");
    let asked = world.tell(Edit::Op(steve()));
    tokio::time::sleep(Duration::from_millis(250)).await;
    let supervisor = world.supervisor.clone();
    let stop = tokio::spawn(async move { supervisor.stop("a").await });
    world
        .until(|state| matches!(state, RunState::Stopping { .. }))
        .await;
    world.write(OPS, "[]");
    let refused = asked.await.unwrap();
    assert!(matches!(refused, Err(Error::NotRunning(_))), "{refused:?}");
    assert_eq!(world.typed(), Vec::<String>::new());
    stop.abort();
    world.supervisor.kill("a").unwrap();
    world.off().await;
}

// What comes late to another number is taken back.

#[tokio::test]
async fn what_comes_late_to_another_number_is_taken_back() {
    let rows = [
        (Edit::Op(steve()), "op Steve", "deop Steve", OPS),
        (
            Edit::Allow(steve()),
            "whitelist add Steve",
            "whitelist remove Steve",
            WHITELIST,
        ),
    ];
    for (edit, command, back, file) in rows {
        let world = World::late(SHORT, LONG).await;
        let started = Instant::now();
        not_taken(world.tell(edit)).await;
        // The answer does not wait for what may still come.
        assert!(started.elapsed() < LONG);
        world.write(file, &listed(OTHER, ""));
        assert_eq!(
            world.sent(2).await,
            [format!("minecraft:{command}"), format!("minecraft:{back}")]
        );
        world.write(file, "[]");
    }
}

#[tokio::test]
async fn what_came_late_is_taken_out_of_the_files_of_a_server_that_ended() {
    let world = World::late(SHORT, LONG).await;
    not_taken(world.tell(Edit::Op(steve()))).await;
    world.write(OPS, &listed(OTHER, r#","level":4"#));
    world.server("exit 0");
    world.comes(OPS, "[]").await;
}

#[tokio::test]
async fn what_comes_late_is_watched_for_a_while_only() {
    let world = World::late(SHORT, Duration::from_millis(200)).await;
    not_taken(world.tell(Edit::Op(steve()))).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    world.write(OPS, &listed(OTHER, r#","level":4"#));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(world.typed(), ["minecraft:op Steve"]);
}

#[tokio::test]
async fn the_one_who_is_asked_for_next_is_not_taken_for_a_stranger() {
    let world = World::late(SHORT, LONG).await;
    not_taken(world.tell(Edit::Op(steve()))).await;
    let asked = world.tell(Edit::Op(account("Steve", OTHER)));
    world.sent(2).await;
    world.write(OPS, &listed(OTHER, r#","level":4"#));
    done(asked).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(world.typed().len(), 2);
}

// The game reads no names into a reason.

#[tokio::test]
async fn an_at_sign_is_typed_as_one_that_names_nobody() {
    let world = World::running(LONG).await;
    let asked = world.ban_with_ip(steve(), Some("mail a@b.c, @a"));
    assert_eq!(
        world.sent(2).await,
        [
            "minecraft:ban-ip Steve mail a\u{ff20}b.c, \u{ff20}a",
            "minecraft:ban Steve mail a\u{ff20}b.c, \u{ff20}a"
        ]
    );
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "a"));
    world.write(BANNED, &ban(STEVE, "forever", "mail a\u{ff20}b.c"));
    done(asked).await;
    world.log("Steve joined the game");
    world.there(&["Steve"]).await;
    let asked = world.kick("Steve", Some("@p"));
    assert_eq!(world.sent(3).await[2], "minecraft:kick Steve \u{ff20}p");
    world.log("Steve left the game");
    assert_eq!(answer(asked).await, Told::Done(None));
}

#[tokio::test]
async fn separators_of_lines_of_every_kind_are_refused() {
    let world = World::running(LONG).await;
    for separator in ['\u{2028}', '\u{2029}', '\u{85}'] {
        let reason = format!("a{separator}op Mallory");
        for asked in [
            world.tell(Edit::Ban {
                who: steve(),
                reason: Some(reason.clone()),
            }),
            world.kick("Steve", Some(&reason)),
            world.ban_with_ip(steve(), Some(&reason)),
        ] {
            let refused = asked.await.unwrap();
            assert!(
                matches!(refused, Err(Error::BadValue { .. })),
                "{refused:?}"
            );
        }
    }
    assert_eq!(world.typed(), Vec::<String>::new());
}

// Who is not there.

#[tokio::test]
async fn nobody_is_missing_where_the_server_says_who_is_there_now() {
    let world = World::answering(LONG).await;
    world.write("answers", "");
    assert_eq!(answer(world.kick("Steve", None)).await, Told::Done(None));
    let others = r#"{"players":{"max":20,"online":1,"sample":[{"name":"Alex"}]}}"#;
    world.write("answers", others);
    assert_eq!(answer(world.kick("Steve", None)).await, Told::Done(None));
    assert_eq!(world.typed(), Vec::<String>::new());
}

#[tokio::test]
async fn without_a_whole_answer_the_kick_is_sent() {
    // It gives no answer at all, one that names not all, and one that names
    // other things than players.
    let answers = [
        None,
        Some(r#"{"players":{"max":20,"online":2,"sample":[{"name":"Alex"}]}}"#),
        Some(r#"{"players":{"max":20,"online":1,"sample":[{"name":"Welcome!"}]}}"#),
    ];
    for answers in answers {
        let world = World::answering(SHORT).await;
        if let Some(answers) = answers {
            world.write("answers", answers);
        }
        not_taken(world.kick("Steve", None)).await;
        assert_eq!(world.typed(), ["minecraft:kick Steve"], "{answers:?}");
    }
}

#[tokio::test]
async fn a_kick_of_one_only_the_answer_names_is_done_by_the_answer() {
    let world = World::answering(LONG).await;
    let steve = r#"{"players":{"max":20,"online":1,"sample":[{"name":"Steve"}]}}"#;
    world.write("answers", steve);
    world.there(&["Steve"]).await;
    let asked = world.kick("Steve", None);
    world.sent(1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!asked.is_finished());
    world.write("answers", "");
    assert_eq!(answer(asked).await, Told::Done(None));
}

/// What another program says that has the port is no answer: neither before the kick is
/// sent nor after it.
#[tokio::test]
async fn nobody_is_missing_because_another_program_at_the_port_says_so() {
    for is_named in [false, true] {
        let world = World::running(SHORT).await;
        if is_named {
            world.log("Steve joined the game");
            world.there(&["Steve"]).await;
        }
        let listener = TcpListener::bind(("127.0.0.1", world.port)).await.unwrap();
        let (tell, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let other = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let json = br#"{"players":{"max":20,"online":0}}"#;
                let head = [json.len() as u8 + 2, 0, json.len() as u8];
                let _ = stream.write_all(&[&head, &json[..]].concat()).await;
                // Until who asked has read that and goes.
                let _ = stream.read_to_end(&mut Vec::new()).await;
                let _ = tell.send(());
            }
        });
        not_taken(world.kick("Steve", None)).await;
        assert_eq!(world.typed(), ["minecraft:kick Steve"], "{is_named}");
        assert!(asked.try_recv().is_ok(), "it was not asked");
        other.abort();
    }
}

/// Nor what somebody says of whom it is not known who it is: it could be another program.
#[tokio::test]
async fn nobody_is_missing_where_it_is_not_known_who_says_so() {
    let world = World::answering_unknown(SHORT).await;
    world.write("answers", "");
    not_taken(world.kick("Steve", None)).await;
    assert_eq!(world.typed(), ["minecraft:kick Steve"]);
}

// What is nothing a command takes is not said to be done either.

#[tokio::test]
async fn what_is_no_name_or_address_is_never_so_already() {
    let world = World::running(LONG).await;
    let odd = |name: &str| account(name, STEVE);
    for edit in [
        Edit::Deop(odd("@a")),
        Edit::Disallow(odd("a b")),
        Edit::Pardon(odd("")),
        Edit::PardonIp("example".into()),
    ] {
        let asked = world.tell(edit);
        assert_eq!(
            answer(asked).await,
            Told::NotTaken {
                said: Vec::new(),
                sent: false
            }
        );
    }
    // An address no command takes is one all the same.
    let asked = world.tell(Edit::PardonIp("::1".into()));
    assert_eq!(answer(asked).await, Told::Done(None));
    assert_eq!(world.typed(), Vec::<String>::new());
}

// A command that was taken in was sent, whatever became of writing it.

#[tokio::test]
async fn what_was_taken_in_by_a_console_that_closed_is_told_by_the_files() {
    for both in [false, true] {
        let world = World::new(ServerKind::Paper, "--close-input", LONG)
            .with_lists()
            .await;
        world.log_line_seen("closed").await;
        let asked = if both {
            world.ban_with_ip(steve(), None)
        } else {
            world.tell(Edit::Op(steve()))
        };
        // Whether a second one is still taken in is a matter of time.
        while world.typed().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if both {
            world.write(BANNED_IPS, &ip_ban("10.0.0.7", "a"));
            world.write(BANNED, &ban(STEVE, "forever", "a"));
        } else {
            world.write(OPS, &op(4, false));
        }
        done(asked).await;
        // What comes now is not even taken in.
        let refused = world.tell(Edit::Allow(steve())).await.unwrap();
        assert!(
            matches!(refused, Err(Error::ConsoleClosed(_))),
            "{refused:?}"
        );
    }
}

// The watch for what comes late.

#[tokio::test]
async fn nothing_is_taken_back_once_the_time_of_the_watch_is_up() {
    let late = Duration::from_millis(500);
    let world = World::late(SHORT, late).await;
    not_taken(world.tell(Edit::Op(steve()))).await;
    world.write(OPS, &listed(OTHER, r#","level":4"#));
    // Nothing runs meanwhile: the next look is after the end.
    std::thread::sleep(late * 2);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(world.typed(), ["minecraft:op Steve"]);
}

#[tokio::test]
async fn a_watch_does_not_act_after_waiting_past_its_end_for_the_turn() {
    let world = World::late(SHORT, Duration::from_secs(1)).await;
    not_taken(world.tell(Edit::Op(steve()))).await;
    let (kick, _held) = world.hold_the_turn().await;
    world.write(OPS, &listed(OTHER, r#","level":4"#));
    let _ = kick.await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(world.typed_for_lists(), ["minecraft:op Steve"]);
}

#[tokio::test]
async fn a_watch_leaves_the_files_of_a_later_run_alone() {
    let world = World::late(SHORT, LONG).await;
    not_taken(world.tell(Edit::Op(steve()))).await;
    let (kick, _held) = world.hold_the_turn().await;
    let theirs = listed(OTHER, r#","level":4"#);
    world.write(OPS, &theirs);
    // The watch waits for the turn while the server is run once more.
    tokio::time::sleep(Duration::from_millis(200)).await;
    world.supervisor.stop("a").await.unwrap();
    let port = free_port();
    let settings = format!("server-ip=127.0.0.1\nserver-port={port}\n");
    world.write(PROPERTIES, &settings);
    world.start().await;
    world.supervisor.stop("a").await.unwrap();
    let _ = kick.await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(world.text(OPS), theirs);
}

#[tokio::test]
async fn a_watch_sends_no_name_where_the_one_who_was_meant_has_it_too() {
    let world = World::late(SHORT, LONG).await;
    not_taken(world.tell(Edit::Op(steve()))).await;
    let both = both(
        &listed(STEVE, r#","level":4"#),
        &listed(OTHER, r#","level":4"#),
    );
    world.write(OPS, &both);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(world.typed(), ["minecraft:op Steve"]);
    assert_eq!(world.text(OPS), both);
}

#[tokio::test]
async fn asking_for_another_number_leaves_the_rest_watched() {
    let world = World::late(SHORT, LONG).await;
    not_taken(world.tell(Edit::Op(steve()))).await;
    // A third one comes late, and another is asked for before the watch saw it.
    let third = "00000000-0000-0000-0000-0000000000c3";
    world.write(OPS, &listed(third, r#","level":4"#));
    let asked = world.tell(Edit::Op(account("Steve", OTHER)));
    world.sent(2).await;
    not_taken(asked).await;
    assert_eq!(world.sent(3).await[2], "minecraft:deop Steve");
    world.write(OPS, "[]");
}

// An address that was replaced is not the one that came.

#[tokio::test]
async fn an_address_is_only_pardoned_while_its_entry_is_the_one_that_came() {
    let world = World::running(LONG).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "a"));
    world.write(BANNED, &ban(OTHER, "forever", "a"));
    world.sent(3).await;
    // Somebody bans it anew while the account is pardoned.
    let theirs = ip_ban("10.0.0.7", "theirs");
    world.write(BANNED_IPS, &theirs);
    world.write(BANNED, "[]");
    not_taken(asked).await;
    assert_eq!(world.typed().len(), 3);
    assert_eq!(world.text(BANNED_IPS), theirs);
}

#[tokio::test]
async fn nor_is_it_taken_out_of_the_files_of_a_server_that_ended() {
    let world = World::running(LONG).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "a"));
    world.write(BANNED, &ban(OTHER, "forever", "a"));
    world.sent(3).await;
    let theirs = ip_ban("10.0.0.7", "theirs");
    world.write(BANNED_IPS, &theirs);
    world.server("exit 0");
    not_taken(asked).await;
    assert_eq!(world.text(BANNED), "[]");
    assert_eq!(world.text(BANNED_IPS), theirs);
}

#[tokio::test]
async fn one_who_was_listed_before_does_not_keep_a_late_stranger() {
    let world = World::late(SHORT, LONG).await;
    let third = "00000000-0000-0000-0000-0000000000c3";
    let theirs = listed(third, r#","level":4"#);
    world.write(OPS, &theirs);
    // Not asked for, then or since.
    not_taken(world.tell(Edit::Op(steve()))).await;
    let came = both(&theirs, &listed(OTHER, r#","level":4"#));
    world.write(OPS, &came);
    assert_eq!(world.sent(2).await[1], "minecraft:deop Steve");
    world.write(OPS, &theirs);
}

// Whether anything was sent, which a screen says in its own words.

#[tokio::test]
async fn a_command_that_nothing_is_said_to_was_sent_all_the_same() {
    let world = World::not_reading(SHORT).await;
    for asked in [world.tell(Edit::Op(steve())), world.kick("Steve", None)] {
        let told = answer(asked).await;
        assert_eq!(
            told,
            Told::NotTaken {
                said: Vec::new(),
                sent: true
            }
        );
    }
    // What no command says of that one is not sent at all.
    let asked = world.tell(Edit::Deop(account("a b", STEVE)));
    assert_eq!(
        answer(asked).await,
        Told::NotTaken {
            said: Vec::new(),
            sent: false
        }
    );
}

#[tokio::test]
async fn an_undo_that_stops_at_its_second_command_has_sent_the_first() {
    let world = World::running(LONG).await;
    let asked = world.ban_with_ip(steve(), None);
    world.sent(2).await;
    world.write(BANNED_IPS, &ip_ban("10.0.0.7", "a"));
    world.write(BANNED, &ban(STEVE, "forever", "a"));
    let undo = done(asked).await;
    // Another number is listed under the name by now: a pardon by name could
    // take that one, so none is sent for the player.
    let another = ban(OTHER, "forever", "b");
    world.write(BANNED, &both(&ban(STEVE, "forever", "a"), &another));
    let asked = world.tell_undo(&undo);
    world.sent(3).await;
    world.write(BANNED_IPS, "[]");
    let told = answer(asked).await;
    assert!(
        matches!(told, Told::NotTaken { sent: true, .. }),
        "{told:?}"
    );
    assert_eq!(world.typed().len(), 3);
}

/// What the game answers when it is asked who is there.
const NOBODY_THERE: &str = "There are 0 of a max of 20 players online: ";

/// An Arclight that runs, with all its lists empty. Which commands it takes is
/// what the test has it answer.
async fn arclight() -> World {
    let world = World::new(ServerKind::Arclight, "", LONG);
    world.with_lists().await
}

/// An operator's entry, as the server writes it for Steve.
fn steve_is_op(world: &World) {
    world.write(OPS, &listed(STEVE, r#","level":4"#));
}

#[tokio::test]
async fn an_arclight_that_answers_after_the_prefix_is_told_with_it_and_asked_once() {
    let world = arclight().await;
    let op = world.tell(Edit::Op(steve()));
    assert_eq!(world.sent(1).await, ["minecraft:list"]);
    world.log(NOBODY_THERE);
    assert_eq!(world.sent(2).await[1], "minecraft:op Steve");
    steve_is_op(&world);
    done(op).await;

    let allow = world.tell(Edit::Allow(steve()));
    assert_eq!(world.sent(3).await[2], "minecraft:whitelist add Steve");
    world.write(WHITELIST, &listed(STEVE, ""));
    done(allow).await;
}

#[tokio::test]
async fn an_arclight_that_is_silent_to_the_prefix_is_told_without_it_in_every_way() {
    let world = arclight().await;
    let op = world.tell(Edit::Op(steve()));
    assert_eq!(world.sent(1).await, ["minecraft:list"]);
    let asked = Instant::now();
    assert_eq!(world.sent(2).await[1], "list");
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );
    world.log(NOBODY_THERE);
    // One answer alone could be the late one to the first: both are asked again.
    assert_eq!(world.sent(4).await[2..], ["minecraft:list", "list"]);
    world.log(NOBODY_THERE);
    assert_eq!(world.sent(5).await[4], "op Steve");
    steve_is_op(&world);
    let back = done(op).await;

    let undone = world.tell_undo(&back);
    assert_eq!(world.sent(6).await[5], "deop Steve");
    world.write(OPS, "[]");
    answer(undone).await;

    // Given to another number, which is taken back.
    let op = world.tell(Edit::Op(steve()));
    assert_eq!(world.sent(7).await[6], "op Steve");
    world.write(OPS, &listed(OTHER, r#","level":4"#));
    assert_eq!(world.sent(8).await[7], "deop Steve");
    world.write(OPS, "[]");
    answer(op).await;

    world.log("Steve joined the game");
    world.there(&["Steve"]).await;
    let gone = world.kick("Steve", None);
    assert_eq!(world.sent(9).await[8], "kick Steve");
    world.log("Steve left the game");
    assert_eq!(answer(gone).await, Told::Done(None));

    let banned = world.ban_with_ip(steve(), None);
    assert_eq!(world.sent(11).await[9..], ["ban-ip Steve", "ban Steve"]);
    world.write(BANNED, &listed(STEVE, ""));
    world.write(BANNED_IPS, r#"[{"ip": "10.0.0.7"}]"#);
    done(banned).await;
}

// The answer to the first question comes just after its time, and that to the
// second not soon after it.
#[tokio::test]
async fn one_late_answer_does_not_make_an_arclight_one_of_bare_commands() {
    let world = arclight().await;
    let op = world.tell(Edit::Op(steve()));
    assert_eq!(world.sent(2).await, ["minecraft:list", "list"]);
    world.log(NOBODY_THERE);
    assert_eq!(world.sent(3).await[2], "minecraft:list");
    // It has caught up and answers the prefix: nothing is kept of either.
    world.log(NOBODY_THERE);
    assert_eq!(world.sent(4).await[3], "minecraft:op Steve");
    steve_is_op(&world);
    done(op).await;

    let allow = world.tell(Edit::Allow(steve()));
    assert_eq!(world.sent(5).await[4], "minecraft:list");
    world.log(NOBODY_THERE);
    assert_eq!(world.sent(6).await[5], "minecraft:whitelist add Steve");
    world.write(WHITELIST, &listed(STEVE, ""));
    done(allow).await;
}

#[tokio::test]
async fn an_arclight_that_hangs_is_not_taken_for_one_that_drops_the_prefix() {
    let world = arclight().await;
    let op = world.tell(Edit::Op(steve()));
    assert_eq!(world.sent(2).await, ["minecraft:list", "list"]);
    // It answers both at once, now that it goes on.
    world.log(NOBODY_THERE);
    world.log(NOBODY_THERE);
    assert_eq!(world.sent(3).await[2], "minecraft:op Steve");
    steve_is_op(&world);
    done(op).await;
}

#[tokio::test]
async fn an_arclight_that_answers_neither_is_told_as_before_and_asked_again_later() {
    let world = arclight().await;
    let op = world.tell(Edit::Op(steve()));
    assert_eq!(world.sent(1).await, ["minecraft:list"]);
    // What someone writes in the chat is no answer.
    world.log("<Steve> There are 0 of a max of 20 players online: ");
    let typed = world.sent(3).await;
    assert_eq!(typed, ["minecraft:list", "list", "minecraft:op Steve"]);
    steve_is_op(&world);
    done(op).await;

    let allow = world.tell(Edit::Allow(steve()));
    assert_eq!(world.sent(4).await[3], "minecraft:list");
    world.log(NOBODY_THERE);
    assert_eq!(world.sent(5).await[4], "minecraft:whitelist add Steve");
    world.write(WHITELIST, &listed(STEVE, ""));
    done(allow).await;
}

#[tokio::test]
async fn two_changes_at_once_ask_an_arclight_once() {
    let world = arclight().await;
    let op = world.tell(Edit::Op(steve()));
    let allow = world.tell(Edit::Allow(steve()));
    assert_eq!(world.sent(1).await, ["minecraft:list"]);
    world.log(NOBODY_THERE);
    world.sent(2).await;
    steve_is_op(&world);
    world.write(WHITELIST, &listed(STEVE, ""));
    answer(op).await;
    answer(allow).await;
    let typed = world.typed();
    let asked = typed.iter().filter(|command| command.ends_with("list"));
    assert_eq!(asked.count(), 1, "{typed:?}");
}

#[tokio::test]
async fn a_new_run_of_an_arclight_is_asked_again() {
    let world = arclight().await;
    let op = world.tell(Edit::Op(steve()));
    world.sent(1).await;
    world.log(NOBODY_THERE);
    world.sent(2).await;
    steve_is_op(&world);
    done(op).await;

    world.supervisor.stop("a").await.unwrap();
    world.off().await;
    world.start().await;
    let allow = world.tell(Edit::Allow(steve()));
    let start = Instant::now();
    while world.typed().last().map(String::as_str) != Some("minecraft:list") {
        assert!(start.elapsed() < PATIENCE, "{:?}", world.typed());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    world.log(NOBODY_THERE);
    world.write(WHITELIST, &listed(STEVE, ""));
    answer(allow).await;
}

/// A server without accounts that runs, with all its lists empty.
async fn without_accounts(kind: ServerKind, args: &str, limit: Duration) -> World {
    let world = World::new(kind, args, limit);
    world.set("online-mode=false");
    world.with_lists().await
}

/// Who has never been on such a server, with the number it makes of the name.
fn newcomer() -> Account {
    Account {
        name: "Nobody".to_string(),
        uuid: offline_uuid("Nobody"),
    }
}

/// A list with the one of this name, by the number of just that spelling.
fn entry_named(name: &str) -> String {
    let uuid = offline_uuid(name);
    format!(r#"[{{"uuid":"{uuid}","name":"{name}","level":4}}]"#)
}

#[tokio::test]
async fn a_new_name_the_game_gives_another_number_is_told_apart() {
    let world = without_accounts(ServerKind::Vanilla, "", LONG).await;
    let rows = [
        (Edit::Op(newcomer()), OPS, "deop nobody"),
        (
            Edit::Allow(newcomer()),
            WHITELIST,
            "whitelist remove nobody",
        ),
        (
            Edit::Ban {
                who: newcomer(),
                reason: None,
            },
            BANNED,
            "pardon nobody",
        ),
    ];
    for (at, (edit, file, back)) in rows.into_iter().enumerate() {
        let asked = world.tell(edit);
        world.sent(2 * at + 1).await;
        world.write(file, &entry_named("nobody"));
        assert_eq!(world.sent(2 * at + 2).await[2 * at + 1], back);
        world.write(file, "[]");
        assert_eq!(answer(asked).await, Told::NewName, "{back}");
    }
}

#[tokio::test]
async fn a_new_name_the_server_only_complains_of_is_told_apart() {
    let world = without_accounts(ServerKind::Fabric, "", SHORT).await;
    let asked = world.tell(Edit::Allow(newcomer()));
    world.sent(1).await;
    world.log("Couldn't find profile with name: Nobody");
    assert_eq!(answer(asked).await, Told::NewName);
}

#[tokio::test]
async fn a_server_that_says_nothing_of_a_new_name_is_only_silent() {
    let world = without_accounts(ServerKind::Vanilla, "--read-when go", SHORT).await;
    let told = answer(world.tell(Edit::Op(newcomer()))).await;
    let silent = Told::NotTaken {
        said: Vec::new(),
        sent: true,
    };
    assert_eq!(told, silent);
}

#[tokio::test]
async fn what_is_not_taken_for_another_reason_stays_as_it_was_told() {
    let is_not_taken = |told: Told, of: &str| {
        assert!(
            matches!(told, Told::NotTaken { sent: true, .. }),
            "{of}: {told:?}"
        );
    };
    // Paper takes a name as it is typed.
    let paper = without_accounts(ServerKind::Paper, "", SHORT).await;
    is_not_taken(answer(paper.tell(Edit::Op(newcomer()))).await, "paper");

    // With accounts the number is not made of the name.
    let accounts = World::new(ServerKind::Vanilla, "", SHORT)
        .with_lists()
        .await;
    is_not_taken(answer(accounts.tell(Edit::Op(steve()))).await, "accounts");

    // Who has been there the game knows.
    let seen = without_accounts(ServerKind::Vanilla, "", SHORT).await;
    seen.write("usercache.json", &entry_named("Nobody"));
    is_not_taken(answer(seen.tell(Edit::Op(newcomer()))).await, "seen");

    // What it gave to another one is still there: that is not to be hidden.
    let kept = without_accounts(ServerKind::Vanilla, "", SHORT).await;
    let asked = kept.tell(Edit::Op(newcomer()));
    kept.sent(1).await;
    kept.write(OPS, &entry_named("nobody"));
    is_not_taken(answer(asked).await, "kept");
}

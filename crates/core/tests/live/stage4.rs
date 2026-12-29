//! Players and the connection from outside, with real servers:
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --release --test live -- --ignored --test-threads=1 stage4::
//!
//! One trial for each thing the design says to look at, so that one can be run
//! alone, and one real server at a time. What a trial finds to be other than the
//! design or the app says is noted and the trial goes on; it fails at its end and
//! its folder stays.
//!
//! The servers listen on 127.0.0.1 only, and so does Geyser. Nobody joins: the
//! players are Notch and jeb_, whose numbers are known, and names that nobody
//! has. The app asks Mojang, ipify.org and mcstatus.io nowhere here: stand-ins on
//! 127.0.0.1 answer. The servers ask Mojang for the names of their commands, and
//! the trials fetch the plugins from their publishers.

use super::*;

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use mcsm_core::http::{Artifact, Hash};
use mcsm_core::people::lists::{self, Edit, List, Lists, Undo};
use mcsm_core::people::live::Told;
use mcsm_core::people::{Account, Found, Names, offline_uuid, people, whitelist_by_default};
use mcsm_core::reach::{self, Holder, Lookout, News, Outside, Proto, ServerSays, Started};
use mcsm_core::run::ConsoleLine;
use serde_json::Value as Json;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// How much memory each server of these trials gets.
const MB: u32 = 1024;
/// Players who exist, and their numbers.
const NOTCH: (&str, &str) = ("Notch", "069a79f4-44e9-4726-a5be-fca90e38aaf5");
const JEB: (&str, &str) = ("jeb_", "853c80ef-3c37-49fd-aa49-938b674adae6");
/// Names nobody has.
const NOBODY: &str = "mcsm_nobody_1";
const NOBODY_TOO: &str = "mcsm_Nobody_2";
/// A reason with what the game would put a name in the place of.
const REASON: &str = "시험 이유 @a";
/// The reason as a command writes it.
const TYPED: &str = "시험 이유 ＠a";
/// An address kept for documents, which no one has.
const IP: &str = "192.0.2.1";
const OTHER_IP: &str = "192.0.2.9";
/// Addresses of the home as the stand-in for ipify says them, as in `reach.rs`.
const HOME: &str = "93.184.216.34";
const MOVED: &str = "93.184.216.35";

fn account(of: (&str, &str)) -> Account {
    Account {
        name: of.0.to_string(),
        uuid: Uuid::parse_str(of.1).unwrap(),
    }
}

/// `live` with a cache that all these trials share, one of them at a time.
async fn live4<F>(name: &str, plain: bool, body: impl FnOnce(Arc<World>) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    static ONE: Semaphore = Semaphore::const_new(1);
    let _one = ONE.acquire().await.unwrap();
    let cache = Common::get().dir.join("stage4-cache");
    live_sharing(name, plain, Some(cache), body).await;
}

struct Trial {
    world: Arc<World>,
    id: String,
    dir: PathBuf,
    kind: ServerKind,
    wrong: Mutex<Vec<String>>,
}

/// How a change is made: by a command of the running server, or in the files.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    Command,
    Files,
}

impl Trial {
    async fn new(
        world: Arc<World>,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Trial {
        let order = Order {
            loader,
            ..order(kind, game, MB)
        };
        let installed = world.install(order).await;
        let Server { dir, config } = installed.server;
        Trial {
            world,
            id: config.id,
            dir,
            kind,
            wrong: Mutex::default(),
        }
    }

    fn note(&self, text: impl AsRef<str>) {
        self.world.note(text);
    }

    fn check(&self, is_so: bool, what: impl AsRef<str>) -> bool {
        let what = what.as_ref();
        if is_so {
            self.note(format!("as expected: {what}"));
        } else {
            self.note(format!("NOT AS EXPECTED: {what}"));
            self.note(format!("  console:\n{}", self.world.tail(&self.id)));
            self.wrong.lock().unwrap().push(what.to_string());
        }
        is_so
    }

    /// Fails if anything was not as expected: the folder of the trial stays then.
    fn end(self) {
        let wrong = self.wrong.into_inner().unwrap();
        assert!(wrong.is_empty(), "not as expected: {wrong:#?}");
    }

    fn lines_since(&self, seq: u64) -> Vec<ConsoleLine> {
        let (lines, _) = self.world.supervisor.console(&self.id);
        lines.into_iter().filter(|line| line.seq > seq).collect()
    }

    fn last_line(&self) -> u64 {
        let (lines, _) = self.world.supervisor.console(&self.id);
        lines.last().map_or(0, |line| line.seq)
    }

    /// Waits for a line of the server that holds `part`.
    async fn line(&self, since: u64, part: &str, limit: Duration) -> Option<String> {
        let start = Instant::now();
        loop {
            let found = self
                .lines_since(since)
                .into_iter()
                .find(|line| line.level != Level::Input && line.text.contains(part));
            if found.is_some() || start.elapsed() > limit {
                return found.map(|line| line.text);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn start(&self) {
        let before = self.last_line();
        let took = self.world.start(&self.id).await;
        // Some count as on before they take commands.
        let done = self.line(before, "Done (", START_LIMIT).await;
        assert!(done.is_some(), "it does not say that it is done");
        self.note(format!("started in {}", seconds(took)));
    }

    async fn stop(&self) {
        self.world.stop(&self.id).await;
    }

    /// Types a command and gives what the server says in the two seconds after.
    async fn say(&self, command: &str) -> Vec<String> {
        let before = self.last_line();
        self.world.supervisor.send(&self.id, command).unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        let lines = self.lines_since(before).into_iter();
        let said: Vec<String> = lines
            .filter(|line| line.level != Level::Input)
            .map(|line| line.text)
            .collect();
        self.note(format!("`{command}` says {said:?}"));
        said
    }

    fn raw(&self, list: List) -> String {
        std::fs::read_to_string(self.dir.join(list.file())).unwrap_or_default()
    }

    fn read(&self) -> Lists {
        lists::read(&self.dir).unwrap()
    }

    fn holds(&self, edit: &Edit) -> bool {
        lists::holds(&self.dir, edit).unwrap_or(false)
    }

    /// The entries of a list as they read.
    fn entries(&self, list: List) -> Vec<Json> {
        let text = self.raw(list);
        serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default()
    }

    /// The entry of a player or an address, without the time it was made.
    fn entry_of(&self, list: List, key: &str, is: &str) -> Option<Json> {
        let entries = self.entries(list);
        let mut found = entries.into_iter().find(|entry| entry[key] == is)?;
        if let Some(fields) = found.as_object_mut() {
            fields.remove("created");
        }
        Some(found)
    }

    /// Makes a change and notes how long it took to be in the files.
    async fn change(&self, way: Way, edit: &Edit) -> Option<Undo> {
        let start = Instant::now();
        let undo = match way {
            Way::Command => match self.world.supervisor.tell_lists(&self.id, edit).await {
                Ok(Told::Done(undo)) => undo,
                other => {
                    self.check(false, format!("{edit:?} by command: {other:?}"));
                    return None;
                }
            },
            Way::Files => match self.world.supervisor.edit_lists(&self.id, edit) {
                Ok(undo) => undo,
                Err(error) => {
                    self.check(false, format!("{edit:?} in the files: {error:?}"));
                    return None;
                }
            },
        };
        // The switch that is so already has nothing to take back.
        let has_way_back = undo.is_some() || matches!(edit, Edit::WhitelistOn(_));
        self.check(
            self.holds(edit) && has_way_back,
            format!(
                "{way:?} {} in {}, with a way back",
                named(edit),
                seconds(start.elapsed())
            ),
        );
        undo
    }

    async fn back(&self, way: Way, undo: &Undo) {
        match way {
            Way::Command => {
                if !self.check(undo.can_be_told(), "a command can take it back") {
                    return;
                }
                let told = self.world.supervisor.tell_undo(&self.id, undo).await;
                let done = matches!(told, Ok(Told::Done(_)));
                self.check(done, format!("taken back by command: {told:?}"));
            }
            Way::Files => {
                let done = self.world.supervisor.undo_lists(&self.id, undo);
                self.check(done.is_ok(), format!("taken back in the files: {done:?}"));
            }
        }
    }

    /// Puts an entry in and takes it back, takes it out and takes that back, and
    /// leaves the list as it was before.
    async fn round(&self, way: Way, put: Edit, take: Edit, list: List, key: &str, is: &str) {
        let what = named(&put);
        let Some(undo) = self.change(way, &put).await else {
            return;
        };
        let in_it = self.entry_of(list, key, is);
        self.back(way, &undo).await;
        self.check(
            self.entry_of(list, key, is).is_none(),
            format!("{way:?}: the way back of {what} takes it out"),
        );
        self.change(way, &put).await;
        let Some(undo) = self.change(way, &take).await else {
            return;
        };
        self.check(
            self.entry_of(list, key, is).is_none(),
            format!("{way:?}: {} takes it out", named(&take)),
        );
        self.back(way, &undo).await;
        let again = self.entry_of(list, key, is);
        self.check(
            again == in_it,
            format!(
                "{way:?}: the way back of {} brings {again:?}, as {in_it:?}",
                named(&take)
            ),
        );
        self.change(way, &take).await;
    }

    /// The switch of the whitelist, turned and taken back.
    async fn switch(&self, way: Way) {
        let was = self.read().whitelist_on;
        for on in [true, false] {
            let edit = Edit::WhitelistOn(on);
            let undo = match way {
                Way::Command => {
                    let told = self.world.supervisor.tell_lists(&self.id, &edit).await;
                    match told {
                        Ok(Told::Done(undo)) => undo,
                        other => {
                            self.check(false, format!("switch {on} by command: {other:?}"));
                            continue;
                        }
                    }
                }
                Way::Files => self.world.supervisor.edit_lists(&self.id, &edit).unwrap(),
            };
            self.check(
                self.read().whitelist_on == Some(on),
                format!("{way:?}: the whitelist reads {on}"),
            );
            // Nothing to take back where it was so already.
            if let Some(undo) = undo {
                self.back(way, &undo).await;
                self.check(
                    self.read().whitelist_on == Some(!on),
                    format!("{way:?}: the way back turns it to {}", !on),
                );
            }
        }
        self.note(format!("the whitelist was {was:?} before the switch"));
    }

    /// The four lists, each put in, taken out and taken back.
    async fn all_lists(&self, way: Way) {
        let notch = account(NOTCH);
        let jeb = account(JEB);
        let ip: IpAddr = IP.parse().unwrap();
        let name = |who: &Account| who.name.clone();
        self.round(
            way,
            Edit::Op(jeb.clone()),
            Edit::Deop(jeb.clone()),
            List::Ops,
            "name",
            &name(&jeb),
        )
        .await;
        self.round(
            way,
            Edit::Allow(jeb.clone()),
            Edit::Disallow(jeb.clone()),
            List::Whitelist,
            "name",
            &name(&jeb),
        )
        .await;
        let ban = Edit::Ban {
            who: notch.clone(),
            reason: Some(REASON.to_string()),
        };
        self.round(
            way,
            ban,
            Edit::Pardon(notch.clone()),
            List::Banned,
            "name",
            &name(&notch),
        )
        .await;
        let ban_ip = Edit::BanIp {
            ip,
            reason: Some(REASON.to_string()),
        };
        self.round(
            way,
            ban_ip,
            Edit::PardonIp(IP.to_string()),
            List::BannedIps,
            "ip",
            IP,
        )
        .await;
        self.switch(way).await;
    }

    /// What is left in the lists, to be looked at again after a restart.
    async fn leave(&self, way: Way, ip: &str) {
        let ip_address: IpAddr = ip.parse().unwrap();
        for edit in [
            Edit::Op(account(NOTCH)),
            Edit::Allow(account(JEB)),
            Edit::Ban {
                who: account(JEB),
                reason: Some(REASON.to_string()),
            },
            Edit::BanIp {
                ip: ip_address,
                reason: Some(REASON.to_string()),
            },
            Edit::WhitelistOn(true),
        ] {
            self.change(way, &edit).await;
        }
    }

    /// Takes all out of the lists again, and turns the whitelist off.
    async fn clear(&self, way: Way, ip: &str) {
        for edit in [
            Edit::Deop(account(NOTCH)),
            Edit::Disallow(account(JEB)),
            Edit::Pardon(account(JEB)),
            Edit::PardonIp(ip.to_string()),
            Edit::WhitelistOn(false),
        ] {
            self.change(way, &edit).await;
        }
    }

    /// The reasons as the files have them now.
    fn reasons(&self) -> (Option<String>, Option<String>) {
        let lists = self.read();
        let banned = lists.banned.first().and_then(|ban| ban.reason.clone());
        let ips = lists.banned_ips.first().and_then(|ban| ban.reason.clone());
        (banned, ips)
    }

    /// Stops and starts the server again and looks at the lists then.
    async fn restart_keeps(&self, when: &str) {
        let before = untimed(self.read());
        self.stop().await;
        let stopped = untimed(self.read());
        self.check(stopped == before, format!("{when}: a stop keeps the lists"));
        self.start().await;
        let after = untimed(self.read());
        self.check(
            after == before,
            format!("{when}: after a restart the lists are as before: {after:?}"),
        );
        let banned = self.say("banlist").await.join("\n");
        for name in before.banned.iter().map(|ban| &ban.who.name) {
            self.check(
                banned.contains(name.as_str()),
                format!("{when}: `banlist` names {name}"),
            );
        }
        let listed = self.say("whitelist list").await.join("\n");
        for who in &before.whitelist {
            self.check(
                listed.contains(&who.name),
                format!("{when}: `whitelist list` names {}", who.name),
            );
        }
    }

    /// How the server writes the lists it rewrites, against what the app wrote
    /// into empty ones with the server off.
    async fn shapes(&self) {
        let notch = account(NOTCH);
        let jeb = account(JEB);
        let lists = [List::Ops, List::Whitelist, List::Banned, List::BannedIps];
        // Empty lists, as the app leaves them or as none was there.
        for edit in [
            Edit::Deop(notch.clone()),
            Edit::Deop(jeb.clone()),
            Edit::Disallow(jeb.clone()),
            Edit::Disallow(notch.clone()),
            Edit::Pardon(jeb.clone()),
            Edit::Pardon(notch.clone()),
            Edit::PardonIp(IP.to_string()),
            Edit::PardonIp(OTHER_IP.to_string()),
        ] {
            if !self.holds(&edit) {
                self.change(Way::Files, &edit).await;
            }
        }
        for list in lists {
            let _ = std::fs::remove_file(self.dir.join(list.file()));
        }
        for edit in [
            Edit::Op(jeb.clone()),
            Edit::Allow(jeb.clone()),
            Edit::Ban {
                who: jeb.clone(),
                reason: Some("shape".to_string()),
            },
            Edit::BanIp {
                ip: OTHER_IP.parse().unwrap(),
                reason: Some("shape".to_string()),
            },
        ] {
            self.change(Way::Files, &edit).await;
        }
        let by_app: Vec<String> = lists.iter().map(|&list| self.raw(list)).collect();
        for (list, text) in lists.iter().zip(&by_app) {
            self.note(format!("the app writes {}:\n{text}", list.file()));
        }
        self.start().await;
        // Each command of the game writes its whole list anew.
        for command in [
            "op Notch",
            "whitelist add Notch",
            "ban Notch shape",
            &format!("ban-ip {IP} shape"),
        ] {
            let command = self.typed(command);
            self.say(&command).await;
        }
        for (list, text) in lists.iter().zip(&by_app) {
            let by_game = self.raw(*list);
            self.note(format!("the game writes {}:\n{by_game}", list.file()));
            self.check(
                shape(&by_game).contains(entry_shape(text).as_str()),
                format!(
                    "{}: the game writes entries in the shape the app does",
                    list.file()
                ),
            );
            // The app's entry, as the game has written it anew.
            let entry = text
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim();
            self.check(
                without_time(&by_game).contains(&without_time(entry)),
                format!(
                    "{}: the game keeps the app's entry to the byte, but for its time",
                    list.file()
                ),
            );
        }
        for command in [
            "deop Notch",
            "whitelist remove Notch",
            "pardon Notch",
            &format!("pardon-ip {IP}"),
        ] {
            let command = self.typed(command);
            self.say(&command).await;
        }
        self.stop().await;
    }

    /// A command as the trial types it itself: with `minecraft:` on Paper, where
    /// a plugin could stand in its place, and bare everywhere else. Arclight
    /// 26.1.2 drops the form with it, which the trial has to get past to see how
    /// the game writes.
    fn typed(&self, command: &str) -> String {
        match self.kind {
            ServerKind::Paper => format!("minecraft:{command}"),
            _ => command.to_string(),
        }
    }

    /// Settings that are written with the server off.
    fn set(&self, key: &str, value: &str) {
        let file = properties_file(&self.dir, self.kind);
        let changes = [entry(key, Value::Text(value.to_string()))];
        config::save(&self.dir, &file, &changes).unwrap();
    }

    /// OP by the app for a name that the running server, which has no accounts,
    /// has not seen. Paper takes it as typed, and so does every server a name
    /// in lower case that no account has. For any other the game takes another
    /// number, and the app says it can be added once the server is off.
    async fn op_without_accounts(&self, name: &str, is_as_typed: bool) {
        let who = Account {
            name: name.to_string(),
            uuid: offline_uuid(name),
        };
        let edit = Edit::Op(who.clone());
        let told = self.world.supervisor.tell_lists(&self.id, &edit).await;
        let is_given = is_as_typed || self.kind == ServerKind::Paper;
        let is_told = match told {
            Ok(Told::Done(Some(_))) => is_given,
            Ok(Told::NewName) => !is_given,
            _ => false,
        };
        self.check(
            is_told,
            format!("without accounts, OP for {name} on the running server: {told:?}"),
        );
        let left: Vec<(String, Uuid)> = self
            .read()
            .ops
            .into_iter()
            .filter(|op| op.who.name.eq_ignore_ascii_case(name))
            .map(|op| (op.who.name, op.who.uuid))
            .collect();
        self.note(format!("operators of the name {name}: {left:?}"));
        self.check(
            left.iter().all(|(_, uuid)| *uuid == who.uuid) && left.is_empty() != is_given,
            format!("the list holds {name} by its own number, or not at all"),
        );
    }

    /// A server without accounts: the numbers it makes of names against the
    /// app's.
    async fn without_accounts(&self) {
        self.set("online-mode", "false");
        self.start().await;
        // What the game itself makes of a name with capitals that nobody had.
        let command = self.typed(&format!("op {NOBODY_TOO}"));
        self.say(&command).await;
        for op in self.read().ops {
            if op.who.name.eq_ignore_ascii_case(NOBODY_TOO) {
                self.note(format!(
                    "the game lists {} as {}; the number of {NOBODY_TOO} is {}",
                    op.who.name,
                    op.who.uuid,
                    offline_uuid(NOBODY_TOO)
                ));
            }
        }
        // The app's own way: a name in lower case, one with capitals and one that
        // an account has.
        for (name, is_as_typed) in [
            ("mcsm_nobody_5", true),
            ("mcsm_Nobody_3", false),
            ("Dinnerbone", false),
        ] {
            self.op_without_accounts(name, is_as_typed).await;
        }
        let who = Account {
            name: NOBODY.to_string(),
            uuid: offline_uuid(NOBODY),
        };
        self.change(Way::Command, &Edit::Allow(who.clone())).await;
        self.stop().await;

        // The app's own way of finding a name, which asks no one here.
        let names = Names::new(self.world.ctx.http.clone()).with_base("http://127.0.0.1:9".into());
        let found = names.find(&self.dir, "mcsm_other").await.unwrap();
        let other = Account {
            name: "mcsm_other".to_string(),
            uuid: offline_uuid("mcsm_other"),
        };
        self.check(
            found == Found::Account(other.clone()),
            format!("off, without accounts, the app finds {found:?}"),
        );
        let ban = Edit::Ban {
            who: other.clone(),
            reason: Some("offline".to_string()),
        };
        self.change(Way::Files, &ban).await;
        self.start().await;
        let banned = self.say("banlist").await.join("\n");
        self.check(
            banned.contains(&other.name),
            "the game has the app's ban of a made-up name",
        );
        let command = self.typed(&format!("pardon {}", other.name));
        let said = self.say(&command).await;
        self.check(
            said.iter().any(|line| line.contains("Unbanned")),
            "the game lifts that ban",
        );
        let shown = people(&self.dir, &[]).unwrap();
        self.note(format!(
            "people without accounts: {:?}",
            shown
                .persons
                .iter()
                .map(|p| (&p.name, p.op, p.allowed, p.trusted))
                .collect::<Vec<_>>()
        ));
        self.stop().await;
        self.set("online-mode", "true");
    }

    /// A name nobody has on a server with accounts: what the server and the app
    /// say of it.
    async fn nobody(&self) {
        let mojang = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mojang)
            .await;
        let names = Names::new(self.world.ctx.http.clone()).with_base(mojang.uri());
        let found = names.find(&self.dir, NOBODY).await.unwrap();
        self.check(
            found == Found::NoSuchPlayer,
            format!("the app, told by Mojang that there is no {NOBODY}, says {found:?}"),
        );
        let command = self.typed(&format!("whitelist add {NOBODY}"));
        let said = self.say(&command).await.join("\n");
        self.check(
            !self.read().whitelist.iter().any(|w| w.name == NOBODY),
            format!("the game does not list a name nobody has: {said}"),
        );
    }
}

/// The lists without when a ban was made: the game writes that anew in the time
/// of this PC, where the app writes it in UTC.
fn untimed(mut lists: Lists) -> Lists {
    lists.banned.iter_mut().for_each(|ban| ban.created = None);
    lists
        .banned_ips
        .iter_mut()
        .for_each(|ban| ban.created = None);
    lists
}

/// The text of a list without the values of `created`, with lines that end alike.
fn without_time(text: &str) -> String {
    let lines = text
        .lines()
        .map(|line| match line.split_once("\"created\": ") {
            Some((before, _)) => format!("{before}\"created\": _,"),
            None => line.to_string(),
        });
    lines.collect::<Vec<_>>().join("\n")
}

/// What a change is called in the notes, without the reason.
fn named(edit: &Edit) -> String {
    match edit {
        Edit::Op(who) => format!("op {}", who.name),
        Edit::Deop(who) => format!("deop {}", who.name),
        Edit::Allow(who) => format!("whitelist add {}", who.name),
        Edit::Disallow(who) => format!("whitelist remove {}", who.name),
        Edit::WhitelistOn(on) => format!("whitelist {on}"),
        Edit::Ban { who, .. } => format!("ban {}", who.name),
        Edit::Pardon(who) => format!("pardon {}", who.name),
        Edit::BanIp { ip, .. } => format!("ban-ip {ip}"),
        Edit::PardonIp(ip) => format!("pardon-ip {ip}"),
    }
}

/// A list file with every value left out: what is left is how it is written.
fn shape(text: &str) -> String {
    let lines = text.lines().map(|line| {
        let line = line.trim_end();
        match line.split_once("\": ") {
            Some((key, rest)) => {
                let comma = if rest.ends_with(',') { "," } else { "" };
                format!("{key}\": _{comma}")
            }
            None => line.to_string(),
        }
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// The shape of the first entry of a list file, without what is around it.
fn entry_shape(text: &str) -> String {
    let shape = shape(text);
    let start = shape.find('{').unwrap_or_default();
    let end = shape.find('}').map_or(shape.len(), |at| at + 1);
    shape[start..end].to_string()
}

/// The lists of a kind of server, running and off, with what is left after a
/// restart, the shapes of the files and a server without accounts.
async fn lists_of(world: Arc<World>, kind: ServerKind, loader: Option<ArclightLoader>, game: &str) {
    let trial = Trial::new(world, kind, loader, game).await;
    let fresh = properties(&trial.dir);
    for key in [
        "white-list",
        "enforce-whitelist",
        "online-mode",
        "op-permission-level",
    ] {
        trial.note(format!("fresh {key} = {:?}", fresh.get(key)));
    }
    trial.start().await;
    trial.note(format!(
        "white-list after the first start: {:?}",
        properties(&trial.dir).get("white-list")
    ));

    trial.all_lists(Way::Command).await;
    trial.nobody().await;
    trial.leave(Way::Command, IP).await;
    let (ban, ban_ip) = trial.reasons();
    trial.check(
        ban.as_deref() == Some(TYPED) && ban_ip.as_deref() == Some(TYPED),
        format!("a command leaves the reasons {ban:?} and {ban_ip:?}"),
    );
    trial.restart_keeps("after commands").await;
    trial.clear(Way::Command, IP).await;
    trial.stop().await;

    trial.all_lists(Way::Files).await;
    trial.leave(Way::Files, IP).await;
    let (ban, ban_ip) = trial.reasons();
    trial.check(
        ban.as_deref() == Some(REASON) && ban_ip.as_deref() == Some(REASON),
        format!("the files keep the reasons {ban:?} and {ban_ip:?}"),
    );
    let before = untimed(trial.read());
    trial.start().await;
    let after = untimed(trial.read());
    trial.check(
        after == before,
        format!("started on the app's files the lists read as before: {after:?}"),
    );
    trial.restart_keeps("after the files were changed").await;
    trial.stop().await;

    // The level of an operator is that of the settings.
    trial.clear(Way::Files, IP).await;
    trial.set("op-permission-level", "2");
    trial.change(Way::Files, &Edit::Op(account(JEB))).await;
    trial.check(
        trial.read().ops.first().map(|op| op.level) == Some(2),
        "the app gives the level of the settings, 2",
    );
    trial.start().await;
    trial.check(
        trial.read().ops.first().map(|op| op.level) == Some(2),
        "the game keeps the level 2",
    );
    trial.change(Way::Command, &Edit::Op(account(NOTCH))).await;
    let levels: Vec<(String, u8)> = trial
        .read()
        .ops
        .iter()
        .map(|op| (op.who.name.clone(), op.level))
        .collect();
    trial.check(
        levels.iter().all(|(_, level)| *level == 2),
        format!("`op` gives the level of the settings: {levels:?}"),
    );
    // Taking out one of level 2 where the settings say 4 is taken back by the
    // files only.
    trial.stop().await;
    trial.set("op-permission-level", "4");
    trial.start().await;
    if let Some(undo) = trial.change(Way::Command, &Edit::Deop(account(JEB))).await {
        trial.check(
            !undo.can_be_told(),
            "a command cannot give the level 2 back where the server gives 4",
        );
    }
    trial.stop().await;
    trial.change(Way::Files, &Edit::Deop(account(NOTCH))).await;

    trial.shapes().await;
    trial.without_accounts().await;
    trial.end();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn lists_vanilla_1_20_1() {
    live4("lists-vanilla-1.20.1", false, async |world| {
        lists_of(world, ServerKind::Vanilla, None, "1.20.1").await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn lists_vanilla_26_4_1() {
    live4("lists-vanilla-26.4.1", false, async |world| {
        lists_of(world, ServerKind::Vanilla, None, "26.4.1").await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn lists_paper() {
    live4("lists-paper", false, async |world| {
        let game = newest(&world.ctx.http, ServerKind::Paper, None).await;
        lists_of(world, ServerKind::Paper, None, &game).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn lists_fabric() {
    live4("lists-fabric", false, async |world| {
        let game = newest(&world.ctx.http, ServerKind::Fabric, None).await;
        lists_of(world, ServerKind::Fabric, None, &game).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn lists_arclight() {
    live4("lists-arclight", false, async |world| {
        let (loader, game) = newest_arclight(&world).await;
        lists_of(world, ServerKind::Arclight, Some(loader), &game).await;
    })
    .await;
}

/// The loader of Arclight that has the newest game version, and that version.
async fn newest_arclight(world: &World) -> (ArclightLoader, String) {
    let mut best: Option<(Vec<u32>, ArclightLoader, String)> = None;
    for loader in [
        ArclightLoader::Forge,
        ArclightLoader::NeoForge,
        ArclightLoader::Fabric,
    ] {
        let game = newest(&world.ctx.http, ServerKind::Arclight, Some(loader)).await;
        world.note(format!("Arclight {loader:?} has {game}"));
        let numbers: Vec<u32> = game.split('.').map(|part| part.parse().unwrap()).collect();
        if best.as_ref().is_none_or(|(most, ..)| *most < numbers) {
            best = Some((numbers, loader, game));
        }
    }
    let (_, loader, game) = best.unwrap();
    (loader, game)
}

/// Which form of a command an Arclight server takes: the one with `minecraft:`,
/// as the app types it, or the bare one. Each form names another player, so
/// that the files tell which was taken.
async fn commands_of_arclight(world: Arc<World>, loader: ArclightLoader, game: &str) {
    let trial = Trial::new(world, ServerKind::Arclight, Some(loader), game).await;
    trial.start().await;
    // It goes on saying how it starts after it says that it is done.
    tokio::time::sleep(Duration::from_secs(15)).await;
    for (command, list, key, is) in [
        ("minecraft:op Notch", List::Ops, "name", "Notch"),
        ("op jeb_", List::Ops, "name", "jeb_"),
        (
            "minecraft:whitelist add Notch",
            List::Whitelist,
            "name",
            "Notch",
        ),
        ("whitelist add jeb_", List::Whitelist, "name", "jeb_"),
        ("minecraft:ban Notch 시험", List::Banned, "name", "Notch"),
        ("ban jeb_ 시험", List::Banned, "name", "jeb_"),
        ("minecraft:ban-ip 192.0.2.1", List::BannedIps, "ip", IP),
        ("ban-ip 192.0.2.9", List::BannedIps, "ip", OTHER_IP),
    ] {
        trial.say(command).await;
        trial.note(format!(
            "`{command}` changes {}: {}",
            list.file(),
            trial.entry_of(list, key, is).is_some()
        ));
    }
    trial.say("minecraft:list").await;
    trial.say("list").await;
    trial.say("minecraft:help op").await;
    let edit = Edit::Deop(account(JEB));
    let told = trial.world.supervisor.tell_lists(&trial.id, &edit).await;
    trial.check(
        matches!(told, Ok(Told::Done(Some(_)))),
        format!("what the app sends takes OP away: {told:?}"),
    );
    let (lines, _) = trial.world.supervisor.console(&trial.id);
    let typed = lines.iter().filter(|line| line.level == Level::Input);
    let typed: Vec<&str> = typed.map(|line| line.text.as_str()).collect();
    let last = &typed[typed.len().saturating_sub(3)..];
    trial.note(format!("the app typed last: {last:?}"));
    trial.stop().await;
    trial.end();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn commands_of_arclight_newest() {
    live4("arclight-commands", false, async |world| {
        let (loader, game) = newest_arclight(&world).await;
        commands_of_arclight(world, loader, &game).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn commands_of_arclight_1_21_1() {
    live4("arclight-commands-1.21.1", false, async |world| {
        commands_of_arclight(world, ArclightLoader::NeoForge, "1.21.1").await;
    })
    .await;
}

// ---- The whitelist of a new server

/// What a new server of a version has of the whitelist, and what the game writes
/// where its settings say nothing of it.
async fn whitelist_of_new(world: Arc<World>, game: &str) {
    let trial = Trial::new(world, ServerKind::Vanilla, None, game).await;
    let read = |when: &str| {
        let found = properties(&trial.dir);
        let white = found.get("white-list").map(|value| format!("{value:?}"));
        let enforce = found
            .get("enforce-whitelist")
            .map(|value| format!("{value:?}"));
        trial.note(format!(
            "{when}: white-list {white:?}, enforce-whitelist {enforce:?}"
        ));
        lists::read(&trial.dir).unwrap().whitelist_on
    };
    let by_default = whitelist_by_default(game);
    trial.note(format!(
        "the app takes the whitelist of {game} for {by_default} by default"
    ));
    let installed = read("as installed");
    trial.check(
        installed.unwrap_or(by_default) == by_default,
        format!("a new server has the whitelist {installed:?}, the app says {by_default}"),
    );
    trial.start().await;
    let started = read("after the first start");
    trial.check(
        started == Some(by_default),
        format!("the game has the whitelist {started:?}"),
    );
    trial.stop().await;

    // Settings that say nothing of it, and nearly none at all.
    for (what, keep) in [
        ("without the white-list line", true),
        ("with next to no settings", false),
    ] {
        let file = trial.dir.join("server.properties");
        let text = std::fs::read_to_string(&file).unwrap();
        let text = if keep {
            text.lines()
                .filter(|line| !line.starts_with("white-list="))
                .map(|line| format!("{line}\n"))
                .collect()
        } else {
            "server-ip=127.0.0.1\n".to_string()
        };
        std::fs::write(&file, text).unwrap();
        let says = ServerSays::of(&trial.dir);
        trial.check(
            says.whitelist_on.is_none(),
            format!("{what} the app reads nothing of the whitelist"),
        );
        trial.start().await;
        let written = read(what);
        trial.check(
            written == Some(by_default),
            format!("{what} the game writes {written:?}, the app says {by_default}"),
        );
        trial.stop().await;
    }
    trial.end();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn whitelist_default_26_3() {
    live4("whitelist-26.3", false, async |world| {
        whitelist_of_new(world, "26.3").await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn whitelist_default_26_4_1() {
    live4("whitelist-26.4.1", false, async |world| {
        whitelist_of_new(world, "26.4.1").await;
    })
    .await;
}

// ---- Plugins

/// Puts a plugin of its publisher into the server, checked by the hash it gives.
async fn plugin(trial: &Trial, url: String, hash: Hash, name: &str) {
    let plugins = trial.dir.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let artifact = Artifact {
        url,
        file_name: name.to_string(),
        hash: Some(hash),
        size: None,
    };
    let http = &trial.world.ctx.http;
    let cancel = CancellationToken::new();
    http.download(&artifact, &plugins.join(name), &|_, _| {}, &cancel)
        .await
        .unwrap();
    // The statistics of plugins are not sent from a trial.
    let metrics = plugins.join("bStats");
    std::fs::create_dir_all(&metrics).unwrap();
    std::fs::write(metrics.join("config.yml"), "enabled: false\n").unwrap();
}

async fn json_of(trial: &Trial, url: &str) -> Json {
    serde_json::from_slice(&trial.world.ctx.http.get(url).await.unwrap()).unwrap()
}

/// The latest release of EssentialsX, by Modrinth.
async fn essentials(trial: &Trial) {
    let found = json_of(
        trial,
        "https://api.modrinth.com/v2/project/essentialsx/version",
    )
    .await;
    let version = found
        .as_array()
        .unwrap()
        .iter()
        .find(|version| version["version_type"] == "release")
        .unwrap();
    let files = version["files"].as_array().unwrap();
    let file = files.iter().find(|file| file["primary"] == true).unwrap();
    trial.note(format!("EssentialsX {}", version["version_number"]));
    plugin(
        trial,
        file["url"].as_str().unwrap().to_string(),
        Hash::Sha512(file["hashes"]["sha512"].as_str().unwrap().to_string()),
        "EssentialsX.jar",
    )
    .await;
}

/// The latest build of one of GeyserMC's plugins.
async fn geysermc(trial: &Trial, project: &str) {
    let base = format!("https://download.geysermc.org/v2/projects/{project}/versions");
    let found = json_of(trial, &format!("{base}/latest/builds/latest")).await;
    let (version, build) = (found["version"].as_str().unwrap(), &found["build"]);
    let sha = found["downloads"]["spigot"]["sha256"].as_str().unwrap();
    trial.note(format!("{project} {version} build {build}"));
    plugin(
        trial,
        format!("{base}/{version}/builds/{build}/downloads/spigot"),
        Hash::Sha256(sha.to_string()),
        &format!("{project}.jar"),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn essentials_paper() {
    live4("essentials-paper", true, async |world| {
        let game = newest(&world.ctx.http, ServerKind::Paper, None).await;
        let trial = Trial::new(world, ServerKind::Paper, None, &game).await;
        essentials(&trial).await;
        let before = trial.last_line();
        trial.start().await;
        let enabled = trial.line(before, "Enabling Essentials", PATIENCE).await;
        trial.check(enabled.is_some(), "EssentialsX is loaded");

        // Each command of the game with `minecraft:` changes its own list.
        for (command, list, name, is_there) in [
            ("minecraft:ban Notch 시험", List::Banned, "Notch", true),
            ("minecraft:pardon Notch", List::Banned, "Notch", false),
            ("minecraft:op Notch", List::Ops, "Notch", true),
            ("minecraft:deop Notch", List::Ops, "Notch", false),
            (
                "minecraft:whitelist add jeb_",
                List::Whitelist,
                "jeb_",
                true,
            ),
            (
                "minecraft:whitelist remove jeb_",
                List::Whitelist,
                "jeb_",
                false,
            ),
        ] {
            trial.say(command).await;
            let listed = trial.entry_of(list, "name", name);
            trial.check(
                listed.is_some() == is_there,
                format!("`{command}` leaves {listed:?} in {}", list.file()),
            );
        }
        trial.say(&format!("minecraft:ban-ip {IP} 시험")).await;
        trial.check(
            trial.entry_of(List::BannedIps, "ip", IP).is_some(),
            "`minecraft:ban-ip` writes banned-ips.json",
        );
        trial.say(&format!("minecraft:pardon-ip {IP}")).await;
        trial.check(
            trial.entry_of(List::BannedIps, "ip", IP).is_none(),
            "`minecraft:pardon-ip` takes it out",
        );
        trial.say("minecraft:whitelist on").await;
        trial.check(
            trial.read().whitelist_on == Some(true),
            "`minecraft:whitelist on`",
        );
        trial.say("minecraft:whitelist off").await;
        trial.check(
            trial.read().whitelist_on == Some(false),
            "`minecraft:whitelist off`",
        );

        // And what the plugin's own commands make of the same, to be told apart.
        trial.say("ban Notch 플러그인").await;
        trial.note(format!(
            "after the plugin's `ban` banned-players.json is:\n{}",
            trial.raw(List::Banned)
        ));
        trial.say("minecraft:pardon Notch").await;
        trial.say("pardon Notch").await;
        trial.say("op Notch").await;
        trial.say("deop Notch").await;

        // The app's own way.
        trial.all_lists(Way::Command).await;
        trial.stop().await;
        trial.end();
    })
    .await;
}

// ---- Bans of an address, and how soon the files have them

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn ban_ip_is_written_at_once() {
    live4("ban-ip", false, async |world| {
        let trial = Trial::new(world, ServerKind::Vanilla, None, "26.4.1").await;
        trial.start().await;
        let commands = [
            (format!("ban-ip {IP} 시험"), List::BannedIps, "ip", IP),
            ("op Notch".to_string(), List::Ops, "name", "Notch"),
            (
                "whitelist add jeb_".to_string(),
                List::Whitelist,
                "name",
                "jeb_",
            ),
            ("ban jeb_ 시험".to_string(), List::Banned, "name", "jeb_"),
        ];
        for (command, list, key, is) in &commands {
            let start = Instant::now();
            trial.world.supervisor.send(&trial.id, command).unwrap();
            while trial.entry_of(*list, key, is).is_none() && start.elapsed() < PATIENCE {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            trial.check(
                trial.entry_of(*list, key, is).is_some(),
                format!("`{command}` is in the file after {:?}", start.elapsed()),
            );
        }
        trial.note(format!("banned-ips.json:\n{}", trial.raw(List::BannedIps)));

        // What a command does not take: an address of the other family, and a
        // player who is not there.
        for command in ["ban-ip 2001:db8::1", "ban-ip Notch"] {
            let before = trial.entries(List::BannedIps).len();
            trial.say(command).await;
            trial.note(format!(
                "`{command}` changes banned-ips.json: {}",
                trial.entries(List::BannedIps).len() != before
            ));
        }
        trial.say(&format!("pardon-ip {IP}")).await;
        trial.check(
            trial.entry_of(List::BannedIps, "ip", IP).is_none(),
            "`pardon-ip` takes it out",
        );
        trial.say(&format!("ban-ip {IP} 다시")).await;
        let held: Vec<Vec<Json>> = [List::Ops, List::Whitelist, List::Banned, List::BannedIps]
            .into_iter()
            .map(|list| trial.entries(list))
            .collect();

        // Ended at once, with no chance to save.
        trial.world.supervisor.kill(&trial.id).unwrap();
        let mut state = trial.world.supervisor.state(&trial.id);
        let over = state.wait_for(|now| now.run.is_none());
        tokio::time::timeout(STOP_LIMIT, over)
            .await
            .unwrap()
            .unwrap();
        let left: Vec<Vec<Json>> = [List::Ops, List::Whitelist, List::Banned, List::BannedIps]
            .into_iter()
            .map(|list| trial.entries(list))
            .collect();
        trial.check(
            left == held,
            "a server that is ended at once leaves the lists as the files had them",
        );
        trial.end();
    })
    .await;
}

// ---- Geyser

/// Where the plugin keeps its settings.
const GEYSER: &str = "plugins/Geyser-Spigot/config.yml";

/// A port no program uses for TCP or UDP.
fn free_both() -> u16 {
    loop {
        let port = free_port();
        if UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}

/// The UDP sockets of these processes, by `netstat`.
fn udp_of(pids: &BTreeSet<u32>) -> Vec<(String, u32)> {
    let told = Command::new("netstat.exe")
        .args(["-a", "-n", "-o"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .unwrap();
    let told = String::from_utf8_lossy(&told.stdout);
    let lines = told.lines().filter_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let ["UDP", at, "*:*", pid] = words[..] else {
            return None;
        };
        let pid = pid.parse().ok()?;
        pids.contains(&pid).then(|| (at.to_string(), pid))
    });
    lines.collect()
}

/// The unconnected ping of RakNet, as a Bedrock client and mcstatus.io send it,
/// to 127.0.0.1: what comes back.
fn bedrock_answers(port: u16) -> Option<String> {
    const MAGIC: [u8; 16] = [
        0x00, 0xff, 0xff, 0x00, 0xfe, 0xfe, 0xfe, 0xfe, 0xfd, 0xfd, 0xfd, 0xfd, 0x12, 0x34, 0x56,
        0x78,
    ];
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut ping = vec![0x01];
    ping.extend(1u64.to_be_bytes());
    ping.extend(MAGIC);
    ping.extend(2u64.to_be_bytes());
    let mut answer = [0u8; 1500];
    for _ in 0..3 {
        socket.send_to(&ping, (Ipv4Addr::LOCALHOST, port)).unwrap();
        // A closed port can come back as an error of the read on Windows.
        if let Ok((length, _)) = socket.recv_from(&mut answer)
            && answer[0] == 0x1c
        {
            // After the id, the time, the guid and the magic come a length and
            // what the server says of itself.
            let said = answer.get(35..length).unwrap_or_default();
            return Some(String::from_utf8_lossy(said).into_owned());
        }
    }
    None
}

/// The ports the app reads, without that of the game.
fn geyser_ports(trial: &Trial) -> Vec<(u16, Proto)> {
    let found = reach::ports(&trial.dir, &trial.world.ctx.reach.get(&trial.id));
    found
        .into_iter()
        .filter(|port| port.what == reach::What::Geyser)
        .map(|port| (port.number, port.proto))
        .collect()
}

/// The processes of the running server.
fn processes_of(trial: &Trial) -> BTreeSet<u32> {
    let pid = trial.world.pid(&trial.id);
    let below = descendants(pid).into_iter().map(|(pid, _)| pid);
    below.chain([pid]).collect()
}

/// Starts the server and waits until Geyser says that it is done.
async fn start_with_geyser(trial: &Trial) {
    let before = trial.last_line();
    trial.start().await;
    // Its "done" is in the language of the PC: only the command in it is not.
    let done = trial
        .line(before, "/geyser help", Duration::from_secs(180))
        .await;
    trial.check(done.is_some(), "Geyser says that it is done");
    let lines = trial.lines_since(before).into_iter();
    let spoken: Vec<String> = lines
        .filter(|line| {
            let text = line.text.to_lowercase();
            text.contains("geyser") || text.contains("floodgate") || text.contains("nethernet")
        })
        .map(|line| line.text)
        .collect();
    trial.note(format!("Geyser says:\n{}", spoken.join("\n")));
}

/// What the running server listens at, TCP and UDP. None of it may be reached
/// from outside.
fn listening_at(trial: &Trial) -> (Vec<String>, Vec<String>) {
    let pids = processes_of(trial);
    let only = |found: Vec<(String, u32)>| -> Vec<String> {
        found.into_iter().map(|(at, _)| at).collect()
    };
    let (tcp, udp) = (only(listeners(&pids)), only(udp_of(&pids)));
    trial.note(format!("listens at TCP {tcp:?}, UDP {udp:?}"));
    for at in tcp.iter().chain(&udp) {
        trial.check(
            at.starts_with("127.0.0.1:"),
            format!("{at} is for this PC only"),
        );
    }
    (tcp, udp)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn geyser_on_paper() {
    live4("geyser-paper", true, async |world| {
        let game = newest(&world.ctx.http, ServerKind::Paper, None).await;
        let trial = Trial::new(world, ServerKind::Paper, None, &game).await;
        let port = free_both();
        let none = geyser_ports(&trial);
        trial.check(none.is_empty(), "without Geyser there is no port of its");
        geysermc(&trial, "geyser").await;
        geysermc(&trial, "floodgate").await;
        // From an older version of its settings, so that Geyser writes them all
        // anew with its own defaults, on this PC only and without asking STUN.
        let settings = trial.dir.join(GEYSER);
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(
            &settings,
            format!(
                "config-version: 11\nbedrock:\n  address: 127.0.0.1\n  port: {port}\n  \
                 signaling:\n    stun-discovery: false\njava:\n  auth-type: floodgate\n"
            ),
        )
        .unwrap();

        // The transport it comes with: NetherNet.
        start_with_geyser(&trial).await;
        let written = std::fs::read_to_string(&settings).unwrap();
        let bedrock: Vec<&str> = written
            .lines()
            .skip_while(|line| *line != "bedrock:")
            .take_while(|line| {
                *line == "bedrock:" || line.starts_with([' ', '#']) || line.is_empty()
            })
            .filter(|line| !line.trim_start().starts_with('#') && !line.trim().is_empty())
            .collect();
        trial.note(format!(
            "the bedrock settings Geyser wrote:\n{}",
            bedrock.join("\n")
        ));
        let ports = geyser_ports(&trial);
        trial.check(
            ports == [(port, Proto::Tcp), (port, Proto::Udp)],
            format!("by NetherNet the app reads {ports:?}"),
        );
        let ping = reach::bedrock_ping(&trial.dir);
        trial.check(
            ping.is_none(),
            format!("and asks about Bedrock at {ping:?}"),
        );
        let (tcp, udp) = listening_at(&trial);
        trial.check(
            tcp.contains(&format!("127.0.0.1:{port}")),
            "Geyser listens at the port over TCP",
        );
        trial.note(format!(
            "a UDP socket at the port before any player: {}",
            udp.contains(&format!("127.0.0.1:{port}"))
        ));
        let answer = bedrock_answers(port);
        trial.check(
            answer.is_none(),
            format!("the ping of RakNet gets {answer:?} from NetherNet only"),
        );
        // Another server of the same settings is told of before its start.
        let found = reach::ports(&trial.dir, &trial.world.ctx.reach.get(&trial.id));
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(other.path().join("plugins/Geyser-Spigot")).unwrap();
        std::fs::copy(&settings, other.path().join(GEYSER)).unwrap();
        std::fs::write(other.path().join("server.properties"), "server-port=1\n").unwrap();
        let others = reach::ports(other.path(), &Default::default());
        let here = Some(IpAddr::from(Ipv4Addr::LOCALHOST));
        let taken = reach::held(&others, here, &[]);
        trial.note(format!(
            "another server would be told {taken:?} by Windows' tables"
        ));
        trial.check(
            taken.iter().any(|held| {
                (held.number, held.proto) == (port, Proto::Tcp)
                    && held.by == Holder::Program(Some("java.exe".to_string()))
            }),
            "the port Geyser listens at over TCP is found taken",
        );
        let running = reach::Other {
            name: "시험 서버".to_string(),
            ports: found,
            at: here,
        };
        let taken = reach::held(&others, here, std::slice::from_ref(&running));
        trial.check(
            taken
                .iter()
                .any(|held| held.by == Holder::Server("시험 서버".to_string())),
            format!("and by the running server: {taken:?}"),
        );

        // Floodgate: a name with a dot, without a player.
        for command in [
            format!("fwhitelist add {NOBODY}"),
            format!("minecraft:whitelist add .{NOBODY}"),
        ] {
            trial.say(&command).await;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        trial.note(format!("whitelist.json:\n{}", trial.raw(List::Whitelist)));
        let names = Names::new(trial.world.ctx.http.clone()).with_base("http://127.0.0.1:9".into());
        let found = names.find(&trial.dir, ".mcsm_other").await.unwrap();
        trial.check(
            found == Found::StartFirst,
            format!("the app, for a name of Geyser's it has not seen, says {found:?}"),
        );
        let floodgate = trial.dir.join("plugins/floodgate/config.yml");
        let floodgate = std::fs::read_to_string(floodgate).unwrap_or_default();
        let prefix = floodgate
            .lines()
            .find(|line| line.starts_with("username-prefix"));
        trial.note(format!("Floodgate: {prefix:?}"));
        trial.stop().await;

        // Both: RakNet at the port, NetherNet at another.
        let webrtc = free_both();
        let file = ConfigFile {
            path: GEYSER.to_string(),
            label: GEYSER.to_string(),
            format: Format::Yaml,
        };
        let changes = [
            (
                vec!["bedrock".to_string(), "transport".to_string()],
                Value::Text("both".to_string()),
            ),
            (
                vec!["bedrock".to_string(), "webrtc-port".to_string()],
                Value::Int(webrtc.into()),
            ),
        ];
        config::save(&trial.dir, &file, &changes).unwrap();
        start_with_geyser(&trial).await;
        let ports = geyser_ports(&trial);
        trial.check(
            ports == [(port, Proto::Tcp), (port, Proto::Udp), (webrtc, Proto::Udp)],
            format!("by both the app reads {ports:?}"),
        );
        let ping = reach::bedrock_ping(&trial.dir);
        trial.check(
            ping == Some(port),
            format!("and asks about Bedrock at {ping:?}"),
        );
        let (tcp, udp) = listening_at(&trial);
        trial.check(
            tcp.contains(&format!("127.0.0.1:{port}")),
            "Geyser listens at the port over TCP",
        );
        trial.check(
            udp.contains(&format!("127.0.0.1:{port}")),
            "and RakNet over UDP at it",
        );
        trial.note(format!(
            "a UDP socket at the port of NetherNet before any player: {}",
            udp.contains(&format!("127.0.0.1:{webrtc}"))
        ));
        let answer = bedrock_answers(port);
        trial.check(
            answer
                .as_deref()
                .is_some_and(|said| said.starts_with("MCPE;")),
            format!("the ping of RakNet gets {answer:?}"),
        );
        let answer = bedrock_answers(webrtc);
        trial.check(
            answer.is_none(),
            format!("and at NetherNet's port {answer:?}"),
        );
        trial.stop().await;
        trial.end();
    })
    .await;
}

// ---- The look at a start, and a port that is taken

/// A stand-in for ipify.org, which says that the home is at `address`.
async fn home_is(address: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(address))
        .mount(&server)
        .await;
    server
}

/// Looks as the app does after a start, and gives the news and what the stand-in
/// was asked.
async fn look(trial: &Trial, lan: Ipv4Addr, address: &str) -> (Vec<News>, Vec<String>) {
    let stand_in = home_is(address).await;
    let uri = stand_in.uri();
    let outside = Outside::new(trial.world.ctx.http.clone()).with_sources(&uri, &uri);
    let lookout = Lookout::new(outside);
    let (port, ip) = trial.world.supervisor.listening(&trial.id).unwrap();
    trial.note(format!("the server listens at {ip:?}:{port}"));
    let states = trial.world.supervisor.state(&trial.id);
    let run = states.borrow().run.unwrap();
    let started = Started {
        id: &trial.id,
        port,
        lan: Some(lan),
    };
    let goes_on = move || states.borrow().run == Some(run);
    let news = Arc::new(Mutex::new(Vec::new()));
    let told = news.clone();
    let (reach, store) = (&trial.world.ctx.reach, &trial.world.ctx.store);
    lookout
        .look(reach, store, started, goes_on, move |found| {
            told.lock().unwrap().push(found)
        })
        .await;
    let asked = stand_in.received_requests().await.unwrap();
    let asked = asked.iter().map(|r| r.url.path().to_string()).collect();
    let news = news.lock().unwrap().clone();
    trial.note(format!("news {news:?}, asked {asked:?}"));
    (news, asked)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn address_at_a_start() {
    live4("address-at-start", false, async |world| {
        let trial = Trial::new(world, ServerKind::Vanilla, None, "26.4.1").await;
        let lan = Ipv4Addr::new(192, 168, 0, 10);
        let other_lan = Ipv4Addr::new(192, 168, 0, 11);

        // A port of Geyser that another program has is told before the start,
        // over UDP and over TCP, and never that of the game.
        let port = free_both();
        let geyser = trial.dir.join(GEYSER);
        std::fs::create_dir_all(geyser.parent().unwrap()).unwrap();
        std::fs::write(
            &geyser,
            format!("bedrock:\n  port: {port}\n  transport: nethernet\n"),
        )
        .unwrap();
        let here = Some(IpAddr::from(Ipv4Addr::LOCALHOST));
        let ports = reach::ports(&trial.dir, &Default::default());
        let free = reach::held(&ports, here, &[]);
        trial.check(free.is_empty(), format!("nothing has the ports: {free:?}"));
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        let taken = reach::held(&ports, here, &[]);
        trial.check(
            taken.len() == 2 && taken.iter().all(|held| held.number == port),
            format!("the ports of Geyser are told taken: {taken:?}"),
        );
        drop((udp, tcp));
        std::fs::remove_dir_all(trial.dir.join("plugins")).unwrap();

        let start_look = |outside: Option<&str>, inside: Option<Ipv4Addr>| {
            let outside = outside.map(|text| text.parse().unwrap());
            let (reach, store) = (&trial.world.ctx.reach, &trial.world.ctx.store);
            reach
                .change(store, &trial.id, |kept| {
                    *kept = Default::default();
                    kept.outside = outside;
                    kept.inside = inside;
                })
                .unwrap();
        };
        trial.start().await;

        start_look(None, None);
        let (news, asked) = look(&trial, lan, MOVED).await;
        trial.check(
            news.is_empty() && asked.is_empty(),
            "a server that was never checked asks nothing",
        );

        start_look(Some(HOME), Some(lan));
        let (news, asked) = look(&trial, lan, MOVED).await;
        let (port, _) = trial.world.supervisor.listening(&trial.id).unwrap();
        let expected = News::Moved {
            home: MOVED.parse().unwrap(),
            address: format!("{MOVED}:{port}"),
            astray: None,
            again: false,
        };
        trial.check(
            news == [expected],
            format!("a new address is told with the port: {news:?}"),
        );
        trial.check(
            asked == ["/"],
            format!("only ipify is asked, once: {asked:?}"),
        );
        let kept = trial.world.ctx.reach.get(&trial.id);
        trial.check(
            kept.moved.is_some() && kept.outside == Some(MOVED.parse().unwrap()),
            "it is kept that the address changed",
        );

        let (news, _) = look(&trial, lan, MOVED).await;
        trial.check(news.is_empty(), "the same address is no news");

        start_look(Some(HOME), Some(lan));
        let (news, _) = look(&trial, other_lan, HOME).await;
        trial.check(
            news == [News::Home],
            format!("another address of this PC at home is told: {news:?}"),
        );

        let mut settings = trial.world.ctx.store.settings();
        settings.look_at_address = false;
        trial.world.ctx.store.save_settings(&settings).unwrap();
        start_look(Some(HOME), Some(lan));
        let (news, asked) = look(&trial, lan, MOVED).await;
        trial.check(
            news.is_empty() && asked.is_empty(),
            "with the switch off nothing is asked",
        );
        trial.stop().await;
        trial.end();
    })
    .await;
}

//! The lists of a server that runs, changed by its own commands.
//!
//! A command is a line typed into its console. Whether it did what was asked is
//! told by the files the server writes, never by what it prints: plugins and
//! languages change that. The command goes by a name, so what came is also
//! checked for whose number it is, and nothing is sent that the server would
//! take for another one, for several or for none. Where a server is too slow to
//! tell, what it may give to another is watched for on.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;
use tokio::sync::broadcast::{self, error::TryRecvError};
use tokio::sync::{OwnedMutexGuard, watch};
use uuid::Uuid;

use super::lists::{
    self, Back, Edit, List, Step, Undo, Whom, Written, check, given_reason, holds, is_so, op_level,
    player, time_of, whom_of, written,
};
use super::who::is_new_to_the_game;
use super::{Account, has_control, is_player_name, reason_of};
use crate::files::runs_elsewhere;
use crate::model::ServerKind;
use crate::ping::Players;
use crate::run::{ConsoleLine, Level, RunSnapshot, RunState, Supervisor, message_of};
use crate::{Error, Result};

/// How often the files are looked at while a command is waited for.
const POLL: Duration = Duration::from_millis(100);
/// How often a server is asked who is there while a kick is waited for.
const ASK_EVERY: Duration = Duration::from_millis(500);
/// How long an Arclight is given to answer `list` before it is taken not to.
const PREFIX_WAIT: Duration = Duration::from_secs(2);
/// How long another answer is looked for after one has come: a server that goes
/// on again after it hung answers both askings at once.
const SECOND_WAIT: Duration = Duration::from_millis(500);
/// How many lines of the console are told where a command was not taken.
const MOST_SAID: usize = 5;
/// The longest name `kick` looks for.
const LONGEST_KICKED: usize = 16;
/// The level `op` gives, unless the server is set to another one.
const USUAL_LEVEL: u8 = 4;

/// What came of telling a running server to change something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    /// It is as asked. The way back is `None` where nothing had to be done, for
    /// a kick and for an undo.
    Done(Option<Undo>),
    /// It is not, or not all of it: what the files show now stays. `said` are the
    /// first lines the console had after the command, for the screen only. A
    /// server can say nothing to one that was sent: `sent` tells whether any was.
    NotTaken { said: Vec<String>, sent: bool },
    /// It is not, for a name a server without accounts has never had: for such
    /// a one the game took another number, which was taken back, or none at
    /// all. It can be added while the server is off.
    NewName,
}

impl Told {
    /// What is told where no command is about exactly whom it should be.
    fn not_sent() -> Told {
        Told::NotTaken {
            said: Vec::new(),
            sent: false,
        }
    }

    /// The same, where something was sent before it was refused.
    fn after(mut self, has_sent: bool) -> Told {
        if let Told::NotTaken { sent, .. } = &mut self {
            *sent |= has_sent;
        }
        self
    }
}

/// The command of the game that asks for a change that passed [`check`].
fn command_of(edit: &Edit) -> String {
    let named = |verb: &str, who: &Account| format!("{verb} {}", who.name);
    match edit {
        Edit::Op(who) => named("op", who),
        Edit::Deop(who) => named("deop", who),
        Edit::Allow(who) => named("whitelist add", who),
        Edit::Disallow(who) => named("whitelist remove", who),
        Edit::WhitelistOn(true) => "whitelist on".to_string(),
        Edit::WhitelistOn(false) => "whitelist off".to_string(),
        Edit::Ban { who, reason } => because(named("ban", who), reason.as_deref()),
        Edit::Pardon(who) => named("pardon", who),
        Edit::BanIp { ip, reason } => because(format!("ban-ip {ip}"), reason.as_deref()),
        Edit::PardonIp(ip) => format!("pardon-ip {ip}"),
    }
}

/// A command with the reason after it, if there is one. The game puts names in
/// the place of an `@a` and its like: another sign is typed for it.
fn because(command: String, reason: Option<&str>) -> String {
    let reason = reason.map(|reason| reason.trim().replace('@', "\u{ff20}"));
    match reason.filter(|reason| !reason.is_empty()) {
        Some(reason) => format!("{command} {reason}"),
        None => command,
    }
}

/// A command of the game as a server of this kind is told it.
fn as_typed(kind: ServerKind, command: String) -> String {
    // A plugin can put its own command in the place of the game's.
    match kind {
        ServerKind::Paper | ServerKind::Spigot | ServerKind::Purpur | ServerKind::Arclight => {
            format!("minecraft:{command}")
        }
        ServerKind::Vanilla
        | ServerKind::Fabric
        | ServerKind::Forge
        | ServerKind::NeoForge
        | ServerKind::Quilt => command,
    }
}

/// Whether this is what `list` answers, in the words of the game or of a plugin.
/// What someone writes has their name before it.
fn is_list_answer(line: &ConsoleLine) -> bool {
    let message = message_of(&line.text);
    line.level != Level::Input
        && message.starts_with("There are ")
        && message.contains("players online")
}

/// Whether a command would be about that one and nothing else: a name the game
/// gives, which it reads neither as a selector nor as several words, and an
/// address the commands take, which none with a colon is.
fn is_sendable(edit: &Edit) -> bool {
    match edit {
        Edit::WhitelistOn(_) => true,
        Edit::Op(who)
        | Edit::Deop(who)
        | Edit::Allow(who)
        | Edit::Disallow(who)
        | Edit::Ban { who, .. }
        | Edit::Pardon(who) => is_player_name(&who.name),
        Edit::BanIp { ip, .. } => ip.is_ipv4(),
        Edit::PardonIp(ip) => ip.parse::<Ipv4Addr>().is_ok(),
    }
}

/// Whether this names no player and no address at all, so that nothing can be
/// said of it.
fn is_malformed(edit: &Edit) -> bool {
    match edit {
        Edit::Deop(who) | Edit::Disallow(who) | Edit::Pardon(who) => !is_player_name(&who.name),
        Edit::PardonIp(ip) => ip.parse::<IpAddr>().is_err(),
        _ => false,
    }
}

/// Whether an answer names all that are there.
fn is_whole(answer: &Players) -> bool {
    let names = &answer.names;
    // Some put lines of their own where the names are.
    names.len() == answer.online as usize && names.iter().all(|name| is_player_name(name))
}

/// Whether a server says that this one is not there.
fn is_missing(answer: &Players, name: &str) -> bool {
    is_whole(answer) && !answer.names.iter().any(|there| there == name)
}

/// The change that takes them off the list.
fn removal(whom: &Whom) -> Option<Edit> {
    Some(match whom {
        Whom::Player(List::Ops, who) => Edit::Deop(who.clone()),
        Whom::Player(List::Whitelist, who) => Edit::Disallow(who.clone()),
        Whom::Player(List::Banned, who) => Edit::Pardon(who.clone()),
        Whom::Player(List::BannedIps, _) => return None,
        Whom::Address(ip) => Edit::PardonIp(ip.clone()),
    })
}

/// The change that puts them on the list as the entry that was taken out had
/// them. `None` if a command would make something else of it, and where there
/// were several.
fn restoring(whom: &Whom, taken: &[String]) -> Option<Edit> {
    let [entry] = taken else {
        return None;
    };
    let entry: Value = serde_json::from_str(entry).ok()?;
    // One the server does not read gave nothing that a command should give.
    if !whom.stands_for(&entry) {
        return None;
    }
    let field = |key| entry.get(key).and_then(Value::as_str);
    // The reason of a ban that a command can give again, if it can.
    let reason = || -> Option<Option<String>> {
        // A command bans for ever.
        if field("expires").and_then(time_of).is_some() {
            return None;
        }
        match given_reason(&entry) {
            None => Some(None),
            // Typed again it would be written with another sign.
            Some(reason) if reason.contains('@') => None,
            Some(reason) => {
                let typed = reason_of(&reason).ok().flatten();
                (typed.as_ref() == Some(&reason)).then_some(typed)
            }
        }
    };
    Some(match whom {
        Whom::Player(List::Ops, who) => {
            let level = entry.get("level").and_then(Value::as_u64);
            let bypasses = entry.get("bypassesPlayerLimit").and_then(Value::as_bool);
            if level != Some(USUAL_LEVEL.into()) || bypasses == Some(true) {
                return None;
            }
            Edit::Op(who.clone())
        }
        Whom::Player(List::Whitelist, who) => Edit::Allow(who.clone()),
        Whom::Player(List::Banned, who) => Edit::Ban {
            who: who.clone(),
            reason: reason()?,
        },
        Whom::Player(List::BannedIps, _) => return None,
        Whom::Address(_) => Edit::BanIp {
            ip: field("ip")?.parse().ok()?,
            reason: reason()?,
        },
    })
}

/// The changes a running server is told to take something back, each with the
/// entry that still has to be there for it.
type Commands<'a> = Vec<(Edit, Option<&'a str>)>;

/// `None` where commands cannot take it back.
fn commands(back: &Back) -> Option<Commands<'_>> {
    let commands: Commands = match back {
        Back::Whitelist(on) => vec![(Edit::WhitelistOn(*on), None)],
        Back::List(Step::Unadd(whom, added)) => vec![(removal(whom)?, Some(added.as_str()))],
        Back::List(Step::Restore(whom, taken)) => vec![(restoring(whom, taken)?, None)],
        // No way back is one of these.
        Back::List(Step::Add(..) | Step::Remove(_)) | Back::FileOnly(_) => return None,
        Back::Each(backs) => {
            let backs: Option<Vec<Commands>> = backs.iter().map(commands).collect();
            backs?.concat()
        }
    };
    let sendable = commands.iter().all(|(edit, _)| is_sendable(edit));
    sendable.then_some(commands)
}

impl Undo {
    /// Whether the commands of a running server bring back what was there, with
    /// [`Supervisor::tell_undo`]. A screen shows no way back where they do not.
    pub fn can_be_told(&self) -> bool {
        commands(&self.0).is_some()
    }
}

/// Those a list has under the name of `who` with another number.
fn others(entries: &[Written], who: &Account) -> Vec<Account> {
    let standing = entries.iter().filter(|entry| entry.stands);
    standing
        .filter_map(|entry| player(&entry.value))
        .filter(|other| other.uuid != who.uuid && other.name.eq_ignore_ascii_case(&who.name))
        .collect()
}

/// Those of them that were not there before: what a command has put there.
fn came(entries: &[Written], who: &Account, before: &[Account]) -> Vec<Account> {
    let mut others = others(entries, who);
    others.retain(|other| before.iter().all(|old| old.uuid != other.uuid));
    others
}

/// The text of the entry by which the server now has them on the list.
fn entry_of(entries: &[Written], whom: &Whom) -> Option<String> {
    let mut standing = entries.iter().rev().filter(|entry| entry.stands);
    let entry = standing.find(|entry| whom.stands_for(&entry.value))?;
    Some(entry.text.clone())
}

/// The addresses that are banned now and were not before, each with its entry.
fn new_addresses(now: &[Written], before: &[Written]) -> Vec<(Whom, String)> {
    let mut new: Vec<(Whom, String)> = Vec::new();
    for entry in now.iter().rev().filter(|entry| entry.stands) {
        let Some(ip) = entry.value.get("ip").and_then(Value::as_str) else {
            continue;
        };
        let address = Whom::Address(ip.to_string());
        let mut old = before.iter().filter(|old| old.stands);
        let is_known = old.any(|old| address.is(&old.value))
            || new.iter().any(|(seen, _)| seen.is(&entry.value));
        if !is_known {
            new.push((address, entry.text.clone()));
        }
    }
    new
}

/// What an addition came to.
enum Came {
    /// The entry that was asked for.
    Asked(String),
    /// Entries of that name with other numbers.
    Others(Vec<Account>),
}

/// What came of the two commands that ban a player and their address.
enum Both {
    /// The entries, by which they are taken back.
    Done(Vec<Back>),
    /// Entries of that name with other numbers, and the address that came with
    /// them with its entry, if only one did.
    Others(Vec<Account>, Option<(Whom, String)>),
    /// The account, and several addresses: none of them is surely theirs.
    Unsure,
}

/// Whether a change is still to be made, by one reading of its list: the list is
/// not so already, and where only what wrote a certain entry is to be taken
/// back, the server goes by that one still.
fn is_open(entries: &[Written], whom: &Whom, adds: bool, only: Option<&Value>) -> bool {
    let standing = entries.iter().filter(|entry| entry.stands);
    if is_so(standing.map(|entry| &entry.value), whom, adds) {
        return false;
    }
    only.is_none_or(|only| {
        let now = entry_of(entries, whom);
        let now: Option<Value> = now.and_then(|now| serde_json::from_str(&now).ok());
        now.as_ref() == Some(only)
    })
}

/// Whether the entry the server goes by for them is still this one.
fn is_still(server_dir: &Path, whom: &Whom, entry: &str) -> bool {
    let entries = written(server_dir, whom.list()).ok();
    entries
        .and_then(|entries| entry_of(&entries, whom))
        .as_deref()
        == Some(entry)
}

/// The watches of a server that are on, each under a number of its own.
#[derive(Default)]
pub(crate) struct Watched {
    watches: HashMap<u64, Watch>,
    /// Of an Arclight: the run that was asked, and whether it takes
    /// `minecraft:` before a command.
    prefix: Option<(u64, bool)>,
}

pub(crate) struct Watch {
    list: List,
    name: String,
    /// The numbers that were asked for under this name since, which it leaves
    /// alone.
    spared: Vec<Uuid>,
}

/// An operator or an entry of the whitelist that did not come in time.
struct Late {
    list: List,
    who: Account,
    /// Those of that name that were there before, with other numbers.
    old: Vec<Account>,
}

/// One asking of a server, from its turn on.
struct Asking<'a> {
    supervisor: &'a Supervisor,
    id: &'a str,
    /// The run that was there when it was asked, which alone is told.
    run: u64,
    state: watch::Receiver<RunSnapshot>,
    dir: PathBuf,
    kind: ServerKind,
    /// The console from the first command on.
    lines: Option<broadcast::Receiver<ConsoleLine>>,
    said: Vec<String>,
    /// Whether this one has asked about the prefix, which it does once.
    has_asked: bool,
    /// What is still to be watched when this is answered.
    late: Option<Late>,
    turn: OwnedMutexGuard<Watched>,
}

impl Asking<'_> {
    fn is_over(&self) -> bool {
        self.state.borrow().run != Some(self.run)
    }

    /// Finds out, once for each run, whether an Arclight takes `minecraft:`
    /// before a command: some drop such a command without a word. To be done
    /// before what is to be sent is looked at, as it takes a while.
    ///
    /// Where nothing sure comes of it, the prefix is used as elsewhere, and the
    /// next one to need it asks again.
    async fn find_prefix(&mut self) -> Result<()> {
        let is_known = matches!(self.turn.prefix, Some((run, _)) if run == self.run);
        if self.kind != ServerKind::Arclight || is_known || self.has_asked {
            return Ok(());
        }
        self.has_asked = true;
        let takes = match self.ask_both().await? {
            None => true,
            Some(0) => return Ok(()),
            // One answer alone can be the late one to the first question: that
            // only the bare command is taken has to come out twice.
            Some(1) => match self.ask_both().await? {
                Some(1) => false,
                _ => return Ok(()),
            },
            // One that only hung answers both.
            Some(_) => true,
        };
        self.turn.prefix = Some((self.run, takes));
        Ok(())
    }

    /// Asks `list` with the prefix, and without it if that is not answered in
    /// its time. `None` if it was; else how many answers came after the second
    /// question, which do not tell which one they are to.
    async fn ask_both(&self) -> Result<Option<usize>> {
        let mut lines = self.supervisor.console(self.id).1;
        let send = |command| {
            self.supervisor
                .send_while_running(self.id, self.run, command)
        };
        send("minecraft:list")?;
        if self.answers(&mut lines, 1).await > 0 {
            return Ok(None);
        }
        send("list")?;
        Ok(Some(self.answers(&mut lines, 2).await))
    }

    /// How many answers to `list` come within a while, up to `most`.
    async fn answers(&self, lines: &mut broadcast::Receiver<ConsoleLine>, most: usize) -> usize {
        let mut end = Instant::now() + PREFIX_WAIT;
        let mut answers = 0;
        loop {
            loop {
                match lines.try_recv() {
                    Ok(line) if is_list_answer(&line) => {
                        answers += 1;
                        end = Instant::now() + SECOND_WAIT;
                    }
                    Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                    Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                }
            }
            if answers >= most || self.is_over() || Instant::now() >= end {
                return answers;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Types a command of the game, as this server takes it.
    fn send(&mut self, command: String) -> Result<()> {
        let is_bare = self.turn.prefix == Some((self.run, false));
        let command = match is_bare {
            true => command,
            false => as_typed(self.kind, command),
        };
        if self.lines.is_none() {
            self.lines = Some(self.supervisor.console(self.id).1);
        }
        self.supervisor
            .send_while_running(self.id, self.run, &command)
    }

    fn tell_command(&mut self, edit: &Edit) -> Result<()> {
        self.send(command_of(edit))
    }

    /// Takes in what the console has printed by now.
    fn listen(&mut self) {
        let Some(lines) = &mut self.lines else {
            return;
        };
        while self.said.len() < MOST_SAID {
            match lines.try_recv() {
                Ok(line) if line.level != Level::Input => self.said.push(line.text),
                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
    }

    fn not_taken(&mut self) -> Told {
        Told::NotTaken {
            said: std::mem::take(&mut self.said),
            sent: true,
        }
    }

    /// Looks at the files before anything is sent. The server may be writing
    /// them, so what cannot be read is looked at again for a while.
    async fn look_first<T>(&self, mut look: impl FnMut() -> Result<T>) -> Result<T> {
        let end = Instant::now() + self.supervisor.command_limit();
        loop {
            match look() {
                Err(_) if Instant::now() < end && !self.is_over() => {
                    tokio::time::sleep(POLL).await;
                }
                looked => return looked,
            }
        }
    }

    /// Looks again and again until `look` finds something, for as long as a
    /// command is waited for. `look` is told whether the run is over, after
    /// which it looks once and no more.
    async fn watch<T>(&mut self, mut look: impl FnMut(bool) -> Option<T>) -> Option<T> {
        let end = Instant::now() + self.supervisor.command_limit();
        loop {
            // Before the files are read: once the run is over they stay.
            let over = self.is_over();
            let found = look(over);
            self.listen();
            if found.is_some() || over || Instant::now() >= end {
                return found;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Has the server make one change and waits until its files show it. With
    /// `written`, only while the entry the server goes by is that one.
    async fn tell(&mut self, edit: &Edit, written_then: Option<&Value>) -> Result<Told> {
        // What the console says is told of this change alone.
        self.lines = None;
        self.said.clear();
        if is_malformed(edit) {
            return Ok(Told::not_sent());
        }
        if is_sendable(edit) {
            self.find_prefix().await?;
        }
        let whom = whom_of(edit);
        // Who is asked for now is no stranger to the watches of that name.
        if let Edit::Op(who) | Edit::Allow(who) = edit
            && let Some((whom, _)) = &whom
        {
            for watch in self.turn.watches.values_mut() {
                if watch.list == whom.list() && watch.name.eq_ignore_ascii_case(&who.name) {
                    watch.spared.push(who.uuid);
                }
            }
        }
        let dir = self.dir.clone();
        // One reading of the list, by which all of this is judged.
        let before = self.look_first(|| match &whom {
            Some((whom, _)) => Ok((written(&dir, whom.list())?, false)),
            None => Ok((Vec::new(), holds(&dir, edit)?)),
        });
        let (before, is_switched) = before.await?;
        let is_open = match &whom {
            Some((whom, adds)) => is_open(&before, whom, *adds, written_then),
            None => !is_switched,
        };
        if !is_open {
            return Ok(Told::Done(None));
        }
        if !is_sendable(edit) {
            return Ok(Told::not_sent());
        }
        match whom {
            Some((whom, true)) => self.tell_addition(edit, &whom, &before).await,
            Some((whom, false)) => self.tell_removal(edit, &whom, &before).await,
            // The switch, which was the other way.
            None => {
                self.tell_command(edit)?;
                let done = |_| holds(&dir, edit).unwrap_or(false).then_some(());
                let was = !matches!(edit, Edit::WhitelistOn(true));
                Ok(match self.watch(done).await {
                    Some(()) => Told::Done(Some(Undo(Back::Whitelist(was)))),
                    None => self.not_taken(),
                })
            }
        }
    }

    /// Takes back a change, by one command after the other.
    async fn undo(&mut self, undo: &Undo) -> Result<Told> {
        let Some(commands) = commands(&undo.0) else {
            return Ok(Told::not_sent());
        };
        let mut has_sent = false;
        for (edit, added) in commands {
            let added: Option<Value> = match added.map(serde_json::from_str).transpose() {
                Ok(added) => added,
                Err(_) => continue,
            };
            if matches!(edit, Edit::Op(_)) && op_level(&self.dir)? != USUAL_LEVEL {
                return Ok(Told::not_sent().after(has_sent));
            }
            let told = match self.tell(&edit, added.as_ref()).await {
                // What was sent before stays sent: the files have what there is.
                Err(_) if has_sent => return Ok(self.not_taken()),
                told => told?,
            };
            if matches!(told, Told::NotTaken { .. } | Told::NewName) {
                return Ok(told.after(has_sent));
            }
            has_sent |= told != Told::Done(None);
        }
        Ok(Told::Done(None))
    }

    async fn tell_addition(
        &mut self,
        edit: &Edit,
        whom: &Whom,
        before: &[Written],
    ) -> Result<Told> {
        let old = match whom {
            Whom::Player(_, who) => others(before, who),
            Whom::Address(_) => Vec::new(),
        };
        // Paper takes a name as it is typed.
        let is_new = match whom {
            Whom::Player(_, who) => {
                !matches!(self.kind, ServerKind::Paper | ServerKind::Purpur)
                    && is_new_to_the_game(&self.dir, who)
            }
            Whom::Address(_) => false,
        };
        self.tell_command(edit)?;
        let dir = self.dir.clone();
        let look = |_| {
            let entries = written(&dir, whom.list()).ok()?;
            if let Some(entry) = entry_of(&entries, whom) {
                return Some(Came::Asked(entry));
            }
            let Whom::Player(_, who) = whom else {
                return None;
            };
            let others = came(&entries, who, &old);
            (!others.is_empty()).then_some(Came::Others(others))
        };
        let came = self.watch(look).await;
        // Another number, taken back; or nothing, of which the server spoke.
        let mut was_another = came.is_none() && !self.said.is_empty() && !self.is_over();
        // What it did not give in time, or could not be taken back.
        let is_open = match came {
            Some(Came::Asked(entry)) => {
                let step = Step::Unadd(whom.clone(), entry);
                return Ok(Told::Done(Some(Undo(Back::List(step)))));
            }
            Some(Came::Others(others)) => {
                let backs = removals(whom.list(), others);
                was_another = self.take_back(backs).await;
                !was_another
            }
            None => true,
        };
        if is_open
            && !self.is_over()
            && let Whom::Player(list @ (List::Ops | List::Whitelist), who) = whom
        {
            self.late = Some(Late {
                list: *list,
                who: who.clone(),
                old,
            });
        }
        Ok(match is_new && was_another {
            true => Told::NewName,
            false => self.not_taken(),
        })
    }

    async fn tell_removal(&mut self, edit: &Edit, whom: &Whom, before: &[Written]) -> Result<Told> {
        // The command goes by the name, and could take the other one.
        if let Whom::Player(_, who) = whom
            && !others(before, who).is_empty()
        {
            return Ok(Told::not_sent());
        }
        let taken = before.iter().filter(|entry| whom.is(&entry.value));
        let taken: Vec<String> = taken.map(|entry| entry.text.clone()).collect();
        // `op` gives the level of the server, whatever this one had.
        let other_level = whom.list() == List::Ops && op_level(&self.dir)? != USUAL_LEVEL;
        self.tell_command(edit)?;
        let dir = self.dir.clone();
        let done = |_| holds(&dir, edit).unwrap_or(false).then_some(());
        Ok(match self.watch(done).await {
            Some(()) => {
                let step = Step::Restore(whom.clone(), taken);
                let back = match other_level {
                    true => Back::FileOnly(step),
                    false => Back::List(step),
                };
                Told::Done(Some(Undo(back)))
            }
            None => self.not_taken(),
        })
    }

    /// Takes off a list again what a command gave by mistake: a number is not the
    /// one that was meant, and whoever has it must not keep what was meant for
    /// another. With an entry beside it, only while the server goes by that one.
    /// `false` if something of it is still there.
    async fn take_back(&mut self, backs: Vec<(Edit, Option<String>)>) -> bool {
        let mut all_gone = true;
        for (back, only) in backs {
            let Some((whom, _)) = whom_of(&back) else {
                continue;
            };
            let dir = self.dir.clone();
            let is_it = |dir: &Path| {
                let only = only.as_deref();
                only.is_none_or(|only| is_still(dir, &whom, only))
            };
            let gone = || holds(&dir, &back).unwrap_or(false);
            // What is there in its place is not the app's to take.
            if !is_it(&dir) {
                continue;
            }
            // It may stop or have ended by now, which the look below finds out.
            if is_sendable(&back) {
                let _ = self.find_prefix().await;
                let _ = self.tell_command(&back);
                self.watch(|_| gone().then_some(())).await;
            }
            // The files of a server that is off can be changed, as long as no
            // other run has begun since.
            if !gone() && self.is_over() {
                let seen = Some((true, Some(self.run)));
                let _ = self.supervisor.change_files(self.id, seen, |server, _| {
                    match is_it(&server.dir) && !runs_elsewhere(&server.dir) {
                        true => lists::edit(&server.dir, &back, SystemTime::now()),
                        false => Ok(None),
                    }
                });
            }
            if !gone() && is_it(&dir) {
                all_gone = false;
                tracing::warn!(
                    server = %self.id,
                    list = ?whom.list(),
                    "a list keeps what a command gave to another one than was asked for"
                );
            }
        }
        all_gone
    }
}

/// What takes these off the list again, however its entries read.
fn removals(list: List, others: Vec<Account>) -> Vec<(Edit, Option<String>)> {
    let others = others.into_iter();
    others
        .filter_map(|other| Some((removal(&Whom::Player(list, other))?, None)))
        .collect()
}

/// Goes on looking for what a command that was not taken in time may still give
/// to another number, and takes itself off the watches when it ends.
async fn see_to_late(supervisor: Arc<Supervisor>, id: String, run: u64, watch: u64, late: Late) {
    look_out(&supervisor, &id, run, watch, late).await;
    supervisor.turn(&id).await.watches.remove(&watch);
}

/// As long as the run lasts, or has ended and no other has begun, and no longer
/// than for a while.
async fn look_out(supervisor: &Arc<Supervisor>, id: &str, run: u64, watch: u64, mut late: Late) {
    let end = Instant::now() + supervisor.late_limit();
    let Ok((dir, _)) = supervisor.folder_and_kind(id) else {
        return;
    };
    let state = supervisor.state(id);
    let is_on = || Instant::now() < end && state.borrow().last_run == Some(run);
    let whom = Whom::Player(late.list, late.who.clone());
    // The end is looked at before the files are.
    while is_on() {
        // And this before them too: once the run is over they stay.
        let over = state.borrow().run != Some(run);
        if let Ok(entries) = written(&dir, late.list) {
            if came(&entries, &late.who, &late.old).is_empty() {
                if entry_of(&entries, &whom).is_some() {
                    return;
                }
            } else {
                let left = end.saturating_duration_since(Instant::now());
                let Ok(turn) = tokio::time::timeout(left, supervisor.turn(id)).await else {
                    return;
                };
                let Some(spared) = turn.watches.get(&watch).map(|watch| watch.spared.clone())
                else {
                    return;
                };
                // Much can have happened while waiting.
                if !is_on() {
                    return;
                }
                let Ok(mut asking) = supervisor.asking_in(id, run, turn) else {
                    return;
                };
                let name = late.who.name.clone();
                let spared_now = spared.iter().map(|&uuid| Account {
                    name: name.clone(),
                    uuid,
                });
                late.old.extend(spared_now);
                if let Ok(entries) = written(&dir, late.list) {
                    let others = came(&entries, &late.who, &late.old);
                    // Who was asked for, then or since.
                    let has_asked = entries.iter().any(|entry| {
                        let there = player(&entry.value).map(|there| there.uuid);
                        entry.stands
                            && there.is_some_and(|there| {
                                there == late.who.uuid || spared.contains(&there)
                            })
                    });
                    // The command goes by the name, and could take the wrong one.
                    if !others.is_empty() && has_asked {
                        tracing::warn!(
                            server = %id,
                            list = ?late.list,
                            "a list keeps another one beside who was asked for under that name"
                        );
                        return;
                    }
                    if !others.is_empty() && asking.take_back(removals(late.list, others)).await {
                        return;
                    }
                }
            }
        }
        if over {
            return;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Runs an asking to its end also where whoever waits for it lets go: what a
/// command gave by mistake is still taken back.
async fn to_the_end(asking: impl Future<Output = Result<Told>> + Send + 'static) -> Result<Told> {
    match tokio::spawn(asking).await {
        Ok(told) => told,
        Err(broken) => match broken.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // The app is closing.
            Err(_) => Err(Error::Cancelled),
        },
    }
}

impl Supervisor {
    /// Waits for the turn to tell a server that is online something.
    async fn asking<'a>(&'a self, id: &'a str) -> Result<Asking<'a>> {
        let state = self.state(id);
        let online = || {
            let now = state.borrow();
            let run = matches!(now.state, RunState::Running { .. }).then_some(now.run);
            run.flatten()
        };
        let not_running = || Error::NotRunning(id.to_string());
        let run = online().ok_or_else(not_running)?;
        let turn = self.turn(id).await;
        // Much can have happened meanwhile.
        if online() != Some(run) {
            return Err(not_running());
        }
        self.asking_in(id, run, turn)
    }

    fn asking_in<'a>(
        &'a self,
        id: &'a str,
        run: u64,
        turn: OwnedMutexGuard<Watched>,
    ) -> Result<Asking<'a>> {
        let (dir, kind) = self.folder_and_kind(id)?;
        Ok(Asking {
            supervisor: self,
            id,
            run,
            state: self.state(id),
            dir,
            kind,
            lines: None,
            said: Vec::new(),
            has_asked: false,
            late: None,
            turn,
        })
    }

    /// Has what did not come in time watched for, after the answer.
    fn watch_late(self: &Arc<Self>, asking: &mut Asking<'_>) {
        static WATCHES: AtomicU64 = AtomicU64::new(0);
        if let Some(late) = asking.late.take() {
            let watch = WATCHES.fetch_add(1, Ordering::Relaxed);
            asking.turn.watches.insert(
                watch,
                Watch {
                    list: late.list,
                    name: late.who.name.clone(),
                    spared: Vec::new(),
                },
            );
            let (id, run) = (asking.id.to_string(), asking.run);
            tokio::spawn(see_to_late(self.clone(), id, run, watch, late));
        }
    }

    /// Changes a list of a server that is online, or its switch for the
    /// whitelist, by its command. What is so already is not sent.
    ///
    /// As with the others here, letting go of this does not end it: what is
    /// sent is seen through.
    ///
    /// Where the server gave a list to another number than the one of the
    /// change, as one without accounts behind a proxy can, that is taken back
    /// and the change is not taken. An operator or an entry of the whitelist
    /// that does not come in time is watched for on, for that case.
    pub async fn tell_lists(self: &Arc<Self>, id: &str, edit: &Edit) -> Result<Told> {
        check(edit)?;
        let (supervisor, id, edit) = (self.clone(), id.to_string(), edit.clone());
        to_the_end(async move {
            let mut asking = supervisor.asking(&id).await?;
            let told = asking.tell(&edit, None).await;
            supervisor.watch_late(&mut asking);
            told
        })
        .await
    }

    /// Takes back a change that [`Self::tell_lists`] or [`Self::ban_with_ip`]
    /// made, by commands. Nothing is sent for what the server does not go by any
    /// more as it was written, and not at all where [`Undo::can_be_told`] says
    /// no.
    pub async fn tell_undo(self: &Arc<Self>, id: &str, undo: &Undo) -> Result<Told> {
        let (supervisor, id, undo) = (self.clone(), id.to_string(), undo.clone());
        to_the_end(async move {
            let mut asking = supervisor.asking(&id).await?;
            let told = asking.undo(&undo).await;
            supervisor.watch_late(&mut asking);
            told
        })
        .await
    }

    /// Sends away someone who is connected. It is done once the server says that
    /// they are not there, in its log or when it is asked. Where it says so
    /// already, nothing is sent.
    pub async fn kick(
        self: &Arc<Self>,
        id: &str,
        name: &str,
        reason: Option<&str>,
    ) -> Result<Told> {
        let reason = reason.map(reason_of).transpose()?.flatten();
        if has_control(name) {
            return Err(Error::BadValue {
                key: "name".to_string(),
                reason: "it holds a line break or a control character",
            });
        }
        let (supervisor, id, name) = (self.clone(), id.to_string(), name.to_string());
        to_the_end(async move { supervisor.send_away(&id, &name, reason).await }).await
    }

    async fn send_away(&self, id: &str, name: &str, reason: Option<String>) -> Result<Told> {
        let mut asking = self.asking(id).await?;
        if !is_player_name(name) || name.len() > LONGEST_KICKED {
            return Ok(Told::not_sent());
        }
        asking.find_prefix().await?;
        let mut there = self.overview(id).borrow().players.names.clone();
        if !there.iter().any(|other| other == name)
            && let Some(answer) = self.answer_of(id).await
        {
            if is_missing(&answer, name) {
                return Ok(Told::Done(None));
            }
            there.extend(answer.names);
        }
        // The command finds a name in any spelling.
        let mut others = there.iter().filter(|other| *other != name);
        if others.any(|other| other.eq_ignore_ascii_case(name)) {
            return Ok(Told::not_sent());
        }
        // Who the log names it also says to have left.
        let is_heard = |names: Vec<String>| names.iter().any(|other| other == name);
        let was_heard = is_heard(self.heard_there(id));
        let kick = because(format!("kick {name}"), reason.as_deref());
        asking.send(kick)?;
        let end = Instant::now() + self.command_limit();
        let mut next_ask = Instant::now();
        loop {
            let over = asking.is_over();
            let mut gone = over || was_heard && !is_heard(self.heard_there(id));
            if !gone && Instant::now() >= next_ask {
                next_ask = Instant::now() + ASK_EVERY;
                let answer = self.answer_of(id).await;
                gone = answer.is_some_and(|answer| is_missing(&answer, name));
            }
            asking.listen();
            if gone {
                return Ok(Told::Done(None));
            }
            if Instant::now() >= end {
                return Ok(asking.not_taken());
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Bans a player and the address they are connected from. It is done once both
    /// entries are there; one that came of it alone stays.
    pub async fn ban_with_ip(
        self: &Arc<Self>,
        id: &str,
        who: &Account,
        reason: Option<&str>,
    ) -> Result<Told> {
        let reason = reason.map(reason_of).transpose()?.flatten();
        let ban = Edit::Ban {
            who: who.clone(),
            reason: reason.clone(),
        };
        check(&ban)?;
        let (supervisor, id, who) = (self.clone(), id.to_string(), who.clone());
        to_the_end(async move { supervisor.ban_both(&id, &who, ban, reason).await }).await
    }

    async fn ban_both(
        &self,
        id: &str,
        who: &Account,
        ban: Edit,
        reason: Option<String>,
    ) -> Result<Told> {
        let mut asking = self.asking(id).await?;
        asking.find_prefix().await?;
        let there = self.overview(id).borrow().players.names.clone();
        let mut alike = there
            .iter()
            .filter(|name| name.eq_ignore_ascii_case(&who.name));
        // The address is that of whoever the command finds by the name.
        if let Some(found) = alike.next()
            && (*found != who.name || alike.next().is_some())
        {
            return Ok(Told::not_sent());
        }
        let dir = asking.dir.clone();
        let before = asking.look_first(|| {
            let banned = written(&dir, List::Banned)?;
            Ok((banned, written(&dir, List::BannedIps)?))
        });
        let (banned_before, ips_before) = before.await?;
        let whom = Whom::Player(List::Banned, who.clone());
        let is_banned = entry_of(&banned_before, &whom).is_some();
        let old = others(&banned_before, who);
        // The address first: a ban sends them away, and then nothing tells theirs.
        let address = because(format!("ban-ip {}", who.name), reason.as_deref());
        asking.send(address)?;
        // From here on both files are looked at to the end, whatever comes of
        // the second command.
        let is_sent = !is_banned && asking.tell_command(&ban).is_ok();
        let look = |_| {
            let banned = written(&dir, List::Banned).ok()?;
            let ips = written(&dir, List::BannedIps).ok()?;
            let new = new_addresses(&ips, &ips_before);
            // Without the command they are not of its doing.
            let others = match is_sent {
                true => came(&banned, who, &old),
                false => Vec::new(),
            };
            if !others.is_empty() {
                let only = <[_; 1]>::try_from(new).ok().map(|[only]| only);
                return Some(Both::Others(others, only));
            }
            let entry = entry_of(&banned, &whom)?;
            let (address, text) = match <[_; 1]>::try_from(new) {
                Ok([only]) => only,
                Err(new) => return (!new.is_empty()).then_some(Both::Unsure),
            };
            let mut backs = vec![Back::List(Step::Unadd(address, text))];
            if is_sent {
                backs.push(Back::List(Step::Unadd(whom.clone(), entry)));
            }
            Some(Both::Done(backs))
        };
        Ok(match asking.watch(look).await {
            Some(Both::Done(backs)) => Told::Done(Some(Undo(Back::Each(backs)))),
            Some(Both::Others(others, address)) => {
                let mut backs = removals(List::Banned, others);
                let address =
                    address.and_then(|(whom, entry)| Some((removal(&whom)?, Some(entry))));
                backs.extend(address);
                asking.take_back(backs).await;
                asking.not_taken()
            }
            Some(Both::Unsure) | None => asking.not_taken(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::people::Account;
    use uuid::Uuid;

    #[test]
    fn what_is_so_and_what_is_to_be_undone_are_judged_on_one_reading() {
        let who = Account {
            name: "Steve".to_string(),
            uuid: Uuid::from_u128(1),
        };
        let whom = Whom::Player(List::Banned, who);
        let entry = |reason: &str| {
            let value = serde_json::json!({
                "uuid": Uuid::from_u128(1).to_string(),
                "name": "Steve",
                "expires": "forever",
                "reason": reason,
            });
            Written {
                text: value.to_string(),
                value,
                stands: true,
            }
        };
        let then = entry("then").value;
        // Taking the ban off again, where it was this one that was written.
        let is_open = |read: &[Written]| is_open(read, &whom, false, Some(&then));
        assert!(is_open(&[entry("then")]));
        // A newer one beside it, which the server goes by.
        assert!(!is_open(&[entry("then"), entry("newer")]));
        // None at all.
        assert!(!is_open(&[]));
    }

    #[test]
    fn each_kind_of_server_is_told_in_its_own_words() {
        use ServerKind::*;
        let who = Account {
            name: "Steve".to_string(),
            uuid: Uuid::nil(),
        };
        let reason = Some("  spam it  ".to_string());
        let ip = "1.2.3.4".parse().unwrap();
        let rows = [
            (Edit::Op(who.clone()), "op Steve"),
            (Edit::Deop(who.clone()), "deop Steve"),
            (Edit::Allow(who.clone()), "whitelist add Steve"),
            (Edit::Disallow(who.clone()), "whitelist remove Steve"),
            (Edit::WhitelistOn(true), "whitelist on"),
            (Edit::WhitelistOn(false), "whitelist off"),
            (
                Edit::Ban {
                    who: who.clone(),
                    reason: reason.clone(),
                },
                "ban Steve spam it",
            ),
            (
                Edit::Ban {
                    who: who.clone(),
                    reason: Some("  ".to_string()),
                },
                "ban Steve",
            ),
            (Edit::Pardon(who), "pardon Steve"),
            (Edit::BanIp { ip, reason }, "ban-ip 1.2.3.4 spam it"),
            (Edit::PardonIp("1.2.3.4".to_string()), "pardon-ip 1.2.3.4"),
            (
                Edit::BanIp {
                    ip,
                    reason: Some("@a a@b".to_string()),
                },
                "ban-ip 1.2.3.4 \u{ff20}a a\u{ff20}b",
            ),
        ];
        for (kinds, prefix) in [
            (&[Vanilla, Fabric, Forge, NeoForge, Quilt][..], ""),
            (&[Paper, Spigot, Purpur, Arclight][..], "minecraft:"),
        ] {
            for kind in kinds {
                for (edit, command) in &rows {
                    let typed = as_typed(*kind, command_of(edit));
                    assert_eq!(typed, format!("{prefix}{command}"));
                }
            }
        }
    }
}

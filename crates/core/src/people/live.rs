//! The lists of a server that runs, changed by its own commands.
//!
//! A command is a line typed into its console. Whether it did what was asked is
//! told by the files the server writes, never by what it prints: plugins and
//! languages change that. The command goes by a name, so what came is also
//! checked for whose number it is, and nothing is sent that the server would
//! take for another one, for several or for none.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::broadcast::{self, error::TryRecvError};
use tokio::sync::{OwnedMutexGuard, watch};

use super::lists::{
    Back, Edit, List, Step, Undo, Whom, Written, check, given_reason, holds, op_level, player,
    time_of, whom_of, written,
};
use super::{Account, has_control, is_player_name, reason_of};
use crate::model::ServerKind;
use crate::run::{ConsoleLine, Level, RunSnapshot, RunState, Supervisor};
use crate::{Error, Result};

/// How often the files are looked at while a command is waited for.
const POLL: Duration = Duration::from_millis(100);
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
    /// first lines the console had after the command, for the screen only, and
    /// none where nothing was sent.
    NotTaken { said: Vec<String> },
}

impl Told {
    /// What is told where no command is about exactly whom it should be.
    fn not_sent() -> Told {
        Told::NotTaken { said: Vec::new() }
    }
}

/// The command that asks a server of this kind for a change that passed
/// [`check`].
pub(crate) fn command_of(kind: ServerKind, edit: &Edit) -> String {
    let named = |verb: &str, who: &Account| format!("{verb} {}", who.name);
    let command = match edit {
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
    };
    as_typed(kind, command)
}

/// A command with the reason after it, if there is one.
fn because(command: String, reason: Option<&str>) -> String {
    let reason = reason.map(str::trim);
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

/// The change that puts them on the list as the entries that were taken out had
/// them. `None` if a command would make something else of them.
fn restoring(whom: &Whom, taken: &[String]) -> Option<Edit> {
    // Of several the server takes the last.
    let entry: Value = serde_json::from_str(taken.last()?).ok()?;
    let field = |key| entry.get(key).and_then(Value::as_str);
    // The reason of a ban that a command can give again, if it can.
    let reason = || -> Option<Option<String>> {
        // A command bans for ever.
        if field("expires").and_then(time_of).is_some() {
            return None;
        }
        match given_reason(&entry) {
            None => Some(None),
            // The game puts names in the place of an `@a`.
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
    /// Entries of that name with other numbers.
    Others(Vec<Account>),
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
    _turn: OwnedMutexGuard<()>,
}

impl Asking<'_> {
    fn is_over(&self) -> bool {
        self.state.borrow().run != Some(self.run)
    }

    fn send(&mut self, command: &str) -> Result<()> {
        if self.lines.is_none() {
            self.lines = Some(self.supervisor.console(self.id).1);
        }
        self.supervisor.send_to(self.id, self.run, command)
    }

    fn tell_command(&mut self, edit: &Edit) -> Result<()> {
        self.send(&command_of(self.kind, edit))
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

    /// Has the server make one change and waits until its files show it.
    async fn tell(&mut self, edit: &Edit) -> Result<Told> {
        // What the console says is told of this change alone.
        self.lines = None;
        self.said.clear();
        let whom = whom_of(edit);
        let dir = self.dir.clone();
        let before = self.look_first(|| {
            let entries = match &whom {
                Some((whom, _)) => written(&dir, whom.list())?,
                None => Vec::new(),
            };
            Ok((holds(&dir, edit)?, entries))
        });
        let (is_so, before) = before.await?;
        if is_so {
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
        Ok(match self.watch(look).await {
            Some(Came::Asked(entry)) => {
                let step = Step::Unadd(whom.clone(), entry);
                Told::Done(Some(Undo(Back::List(step))))
            }
            Some(Came::Others(others)) => {
                self.take_back(whom.list(), others).await;
                self.not_taken()
            }
            None => self.not_taken(),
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

    /// Takes a list away again from whom a command gave it to by mistake: their
    /// number is not the one that was meant, and whoever has it must not keep
    /// what was meant for another.
    async fn take_back(&mut self, list: List, others: Vec<Account>) {
        for other in others {
            let Some(back) = removal(&Whom::Player(list, other)) else {
                continue;
            };
            let dir = self.dir.clone();
            let gone = || holds(&dir, &back).unwrap_or(false);
            // It may have ended by now, which the look below finds out.
            if is_sendable(&back) {
                let _ = self.tell_command(&back);
                self.watch(|_| gone().then_some(())).await;
            }
            // The files of a server that is off can be changed.
            if !gone() && self.is_over() {
                let _ = self.supervisor.edit_lists(self.id, &back);
            }
            if !gone() {
                tracing::warn!(
                    server = %self.id,
                    ?list,
                    "a list keeps what a command gave to another number than was asked for"
                );
            }
        }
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
        let (dir, kind) = self.folder_and_kind(id)?;
        Ok(Asking {
            supervisor: self,
            id,
            run,
            state,
            dir,
            kind,
            lines: None,
            said: Vec::new(),
            _turn: turn,
        })
    }

    /// Changes a list of a server that is online, or its switch for the
    /// whitelist, by its command. What is so already is not sent.
    ///
    /// As with the others here, letting go of this does not end it: what is
    /// sent is seen through.
    ///
    /// Where the server gave a list to another number than the one of the
    /// change, as one without accounts behind a proxy can, that is taken back
    /// and the change is not taken.
    pub async fn tell_lists(self: &Arc<Self>, id: &str, edit: &Edit) -> Result<Told> {
        check(edit)?;
        let (supervisor, id, edit) = (self.clone(), id.to_string(), edit.clone());
        to_the_end(async move { supervisor.asking(&id).await?.tell(&edit).await }).await
    }

    /// Takes back a change that [`Self::tell_lists`] or [`Self::ban_with_ip`]
    /// made, by commands. Nothing is sent for what is not there any more as it was
    /// written, and not at all where [`Undo::can_be_told`] says no.
    pub async fn tell_undo(self: &Arc<Self>, id: &str, undo: &Undo) -> Result<Told> {
        let (supervisor, id, undo) = (self.clone(), id.to_string(), undo.clone());
        to_the_end(async move { supervisor.undo_told(&id, &undo).await }).await
    }

    async fn undo_told(&self, id: &str, undo: &Undo) -> Result<Told> {
        let mut asking = self.asking(id).await?;
        let Some(commands) = commands(&undo.0) else {
            return Ok(Told::not_sent());
        };
        for (edit, added) in commands {
            if let Some(added) = added {
                let Some((whom, _)) = whom_of(&edit) else {
                    continue;
                };
                let dir = asking.dir.clone();
                let entries = asking.look_first(|| written(&dir, whom.list())).await?;
                let added: Option<Value> = serde_json::from_str(added).ok();
                let is_there = entries
                    .iter()
                    .any(|entry| entry.stands && Some(&entry.value) == added.as_ref());
                if !is_there {
                    continue;
                }
            }
            if matches!(edit, Edit::Op(_)) && op_level(&asking.dir)? != USUAL_LEVEL {
                return Ok(Told::not_sent());
            }
            let told = asking.tell(&edit).await?;
            if matches!(told, Told::NotTaken { .. }) {
                return Ok(told);
            }
        }
        Ok(Told::Done(None))
    }

    /// Sends away someone who is connected. It is done once they are not among
    /// those who are there.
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
        let overview = self.overview(id);
        let before = overview.borrow().players.clone();
        // The command finds a name in any spelling.
        let alike = before.names.iter();
        let alike = alike.filter(|there| there.eq_ignore_ascii_case(name));
        if alike.count() > 1 {
            return Ok(Told::not_sent());
        }
        if !before.names.iter().any(|there| there == name) {
            // A server can name only some of those on it.
            return Ok(match before.online as usize <= before.names.len() {
                true => Told::Done(None),
                false => Told::not_sent(),
            });
        }
        let kick = because(format!("kick {name}"), reason.as_deref());
        asking.send(&as_typed(asking.kind, kick))?;
        let gone = |over| {
            let now = overview.borrow();
            let players = &now.players;
            let is_listed = players.names.iter().any(|there| there == name);
            let fewer =
                players.online < before.online || players.online as usize <= players.names.len();
            (over || !is_listed && fewer).then_some(())
        };
        Ok(match asking.watch(gone).await {
            Some(()) => Told::Done(None),
            None => asking.not_taken(),
        })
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
        asking.send(&as_typed(asking.kind, address))?;
        if !is_banned {
            asking.tell_command(&ban)?;
        }
        let look = |_| {
            let banned = written(&dir, List::Banned).ok()?;
            let others = came(&banned, who, &old);
            if !others.is_empty() {
                return Some(Both::Others(others));
            }
            let entry = entry_of(&banned, &whom)?;
            let ips = written(&dir, List::BannedIps).ok()?;
            let new = ips.iter().rev().filter(|ip| ip.stands).find_map(|new| {
                let ip = new.value.get("ip")?.as_str()?;
                let address = Whom::Address(ip.to_string());
                let was_there = ips_before
                    .iter()
                    .any(|old| old.stands && address.is(&old.value));
                (!was_there).then(|| (address, new.text.clone()))
            })?;
            let mut backs = vec![Back::List(Step::Unadd(new.0, new.1))];
            if !is_banned {
                backs.push(Back::List(Step::Unadd(whom.clone(), entry)));
            }
            Some(Both::Done(backs))
        };
        Ok(match asking.watch(look).await {
            Some(Both::Done(backs)) => Told::Done(Some(Undo(Back::Each(backs)))),
            Some(Both::Others(others)) => {
                asking.take_back(List::Banned, others).await;
                asking.not_taken()
            }
            None => asking.not_taken(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::people::Account;
    use uuid::Uuid;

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
        ];
        for (kinds, prefix) in [
            (&[Vanilla, Fabric, Forge, NeoForge, Quilt][..], ""),
            (&[Paper, Spigot, Purpur, Arclight][..], "minecraft:"),
        ] {
            for kind in kinds {
                for (edit, command) in &rows {
                    assert_eq!(command_of(*kind, edit), format!("{prefix}{command}"));
                }
            }
        }
    }
}

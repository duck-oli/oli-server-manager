//! The four lists a server keeps of its players, and its switch for the
//! whitelist, read and changed in the files of the server.
//!
//! The lists say who may do anything there, so only the entries of whom a change
//! is about are touched: the others stay to the byte, also those the app cannot
//! make sense of. A file that cannot be read is not written to.

use std::collections::HashMap;
use std::net::IpAddr;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use serde_json::value::RawValue;
use uuid::Uuid;

use super::{Account, has_control, is_player_name, reason_of};
use crate::config::{self, MAX_BYTES, Properties, read_own, rewrite_or_leave};
use crate::files::runs_elsewhere;
use crate::run::Supervisor;
use crate::{APP_NAME, Error, Result};

/// The reason the server writes for a ban that was given none.
const NO_REASON: &str = "Banned by an operator.";
const BOM: char = '\u{FEFF}';
const WHITE_LIST: &str = "white-list";
const SETTINGS: &str = "server.properties";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum List {
    Ops,
    Whitelist,
    Banned,
    BannedIps,
}

impl List {
    pub fn file(self) -> &'static str {
        match self {
            List::Ops => "ops.json",
            List::Whitelist => "whitelist.json",
            List::Banned => "banned-players.json",
            List::BannedIps => "banned-ips.json",
        }
    }

    /// Where servers before 1.7.6 keep the list.
    fn old_file(self) -> &'static str {
        match self {
            List::Ops => "ops.txt",
            List::Whitelist => "white-list.txt",
            List::Banned => "banned-players.txt",
            List::BannedIps => "banned-ips.txt",
        }
    }

    /// Whether an entry is a ban whose time is over. The game takes what it
    /// cannot read as a time for ever.
    fn ran_out(self, entry: &Value, now: SystemTime) -> bool {
        let expires = text(entry, "expires").and_then(time_of);
        matches!(self, List::Banned | List::BannedIps)
            && expires.is_some_and(|expires| expires < seconds(now))
    }

    /// The entries that count: not a ban that ran out, and none of a player or
    /// an address whose last entry ran out, which is the one the server takes.
    fn standing<'a>(self, entries: &'a [Entry], now: SystemTime) -> Vec<&'a Value> {
        let known_by = |entry: &Value| match self {
            List::BannedIps => text(entry, "ip").map(address),
            _ => player(entry).map(|player| player.uuid.to_string()),
        };
        let values = || entries.iter().map(|entry| &entry.value);
        // A later one takes the place of an earlier one here too.
        let last: HashMap<String, bool> = values()
            .filter_map(|entry| Some((known_by(entry)?, self.ran_out(entry, now))))
            .collect();
        values()
            .filter(|entry| {
                !self.ran_out(entry, now) && !known_by(entry).is_some_and(|key| last[&key])
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub who: Account,
    pub level: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ban {
    pub who: Account,
    pub reason: Option<String>,
    /// As the file writes it.
    pub created: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpBan {
    pub ip: String,
    pub reason: Option<String>,
    pub created: Option<String>,
}

impl Ban {
    /// When they were banned, where the file says it in a way the game reads.
    pub fn created_at(&self) -> Option<SystemTime> {
        moment(self.created.as_deref()?)
    }
}

impl IpBan {
    /// [`Ban::created_at`] of an address.
    pub fn created_at(&self) -> Option<SystemTime> {
        moment(self.created.as_deref()?)
    }
}

fn moment(written: &str) -> Option<SystemTime> {
    let after = u64::try_from(time_of(written)?).ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(after))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lists {
    pub ops: Vec<Op>,
    pub whitelist: Vec<Account>,
    pub banned: Vec<Ban>,
    pub banned_ips: Vec<IpBan>,
    /// What the settings say. `None` if they do not: then the game goes by its
    /// own way, see [`whitelist_by_default`](super::whitelist_by_default).
    pub whitelist_on: Option<bool>,
    pub online_mode: bool,
    /// The lists whose files cannot be read. They are empty here.
    pub unread: Vec<List>,
}

/// A change the user asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    Op(Account),
    Deop(Account),
    Allow(Account),
    Disallow(Account),
    WhitelistOn(bool),
    Ban {
        who: Account,
        reason: Option<String>,
    },
    Pardon(Account),
    BanIp {
        ip: IpAddr,
        reason: Option<String>,
    },
    PardonIp(String),
}

/// How a change that was made is taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undo(pub(super) Back);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Back {
    Whitelist(bool),
    List(Step),
    /// A step that no command of a running server does: only the files can.
    FileOnly(Step),
    /// Of a change of several lists.
    Each(Vec<Back>),
}

/// Whom a change of a list is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Whom {
    Player(List, Account),
    Address(String),
}

/// What is done to the file of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Step {
    /// Puts them on it, with an entry of these fields.
    Add(Whom, Vec<(&'static str, Value)>),
    /// Takes out every entry of theirs.
    Remove(Whom),
    /// Takes back an `Add`, of which this is the entry as it was written.
    Unadd(Whom, String),
    /// Takes back a `Remove`, with the entries as they were written.
    Restore(Whom, Vec<String>),
}

impl Whom {
    pub(super) fn list(&self) -> List {
        match self {
            Whom::Player(list, _) => *list,
            Whom::Address(_) => List::BannedIps,
        }
    }

    /// Whether an entry is about them: by the number, or by the name where an
    /// entry has none.
    pub(super) fn is(&self, entry: &Value) -> bool {
        match self {
            Whom::Player(_, who) => {
                match text(entry, "uuid").and_then(|uuid| Uuid::parse_str(uuid).ok()) {
                    Some(uuid) => uuid == who.uuid,
                    None => {
                        text(entry, "name").is_some_and(|name| name.eq_ignore_ascii_case(&who.name))
                    }
                }
            }
            Whom::Address(ip) => {
                text(entry, "ip").is_some_and(|other| address(other) == address(ip))
            }
        }
    }

    /// Whether an entry puts them on the list for the server too.
    pub(super) fn stands_for(&self, entry: &Value) -> bool {
        self.is(entry) && (matches!(self, Whom::Address(_)) || player(entry).is_some())
    }
}

impl Step {
    fn whom(&self) -> &Whom {
        match self {
            Step::Add(whom, _)
            | Step::Remove(whom)
            | Step::Unadd(whom, _)
            | Step::Restore(whom, _) => whom,
        }
    }
}

/// An entry of a list: the text that writes it, and what it reads as.
struct Entry<'a> {
    written: &'a str,
    value: Value,
}

/// An entry that is to be written.
enum New<'a> {
    Fields(&'a [(&'static str, Value)]),
    /// As it was in the file.
    Written(&'a str),
}

impl New<'_> {
    /// The text of the entry: on lines of its own with `lines`, which are the
    /// line ending, the indent of the entry and that of its fields beyond it.
    fn text(&self, lines: Option<(&str, &str, &str)>) -> String {
        let fields = match self {
            New::Written(written) => return written.to_string(),
            New::Fields(fields) => fields,
        };
        match lines {
            Some((newline, indent, step)) => {
                let fields: Vec<String> = fields
                    .iter()
                    .map(|(key, value)| format!("{indent}{step}\"{key}\": {value}"))
                    .collect();
                let fields = fields.join(&format!(",{newline}"));
                format!("{{{newline}{fields}{newline}{indent}}}")
            }
            None => {
                let fields: Vec<String> = fields
                    .iter()
                    .map(|(key, value)| format!("\"{key}\":{value}"))
                    .collect();
                format!("{{{}}}", fields.join(","))
            }
        }
    }
}

/// The lists of a server as its files have them, whether it runs or not.
pub fn read(server_dir: &Path) -> Result<Lists> {
    let settings = config::read_file(server_dir, SETTINGS)?;
    let properties = Properties::of_file(settings.as_deref());
    let now = SystemTime::now();
    let mut unread = Vec::new();
    let mut entries = |list| -> Vec<Value> {
        let found = bytes_of(server_dir, list).and_then(|bytes| {
            let bytes = bytes.unwrap_or_default();
            let (_, body) = body_of(list, &bytes)?;
            let entries = entries_of(list, body)?;
            Ok(list.standing(&entries, now).into_iter().cloned().collect())
        });
        found.unwrap_or_else(|_| {
            unread.push(list);
            Vec::new()
        })
    };
    let ops = entries(List::Ops)
        .iter()
        .filter_map(|entry| {
            let level = entry.get("level").and_then(Value::as_u64);
            Some(Op {
                who: player(entry)?,
                // None is what the server takes for one that is not there.
                level: level.and_then(|level| level.try_into().ok()).unwrap_or(0),
            })
        })
        .collect();
    let whitelist = entries(List::Whitelist).iter().filter_map(player).collect();
    let banned = entries(List::Banned)
        .iter()
        .filter_map(|entry| {
            Some(Ban {
                who: player(entry)?,
                reason: given_reason(entry),
                created: text(entry, "created").map(String::from),
            })
        })
        .collect();
    let banned_ips = entries(List::BannedIps)
        .iter()
        .filter_map(|entry| {
            Some(IpBan {
                ip: text(entry, "ip")?.to_string(),
                reason: given_reason(entry),
                created: text(entry, "created").map(String::from),
            })
        })
        .collect();
    let online = properties.get("online-mode");
    // Only what a file says: the basic entries are nobody's choice.
    let whitelist_on = settings.and_then(|_| whitelist_on(&properties));
    Ok(Lists {
        ops,
        whitelist,
        banned,
        banned_ips,
        whitelist_on,
        online_mode: online.is_none_or(|value| value.eq_ignore_ascii_case("true")),
        unread,
    })
}

/// Whether the server would already find in the files what `edit` asks for.
pub fn holds(server_dir: &Path, edit: &Edit) -> Result<bool> {
    check(edit)?;
    let Some((whom, adds)) = whom_of(edit) else {
        let on = matches!(edit, Edit::WhitelistOn(true));
        return Ok(whitelist_named(server_dir)? == Some(on));
    };
    let list = whom.list();
    let bytes = bytes_of(server_dir, list)?.unwrap_or_default();
    let (_, body) = body_of(list, &bytes)?;
    let entries = entries_of(list, body)?;
    let entries = list.standing(&entries, SystemTime::now());
    Ok(is_so(entries, &whom, adds))
}

/// Whether the entries of a list that stand are as a change asks.
pub(super) fn is_so<'a>(
    standing: impl IntoIterator<Item = &'a Value>,
    whom: &Whom,
    adds: bool,
) -> bool {
    let mut standing = standing.into_iter();
    match adds {
        true => standing.any(|entry| whom.stands_for(entry)),
        false => !standing.any(|entry| whom.is(entry)),
    }
}

/// Whom a change of a list is about, and whether it puts them on it. `None` for
/// the switch.
pub(super) fn whom_of(edit: &Edit) -> Option<(Whom, bool)> {
    let player = |list, who: &Account| Whom::Player(list, who.clone());
    Some(match edit {
        Edit::WhitelistOn(_) => return None,
        Edit::Op(who) => (player(List::Ops, who), true),
        Edit::Deop(who) => (player(List::Ops, who), false),
        Edit::Allow(who) => (player(List::Whitelist, who), true),
        Edit::Disallow(who) => (player(List::Whitelist, who), false),
        Edit::Ban { who, .. } => (player(List::Banned, who), true),
        Edit::Pardon(who) => (player(List::Banned, who), false),
        Edit::BanIp { ip, .. } => (Whom::Address(ip.to_string()), true),
        Edit::PardonIp(ip) => (Whom::Address(ip.clone()), false),
    })
}

/// An entry of the file of a list.
pub(super) struct Written {
    pub(super) text: String,
    pub(super) value: Value,
    /// Whether the server takes it: a ban that ran out does not count.
    pub(super) stands: bool,
}

/// The entries of a list as they are written.
pub(super) fn written(server_dir: &Path, list: List) -> Result<Vec<Written>> {
    let bytes = bytes_of(server_dir, list)?.unwrap_or_default();
    let (_, body) = body_of(list, &bytes)?;
    let entries = entries_of(list, body)?;
    let standing = list.standing(&entries, SystemTime::now());
    let stands: Vec<bool> = entries
        .iter()
        .map(|entry| standing.iter().any(|s| std::ptr::eq(*s, &entry.value)))
        .collect();
    let written = entries.into_iter().zip(stands);
    Ok(written
        .map(|(entry, stands)| Written {
            text: entry.written.to_string(),
            value: entry.value,
            stands,
        })
        .collect())
}

/// Changes the files of a server, which must not run: it would write its lists
/// over what is written here. `None` if they are so already, and then nothing is
/// written.
pub fn edit(server_dir: &Path, edit: &Edit, now: SystemTime) -> Result<Option<Undo>> {
    check(edit)?;
    let ban = |reason: &Option<String>| -> Result<Vec<(&'static str, Value)>> {
        let reason = reason.as_deref().map(reason_of).transpose()?.flatten();
        Ok(vec![
            ("created", utc(now).into()),
            ("source", APP_NAME.into()),
            ("expires", "forever".into()),
            ("reason", reason.as_deref().unwrap_or(NO_REASON).into()),
        ])
    };
    let named = |who: &Account| -> Vec<(&'static str, Value)> {
        vec![
            ("uuid", who.uuid.to_string().into()),
            ("name", who.name.as_str().into()),
        ]
    };
    let player = |list, who: &Account| Whom::Player(list, who.clone());
    let step = match edit {
        Edit::WhitelistOn(on) => return switch(server_dir, *on, || {}),
        Edit::Op(who) => {
            let mut fields = named(who);
            fields.push(("level", op_level(server_dir)?.into()));
            fields.push(("bypassesPlayerLimit", false.into()));
            Step::Add(player(List::Ops, who), fields)
        }
        Edit::Deop(who) => Step::Remove(player(List::Ops, who)),
        Edit::Allow(who) => Step::Add(player(List::Whitelist, who), named(who)),
        Edit::Disallow(who) => Step::Remove(player(List::Whitelist, who)),
        Edit::Ban { who, reason } => {
            let fields = [named(who), ban(reason)?].concat();
            Step::Add(player(List::Banned, who), fields)
        }
        Edit::Pardon(who) => Step::Remove(player(List::Banned, who)),
        Edit::BanIp { ip, reason } => {
            let ip = ip.to_string();
            let mut fields = vec![("ip", Value::from(ip.as_str()))];
            fields.extend(ban(reason)?);
            Step::Add(Whom::Address(ip), fields)
        }
        Edit::PardonIp(ip) => Step::Remove(Whom::Address(ip.clone())),
    };
    let back = write(server_dir, &step, now, || {})?;
    Ok(back.map(|step| Undo(Back::List(step))))
}

/// Takes a change back. What was added goes by its very text, and whoever was
/// taken out and is there again meanwhile stays as they are now.
pub fn undo(server_dir: &Path, undo: &Undo) -> Result<()> {
    take_back(server_dir, &undo.0)
}

fn take_back(server_dir: &Path, back: &Back) -> Result<()> {
    match back {
        Back::Whitelist(on) => switch(server_dir, *on, || {}).map(drop),
        Back::List(step) | Back::FileOnly(step) => {
            write(server_dir, step, SystemTime::now(), || {}).map(drop)
        }
        Back::Each(backs) => backs
            .iter()
            .try_for_each(|back| take_back(server_dir, back)),
    }
}

impl Supervisor {
    /// [`edit`] for a server that is off, which is not started meanwhile.
    pub fn edit_lists(&self, id: &str, edit: &Edit) -> Result<Option<Undo>> {
        self.while_off(id, |dir| self::edit(dir, edit, SystemTime::now()))
    }

    /// [`undo`] for a server that is off.
    pub fn undo_lists(&self, id: &str, undo: &Undo) -> Result<()> {
        self.while_off(id, |dir| self::undo(dir, undo))
    }

    fn while_off<T>(&self, id: &str, work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        self.change_files(id, None, |server, running| {
            if running {
                return Err(Error::AlreadyRunning(id.to_string()));
            }
            // One that another program runs keeps what it read at its start, and
            // writes its own over the files.
            if runs_elsewhere(&server.dir) {
                return Err(Error::RunsElsewhere(id.to_string()));
            }
            work(&server.dir)
        })
    }
}

/// Refuses what is no name or holds what could end a line. What is only taken out
/// of a file may be named as the file has it.
pub(super) fn check(edit: &Edit) -> Result<()> {
    let bad = |key: &str, reason| {
        Err(Error::BadValue {
            key: key.to_string(),
            reason,
        })
    };
    match edit {
        Edit::Op(who) | Edit::Allow(who) | Edit::Ban { who, .. } if !is_player_name(&who.name) => {
            bad("name", "this is not the name of a player")
        }
        Edit::Deop(who) | Edit::Disallow(who) | Edit::Pardon(who) if has_control(&who.name) => {
            bad("name", "it holds a line break or a control character")
        }
        Edit::PardonIp(ip) if has_control(ip) => {
            bad("ip", "it holds a line break or a control character")
        }
        Edit::Ban {
            reason: Some(reason),
            ..
        }
        | Edit::BanIp {
            reason: Some(reason),
            ..
        } => reason_of(reason).map(drop),
        _ => Ok(()),
    }
}

/// Switches the whitelist. How it was is judged on the bytes that are replaced:
/// what somebody else switched meanwhile is not the app's to undo. Where nothing
/// is said of it, what the game would do is not known here: it is written.
fn switch(server_dir: &Path, on: bool, before_replace: impl FnMut()) -> Result<Option<Undo>> {
    let make = |before: Option<&[u8]>| {
        let mut properties = Properties::of_file(before);
        let named = before.and_then(|_| whitelist_on(&properties));
        if named == Some(on) {
            return Ok((None, None));
        }
        properties.set(WHITE_LIST, &on.to_string());
        let undo = Undo(Back::Whitelist(!on));
        Ok((Some(undo), Some(properties.to_bytes())))
    };
    rewrite_or_leave(server_dir, SETTINGS, make, before_replace)
}

/// What a `server.properties` says of the whitelist. Only `true` is on, as the
/// game reads it.
fn whitelist_on(properties: &Properties) -> Option<bool> {
    let value = properties.get(WHITE_LIST);
    value.map(|value| value.eq_ignore_ascii_case("true"))
}

/// [`whitelist_on`] of a server's file, which says nothing if it is not there.
fn whitelist_named(server_dir: &Path) -> Result<Option<bool>> {
    let bytes = config::read_file(server_dir, SETTINGS)?;
    Ok(bytes.and_then(|bytes| whitelist_on(&Properties::parse(&bytes))))
}

/// The level the server gives whom it makes an operator.
pub(super) fn op_level(server_dir: &Path) -> Result<u8> {
    let properties = config::load(server_dir)?;
    let level = properties.get("op-permission-level");
    let level = level.and_then(|level| level.parse().ok());
    Ok(level.filter(|level| (1..=4).contains(level)).unwrap_or(4))
}

/// Does a step to the file of its list and gives the step that takes it back.
/// `None` if there is nothing to do, and then nothing is written.
/// `before_replace` is that of [`rewrite_or_leave`].
fn write(
    server_dir: &Path,
    step: &Step,
    now: SystemTime,
    before_replace: impl FnMut(),
) -> Result<Option<Step>> {
    let list = step.whom().list();
    let make = |before: Option<&[u8]>| {
        not_only_old(server_dir, list, before)?;
        Ok(match apply(step, before, now)? {
            Some((after, back)) => (Some(back), Some(after)),
            None => (None, None),
        })
    };
    match rewrite_or_leave(server_dir, list.file(), make, before_replace) {
        // It is larger than what is read.
        Err(Error::Parse { .. }) => Err(unreadable(list)),
        written => written,
    }
}

/// What a step makes of the bytes of its list, and the step that takes it back.
/// `None` if there is nothing to do.
fn apply(step: &Step, bytes: Option<&[u8]>, now: SystemTime) -> Result<Option<(Vec<u8>, Step)>> {
    let whom = step.whom();
    let list = whom.list();
    let (mark, body) = body_of(list, bytes.unwrap_or_default())?;
    let entries = entries_of(list, body)?;
    let mut expected: Vec<&str> = entries.iter().map(|entry| entry.written).collect();
    let (after, back) = match step {
        Step::Add(_, fields) => {
            let standing = list.standing(&entries, now);
            if standing.iter().any(|entry| whom.stands_for(entry)) {
                return Ok(None);
            }
            let after = with(body, &entries, &[New::Fields(fields)]);
            // What was written, by which undoing finds it.
            let added = entries_of(list, &after)?.pop();
            let added = added.ok_or_else(|| unreadable(list))?.written.to_string();
            (after, Step::Unadd(whom.clone(), added))
        }
        Step::Remove(_) | Step::Unadd(..) => {
            let goes: Vec<bool> = match step {
                // That one entry and no other. It was put at the end.
                Step::Unadd(_, added) => {
                    let at = entries.iter().rposition(|entry| entry.written == added);
                    (0..entries.len()).map(|index| Some(index) == at).collect()
                }
                _ => entries.iter().map(|entry| whom.is(&entry.value)).collect(),
            };
            let (taken, kept): (Vec<_>, Vec<_>) =
                entries.iter().zip(&goes).partition(|(_, goes)| **goes);
            if taken.is_empty() {
                return Ok(None);
            }
            expected = kept.iter().map(|(entry, _)| entry.written).collect();
            let taken = taken.iter().map(|(entry, _)| entry.written.to_string());
            let back = Step::Restore(whom.clone(), taken.collect());
            (without(body, &entries, &goes), back)
        }
        Step::Restore(_, taken) => {
            let standing = list.standing(&entries, now);
            if standing.iter().any(|entry| whom.is(entry)) {
                return Ok(None);
            }
            expected.extend(taken.iter().map(String::as_str));
            let taken: Vec<New> = taken.iter().map(|entry| New::Written(entry)).collect();
            (with(body, &entries, &taken), Step::Remove(whom.clone()))
        }
    };
    // Put down only if it reads as what was meant, the new entry aside.
    let written = entries_of(list, &after)?;
    let added = usize::from(matches!(step, Step::Add(..)));
    let as_meant = written.len() == expected.len() + added
        && written.iter().zip(&expected).all(|(a, b)| a.written == *b);
    let after = [mark, &after].concat().into_bytes();
    if !as_meant || after.len() > MAX_BYTES {
        return Err(unreadable(list));
    }
    Ok(Some((after, back)))
}

/// What the file of a list holds now. `None` if there is none yet.
fn bytes_of(server_dir: &Path, list: List) -> Result<Option<Vec<u8>>> {
    let bytes = match read_own(server_dir, list.file()) {
        // It is larger than what is read.
        Err(Error::Parse { .. }) => return Err(unreadable(list)),
        read => read?,
    };
    not_only_old(server_dir, list, bytes.as_deref())?;
    Ok(bytes)
}

/// Refuses a list of which there is only the old file: the server makes the new
/// one from it when it starts.
fn not_only_old(server_dir: &Path, list: List, bytes: Option<&[u8]>) -> Result<()> {
    if bytes.is_none() && server_dir.join(list.old_file()).exists() {
        return Err(unreadable(list));
    }
    Ok(())
}

/// The text of a list file, apart from a byte order mark before it, which the
/// game reads over and JSON does not have.
fn body_of(list: List, bytes: &[u8]) -> Result<(&str, &str)> {
    let text = std::str::from_utf8(bytes).map_err(|_| unreadable(list))?;
    let body = text.strip_prefix(BOM).unwrap_or(text);
    Ok((&text[..text.len() - body.len()], body))
}

/// The entries of a list. One that cannot be taken in whole, such as for a
/// number out of range or for how deep it goes, could be about anybody: then
/// the list cannot be read.
fn entries_of(list: List, body: &str) -> Result<Vec<Entry<'_>>> {
    if is_blank(body) {
        return Ok(Vec::new());
    }
    let written: Vec<&RawValue> = serde_json::from_str(body).map_err(|_| unreadable(list))?;
    written
        .into_iter()
        .map(|raw| {
            let written = raw.get();
            let value = serde_json::from_str(written).map_err(|_| unreadable(list))?;
            Ok(Entry { written, value })
        })
        .collect()
}

fn is_blank(body: &str) -> bool {
    body.trim_matches([' ', '\t', '\r', '\n']).is_empty()
}

/// Where in `body` the text of an entry of it is.
fn span(body: &str, entry: &str) -> Range<usize> {
    let start = entry.as_ptr() as usize - body.as_ptr() as usize;
    start..start + entry.len()
}

/// Where the brackets of the array are, around which JSON has only blanks.
fn brackets(body: &str) -> (usize, usize) {
    let open = body.find('[').unwrap_or_default();
    let close = body.rfind(']').unwrap_or(body.len());
    (open, close)
}

/// `body` without the entries that `goes` picks: the text of each and one comma
/// go, all in one pass.
fn without(body: &str, entries: &[Entry], goes: &[bool]) -> String {
    let Some(first_kept) = goes.iter().position(|goes| !goes) else {
        let (open, close) = brackets(body);
        return [&body[..=open], &body[close..]].concat();
    };
    let at = |index: usize| span(body, entries[index].written);
    let mut left = String::with_capacity(body.len());
    let mut done = 0;
    for index in (0..entries.len()).filter(|&index| goes[index]) {
        // Before all that stay, the comma after it goes, else the one before it.
        let cut = if index < first_kept {
            at(index).start..at(index + 1).start
        } else {
            at(index - 1).end..at(index).end
        };
        left.push_str(&body[done..cut.start]);
        done = cut.end;
    }
    left.push_str(&body[done..]);
    left
}

/// `body` with more entries at its end, laid out as the last one is. The first
/// one of a list is written as the server writes it.
fn with(body: &str, entries: &[Entry], new: &[New]) -> String {
    let joined = |lines, between: &str| {
        let new: Vec<String> = new.iter().map(|new| new.text(lines)).collect();
        new.join(&format!(",{between}"))
    };
    let Some(last) = entries.last() else {
        let new = joined(Some(("\n", "  ", "  ")), "\n  ");
        if is_blank(body) {
            return format!("[\n  {new}\n]");
        }
        let (open, close) = brackets(body);
        return format!("{}\n  {new}\n{}", &body[..=open], &body[close..]);
    };
    let last = last.written;
    let end = span(body, last).end;
    // The blanks between the last entry and what comes before it.
    let gap = match entries {
        [.., before, _] => &body[span(body, before.written).end..span(body, last).start],
        _ => &body[brackets(body).0 + 1..span(body, last).start],
    };
    let gap = gap.split_once(',').map_or(gap, |(_, after)| after);
    let lines = gap
        .rsplit_once('\n')
        // An entry on one line is followed by one on one line.
        .filter(|_| last.contains('\n'))
        .map(|(_, indent)| {
            let newline = if gap.contains("\r\n") { "\r\n" } else { "\n" };
            let second = last.lines().nth(1).unwrap_or_default();
            let inner = &second[..second.len() - second.trim_start().len()];
            let step = inner.strip_prefix(indent).filter(|step| !step.is_empty());
            (newline, indent, step.unwrap_or("  "))
        });
    format!(
        "{},{gap}{}{}",
        &body[..end],
        joined(lines, gap),
        &body[end..]
    )
}

fn text<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry.get(key)?.as_str()
}

/// The player of an entry, if the server reads it: it takes none without a name
/// and a number written with its hyphens.
pub(super) fn player(entry: &Value) -> Option<Account> {
    let written = text(entry, "uuid")?;
    let uuid = Uuid::parse_str(written)
        .ok()
        .filter(|_| written.len() == 36)?;
    let name = text(entry, "name")?.to_string();
    Some(Account { name, uuid })
}

pub(super) fn given_reason(entry: &Value) -> Option<String> {
    let reason = text(entry, "reason").filter(|reason| *reason != NO_REASON);
    reason.map(String::from)
}

/// An address is the same however it is written. What is none is only itself.
fn address(written: &str) -> String {
    let address = written.parse::<IpAddr>().map(|address| address.to_string());
    address.unwrap_or_else(|_| written.to_string())
}

fn unreadable(list: List) -> Error {
    Error::ListUnreadable { file: list.file() }
}

/// The seconds since 1970 of a time as the game writes it,
/// `yyyy-MM-dd HH:mm:ss Z`. `None` for what is none, such as a day its month
/// does not have.
pub(super) fn time_of(written: &str) -> Option<i64> {
    let [date, time, zone] = parts(written, ' ')?;
    let [year, month, day] = parts(date, '-')?;
    let [hour, minute, second] = parts(time, ':')?;
    let year = number(year)?;
    let month = number(month).filter(|month| (1..=12).contains(month))?;
    let day = number(day).filter(|day| (1..=days_in(year, month)).contains(day))?;
    let hour = number(hour).filter(|hour| *hour < 24)?;
    let minute = number(minute).filter(|minute| *minute < 60)?;
    let second = number(second).filter(|second| *second < 60)?;
    // The count of days of a date, after Howard Hinnant: the reverse of `utc`.
    let year = year - i64::from(month <= 2);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let year_of_era = year.rem_euclid(400);
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = year.div_euclid(400) * 146_097 + day_of_era - 719_468;
    let local = days * 86_400 + hour * 3600 + minute * 60 + second;
    Some(local - east_of_utc(zone)?)
}

fn days_in(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The seconds a zone is east of UTC: `+hhmm`, `UTC`, `GMT` or `GMT+hh:mm`, as
/// Java reads them. Java knows other names too, which are not read here.
fn east_of_utc(zone: &str) -> Option<i64> {
    if zone.eq_ignore_ascii_case("UTC") || zone.eq_ignore_ascii_case("GMT") {
        return Some(0);
    }
    let gmt = zone
        .get(..3)
        .is_some_and(|name| name.eq_ignore_ascii_case("GMT"));
    let offset = if gmt { &zone[3..] } else { zone };
    let (east, digits) = match offset.split_at_checked(1)? {
        ("+", digits) => (1, digits),
        ("-", digits) => (-1, digits),
        _ => return None,
    };
    let (hours, minutes) = if gmt {
        let (hours, minutes) = digits.split_once(':')?;
        (hours.len() <= 2 && minutes.len() == 2).then_some((hours, minutes))?
    } else {
        digits.split_at_checked(2).filter(|_| digits.len() == 4)?
    };
    let hours = number(hours).filter(|hours| *hours < 24)?;
    let minutes = number(minutes).filter(|minutes| *minutes < 60)?;
    Some(east * (hours * 3600 + minutes * 60))
}

fn parts<const N: usize>(text: &str, between: char) -> Option<[&str; N]> {
    let parts: Vec<&str> = text.split(between).collect();
    parts.try_into().ok()
}

/// No more than four digits, so that nothing made of them is too large.
fn number(digits: &str) -> Option<i64> {
    let fits = digits.len() <= 4 && digits.bytes().all(|byte| byte.is_ascii_digit());
    digits.parse().ok().filter(|_| fits)
}

fn seconds(time: SystemTime) -> i64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
}

/// A time as the game writes when a ban was made, in UTC.
fn utc(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since.as_secs();
    // The date of a count of days, after Howard Hinnant: in eras of 400 years,
    // and in years that begin in March, so that a leap day ends one.
    let days = seconds / 86_400 + 719_468;
    let (era, day_of_era) = (days / 146_097, days % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * from_march + 2) / 5 + 1;
    let month = if from_march < 10 {
        from_march + 3
    } else {
        from_march - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} +0000")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use super::*;

    fn account(name: &str, number: u128) -> Account {
        Account {
            name: name.to_string(),
            uuid: Uuid::from_u128(number),
        }
    }

    fn entry(name: &str, number: u128) -> String {
        format!(
            "{{\"uuid\":\"{}\",\"name\":\"{name}\"}}",
            Uuid::from_u128(number)
        )
    }

    #[test]
    fn a_list_changed_meanwhile_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("whitelist.json");
        let (first, theirs) = (entry("first", 1), entry("theirs", 3));
        fs::write(&file, format!("[{first}]")).unwrap();
        let add = Step::Add(
            Whom::Player(List::Whitelist, account("mine", 2)),
            vec![
                ("uuid", Uuid::from_u128(2).to_string().into()),
                ("name", "mine".into()),
            ],
        );
        let mut meanwhile = Some(format!("[{first},{theirs}]"));
        let back = write(dir.path(), &add, SystemTime::now(), || {
            if let Some(text) = meanwhile.take() {
                fs::write(&file, text).unwrap();
            }
        })
        .unwrap();
        assert!(back.is_some());
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!("[{first},{theirs},{}]", entry("mine", 2))
        );

        // Someone else has done it meanwhile: nothing is left to do.
        let remove = Step::Remove(Whom::Player(List::Whitelist, account("first", 1)));
        let mut meanwhile = Some(format!("[{theirs}]"));
        let back = write(dir.path(), &remove, SystemTime::now(), || {
            if let Some(text) = meanwhile.take() {
                fs::write(&file, text).unwrap();
            }
        })
        .unwrap();
        assert!(back.is_none());
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("[{theirs}]"));
    }

    #[test]
    fn a_time_of_a_ban_is_read_with_its_zone() {
        // 2026-12-28 12:34:56 UTC.
        for written in [
            "2026-12-28 12:34:56 +0000",
            "2026-12-28 21:34:56 +0900",
            "2026-12-28 03:34:56 -0900",
            "2026-12-28 18:04:56 +0530",
            "2026-12-28 12:34:56 UTC",
            "2026-12-28 12:34:56 utc",
            "2026-12-28 12:34:56 GMT",
            "2026-12-28 21:34:56 GMT+09:00",
            "2026-12-28 03:34:56 gmt-9:00",
        ] {
            assert_eq!(time_of(written), Some(1_798_461_296), "{written}");
        }
        for seconds in [0, 951_868_799, 1_709_251_200, 1_798_761_599] {
            let written = utc(UNIX_EPOCH + Duration::from_secs(seconds));
            assert_eq!(time_of(&written), i64::try_from(seconds).ok(), "{written}");
        }
        for none in [
            "forever",
            "",
            "2026-12-28 12:34:56",
            "2026-12-28 12:34:56 KST",
            "2026-12-28 12:34:56 GMT+9",
            "2026-12-28 12:34:56 GMT+0900",
            "2026-12-28 12:34:56 GMT+24:00",
            "2026-12-28 12:34:56 GMT+09:60",
            "2026-12-28 12:34:56 +0060",
            "2026-12-28 12:34:56 +2400",
            "2026-13-28 12:34:56 +0000",
            "2026-00-28 12:34:56 +0000",
            "2026-12-00 12:34:56 +0000",
            "2026-12-32 12:34:56 +0000",
            "2026-04-31 12:34:56 +0000",
            "2026-02-29 12:34:56 +0000",
            "1900-02-29 12:34:56 +0000",
            "2026-12-28 24:00:00 +0000",
            "2026-12-28 12:60:00 +0000",
            "2026-12-28 12:34:60 +0000",
            "2026-12-28 12:34 +0000",
            "99999999999999999999-01-01 00:00:00 +0000",
        ] {
            assert_eq!(time_of(none), None, "{none}");
        }
    }

    #[test]
    fn nothing_to_do_writes_nothing_where_the_file_went_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("whitelist.json");
        fs::write(&file, format!("[{}]", entry("first", 1))).unwrap();
        let remove = Step::Remove(Whom::Player(List::Whitelist, account("first", 1)));
        let back = write(dir.path(), &remove, SystemTime::now(), || {
            let _ = fs::remove_file(&file);
        })
        .unwrap();
        assert!(back.is_none());
        assert!(!file.exists());
    }

    #[test]
    fn an_old_list_is_looked_for_at_each_try() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("whitelist.json");
        fs::write(&file, "[]").unwrap();
        let add = Step::Add(
            Whom::Player(List::Whitelist, account("mine", 2)),
            vec![("name", "mine".into())],
        );
        let written = write(dir.path(), &add, SystemTime::now(), || {
            let _ = fs::remove_file(&file);
            fs::write(dir.path().join("white-list.txt"), "theirs\n").unwrap();
        });
        assert!(
            matches!(written, Err(Error::ListUnreadable { .. })),
            "{written:?}"
        );
        assert!(!file.exists());
    }

    #[test]
    fn a_switch_somebody_else_made_is_not_undone_by_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.properties");
        fs::write(&file, "white-list=true\n").unwrap();
        let back = switch(dir.path(), false, || {
            fs::write(&file, "white-list=false\n# theirs\n").unwrap();
        })
        .unwrap();
        assert!(back.is_none(), "{back:?}");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "white-list=false\n# theirs\n"
        );
    }

    #[test]
    fn a_time_is_written_as_a_date_of_utc() {
        for (seconds, written) in [
            (0, "1970-01-01 00:00:00 +0000"),
            (951_868_799, "2000-02-29 23:59:59 +0000"),
            (1_709_251_200, "2024-03-01 00:00:00 +0000"),
            (1_798_761_599, "2026-12-31 23:59:59 +0000"),
        ] {
            assert_eq!(utc(UNIX_EPOCH + Duration::from_secs(seconds)), written);
        }
    }
}

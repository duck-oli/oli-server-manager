//! The four lists a server keeps of its players, and its switch for the
//! whitelist, read and changed in the files of the server.
//!
//! The lists say who may do anything there, so only the entries of whom a change
//! is about are touched: the others stay to the byte, also those the app cannot
//! make sense of. A file that cannot be read is not written to.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::ops::Range;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use serde_json::value::RawValue;
use uuid::Uuid;

use super::{Account, has_control, is_player_name, reason_of};
use crate::config::{self, MAX_BYTES, Properties, read_own, rewrite};
use crate::run::Supervisor;
use crate::{APP_NAME, Error, Result};

/// The reason the server writes for a ban that was given none.
const NO_REASON: &str = "Banned by an operator.";
const BOM: char = '\u{FEFF}';
const WHITE_LIST: &str = "white-list";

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
    fn standing(self, entries: &[&RawValue], now: SystemTime) -> Vec<Value> {
        let known_by = |entry: &Value| match self {
            List::BannedIps => text(entry, "ip").map(String::from),
            _ => player(entry).map(|player| player.uuid.to_string()),
        };
        let mut entries: Vec<Value> = entries.iter().map(|entry| value(entry)).collect();
        // A later one takes the place of an earlier one here too.
        let last: HashMap<String, bool> = entries
            .iter()
            .filter_map(|entry| Some((known_by(entry)?, self.ran_out(entry, now))))
            .collect();
        entries.retain(|entry| {
            !self.ran_out(entry, now) && !known_by(entry).is_some_and(|key| last[&key])
        });
        entries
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lists {
    pub ops: Vec<Op>,
    pub whitelist: Vec<Account>,
    pub banned: Vec<Ban>,
    pub banned_ips: Vec<IpBan>,
    pub whitelist_on: bool,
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
pub struct Undo(Back);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Back {
    Whitelist(bool),
    List(Step),
}

/// Whom a change of a list is about.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Whom {
    Player(List, Account),
    Address(String),
}

/// What is done to the file of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// Puts them on it, with an entry of these fields.
    Add(Whom, Vec<(&'static str, Value)>),
    /// Takes out every entry of theirs.
    Remove(Whom),
    /// Takes back an `Add`: what the server did not read before stays.
    Unadd(Whom),
    /// Takes back a `Remove`, with the entries as they were written.
    Restore(Whom, Vec<String>),
}

impl Whom {
    fn list(&self) -> List {
        match self {
            Whom::Player(list, _) => *list,
            Whom::Address(_) => List::BannedIps,
        }
    }

    /// Whether an entry is about them: by the number, or by the name where an
    /// entry has none.
    fn is(&self, entry: &Value) -> bool {
        match self {
            Whom::Player(_, who) => {
                match text(entry, "uuid").and_then(|uuid| Uuid::parse_str(uuid).ok()) {
                    Some(uuid) => uuid == who.uuid,
                    None => {
                        text(entry, "name").is_some_and(|name| name.eq_ignore_ascii_case(&who.name))
                    }
                }
            }
            Whom::Address(ip) => text(entry, "ip").is_some_and(|other| same_address(ip, other)),
        }
    }

    /// Whether an entry puts them on the list for the server too.
    fn stands_for(&self, entry: &Value) -> bool {
        self.is(entry) && (matches!(self, Whom::Address(_)) || player(entry).is_some())
    }
}

impl Step {
    fn whom(&self) -> &Whom {
        match self {
            Step::Add(whom, _)
            | Step::Remove(whom)
            | Step::Unadd(whom)
            | Step::Restore(whom, _) => whom,
        }
    }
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
    let properties = config::load(server_dir)?;
    let now = SystemTime::now();
    let mut unread = Vec::new();
    let mut entries = |list| -> Vec<Value> {
        let found = bytes_of(server_dir, list).and_then(|bytes| {
            let bytes = bytes.unwrap_or_default();
            let (_, body) = body_of(list, &bytes)?;
            Ok(list.standing(&entries_of(list, body)?, now))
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
    Ok(Lists {
        ops,
        whitelist,
        banned,
        banned_ips,
        whitelist_on: whitelist_on(&properties),
        online_mode: online.is_none_or(|value| value.eq_ignore_ascii_case("true")),
        unread,
    })
}

/// Whether the server would already find in the files what `edit` asks for.
pub fn holds(server_dir: &Path, edit: &Edit) -> Result<bool> {
    let (whom, adds) = match edit {
        Edit::WhitelistOn(on) => return Ok(whitelist_on(&config::load(server_dir)?) == *on),
        Edit::Op(who) => (Whom::Player(List::Ops, who.clone()), true),
        Edit::Deop(who) => (Whom::Player(List::Ops, who.clone()), false),
        Edit::Allow(who) => (Whom::Player(List::Whitelist, who.clone()), true),
        Edit::Disallow(who) => (Whom::Player(List::Whitelist, who.clone()), false),
        Edit::Ban { who, .. } => (Whom::Player(List::Banned, who.clone()), true),
        Edit::Pardon(who) => (Whom::Player(List::Banned, who.clone()), false),
        Edit::BanIp { ip, .. } => (Whom::Address(ip.to_string()), true),
        Edit::PardonIp(ip) => (Whom::Address(ip.clone()), false),
    };
    let list = whom.list();
    let bytes = bytes_of(server_dir, list)?.unwrap_or_default();
    let (_, body) = body_of(list, &bytes)?;
    let entries = list.standing(&entries_of(list, body)?, SystemTime::now());
    Ok(if adds {
        entries.iter().any(|entry| whom.stands_for(entry))
    } else {
        !entries.iter().any(|entry| whom.is(entry))
    })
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
        Edit::WhitelistOn(on) => return switch(server_dir, *on),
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

/// Takes a change back. Whoever was taken out and is there again meanwhile
/// stays as they are now.
pub fn undo(server_dir: &Path, undo: &Undo) -> Result<()> {
    match &undo.0 {
        Back::Whitelist(on) => switch(server_dir, *on).map(drop),
        Back::List(step) => write(server_dir, step, SystemTime::now(), || {}).map(drop),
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
            work(&server.dir)
        })
    }
}

/// Refuses what is no name or holds what could end a line. What is only taken out
/// of a file may be named as the file has it.
fn check(edit: &Edit) -> Result<()> {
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
        _ => Ok(()),
    }
}

fn switch(server_dir: &Path, on: bool) -> Result<Option<Undo>> {
    if whitelist_on(&config::load(server_dir)?) == on {
        return Ok(None);
    }
    let change = BTreeMap::from([(WHITE_LIST.to_string(), on.to_string())]);
    config::save_changes(server_dir, &change)?;
    Ok(Some(Undo(Back::Whitelist(!on))))
}

fn whitelist_on(properties: &Properties) -> bool {
    let value = properties.get(WHITE_LIST);
    value.is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

/// The level the server gives whom it makes an operator.
fn op_level(server_dir: &Path) -> Result<u8> {
    let properties = config::load(server_dir)?;
    let level = properties.get("op-permission-level");
    let level = level.and_then(|level| level.parse().ok());
    Ok(level.filter(|level| (1..=4).contains(level)).unwrap_or(4))
}

/// Does a step to the file of its list and gives the step that takes it back.
/// `None` if there is nothing to do, and then nothing is written.
/// `before_replace` is that of [`rewrite`].
fn write(
    server_dir: &Path,
    step: &Step,
    now: SystemTime,
    before_replace: impl FnMut(),
) -> Result<Option<Step>> {
    let list = step.whom().list();
    // Looked at first, so that a list that is not there is not made for nothing.
    if apply(step, bytes_of(server_dir, list)?.as_deref(), now)?.is_none() {
        return Ok(None);
    }
    rewrite(
        server_dir,
        list.file(),
        |before| {
            Ok(match apply(step, before, now)? {
                Some((after, back)) => (Some(back), after),
                // Someone else did it meanwhile.
                None => (None, before.map_or_else(|| b"[]".to_vec(), <[u8]>::to_vec)),
            })
        },
        before_replace,
    )
}

/// What a step makes of the bytes of its list, and the step that takes it back.
/// `None` if there is nothing to do.
fn apply(step: &Step, bytes: Option<&[u8]>, now: SystemTime) -> Result<Option<(Vec<u8>, Step)>> {
    let whom = step.whom();
    let list = whom.list();
    let (mark, body) = body_of(list, bytes.unwrap_or_default())?;
    let entries = entries_of(list, body)?;
    let mut expected: Vec<&str> = entries.iter().map(|entry| entry.get()).collect();
    let mut after = body.to_string();
    let back = match step {
        Step::Add(_, fields) => {
            let standing = list.standing(&entries, now);
            if standing.iter().any(|entry| whom.stands_for(entry)) {
                return Ok(None);
            }
            after = with(body, &entries, &New::Fields(fields));
            Step::Unadd(whom.clone())
        }
        Step::Remove(_) | Step::Unadd(_) => {
            let goes = |entry: &&RawValue| {
                let entry = value(entry);
                match step {
                    Step::Unadd(_) => whom.stands_for(&entry) && !list.ran_out(&entry, now),
                    _ => whom.is(&entry),
                }
            };
            let taken: Vec<String> = entries
                .iter()
                .filter(|entry| goes(entry))
                .map(|entry| entry.get().to_string())
                .collect();
            if taken.is_empty() {
                return Ok(None);
            }
            expected.retain(|entry| !taken.iter().any(|gone| gone == entry));
            for _ in &taken {
                let left = entries_of(list, &after)?;
                let at = left
                    .iter()
                    .position(&goes)
                    .ok_or_else(|| unreadable(list))?;
                after = without(&after, &left, at);
            }
            Step::Restore(whom.clone(), taken)
        }
        Step::Restore(_, taken) => {
            let standing = list.standing(&entries, now);
            if standing.iter().any(|entry| whom.is(entry)) {
                return Ok(None);
            }
            for entry in taken {
                let there = entries_of(list, &after)?;
                after = with(&after, &there, &New::Written(entry));
                expected.push(entry);
            }
            Step::Remove(whom.clone())
        }
    };
    // Put down only if it reads as what was meant, the new entry aside.
    let written = entries_of(list, &after)?;
    let added = usize::from(matches!(step, Step::Add(..)));
    let as_meant = written.len() == expected.len() + added
        && written.iter().zip(&expected).all(|(a, b)| a.get() == *b);
    let after = [mark, &after].concat().into_bytes();
    if !as_meant || after.len() > MAX_BYTES {
        return Err(unreadable(list));
    }
    Ok(Some((after, back)))
}

/// What the file of a list holds now. `None` if there is none yet.
fn bytes_of(server_dir: &Path, list: List) -> Result<Option<Vec<u8>>> {
    match read_own(server_dir, list.file()) {
        // It is larger than what is read.
        Err(Error::Parse { .. }) => Err(unreadable(list)),
        // The server makes the new list from the old one when it starts.
        Ok(None) if server_dir.join(list.old_file()).exists() => Err(unreadable(list)),
        read => read,
    }
}

/// The text of a list file, apart from a byte order mark before it, which the
/// game reads over and JSON does not have.
fn body_of(list: List, bytes: &[u8]) -> Result<(&str, &str)> {
    let text = std::str::from_utf8(bytes).map_err(|_| unreadable(list))?;
    let body = text.strip_prefix(BOM).unwrap_or(text);
    Ok((&text[..text.len() - body.len()], body))
}

/// The entries of a list, each as the text writes it.
fn entries_of(list: List, body: &str) -> Result<Vec<&RawValue>> {
    if is_blank(body) {
        return Ok(Vec::new());
    }
    serde_json::from_str(body).map_err(|_| unreadable(list))
}

fn is_blank(body: &str) -> bool {
    body.trim_matches([' ', '\t', '\r', '\n']).is_empty()
}

/// Where in `body` an entry of it is.
fn span(body: &str, entry: &RawValue) -> Range<usize> {
    let start = entry.get().as_ptr() as usize - body.as_ptr() as usize;
    start..start + entry.get().len()
}

/// Where the brackets of the array are, around which JSON has only blanks.
fn brackets(body: &str) -> (usize, usize) {
    let open = body.find('[').unwrap_or_default();
    let close = body.rfind(']').unwrap_or(body.len());
    (open, close)
}

/// `body` without its entry `at`: the text of that and one comma go.
fn without(body: &str, entries: &[&RawValue], at: usize) -> String {
    let cut = if entries.len() == 1 {
        let (open, close) = brackets(body);
        open + 1..close
    } else if at == 0 {
        span(body, entries[0]).start..span(body, entries[1]).start
    } else {
        span(body, entries[at - 1]).end..span(body, entries[at]).end
    };
    [&body[..cut.start], &body[cut.end..]].concat()
}

/// `body` with one more entry at its end, laid out as the last one is. The first
/// one is written as the server writes it.
fn with(body: &str, entries: &[&RawValue], new: &New) -> String {
    let Some(last) = entries.last() else {
        let entry = new.text(Some(("\n", "  ", "  ")));
        if is_blank(body) {
            return format!("[\n  {entry}\n]");
        }
        let (open, close) = brackets(body);
        return format!("{}\n  {entry}\n{}", &body[..=open], &body[close..]);
    };
    let end = span(body, last).end;
    // The blanks between the last entry and what comes before it.
    let gap = match entries {
        [.., before, _] => &body[span(body, before).end..span(body, last).start],
        _ => &body[brackets(body).0 + 1..span(body, last).start],
    };
    let gap = gap.split_once(',').map_or(gap, |(_, after)| after);
    let lines = gap
        .rsplit_once('\n')
        // An entry on one line is followed by one on one line.
        .filter(|_| last.get().contains('\n'))
        .map(|(_, indent)| {
            let newline = if gap.contains("\r\n") { "\r\n" } else { "\n" };
            let second = last.get().lines().nth(1).unwrap_or_default();
            let inner = &second[..second.len() - second.trim_start().len()];
            let step = inner.strip_prefix(indent).filter(|step| !step.is_empty());
            (newline, indent, step.unwrap_or("  "))
        });
    format!("{},{gap}{}{}", &body[..end], new.text(lines), &body[end..])
}

fn value(entry: &RawValue) -> Value {
    // One that cannot be read, such as for how deep it goes, is about nobody.
    serde_json::from_str(entry.get()).unwrap_or(Value::Null)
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

fn given_reason(entry: &Value) -> Option<String> {
    let reason = text(entry, "reason").filter(|reason| *reason != NO_REASON);
    reason.map(String::from)
}

/// An address is the same however it is written. What is none is only itself.
fn same_address(a: &str, b: &str) -> bool {
    match (a.parse::<IpAddr>(), b.parse::<IpAddr>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn unreadable(list: List) -> Error {
    Error::ListUnreadable { file: list.file() }
}

/// The seconds since 1970 of a time as the game writes it,
/// `yyyy-MM-dd HH:mm:ss Z`. `None` for what is none.
pub(super) fn time_of(written: &str) -> Option<i64> {
    let [date, time, zone] = parts(written, ' ')?;
    let [year, month, day] = parts(date, '-')?;
    let [hour, minute, second] = parts(time, ':')?;
    let (east, zone) = match zone.split_at_checked(1)? {
        ("+", zone) => (1, zone),
        ("-", zone) => (-1, zone),
        _ => return None,
    };
    let zone = number(zone).filter(|_| zone.len() == 4)?;
    let month = number(month).filter(|month| (1..=12).contains(month))?;
    // The count of days of a date, after Howard Hinnant: the reverse of `utc`.
    let year = number(year)? - i64::from(month <= 2);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + number(day)? - 1;
    let year_of_era = year.rem_euclid(400);
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = year.div_euclid(400) * 146_097 + day_of_era - 719_468;
    let local = days * 86_400 + number(hour)? * 3600 + number(minute)? * 60 + number(second)?;
    Some(local - east * (zone / 100 * 3600 + zone % 100 * 60))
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
            "2026-12-28 12:34:56 UTC",
            "2026-13-28 12:34:56 +0000",
            "2026-12-28 12:34 +0000",
            "99999999999999999999-01-01 00:00:00 +0000",
        ] {
            assert_eq!(time_of(none), None, "{none}");
        }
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

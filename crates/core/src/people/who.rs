//! Whom a name stands for on a server, and who was there.
//!
//! The server goes by the number: whoever has that of an operator is one,
//! whatever their name. So a number is only taken for a name if it is of the kind
//! the server now knows its players by, and where neither the files nor anyone
//! else can tell which it is, the server has to run and tell. An account can give
//! its name up to another one, so with accounts an old file tells nothing.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::lists::{self, IpBan, Lists, player, time_of};
use super::{Account, People, Person, is_player_name};
use crate::config::{self, ConfigFile, Format, read_own};
use crate::files::handles::is_link;
use crate::files::reach;
use crate::http::Http;
use crate::{Error, Result};

const MOJANG: &str = "https://api.minecraftservices.com";
/// Where the server notes who was there.
const CACHE: &str = "usercache.json";
/// The most that is read of an answer of Mojang.
const MAX_ANSWER: usize = 4096;
/// The most players that are shown of those who are on no list and not there.
const MAX_OTHERS: usize = 200;
/// The files that can say that a proxy sends the server its players, and where.
const PROXY_SWITCHES: [(&str, &[&str]); 3] = [
    (
        "config/paper-global.yml",
        &["proxies", "velocity", "enabled"],
    ),
    ("paper.yml", &["settings", "velocity-support", "enabled"]),
    ("spigot.yml", &["settings", "bungeecord"]),
];

/// The number a server without accounts gives a name, as Java's
/// `nameUUIDFromBytes` makes it.
pub fn offline_uuid(name: &str) -> Uuid {
    let digest = Md5::digest(format!("OfflinePlayer:{name}"));
    uuid::Builder::from_md5_bytes(digest.into()).into_uuid()
}

/// What looking for a player came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Account(Account),
    NoSuchPlayer,
    /// Only the running server can tell: it has to be started first.
    StartFirst,
}

/// Looks up whom a name stands for.
#[derive(Debug, Clone)]
pub struct Names {
    http: Arc<Http>,
    base: String,
}

impl Names {
    pub fn new(http: Arc<Http>) -> Names {
        Names {
            http,
            base: MOJANG.to_string(),
        }
    }

    /// Asks elsewhere, for tests.
    pub fn with_base(self, base: String) -> Names {
        Names { base, ..self }
    }

    /// The player of this name on the server in `server_dir`: as its files have
    /// them, else as Mojang or the server itself would make them.
    ///
    /// With accounts the files are only believed for one whom the server itself
    /// would not ask about anew; any other name is asked of Mojang.
    pub async fn find(&self, server_dir: &Path, name: &str) -> Result<Found> {
        if !is_player_name(name) {
            return Err(Error::BadValue {
                key: "name".to_string(),
                reason: "this is not the name of a player",
            });
        }
        let lists = lists::read(server_dir)?;
        let numbers = Numbers::of(server_dir, lists.online_mode);
        if let Some(who) = on_disk(server_dir, &lists, numbers, name) {
            return Ok(Found::Account(who));
        }
        // Only Geyser knows the numbers of its players.
        if name.starts_with('.') {
            return Ok(Found::StartFirst);
        }
        Ok(match numbers {
            Numbers::Accounts => self.ask(name).await,
            Numbers::FromNames => Found::Account(Account {
                name: name.to_string(),
                uuid: offline_uuid(name),
            }),
            Numbers::Proxied => Found::StartFirst,
        })
    }

    /// Whom the name of `who`, a row of the players, stands for now, before
    /// anything is given to the name. With accounts a name can pass to another
    /// one, so the files are believed as far as for a typed name. Elsewhere, and
    /// for a name of a bridge, the number is the player's for good.
    pub async fn anew(&self, server_dir: &Path, who: &Account) -> Result<Found> {
        let lists = lists::read(server_dir)?;
        let numbers = Numbers::of(server_dir, lists.online_mode);
        if numbers != Numbers::Accounts || who.name.starts_with('.') {
            return Ok(Found::Account(who.clone()));
        }
        self.find(server_dir, &who.name).await
    }

    /// What Mojang says of a name. Whatever is no clear answer is none.
    async fn ask(&self, name: &str) -> Found {
        let url = format!("{}/minecraft/profile/lookup/name/{name}", self.base);
        // An error can tell the address, which holds the name: it goes nowhere.
        match self.http.small(&url, MAX_ANSWER).await {
            Err(Error::HttpStatus(404)) => Found::NoSuchPlayer,
            answer => answer
                .ok()
                .and_then(|answer| profile_of(&answer, name))
                .map_or(Found::StartFirst, Found::Account),
        }
    }
}

/// The account of an answer of Mojang, if it is one about the name that was
/// asked, with a number written without hyphens.
fn profile_of(answer: &[u8], asked: &str) -> Option<Account> {
    #[derive(Deserialize)]
    struct Profile {
        id: String,
        name: String,
    }
    let profile: Profile = serde_json::from_slice(answer).ok()?;
    if profile.id.len() != 32 || !profile.name.eq_ignore_ascii_case(asked) {
        return None;
    }
    let uuid = Uuid::parse_str(&profile.id).ok()?;
    Some(Account {
        name: profile.name,
        uuid,
    })
}

/// What numbers a server now knows its players by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Numbers {
    /// Those of their accounts, which are of version 4.
    Accounts,
    /// Those it makes of their names, as [`offline_uuid`] does.
    FromNames,
    /// Whatever the proxy before it sends.
    Proxied,
}

impl Numbers {
    pub(super) fn of(server_dir: &Path, online_mode: bool) -> Numbers {
        let behind_proxy = || {
            PROXY_SWITCHES
                .iter()
                .any(|(file, path)| switched_on(server_dir, file, path))
        };
        if online_mode {
            Numbers::Accounts
        } else if behind_proxy() {
            Numbers::Proxied
        } else {
            Numbers::FromNames
        }
    }

    /// Whether the server can know the player of this name by this number. Those
    /// of Geyser's players are of their own kind.
    fn fits(self, name: &str, uuid: Uuid) -> bool {
        name.starts_with('.')
            || match self {
                Numbers::Accounts => uuid.get_version_num() == 4,
                Numbers::FromNames => uuid == offline_uuid(name),
                Numbers::Proxied => true,
            }
    }

    /// Whether `written` can be how the server writes the name `name`. Where the
    /// number is made of the name, "Steve" and "steve" are two players. Those of
    /// Geyser have numbers of their own.
    fn same_player(self, written: &str, name: &str) -> bool {
        match self {
            Numbers::FromNames if !name.starts_with('.') => written == name,
            _ => written.eq_ignore_ascii_case(name),
        }
    }
}

/// Whether a YAML file of the server has this switch on. One that is there and
/// cannot be read may have.
fn switched_on(server_dir: &Path, file: &str, path: &[&str]) -> bool {
    let file = ConfigFile {
        path: file.to_string(),
        label: file.to_string(),
        format: Format::Yaml,
    };
    match config::read(server_dir, &file) {
        Ok(document) => document.entries().iter().any(|entry| match &entry.value {
            config::Value::Bool(on) => *on && entry.path == path,
            config::Value::Text(text) => text.eq_ignore_ascii_case("true") && entry.path == path,
            // Written in a way that is not followed here: the switch, or what it
            // is in, may hold it.
            config::Value::Complex => leads_to(&entry.path, path),
            _ => false,
        }),
        Err(Error::Io { source, .. }) => source.kind() != ErrorKind::NotFound,
        Err(_) => true,
    }
}

/// Whether what is at `at` can hold what is at `path`: it is on the way there,
/// or a `<<` which brings keys into a map that is.
fn leads_to(at: &[String], path: &[&str]) -> bool {
    let at = match at.split_last() {
        Some((last, map)) if last == "<<" => map,
        _ => at,
    };
    at.len() <= path.len() && at.iter().zip(path).all(|(a, b)| a == b)
}

/// An entry of `usercache.json`.
struct Seen {
    who: Account,
    /// When the server would ask anew, which is later the later they were there.
    expires: Option<i64>,
}

/// Whether a server without accounts has never had this one. For a command about
/// such a name the game looks it up itself, and can come to another number than
/// the server makes of the name: that of it in lower case, or of an account.
pub(super) fn is_new_to_the_game(server_dir: &Path, who: &Account) -> bool {
    let is_from_names = lists::read(server_dir)
        .is_ok_and(|lists| Numbers::of(server_dir, lists.online_mode) == Numbers::FromNames);
    is_from_names && !seen(server_dir).iter().any(|seen| seen.who == *who)
}

/// What `usercache.json` holds, the oldest first. It is only a note of the
/// server's: one that cannot be read is as none. The game writes the latest
/// first, which tells entries of one time apart.
fn seen(server_dir: &Path) -> Vec<Seen> {
    let bytes = read_own(server_dir, CACHE).ok().flatten();
    let bytes = bytes.unwrap_or_default();
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let entries: Vec<Value> = serde_json::from_slice(body).unwrap_or_default();
    let mut seen: Vec<Seen> = entries
        .iter()
        .rev()
        .filter_map(|entry| {
            let expires = entry.get("expiresOn").and_then(Value::as_str);
            Some(Seen {
                who: player(entry)?,
                expires: expires.and_then(time_of),
            })
        })
        .collect();
    seen.sort_by_key(|seen| seen.expires);
    seen
}

/// The player the files of the server have under this name: of `usercache.json`
/// the latest one, else the one the lists agree on.
///
/// With accounts a name may have changed hands since it was written down. There
/// only an entry of `usercache.json` that has not expired is taken, and no list,
/// which says no time. Geyser's names are not Mojang's to hand on.
fn on_disk(server_dir: &Path, lists: &Lists, numbers: Numbers, name: &str) -> Option<Account> {
    let mut seen = seen(server_dir);
    let only_fresh = numbers == Numbers::Accounts && !name.starts_with('.');
    if only_fresh {
        // A clock that cannot be read leaves nothing fresh.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok();
        let now = now.and_then(|now| i64::try_from(now.as_secs()).ok());
        seen.retain(|seen| {
            let ends = seen.expires.zip(now);
            ends.is_some_and(|(expires, now)| expires > now)
        });
    }
    let cached = of_name(seen.iter().map(|seen| &seen.who), numbers, name);
    if let Some(&latest) = cached.last() {
        return Some(latest.clone());
    }
    if only_fresh {
        return None;
    }
    let listed = lists
        .ops
        .iter()
        .map(|op| &op.who)
        .chain(&lists.whitelist)
        .chain(lists.banned.iter().map(|ban| &ban.who));
    let listed = of_name(listed, numbers, name);
    let first = *listed.first()?;
    let agreed = listed.iter().all(|who| who.uuid == first.uuid);
    agreed.then(|| first.clone())
}

/// Those of `whom` who are called `name`, in any case, and have a number that
/// fits. Where the spelling tells players apart, those spelled so go first.
fn of_name<'a>(
    whom: impl Iterator<Item = &'a Account>,
    numbers: Numbers,
    name: &str,
) -> Vec<&'a Account> {
    let mut found: Vec<&Account> = whom
        .filter(|who| who.name.eq_ignore_ascii_case(name) && numbers.fits(&who.name, who.uuid))
        .collect();
    if found.iter().any(|who| numbers.same_player(&who.name, name)) {
        found.retain(|who| numbers.same_player(&who.name, name));
    }
    found
}

/// Everyone who is known of, each number once.
#[derive(Default)]
struct Roll {
    persons: Vec<Person>,
    by_number: HashMap<Uuid, usize>,
}

impl Roll {
    fn person(&mut self, who: &Account) -> &mut Person {
        let at = *self.by_number.entry(who.uuid).or_insert_with(|| {
            self.persons.push(Person::named(&who.name, Some(who.uuid)));
            self.persons.len() - 1
        });
        &mut self.persons[at]
    }
}

/// Everyone who is there, who was there and who is on a list of the server in
/// `server_dir`; `online` names those who are there now. Those who are there go
/// first, then the latest, then those never seen by name.
pub fn people(server_dir: &Path, online: &[String]) -> Result<People> {
    let lists = lists::read(server_dir)?;
    let numbers = Numbers::of(server_dir, lists.online_mode);
    let mut roll = Roll::default();
    // The later entry of a list takes the place of an earlier one.
    for op in lists.ops {
        roll.person(&op.who).op = Some(op.level);
    }
    for who in &lists.whitelist {
        roll.person(who).allowed = true;
    }
    for ban in lists.banned {
        let person = roll.person(&ban.who);
        person.ban = Some(ban);
    }
    // How late each one is in `usercache.json`.
    let mut late = HashMap::new();
    for (at, seen) in seen(server_dir).into_iter().enumerate() {
        let who = seen.who;
        if numbers.fits(&who.name, who.uuid) {
            late.insert(who.uuid, at);
            // The server notes the name anew, the lists keep an old one.
            roll.person(&who).name.clone_from(&who.name);
        }
    }
    // Without accounts the number of one who is there is that of their very name.
    if numbers == Numbers::FromNames {
        let players = online.iter().filter(|name| is_player_name(name));
        for name in players.filter(|name| !name.starts_with('.')) {
            let person = roll.person(&Account {
                name: name.clone(),
                uuid: offline_uuid(name),
            });
            person.name.clone_from(name);
            person.online = true;
        }
    }
    for person in &mut roll.persons {
        let uuid = person.uuid;
        person.trusted = uuid.is_some_and(|uuid| numbers.fits(&person.name, uuid));
    }
    note_times(server_dir, &mut roll);

    let mut persons = roll.persons;
    for name in online {
        if persons.iter().any(|p| p.online && p.name == *name) {
            continue;
        }
        let known = persons
            .iter_mut()
            .filter(|p| p.trusted && !p.online && numbers.same_player(&p.name, name))
            .max_by_key(|p| (p.name == *name, p.uuid.and_then(|uuid| late.get(&uuid))));
        match known {
            Some(person) => {
                person.name.clone_from(name);
                person.online = true;
            }
            None => persons.push(Person {
                online: true,
                ..Person::named(name, None)
            }),
        }
    }
    persons.sort_by_cached_key(|p| {
        let name = (p.name.to_lowercase(), p.name.clone());
        (!p.online, Reverse(p.last), name)
    });
    let mut others = 0;
    persons.retain(|p| {
        let kept = p.online || p.op.is_some() || p.allowed || p.ban.is_some();
        others += usize::from(!kept);
        kept || others <= MAX_OTHERS
    });
    Ok(People {
        persons,
        banned_ips: each_address_once(lists.banned_ips),
        whitelist_on: lists.whitelist_on,
        online_mode: lists.online_mode,
        unread: lists.unread,
    })
}

/// Notes when each of them was last there: the time of their player file, which
/// the game writes while they play and as they leave. Only their own files are
/// asked for: such a folder has one for everyone who ever joined, and is not
/// listed for the few who are told of here.
fn note_times(server_dir: &Path, roll: &mut Roll) {
    let Some(world) = config::world(server_dir) else {
        return;
    };
    // Where the files are since 26.1, and where they were before.
    for folder in ["players/data", "playerdata"] {
        let folder = format!("{world}/{folder}");
        // A link can lead into another server's world, or anywhere at all. What is
        // reached is held, so that nothing on the way becomes one while it is read.
        let Ok(reached) = reach(server_dir, &folder) else {
            continue;
        };
        if !reached.is_dir() {
            continue;
        }
        let folder = server_dir.join(&folder);
        for person in &mut roll.persons {
            let Some(uuid) = person.uuid else {
                continue;
            };
            #[cfg(test)]
            ASKED.with(|asked| asked.set(asked.get() + 1));
            // The file itself: a link is not followed. The game names it by the
            // number as it is written everywhere, with hyphens.
            let file = fs::symlink_metadata(folder.join(format!("{uuid}.dat"))).ok();
            let plain = file.filter(|file| file.is_file() && !is_link(file));
            let written = plain.and_then(|file| file.modified().ok());
            person.last = person.last.max(written);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How many player files were asked for on this thread.
    static ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The bans of addresses, of each only the last, however it is written.
fn each_address_once(bans: Vec<IpBan>) -> Vec<IpBan> {
    let mut once: Vec<IpBan> = Vec::new();
    let mut places = HashMap::new();
    for ban in bans {
        let address = match ban.ip.parse::<IpAddr>() {
            Ok(address) => address.to_string(),
            Err(_) => ban.ip.clone(),
        };
        let at = *places.entry(address).or_insert(once.len());
        match once.get_mut(at) {
            Some(earlier) => *earlier = ban,
            None => once.push(ban),
        }
    }
    once
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of player files holds one for everyone who ever joined. What is
    /// asked of it goes by how many are told of, not by how many files it has.
    #[test]
    fn only_the_player_files_of_those_who_are_listed_are_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("world/playerdata");
        fs::create_dir_all(&folder).unwrap();
        let numbered = |n: usize| format!("00000000-0000-4000-8000-{n:012}");
        for n in 0..300 {
            fs::write(folder.join(format!("{}.dat", numbered(n))), b"").unwrap();
        }
        let day = UNIX_EPOCH + std::time::Duration::from_secs(86_400 * 30);
        let listed = fs::File::options()
            .write(true)
            .open(folder.join(format!("{}.dat", numbered(7))))
            .unwrap();
        listed.set_modified(day).unwrap();
        drop(listed);
        let ops = format!(
            r#"[{{"uuid":"{}","name":"Alice","level":4}},{{"uuid":"{}","name":"Bob","level":4}}]"#,
            numbered(7),
            numbered(999)
        );
        fs::write(dir.path().join("ops.json"), ops).unwrap();
        fs::write(dir.path().join("server.properties"), "online-mode=true\n").unwrap();

        ASKED.with(|asked| asked.set(0));
        let found = people(dir.path(), &[]).unwrap();
        let last = |name: &str| found.persons.iter().find(|p| p.name == name).unwrap().last;
        assert_eq!((last("Alice"), last("Bob")), (Some(day), None));
        // Two people, in the one folder of the two that is there.
        assert_eq!(ASKED.with(|asked| asked.get()), 2);
    }
}

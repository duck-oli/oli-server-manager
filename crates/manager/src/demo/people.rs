//! What the demo has of players: a list for each server, which a wish changes
//! as the real backend changes the lists, as far as a screen shows it.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use mcsm_core::{
    Error, Result,
    config::Properties,
    people::{
        Account, Found, People, Person,
        lists::{Ban, Edit, IpBan, List},
        offline_uuid,
    },
    run::RunState,
};
use tokio::sync::watch;

use super::{Call, DemoBackend, Inner, files, ready};
use crate::backend::{Changed, Fut, WayBack};

#[derive(Default)]
pub(super) struct DemoPeople {
    known: HashMap<String, Known>,
    /// How often the people were asked for.
    reads: usize,
    /// The servers whose people cannot be read.
    unreadable: HashSet<String>,
    /// Once they are held, each reading has a gate of its own, in the order
    /// they were asked.
    held_reads: Option<Vec<watch::Sender<bool>>>,
    held_changes: Option<watch::Sender<bool>>,
    /// What the next change answers instead of being made.
    change_error: Option<Error>,
    /// What the next change says instead of being made, and whether anything
    /// was sent.
    not_taken: Option<Changed>,
    without_way_back: bool,
    found: HashMap<String, Found>,
    /// Once the searches for players are held, what holds them.
    held_finds: Option<watch::Sender<bool>>,
}

/// Where the settings of a demo server keep the switch of the whitelist.
const SETTINGS: &str = "server.properties";
const WHITE_LIST: &str = "white-list";

/// What the settings of a demo server say of the whitelist.
fn whitelist_of(trees: &files::Shared, id: &str) -> Option<bool> {
    let text = files::text_of(trees, id, SETTINGS)?;
    let properties = Properties::parse(text.as_bytes());
    let value = properties.get(WHITE_LIST);
    value.map(|value| value.eq_ignore_ascii_case("true"))
}

/// A server without the file gets the basic entries with it, as from the core.
fn switch_whitelist(trees: &files::Shared, id: &str, on: bool) {
    let text = files::text_of(trees, id, SETTINGS);
    let mut properties = Properties::of_file(text.as_deref().map(str::as_bytes));
    properties.set(WHITE_LIST, &on.to_string());
    let text = String::from_utf8_lossy(&properties.to_bytes()).into_owned();
    files::write_text(trees, id, SETTINGS, &text);
}

/// What is known of the players of a server, without who is there.
#[derive(Default, Clone)]
struct Known {
    persons: Vec<Person>,
    banned_ips: Vec<IpBan>,
    unread: Vec<List>,
}

/// What a change does to what is known, and the change that takes it back.
fn apply(known: &mut Known, edit: &Edit) -> Option<Edit> {
    let find = |known: &mut Known, who: &Account| -> usize {
        let at = known.persons.iter().position(|p| p.uuid == Some(who.uuid));
        at.unwrap_or_else(|| {
            known.persons.push(Person {
                name: who.name.clone(),
                uuid: Some(who.uuid),
                trusted: true,
                online: false,
                last: None,
                op: None,
                allowed: false,
                ban: None,
            });
            known.persons.len() - 1
        })
    };
    match edit {
        Edit::Op(who) => {
            let at = find(known, who);
            known.persons[at].op = Some(4);
            Some(Edit::Deop(who.clone()))
        }
        Edit::Deop(who) => {
            let at = find(known, who);
            known.persons[at].op = None;
            Some(Edit::Op(who.clone()))
        }
        Edit::Allow(who) => {
            let at = find(known, who);
            known.persons[at].allowed = true;
            Some(Edit::Disallow(who.clone()))
        }
        Edit::Disallow(who) => {
            let at = find(known, who);
            known.persons[at].allowed = false;
            Some(Edit::Allow(who.clone()))
        }
        Edit::Ban { who, reason } => {
            let at = find(known, who);
            known.persons[at].ban = Some(Ban {
                who: who.clone(),
                reason: reason.clone(),
                created: None,
            });
            Some(Edit::Pardon(who.clone()))
        }
        Edit::Pardon(who) => {
            let at = find(known, who);
            let ban = known.persons[at].ban.take()?;
            Some(Edit::Ban {
                who: who.clone(),
                reason: ban.reason,
            })
        }
        Edit::BanIp { ip, reason } => {
            known.banned_ips.push(IpBan {
                ip: ip.to_string(),
                reason: reason.clone(),
                created: None,
            });
            Some(Edit::PardonIp(ip.to_string()))
        }
        Edit::PardonIp(ip) => {
            let at = known.banned_ips.iter().position(|ban| ban.ip == *ip)?;
            let ban = known.banned_ips.remove(at);
            Some(Edit::BanIp {
                ip: ip.parse().ok()?,
                reason: ban.reason,
            })
        }
        Edit::WhitelistOn(on) => Some(Edit::WhitelistOn(!on)),
    }
}

/// The people as they are read: those who are there first, then the latest.
fn read(inner: &Inner, id: &str, trees: &files::Shared) -> Result<People> {
    if inner.people.unreadable.contains(id) {
        return Err(Error::UnknownServer(id.to_string()));
    }
    let known = inner.people.known.get(id).cloned().unwrap_or_default();
    let server = inner.servers.iter().find(|server| server.config.id == id);
    let online = server.map_or_else(Vec::new, |server| {
        let state = server.state.borrow().state.clone();
        match state {
            RunState::Running { .. } | RunState::Stopping { .. } => {
                server.overview.borrow().players.names.clone()
            }
            _ => Vec::new(),
        }
    });
    let mut persons = known.persons;
    for person in &mut persons {
        person.online = online.contains(&person.name);
        for (list, gone) in [
            (List::Ops, &mut person.op as &mut dyn Gone),
            (List::Whitelist, &mut person.allowed),
            (List::Banned, &mut person.ban),
        ] {
            if known.unread.contains(&list) {
                gone.forget();
            }
        }
    }
    for name in &online {
        if !persons.iter().any(|person| person.name == *name) {
            persons.push(Person {
                name: name.clone(),
                uuid: None,
                trusted: false,
                online: true,
                last: None,
                op: None,
                allowed: false,
                ban: None,
            });
        }
    }
    persons.sort_by_cached_key(|p| (!p.online, Reverse(p.last), p.name.to_lowercase()));
    let banned_ips = match known.unread.contains(&List::BannedIps) {
        true => Vec::new(),
        false => known.banned_ips,
    };
    Ok(People {
        persons,
        banned_ips,
        whitelist_on: whitelist_of(trees, id),
        online_mode: true,
        unread: known.unread,
    })
}

/// A field of a person that is of a list, which is empty if that cannot be read.
trait Gone {
    fn forget(&mut self);
}

impl<T> Gone for Option<T> {
    fn forget(&mut self) {
        *self = None;
    }
}

impl Gone for bool {
    fn forget(&mut self) {
        *self = false;
    }
}

fn locked(inner: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `work`, once the changes are not held.
fn after_the_gate<T: Send + 'static>(
    inner: Arc<Mutex<Inner>>,
    work: impl FnOnce(&mut Inner) -> T + Send + 'static,
) -> Fut<T> {
    let gate = locked(&inner)
        .people
        .held_changes
        .as_ref()
        .map(watch::Sender::subscribe);
    Box::pin(async move {
        if let Some(mut gate) = gate {
            let _ = gate.wait_for(|held| !*held).await;
        }
        work(&mut locked(&inner))
    })
}

/// The change, made or refused as the test or the demo said.
fn change(inner: &mut Inner, id: &str, edit: &Edit, trees: &files::Shared) -> Result<Changed> {
    if let Some(error) = inner.people.change_error.take() {
        return Err(error);
    }
    if let Some(not_taken) = inner.people.not_taken.take() {
        return Ok(not_taken);
    }
    let without = inner.people.without_way_back;
    if let Edit::WhitelistOn(on) = edit {
        switch_whitelist(trees, id, *on);
    }
    let known = inner.people.known.entry(id.to_string()).or_default();
    let back = apply(known, edit);
    Ok(Changed::Done(back.filter(|_| !without).map(WayBack::Demo)))
}

impl DemoBackend {
    pub(super) fn people_of(&self, id: &str) -> Fut<Result<People>> {
        let gate = {
            let mut inner = self.lock();
            inner.people.reads += 1;
            inner.people.held_reads.as_mut().map(|held| {
                let gate = watch::Sender::new(true);
                let waiting = gate.subscribe();
                held.push(gate);
                waiting
            })
        };
        let (inner, id, trees) = (self.inner.clone(), id.to_string(), self.folders());
        Box::pin(async move {
            if let Some(mut gate) = gate {
                let _ = gate.wait_for(|held| !*held).await;
            }
            read(&locked(&inner), &id, &trees)
        })
    }

    pub(super) fn change_people(&self, id: &str, edit: Edit) -> Fut<Result<Changed>> {
        self.call(Call::EditPeople(id.to_string(), edit.clone()));
        let (id, trees) = (id.to_string(), self.folders());
        after_the_gate(self.inner.clone(), move |inner| {
            change(inner, &id, &edit, &trees)
        })
    }

    pub(super) fn ban_with_address(
        &self,
        id: &str,
        who: Account,
        reason: Option<String>,
    ) -> Fut<Result<Changed>> {
        self.call(Call::BanWithIp(
            id.to_string(),
            who.name.clone(),
            reason.clone(),
        ));
        let (id, trees) = (id.to_string(), self.folders());
        let edit = Edit::Ban { who, reason };
        after_the_gate(self.inner.clone(), move |inner| {
            change(inner, &id, &edit, &trees)
        })
    }

    pub(super) fn take_back_people(&self, id: &str, way: WayBack) -> Fut<Result<Changed>> {
        self.call(Call::UndoPeople(id.to_string(), way.clone()));
        if let WayBack::DemoAsked(one) = way {
            self.restored_asked(id, one);
            return ready(Ok(Changed::Done(None)));
        }
        let WayBack::Demo(edit) = way else {
            return ready(Err(Error::Cancelled));
        };
        let (id, trees) = (id.to_string(), self.folders());
        after_the_gate(self.inner.clone(), move |inner| {
            Ok(match change(inner, &id, &edit, &trees)? {
                Changed::Done(_) => Changed::Done(None),
                not_taken => not_taken,
            })
        })
    }

    pub(super) fn send_player_away(&self, id: &str, name: &str) -> Fut<Result<Changed>> {
        self.call(Call::Kick(id.to_string(), name.to_string()));
        let (id, name) = (id.to_string(), name.to_string());
        after_the_gate(self.inner.clone(), move |inner| {
            if let Some(error) = inner.people.change_error.take() {
                return Err(error);
            }
            if let Some(not_taken) = inner.people.not_taken.take() {
                return Ok(not_taken);
            }
            let server = inner.servers.iter_mut().find(|s| s.config.id == id);
            if let Some(server) = server {
                let mut overview = server.overview.borrow().clone();
                overview.players.names.retain(|there| *there != name);
                overview.players.online = overview.players.names.len() as u32;
                server.overview.send_replace(overview);
            }
            Ok(Changed::Done(None))
        })
    }

    pub(super) fn player_named(&self, id: &str, name: &str) -> Fut<Result<Found>> {
        self.call(Call::FindPlayer(id.to_string(), name.to_string()));
        let found = self.lock().people.found.get(name).cloned();
        let found = found.unwrap_or_else(|| {
            Found::Account(Account {
                name: name.to_string(),
                uuid: offline_uuid(name),
            })
        });
        self.once_searched(found)
    }

    /// The name of a row has its number still, unless the test said otherwise.
    pub(super) fn player_of_row(&self, id: &str, who: Account) -> Fut<Result<Found>> {
        self.call(Call::PlayerAnew(id.to_string(), who.name.clone()));
        let found = self.lock().people.found.get(&who.name).cloned();
        self.once_searched(found.unwrap_or(Found::Account(who)))
    }

    /// `found`, once the searches are not held.
    fn once_searched(&self, found: Found) -> Fut<Result<Found>> {
        let gate = self
            .lock()
            .people
            .held_finds
            .as_ref()
            .map(watch::Sender::subscribe);
        Box::pin(async move {
            if let Some(mut gate) = gate {
                let _ = gate.wait_for(|held| !*held).await;
            }
            Ok(found)
        })
    }

    pub fn hold_player_search(&self) {
        self.lock().people.held_finds = Some(watch::Sender::new(true));
    }

    pub fn release_player_search(&self) {
        if let Some(held) = self.lock().people.held_finds.take() {
            held.send_replace(false);
        }
    }

    /// What is known of the players of the server. Whether they are there
    /// follows from its overview, whatever `online` says.
    pub fn set_people(&self, id: &str, persons: Vec<Person>, banned_ips: Vec<IpBan>) {
        let mut inner = self.lock();
        let known = inner.people.known.entry(id.to_string()).or_default();
        known.persons = persons;
        known.banned_ips = banned_ips;
    }

    pub fn set_people_unread(&self, id: &str, unread: Vec<List>) {
        let mut inner = self.lock();
        inner.people.known.entry(id.to_string()).or_default().unread = unread;
    }

    /// How often the people of any server were asked for.
    pub fn people_reads(&self) -> usize {
        self.lock().people.reads
    }

    /// How often a change of the lists was taken back.
    pub fn undos(&self) -> usize {
        let calls = self.calls();
        let undone = calls.iter().filter(|c| matches!(c, Call::UndoPeople(..)));
        undone.count()
    }

    pub fn fail_people_read(&self, id: &str, fails: bool) {
        let mut inner = self.lock();
        match fails {
            true => inner.people.unreadable.insert(id.to_string()),
            false => inner.people.unreadable.remove(id),
        };
    }

    pub fn hold_people_reads(&self) {
        self.lock().people.held_reads = Some(Vec::new());
    }

    /// Lets the reading answer that was asked as the `asked`th since they were
    /// held, counted from none.
    pub fn release_people_read(&self, asked: usize) {
        let held = self.lock().people.held_reads.as_ref().map(|held| {
            let gate = held.get(asked).expect("that many readings were asked");
            gate.send_replace(false);
        });
        assert!(held.is_some(), "readings are not held");
    }

    pub fn hold_people_changes(&self) {
        self.lock().people.held_changes = Some(watch::Sender::new(true));
    }

    pub fn release_people_changes(&self) {
        if let Some(held) = self.lock().people.held_changes.take() {
            held.send_replace(false);
        }
    }

    /// The next change of the lists or kick fails with `error`.
    pub fn fail_people_change(&self, error: Error) {
        self.lock().people.change_error = Some(error);
    }

    /// The next change of the lists or kick is not taken by the server, which
    /// said `said`; nothing was sent where it said nothing.
    pub fn set_people_not_taken(&self, said: &[&str]) {
        let said: Vec<String> = said.iter().map(|line| line.to_string()).collect();
        let sent = !said.is_empty();
        self.lock().people.not_taken = Some(Changed::NotTaken { said, sent });
    }

    /// The next change of the lists or kick is sent, and nothing is answered.
    pub fn set_people_unanswered(&self) {
        let said = Vec::new();
        self.lock().people.not_taken = Some(Changed::NotTaken { said, sent: true });
    }

    /// The next change of the lists is of a name that only a server that is off
    /// takes.
    pub fn set_people_new_name(&self) {
        self.lock().people.not_taken = Some(Changed::NewName);
    }

    /// Changes from now on cannot be taken back.
    pub fn set_people_without_way_back(&self) {
        self.lock().people.without_way_back = true;
    }

    pub fn set_player_found(&self, name: &str, found: Found) {
        self.lock().people.found.insert(name.to_string(), found);
    }

    /// What the overview of the server says now.
    pub fn overview_now(&self, id: &str) -> mcsm_core::metrics::Overview {
        let now = self.with_server_mut(id, |server| server.overview.borrow().clone());
        now.unwrap_or_default()
    }

    /// Adds `count` who were there before, for the search that comes with many.
    pub fn add_many_players(&self, id: &str, count: usize) {
        let now = SystemTime::now();
        let mut inner = self.lock();
        let known = inner.people.known.entry(id.to_string()).or_default();
        for n in 0..count {
            let name = format!("player_{n:02}");
            known.persons.push(Person {
                uuid: Some(offline_uuid(&name)),
                name,
                trusted: true,
                online: false,
                last: now.checked_sub(Duration::from_secs(3600 * 24 * (n as u64 + 2))),
                op: None,
                allowed: n % 3 == 0,
                ban: None,
            });
        }
    }

    /// The mockup of the page of players, `docs/design/users.html`.
    pub fn users_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 3600);
        let ago = |days: u32| Some(now - day * days);
        let person = |name: &str, last: Option<SystemTime>| Person {
            name: name.to_string(),
            uuid: Some(offline_uuid(name)),
            trusted: true,
            online: false,
            last,
            op: None,
            allowed: false,
            ban: None,
        };
        let op = |mut p: Person| {
            p.op = Some(4);
            p
        };
        let w = |mut p: Person| {
            p.allowed = true;
            p
        };
        let mut boom = person("xX_boom_Xx", ago(11));
        let banned = local_date(now - day * 11);
        boom.ban = Some(Ban {
            who: Account {
                name: boom.name.clone(),
                uuid: offline_uuid(&boom.name),
            },
            reason: Some("건물 부숨".to_string()),
            created: Some(banned.clone()),
        });
        let persons = vec![
            w(op(person("Mindeulle", ago(0)))),
            w(person("BamBird", ago(0))),
            person("gorani_22", ago(0)),
            w(person("SnowFox", ago(0))),
            w(op(person("dotori", ago(1)))),
            person("Haneul7", ago(9)),
            boom,
        ];
        demo.set_people(
            "oak",
            persons,
            vec![IpBan {
                ip: "203.0.113.50".to_string(),
                reason: Some("건물 부숨".to_string()),
                created: Some(banned),
            }],
        );
        let mut overview = demo.overview_now("oak");
        overview.players.online = 4;
        overview.players.names = ["Mindeulle", "BamBird", "gorani_22", "SnowFox"]
            .map(str::to_string)
            .to_vec();
        demo.set_overview("oak", overview);
        // The mockup has its switch off, which a server of this version would
        // not have of itself.
        switch_whitelist(&demo.folders(), "oak", false);
        demo
    }
}

/// `at` as the game writes a time in a list, in UTC.
fn local_date(at: SystemTime) -> String {
    let since = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let at = mcsm_core::schedule::Local::after_epoch(since.as_secs() as i64);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} +0000",
        at.year, at.month, at.day, at.hour, at.minute, at.second
    )
}

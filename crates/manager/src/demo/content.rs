//! What the demo has of mods, plugins and data packs: the folders of each
//! server as a list, and what waits for the next start. A wish does to the
//! list what the real backend does to the folders, as far as the page shows it.

mod find;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, MutexGuard, PoisonError},
    time::SystemTime,
};

use mcsm_core::{
    Error, Result,
    content::{
        ChangeId, Done, Edit, From, Item, ItemId, Kind, Left, Newer, Told, Waiting,
        choose::{Choice, Clash, Put},
        modrinth::{Channel, Version},
    },
    files::RelPath,
    model::{ArclightLoader, ServerKind},
    web_files::WebFile,
};
use tokio::sync::watch;

use super::{Call, DemoBackend, Inner};
use crate::backend::{Fut, Settings};

#[derive(Default)]
pub(super) struct DemoContent {
    folders: HashMap<String, Folder>,
    offline: bool,
    held_lists: Option<watch::Sender<bool>>,
    held_changes: Option<watch::Sender<bool>>,
    held_choices: Option<watch::Sender<bool>>,
    /// Once they are held, each question about settings and about the change
    /// that failed has a gate of its own, in the order they were asked.
    held_settings: Option<Vec<watch::Sender<bool>>>,
    held_failed: Option<Vec<watch::Sender<bool>>>,
    /// What the next change and the next taking back answer.
    change_errors: VecDeque<Error>,
    /// What the next change is said to have left, and where each is.
    change_left: (Vec<Left>, Vec<ItemId>),
    take_back_error: Option<Error>,
    /// What every choice is said to take along, to clash with and to miss.
    along: Vec<String>,
    clashes: Vec<Clash>,
    missing: Vec<String>,
    /// The servers that updates were looked for, in that order.
    looks: Vec<String>,
    /// By the name of the thing.
    settings: HashMap<String, Settings>,
    /// The servers that have not been on since their last change.
    failed_after: HashSet<String>,
    changed: watch::Sender<u64>,
    changes: u64,
    find: find::DemoFind,
}

type Items = Vec<(Kind, Item)>;

/// What is in the folders of a server, and what waits to become of it.
#[derive(Default, Clone)]
struct Folder {
    items: Items,
    next: Option<Waits>,
    /// The last change that was done, and the folders before it.
    last: Option<(ChangeId, Items)>,
}

/// What waits for the next start.
#[derive(Clone)]
struct Waits {
    /// The change that was asked for last.
    change: ChangeId,
    /// The folders as they are to be.
    wanted: Items,
    /// What waited before that change, to be had back once: `None` when it
    /// has been, and `Some(None)` when nothing did.
    earlier: Option<Option<(ChangeId, Items)>>,
}

impl DemoContent {
    /// The name of one more change.
    fn next_change(&mut self) -> ChangeId {
        self.changes += 1;
        ChangeId::stand_in(&format!("change-{}", self.changes))
    }

    pub(super) fn drop_next(&mut self, id: &str) {
        if let Some(folder) = self.folders.get_mut(id) {
            folder.next = None;
        }
        self.tell();
    }

    pub(super) fn tell(&self) {
        self.changed.send_modify(|count| *count += 1);
    }
}

/// A gate of its own for one more question, if they are held.
fn gate_of(held: &mut Option<Vec<watch::Sender<bool>>>) -> Option<watch::Receiver<bool>> {
    let gates = held.as_mut()?;
    let gate = watch::Sender::new(true);
    let waits = gate.subscribe();
    gates.push(gate);
    Some(waits)
}

/// What a wish is about, if it is about something that is there.
fn about(edit: &Edit) -> Option<&ItemId> {
    match edit {
        Edit::On(at) | Edit::Off(at) | Edit::Out(at) | Edit::Back(at) => Some(at),
        Edit::Put(put) => put.over.as_ref(),
        Edit::PutFile { over, .. } => over.as_ref(),
    }
}

/// What is to become of `item`, if the folders are to be `wanted`.
fn waits_for(wanted: &[(Kind, Item)], item: &Item) -> Option<Waiting> {
    let found = wanted.iter().find(|(_, then)| then.at == item.at);
    let Some((_, then)) = found else {
        return Some(Waiting::Out);
    };
    if then.version != item.version || then.file != item.file {
        let version = then.version.clone();
        return Some(Waiting::Becomes {
            number: version.unwrap_or_else(|| then.file.clone()),
            on: then.on,
        });
    }
    match (item.on, then.on) {
        (false, true) => Some(Waiting::On),
        (true, false) => Some(Waiting::Off),
        _ => None,
    }
}

impl Folder {
    /// What waits of one of the things that are there.
    fn waiting_for(&self, item: &Item) -> Option<Waiting> {
        waits_for(&self.next.as_ref()?.wanted, item)
    }

    /// How many things are not as they are to be.
    fn waiting(&self) -> usize {
        let Some(next) = &self.next else {
            return 0;
        };
        let changed = self.items.iter();
        let changed = changed.filter(|(_, item)| waits_for(&next.wanted, item).is_some());
        let is_new = |(_, then): &&(Kind, Item)| {
            let there = self.items.iter().any(|(_, item)| item.at == then.at);
            !there
        };
        changed.count() + next.wanted.iter().filter(is_new).count()
    }

    /// What waits from now on, if it is anything at all.
    fn wait_for(&mut self, next: Option<Waits>) {
        self.next = next;
        if self.waiting() == 0 {
            self.next = None;
        }
    }

    /// Does `edits` to `wanted`. What was to go comes back for a wish about it.
    fn wish(&self, wanted: &mut Items, edits: Vec<Edit>) {
        for edit in edits {
            if let Some(at) = about(&edit)
                && !wanted.iter().any(|(_, item)| item.at == *at)
                && let Some(there) = self.items.iter().find(|(_, item)| item.at == *at)
            {
                wanted.push(there.clone());
            }
            carry_out(wanted, edit);
        }
    }
}

fn carry_out(items: &mut Vec<(Kind, Item)>, edit: Edit) {
    let Some(at) = about(&edit).cloned() else {
        match edit {
            Edit::Put(put) => items.push((put.kind, put_in(put))),
            Edit::PutFile {
                name,
                kind,
                page,
                curseforge,
                ..
            } => {
                let item = own(dir_of(kind), &name, &name, None);
                items.push((
                    kind,
                    Item {
                        page,
                        curseforge,
                        ..item
                    },
                ));
            }
            _ => {}
        }
        return;
    };
    let Some(place) = items.iter().position(|(_, item)| item.at == at) else {
        return;
    };
    let item = &mut items[place].1;
    match edit {
        Edit::On(_) => item.on = true,
        Edit::Off(_) => item.on = false,
        Edit::Out(_) => drop(items.remove(place)),
        Edit::Back(_) => item.version = item.before.take(),
        Edit::Put(put) => {
            item.before = item.version.replace(put.version.number);
            item.newer = None;
            item.fits = true;
            item.made_for = None;
            if let From::Modrinth { version, .. } = &mut item.from {
                *version = put.version.id;
            }
        }
        Edit::PutFile {
            name,
            page,
            curseforge,
            ..
        } => {
            item.page = page;
            item.curseforge = curseforge;
            item.version = None;
            item.from = From::Own;
            item.file = name;
        }
    }
}

/// The folder of the server that what is of this kind is put into.
fn dir_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Mod => "mods",
        Kind::Plugin => "plugins",
        Kind::DataPack => "world/datapacks",
    }
}

/// What a put without anything there to take the place of adds to the list.
fn put_in(put: Put) -> Item {
    let dir = dir_of(put.kind);
    let file = format!("{}.jar", put.slug);
    Item {
        at: ItemId::stand_in(&format!("{dir}/{file}")),
        file,
        name: put.title,
        version: Some(put.version.number),
        on: true,
        folder: false,
        from: From::Modrinth {
            project: put.version.project,
            slug: put.slug,
            version: put.version.id,
        },
        newer: None,
        fits: true,
        needed_by: Vec::new(),
        waiting: None,
        before: None,
        in_pack: false,
        page: None,
        curseforge: false,
        makes_terrain: false,
        icon: put.icon,
        beta: put.version.channel != Channel::Release,
        made_for: None,
    }
}

/// What a change is called in the record of the calls.
fn told_as(items: &[(Kind, Item)], edit: &Edit) -> String {
    let name = |at: &ItemId| {
        let found = items.iter().find(|(_, item)| item.at == *at);
        found.map_or_else(|| at.as_str().to_string(), |(_, item)| item.name.clone())
    };
    match edit {
        Edit::On(at) => format!("on {}", name(at)),
        Edit::Off(at) => format!("off {}", name(at)),
        Edit::Out(at) => format!("out {}", name(at)),
        Edit::Back(at) => format!("back {}", name(at)),
        Edit::Put(put) => format!("put {} {}", put.title, put.version.number),
        Edit::PutFile {
            name: file, over, ..
        } => match over {
            Some(at) => format!("put {file} over {}", name(at)),
            None => format!("put {file}"),
        },
    }
}

fn locked(inner: &Arc<std::sync::Mutex<Inner>>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `value`, once `gate` says `false` if there is one.
pub(super) fn later<T: Send + 'static>(
    gate: Option<watch::Receiver<bool>>,
    value: impl FnOnce() -> T + Send + 'static,
) -> Fut<T> {
    Box::pin(async move {
        if let Some(mut gate) = gate {
            let _ = gate.wait_for(|held| !*held).await;
        }
        value()
    })
}

/// What waits is done, as right before a start.
pub(super) fn apply(inner: &mut Inner, id: &str) {
    let content = &mut inner.content;
    let Some(folder) = content.folders.get_mut(id) else {
        return;
    };
    let Some(next) = folder.next.take() else {
        return;
    };
    let before = std::mem::replace(&mut folder.items, next.wanted);
    folder.last = Some((next.change, before));
    content.tell();
}

impl DemoBackend {
    fn is_off(&self, id: &str) -> bool {
        let state = self.with_server_mut(id, |server| server.state.borrow().state.clone());
        state.is_none_or(|state| state.is_off())
    }

    /// What is in the folders of a server from now on.
    pub fn set_content(&self, id: &str, items: Vec<(Kind, Item)>) {
        let content = &mut self.lock().content;
        content.folders.entry(id.to_string()).or_default().items = items;
        content.tell();
    }

    /// What the server has, as if all of it had come with its pack.
    pub fn set_in_pack(&self, id: &str) {
        let content = &mut self.lock().content;
        if let Some(folder) = content.folders.get_mut(id) {
            let items = folder.items.iter_mut();
            items.for_each(|(_, item)| item.in_pack = true);
        }
        content.tell();
    }

    /// Modrinth cannot be reached from now on, or can be again.
    pub fn set_content_offline(&self, offline: bool) {
        self.lock().content.offline = offline;
    }

    /// What every choice takes along, what clashes (the new one and the one
    /// that is there) and what has nothing that fits.
    pub fn set_content_choice(
        &self,
        along: Vec<String>,
        clashes: Vec<(String, String)>,
        missing: Vec<String>,
    ) {
        let content = &mut self.lock().content;
        content.along = along;
        let clashes = clashes.into_iter();
        content.clashes = clashes.map(|(new, has)| Clash { new, has }).collect();
        content.missing = missing;
    }

    /// Where the settings of what is called `name` are.
    pub fn set_content_settings(&self, name: &str, folder: &str, choose: Option<&str>) {
        let folder = RelPath::parse(folder).expect("a path of the server folder");
        let settings = (folder, choose.map(str::to_string));
        self.lock()
            .content
            .settings
            .insert(name.to_string(), settings);
    }

    /// The server has, or has not, been on since its last change.
    pub fn set_content_failed_after(&self, id: &str, failed: bool) {
        let content = &mut self.lock().content;
        match failed {
            true => content.failed_after.insert(id.to_string()),
            false => content.failed_after.remove(id),
        };
    }

    /// Holds back the lists from now on, until they are released.
    pub fn hold_content_lists(&self) {
        self.lock().content.held_lists = Some(watch::Sender::new(true));
    }

    pub fn release_content_lists(&self) {
        if let Some(held) = self.lock().content.held_lists.take() {
            held.send_replace(false);
        }
    }

    /// Holds back the changes from now on, until they are released.
    pub fn hold_content_changes(&self) {
        self.lock().content.held_changes = Some(watch::Sender::new(true));
    }

    pub fn release_content_changes(&self) {
        if let Some(held) = self.lock().content.held_changes.take() {
            held.send_replace(false);
        }
    }

    /// Holds back what is chosen from now on, until it is released.
    pub fn hold_content_choices(&self) {
        self.lock().content.held_choices = Some(watch::Sender::new(true));
    }

    pub fn release_content_choices(&self) {
        if let Some(held) = self.lock().content.held_choices.take() {
            held.send_replace(false);
        }
    }

    /// Holds back what is told of settings from now on, each answer until it is
    /// released by its number, counted from 0.
    pub fn hold_content_settings(&self) {
        self.lock().content.held_settings = Some(Vec::new());
    }

    pub fn release_content_settings(&self, asked: usize) {
        let content = &self.lock().content;
        let gate = content
            .held_settings
            .as_ref()
            .and_then(|held| held.get(asked));
        if let Some(gate) = gate {
            gate.send_replace(false);
        }
    }

    /// The same for what is told of the change after which nothing ran.
    pub fn hold_content_failed_after(&self) {
        self.lock().content.held_failed = Some(Vec::new());
    }

    pub fn release_content_failed_after(&self, asked: usize) {
        let content = &self.lock().content;
        let gate = content
            .held_failed
            .as_ref()
            .and_then(|held| held.get(asked));
        if let Some(gate) = gate {
            gate.send_replace(false);
        }
    }

    /// The next change does not work, after those that are told of already.
    pub fn fail_content_change(&self, error: Error) {
        self.lock().content.change_errors.push_back(error);
    }

    /// The next change that is made leaves these, which are at these places.
    pub fn leave_of_content_change(&self, left: Vec<Left>, at: Vec<ItemId>) {
        self.lock().content.change_left = (left, at);
    }

    /// The next taking back does not work.
    pub fn fail_content_take_back(&self, error: Error) {
        self.lock().content.take_back_error = Some(error);
    }

    /// The servers that updates were looked for, in that order.
    pub fn content_looks(&self) -> Vec<String> {
        self.lock().content.looks.clone()
    }

    pub(super) fn listed(&self, id: &str, kind: Kind) -> Fut<Result<Vec<Item>>> {
        let inner = self.lock();
        let folder = inner.content.folders.get(id);
        let items: Vec<Item> = folder.map_or_else(Vec::new, |folder| {
            let of_kind = folder.items.iter().filter(|(of, _)| *of == kind);
            of_kind
                .map(|(_, item)| Item {
                    waiting: folder.waiting_for(item),
                    ..item.clone()
                })
                .collect()
        });
        let held = &inner.content.held_lists;
        let gate = held.as_ref().map(watch::Sender::subscribe);
        later(gate, move || Ok(items))
    }

    pub(super) fn looked(&self, id: &str) -> Result<()> {
        let content = &mut self.lock().content;
        content.looks.push(id.to_string());
        match content.offline {
            true => Err(Error::Offline),
            false => Ok(()),
        }
    }

    pub(super) fn updates_of(&self, id: &str) -> usize {
        let inner = self.lock();
        let Some(folder) = inner.content.folders.get(id) else {
            return 0;
        };
        let left = folder
            .items
            .iter()
            .filter(|(_, item)| item.newer.is_some() && folder.waiting_for(item).is_none());
        left.count()
    }

    pub(super) fn content_watch(&self) -> watch::Receiver<u64> {
        self.lock().content.changed.subscribe()
    }

    pub(super) fn waiting_of(&self, id: &str) -> usize {
        let inner = self.lock();
        let folder = inner.content.folders.get(id);
        folder.map_or(0, Folder::waiting)
    }

    pub(super) fn waits_of(&self, id: &str) -> (usize, Option<ChangeId>) {
        let inner = self.lock();
        let folder = inner.content.folders.get(id);
        let next = folder.and_then(|folder| folder.next.as_ref());
        let change = next.map(|next| next.change.clone());
        (folder.map_or(0, Folder::waiting), change)
    }

    pub(super) fn chosen(&self, id: &str, items: &[ItemId]) -> Fut<Result<Choice>> {
        let chosen = self.choice_of(id, items);
        let inner = self.lock();
        let held = inner.content.held_choices.as_ref();
        let gate = held.map(watch::Sender::subscribe);
        later(gate, move || chosen)
    }

    fn choice_of(&self, id: &str, items: &[ItemId]) -> Result<Choice> {
        let inner = self.lock();
        let content = &inner.content;
        if content.offline {
            return Err(Error::Offline);
        }
        let folder = content.folders.get(id);
        let folder = folder.map_or(&[][..], |folder| &folder.items[..]);
        let puts = items.iter().filter_map(|at| {
            let (kind, item) = folder.iter().find(|(_, item)| item.at == *at)?;
            let newer = item.newer.as_ref()?;
            let (project, slug) = match &item.from {
                From::Modrinth { project, slug, .. } => (project.clone(), slug.clone()),
                From::Own => return None,
            };
            Some(Put {
                kind: *kind,
                version: newer_version(project, newer),
                title: item.name.clone(),
                slug,
                icon: item.icon.clone(),
                terrain: Some(item.makes_terrain),
                over: Some(at.clone()),
            })
        });
        Ok(Choice {
            puts: puts.collect(),
            on: Vec::new(),
            along: content.along.clone(),
            clashes: content.clashes.clone(),
            missing: content.missing.clone(),
        })
    }

    /// As if something had changed them that was not asked for here.
    pub fn tell_contents_changed(&self) {
        self.lock().content.tell();
    }

    pub(super) fn changed_by(&self, id: &str, edits: Vec<Edit>) -> Fut<Result<Done>> {
        let gate = {
            let inner = self.lock();
            let folder = inner.content.folders.get(id);
            let items = folder.map_or(&[][..], |folder| &folder.items[..]);
            let told = edits.iter().map(|edit| told_as(items, edit)).collect();
            let held = &inner.content.held_changes;
            let gate = held.as_ref().map(watch::Sender::subscribe);
            drop(inner);
            self.call(Call::ChangeContent(id.to_string(), told));
            gate
        };
        let off = self.is_off(id);
        let (inner, id) = (self.inner.clone(), id.to_string());
        later(gate, move || {
            let content = &mut locked(&inner).content;
            if let Some(error) = content.change_errors.pop_front() {
                return Err(error);
            }
            let change = content.next_change();
            let folder = content.folders.entry(id).or_default();
            let prev = folder.next.take();
            let mut wanted = match &prev {
                Some(prev) => prev.wanted.clone(),
                None => folder.items.clone(),
            };
            folder.wish(&mut wanted, edits);
            if off {
                let before = std::mem::replace(&mut folder.items, wanted);
                folder.last = Some((change.clone(), before));
            } else {
                folder.wait_for(Some(Waits {
                    change: change.clone(),
                    wanted,
                    earlier: Some(prev.map(|prev| (prev.change, prev.wanted))),
                }));
            }
            content.tell();
            let (left, left_at) = std::mem::take(&mut content.change_left);
            Ok(Done {
                change,
                told: if off { Told::Now } else { Told::AtNextStart },
                left,
                left_at,
            })
        })
    }

    pub(super) fn taken_back(&self, id: &str, change: ChangeId) -> Fut<Result<Told>> {
        self.call(Call::TakeBackContent(id.to_string()));
        let gate = {
            let inner = self.lock();
            let held = inner.content.held_changes.as_ref();
            held.map(watch::Sender::subscribe)
        };
        let off = self.is_off(id);
        let (inner, id) = (self.inner.clone(), id.to_string());
        later(gate, move || {
            take_back(&mut locked(&inner).content, &id, &change, off)
        })
    }

    pub(super) fn failed_change(&self, id: &str) -> Fut<Option<ChangeId>> {
        let mut inner = self.lock();
        let failed = inner.content.failed_after.contains(id);
        let change = failed.then(|| {
            let folder = inner.content.folders.get(id);
            let last = folder.and_then(|folder| folder.last.as_ref());
            last.map_or_else(|| ChangeId::stand_in("earlier"), |(id, _)| id.clone())
        });
        let gate = gate_of(&mut inner.content.held_failed);
        later(gate, move || change)
    }
}

/// As the real one does: of what waits the last change alone, once; of what
/// was done the last change alone.
fn take_back(content: &mut DemoContent, id: &str, change: &ChangeId, off: bool) -> Result<Told> {
    if let Some(error) = content.take_back_error.take() {
        return Err(error);
    }
    let again = content.next_change();
    let failed = content.failed_after.contains(id);
    let folder = content.folders.entry(id.to_string()).or_default();
    let mut told = Told::Now;
    if let Some(next) = folder.next.as_ref().filter(|next| next.change == *change) {
        let earlier = next.earlier.clone().ok_or(Error::NoSuchChange)?;
        folder.wait_for(earlier.map(|(change, wanted)| Waits {
            change,
            wanted,
            earlier: None,
        }));
    } else if folder.last.as_ref().is_some_and(|(last, _)| last == change) {
        let (_, before) = folder.last.take().expect("seen above");
        let prev = folder.next.take();
        if off {
            folder.items = before;
        } else {
            folder.wait_for(Some(Waits {
                change: again,
                wanted: before,
                earlier: Some(prev.map(|prev| (prev.change, prev.wanted))),
            }));
            told = Told::AtNextStart;
        }
    } else if !failed {
        return Err(Error::NoSuchChange);
    }
    content.failed_after.remove(id);
    content.tell();
    Ok(told)
}

impl DemoBackend {
    pub(super) fn dropped_waiting(&self, id: &str) -> Fut<Result<()>> {
        self.call(Call::DropContentWaiting(id.to_string()));
        let gate = {
            let inner = self.lock();
            let held = inner.content.held_changes.as_ref();
            held.map(watch::Sender::subscribe)
        };
        let (inner, id) = (self.inner.clone(), id.to_string());
        later(gate, move || {
            let content = &mut locked(&inner).content;
            content.drop_next(&id);
            Ok(())
        })
    }

    /// As the core with a change of the pack: what waits goes, if the user
    /// said so of that, and nothing is done over anything else.
    pub(super) fn give_up_with_pack(&self, id: &str, gives_up: Option<&ChangeId>) -> Result<bool> {
        match self.waits_of(id).1 {
            None => Ok(false),
            waits if waits.as_ref() == gives_up => Ok(true),
            Some(_) => Err(Error::ContentWaits(id.to_string())),
        }
    }

    pub(super) fn settings_of(&self, id: &str, at: &ItemId) -> Fut<Result<Option<Settings>>> {
        let mut inner = self.lock();
        let folder = inner.content.folders.get(id);
        let item = folder.and_then(|folder| folder.items.iter().find(|(_, item)| item.at == *at));
        let settings = item.and_then(|(_, item)| inner.content.settings.get(&item.name));
        let settings = settings.cloned();
        let gate = gate_of(&mut inner.content.held_settings);
        later(gate, move || Ok(settings))
    }

    /// What `docs/design/content.html` shows, for `--demo content`: the mockup
    /// with plugins and data packs for the village, and mods for the lab.
    pub fn content_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.set_content("oak", village());
        demo.set_content("lab", laboratory());
        demo.add_mockup_worlds();
        demo.set_content_need("farmers-delight", "Cloth Config", "20.0");
        demo
    }

    /// The demo of the menu of one thing: LuckPerms has settings to open.
    pub fn content_menu_mockup() -> DemoBackend {
        let demo = DemoBackend::content_mockup();
        demo.set_content_settings("LuckPerms", "plugins/LuckPerms", None);
        demo
    }

    /// The mockup with a file that has just been downloaded from CurseForge.
    pub fn content_web_mockup() -> DemoBackend {
        let demo = DemoBackend::content_mockup();
        demo.set_came(vec![WebFile {
            path: "ShopKeeper-4.0.jar".into(),
            name: "ShopKeeper-4.0.jar".to_string(),
            size: 3 << 20,
            page: None,
        }]);
        demo
    }

    /// The demo of an empty tab: a server of a kind that takes everything, with
    /// nothing in it.
    pub fn content_empty_mockup() -> DemoBackend {
        let demo = DemoBackend::new();
        let mut arc = super::config("arc", "참나무 마을", ServerKind::Arclight, 0);
        arc.loader = Some(ArclightLoader::Forge);
        demo.add(arc);
        demo
    }
}

/// The version that `newer` tells of, as much of it as a change needs.
fn newer_version(project: String, newer: &Newer) -> Version {
    Version {
        id: newer.version.clone(),
        project,
        number: newer.number.clone(),
        channel: if newer.beta {
            Channel::Beta
        } else {
            Channel::Release
        },
        published: SystemTime::UNIX_EPOCH,
        games: Vec::new(),
        loaders: Vec::new(),
        environment: None,
        needs: Vec::new(),
        files: Vec::new(),
    }
}

/// One of the mockup's, of Modrinth with a version, and with a newer one if
/// there is one.
pub(super) fn found(dir: &str, name: &str, version: &str, newer: Option<&str>) -> Item {
    let slug = name.to_lowercase().replace(' ', "-");
    let file = format!("{slug}-{version}.jar");
    Item {
        at: ItemId::stand_in(&format!("{dir}/{file}")),
        file,
        name: name.to_string(),
        version: Some(version.to_string()),
        on: true,
        folder: false,
        from: From::Modrinth {
            project: slug.clone(),
            version: format!("{slug}-{version}"),
            slug,
        },
        newer: newer.map(|number| Newer {
            version: format!("{name}-{number}"),
            number: number.to_string(),
            beta: false,
        }),
        fits: true,
        needed_by: Vec::new(),
        waiting: None,
        before: None,
        in_pack: false,
        page: None,
        curseforge: false,
        makes_terrain: false,
        icon: None,
        beta: false,
        made_for: None,
    }
}

/// One the user put in by hand.
pub(super) fn own(dir: &str, file: &str, name: &str, version: Option<&str>) -> Item {
    Item {
        at: ItemId::stand_in(&format!("{dir}/{file}")),
        file: file.to_string(),
        name: name.to_string(),
        version: version.map(str::to_string),
        on: true,
        folder: false,
        from: From::Own,
        newer: None,
        fits: true,
        needed_by: Vec::new(),
        waiting: None,
        before: None,
        in_pack: false,
        page: None,
        curseforge: false,
        makes_terrain: false,
        icon: None,
        beta: false,
        made_for: None,
    }
}

fn village() -> Vec<(Kind, Item)> {
    let plugin = |name, version, newer| found("plugins", name, version, newer);
    let mut vault = plugin("Vault", "1.7.3", None);
    vault.needed_by = vec!["EssentialsX".to_string()];
    let mut chunky = plugin("Chunky", "1.4.40", None);
    chunky.on = false;
    let shop = own("plugins", "마을상점.jar", "마을상점.jar", None);
    let mut chat = own("plugins", "OldChat.jar", "OldChat.jar", Some("1.2"));
    chat.fits = false;
    chat.made_for = Some("1.20".to_string());
    let mut terralith = found("world/datapacks", "Terralith", "2.6.0", None);
    terralith.makes_terrain = true;
    let sleep = own(
        "world/datapacks",
        "one-sleep.zip",
        "한칸 잠자기",
        Some("1.4"),
    );
    let plugins = [
        plugin("LuckPerms", "5.5.2", Some("5.5.4")),
        plugin("EssentialsX", "2.22.0", None),
        vault,
        plugin("CoreProtect", "23.1", Some("23.2")),
        plugin("WorldEdit", "7.4.0", None),
        plugin("WorldGuard", "7.0.14", Some("7.0.15")),
        chunky,
        shop,
        chat,
    ];
    let packs = [terralith, sleep];
    let plugins = plugins.into_iter().map(|item| (Kind::Plugin, item));
    plugins
        .chain(packs.into_iter().map(|item| (Kind::DataPack, item)))
        .collect()
}

fn laboratory() -> Vec<(Kind, Item)> {
    let of = |name, version, newer| (Kind::Mod, found("mods", name, version, newer));
    vec![
        of("Ferrite Core", "7.0.2", None),
        of("Lithium", "0.15.0", None),
    ]
}

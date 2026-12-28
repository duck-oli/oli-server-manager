//! What the demo has of mods, plugins and data packs: the folders of each
//! server as a list, and what waits for the next start. A wish does to the
//! list what the real backend does to the folders, as far as the page shows it.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, MutexGuard, PoisonError},
    time::SystemTime,
};

use mcsm_core::{
    Error, Result,
    content::{
        ChangeId, Done, Edit, From, Item, ItemId, Kind, Newer, Told, Waiting,
        choose::{Choice, Clash, Put},
        modrinth::{Channel, Version},
    },
    files::RelPath,
    model::{ArclightLoader, ServerKind},
};
use tokio::sync::watch;

use super::{Call, DemoBackend, Inner};
use crate::backend::{Fut, Settings};

/// What is in the folders of a server, and what waits to become of it.
type Held = (Vec<(Kind, Item)>, Vec<Edit>);

#[derive(Default)]
pub(super) struct DemoContent {
    folders: HashMap<String, Folder>,
    offline: bool,
    held_lists: Option<watch::Sender<bool>>,
    held_changes: Option<watch::Sender<bool>>,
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
}

#[derive(Default, Clone)]
struct Folder {
    items: Vec<(Kind, Item)>,
    waiting: Vec<Edit>,
    /// The last change, and the folder and what waited as they were before it.
    last: Option<(ChangeId, Box<Held>)>,
}

impl DemoContent {
    fn tell(&self) {
        self.changed.send_modify(|count| *count += 1);
    }
}

/// What a wish is about, if it is about something that is there.
fn about(edit: &Edit) -> Option<&ItemId> {
    match edit {
        Edit::On(at) | Edit::Off(at) | Edit::Out(at) | Edit::Back(at) => Some(at),
        Edit::Put(put) => put.over.as_ref(),
        Edit::PutFile { over, .. } => over.as_ref(),
    }
}

fn waits_for(waiting: &[Edit], item: &Item) -> Option<Waiting> {
    let edit = waiting.iter().find(|edit| about(edit) == Some(&item.at))?;
    Some(match edit {
        Edit::On(_) => Waiting::On,
        Edit::Off(_) => Waiting::Off,
        Edit::Out(_) => Waiting::Out,
        Edit::Back(_) => Waiting::Becomes(item.before.clone().unwrap_or_default()),
        Edit::Put(put) => Waiting::Becomes(put.version.number.clone()),
        Edit::PutFile { name, .. } => Waiting::Becomes(name.clone()),
    })
}

/// Notes a wish in what waits: the last one for a thing counts, and a wish back
/// to how it is drops out.
fn wish(folder: &mut Folder, edit: Edit) {
    if let Some(at) = about(&edit) {
        folder.waiting.retain(|old| about(old) != Some(at));
        let now = folder.items.iter().find(|(_, item)| item.at == *at);
        let as_it_is = match (&edit, now) {
            (Edit::On(_), Some((_, item))) => item.on,
            (Edit::Off(_), Some((_, item))) => !item.on,
            _ => false,
        };
        if as_it_is {
            return;
        }
    }
    folder.waiting.push(edit);
}

fn carry_out(items: &mut Vec<(Kind, Item)>, edit: Edit) {
    let Some(at) = about(&edit).cloned() else {
        if let Edit::Put(put) = edit {
            items.push((put.kind, put_in(put)));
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
        Edit::PutFile { .. } => {}
    }
}

/// What a put without anything there to take the place of adds to the list.
fn put_in(put: Put) -> Item {
    let dir = match put.kind {
        Kind::Mod => "mods",
        Kind::Plugin => "plugins",
        Kind::DataPack => "world/datapacks",
    };
    let file = format!("{}.jar", put.slug);
    Item {
        at: ItemId::stand_in(&format!("{dir}/{file}")),
        file,
        name: put.title,
        version: Some(put.version.number),
        on: true,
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
        Edit::PutFile { name, .. } => format!("put {name}"),
    }
}

fn locked(inner: &Arc<std::sync::Mutex<Inner>>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `value`, once `gate` says `false` if there is one.
fn later<T: Send + 'static>(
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
    if folder.waiting.is_empty() {
        return;
    }
    for edit in std::mem::take(&mut folder.waiting) {
        carry_out(&mut folder.items, edit);
    }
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
                    waiting: waits_for(&folder.waiting, item),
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
            .filter(|(_, item)| item.newer.is_some() && waits_for(&folder.waiting, item).is_none());
        left.count()
    }

    pub(super) fn content_watch(&self) -> watch::Receiver<u64> {
        self.lock().content.changed.subscribe()
    }

    pub(super) fn waiting_of(&self, id: &str) -> usize {
        let inner = self.lock();
        let folder = inner.content.folders.get(id);
        folder.map_or(0, |folder| folder.waiting.len())
    }

    pub(super) fn chosen(&self, id: &str, items: &[ItemId]) -> Result<Choice> {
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
            content.changes += 1;
            let change = ChangeId::stand_in(&format!("change-{}", content.changes));
            let folder = content.folders.entry(id).or_default();
            let before = Box::new((folder.items.clone(), folder.waiting.clone()));
            folder.last = Some((change.clone(), before));
            if off {
                for edit in std::mem::take(&mut folder.waiting).into_iter().chain(edits) {
                    carry_out(&mut folder.items, edit);
                }
            } else {
                for edit in edits {
                    wish(folder, edit);
                }
            }
            content.tell();
            Ok(Done {
                change,
                told: if off { Told::Now } else { Told::AtNextStart },
                left: Vec::new(),
            })
        })
    }

    pub(super) fn taken_back(&self, id: &str, change: &ChangeId) -> Result<Told> {
        self.call(Call::TakeBackContent(id.to_string()));
        let content = &mut self.lock().content;
        let failed = content.failed_after.remove(id);
        let folder = content.folders.entry(id.to_string()).or_default();
        match folder.last.take() {
            // What still waits is given up as a whole, as the real one does.
            Some((last, before)) if last == *change => {
                if folder.waiting.is_empty() {
                    folder.items = before.0;
                } else {
                    folder.waiting.clear();
                }
            }
            _ if failed => {}
            other => {
                folder.last = other;
                return Err(Error::NoSuchChange);
            }
        }
        content.tell();
        Ok(Told::Now)
    }

    pub(super) fn failed_change(&self, id: &str) -> Option<ChangeId> {
        let inner = self.lock();
        let failed = inner.content.failed_after.contains(id);
        failed.then(|| {
            let folder = inner.content.folders.get(id);
            let last = folder.and_then(|folder| folder.last.as_ref());
            last.map_or_else(|| ChangeId::stand_in("earlier"), |(id, _)| id.clone())
        })
    }

    pub(super) fn dropped_waiting(&self, id: &str) -> Result<()> {
        self.call(Call::DropContentWaiting(id.to_string()));
        let content = &mut self.lock().content;
        if let Some(folder) = content.folders.get_mut(id) {
            folder.waiting.clear();
        }
        content.tell();
        Ok(())
    }

    pub(super) fn settings_of(&self, id: &str, at: &ItemId) -> Result<Option<Settings>> {
        let inner = self.lock();
        let folder = inner.content.folders.get(id);
        let item = folder.and_then(|folder| folder.items.iter().find(|(_, item)| item.at == *at));
        let settings = item.and_then(|(_, item)| inner.content.settings.get(&item.name));
        Ok(settings.cloned())
    }

    /// What `docs/design/content.html` shows, for `--demo content`: the mockup
    /// with plugins and data packs for the village, and mods for the lab.
    pub fn content_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.set_content("oak", village());
        demo.set_content("lab", laboratory());
        demo
    }

    /// The demo of the menu of one thing: LuckPerms has settings to open.
    pub fn content_menu_mockup() -> DemoBackend {
        let demo = DemoBackend::content_mockup();
        demo.set_content_settings("LuckPerms", "plugins/LuckPerms", None);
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
fn found(dir: &str, name: &str, version: &str, newer: Option<&str>) -> Item {
    let slug = name.to_lowercase().replace(' ', "-");
    let file = format!("{slug}-{version}.jar");
    Item {
        at: ItemId::stand_in(&format!("{dir}/{file}")),
        file,
        name: name.to_string(),
        version: Some(version.to_string()),
        on: true,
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
        makes_terrain: false,
        icon: None,
        beta: false,
        made_for: None,
    }
}

/// One the user put in by hand.
fn own(dir: &str, file: &str, name: &str, version: Option<&str>) -> Item {
    Item {
        at: ItemId::stand_in(&format!("{dir}/{file}")),
        file: file.to_string(),
        name: name.to_string(),
        version: version.map(str::to_string),
        on: true,
        from: From::Own,
        newer: None,
        fits: true,
        needed_by: Vec::new(),
        waiting: None,
        before: None,
        in_pack: false,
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

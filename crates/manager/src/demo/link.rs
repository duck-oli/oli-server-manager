//! The friends of the demo, which no connection leads to: how many are on is what
//! a test says, and nothing that is chosen for them is on a disk.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use mcsm_core::{
    Error, Result,
    content::Sha512,
    friends::{
        Added, AddedFrom, AskFirst, Asked, Defaults, InTheWay, NotSent, OfWhat, Unsent,
        not_for_friends,
    },
    model::ServerKind,
    run::RunState,
};
use mcsm_link::{File, Invite, Loader, LoaderKind, Pack, Place, Secret, Source};
use tokio::sync::watch;

use super::{DemoBackend, config, past, ready};
use crate::{
    backend::Who,
    backend::{Fut, WayBack},
    link::chosen::{Choices, Put, Sent},
};

/// The version of the loader of the demo's servers.
const LOADER: &str = "0.18.4";

#[derive(Default)]
pub(super) struct DemoLink {
    pub(super) count: watch::Sender<usize>,
    playing: Mutex<HashSet<Who>>,
    /// Whether nobody gets into a game any more.
    shut: AtomicBool,
    kept: Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    /// Whether the app shows nothing of the launcher, as a real build.
    hidden: bool,
    /// How often the link was made anew.
    renewed: u8,
    asked: HashMap<String, Vec<Asked>>,
    /// How often who came was read.
    asked_reads: usize,
    held_asked: Option<watch::Sender<bool>>,
    trouble: Option<Error>,
    servers: HashMap<String, DemoFriends>,
    /// What the next change of what is chosen answers with.
    fails: Option<Error>,
    /// The projects of which nothing fits.
    unfit: HashSet<String>,
    /// How often what friends get was asked for.
    listed: usize,
    held_lists: Option<watch::Sender<bool>>,
    held_count: Option<watch::Sender<bool>>,
    /// Writes that wait to be let through, with the gate of each.
    held_writes: Option<Vec<(Write, watch::Sender<bool>)>>,
    /// Readings of the choices that wait, the oldest first, from when this is
    /// there.
    held_choices: Option<VecDeque<watch::Sender<bool>>>,
}

/// What a write does once it is let through.
type Write = Box<dyn FnOnce(&mut Kept) + Send>;

/// What the demo has of friends for one server.
#[derive(Debug, Clone, Default)]
struct DemoFriends {
    hidden: bool,
    way: InTheWay,
    own: Vec<Added>,
    defaults: Defaults,
    /// What the server itself has for friends.
    server: Vec<File>,
    next_start: HashSet<String>,
    /// The own files that are not sent, by name.
    unsent: HashMap<String, NotSent>,
    /// What of the server itself friends do not get.
    lacking: Vec<Unsent>,
}

/// A hash that is another for another name.
fn hash(name: &str) -> Sha512 {
    let mut bytes = [0_u8; 64];
    for (ix, byte) in name.bytes().enumerate() {
        bytes[ix % 64] = bytes[ix % 64].wrapping_mul(31).wrapping_add(byte);
    }
    Sha512(bytes)
}

const MB: u64 = 1024 * 1024;

/// A file of the server itself, as a friend is told of it.
pub fn demo_server_file(name: &str, title: &str, number: &str, mb: u64, from: &str) -> File {
    let source = match from {
        "host" => Source::Host,
        "web" => Source::Web {
            page: "https://www.curseforge.com/minecraft/mc-mods".to_string(),
        },
        _ => Source::Modrinth {
            url: format!("https://cdn.modrinth.com/data/{title}/{name}"),
            project: title.to_lowercase(),
            version: number.to_string(),
        },
    };
    File {
        place: Place::Mod,
        name: name.to_string(),
        title: title.to_string(),
        number: Some(number.to_string()),
        size: mb * MB,
        sha512: hash(name).0,
        must: true,
        from: source,
    }
}

/// A file for friends only.
pub fn demo_added(
    place: Place,
    name: &str,
    title: &str,
    number: &str,
    mb: u64,
    must: bool,
) -> Added {
    Added {
        place,
        name: name.to_string(),
        title: title.to_string(),
        number: Some(number.to_string()),
        size: mb * MB,
        sha512: hash(name),
        must,
        from: AddedFrom::Modrinth {
            url: format!("https://cdn.modrinth.com/data/{title}/{name}"),
            project: title.to_lowercase().replace(' ', "-"),
            version: number.to_string(),
        },
        mod_id: None,
    }
}

impl DemoLink {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn server<R>(&self, id: &str, f: impl FnOnce(&mut DemoFriends) -> R) -> R {
        let mut kept = self.kept();
        f(kept.servers.entry(id.to_string()).or_default())
    }

    /// A change of what is chosen, which fails once where the test says so.
    fn change<R>(&self, id: &str, f: impl FnOnce(&mut DemoFriends) -> Result<R>) -> Result<R> {
        let fails = self.kept().fails.take();
        match fails {
            Some(error) => Err(error),
            None => self.server(id, f),
        }
    }

    pub(super) fn link(&self) -> String {
        let invite = Invite {
            host: [1; 32],
            secret: Secret::new([self.kept().renewed; 32]),
        };
        invite.link()
    }

    pub(super) fn renew(&self) -> Fut<Result<String>> {
        let next = self.kept().renewed + 1;
        let invite = Invite {
            host: [1; 32],
            secret: Secret::new([next; 32]),
        };
        let link = invite.link();
        self.write(move |kept| kept.renewed += 1, move || Ok(link.clone()))
    }

    /// Does `apply`, at once or when the write is let through.
    fn write<T: Send + 'static>(
        &self,
        apply: impl FnOnce(&mut Kept) + Send + 'static,
        answer: impl FnOnce() -> Result<T>,
    ) -> Fut<Result<T>> {
        let mut kept = self.kept();
        match &mut kept.held_writes {
            Some(held) => {
                let gate = watch::Sender::new(true);
                let shut = gate.subscribe();
                held.push((Box::new(apply), gate));
                past(Some(shut), answer())
            }
            None => {
                apply(&mut kept);
                ready(answer())
            }
        }
    }

    /// The same for what is chosen of one server, which can fail.
    fn choose(
        &self,
        id: &str,
        apply: impl FnOnce(&mut DemoFriends) -> Result<()> + Send + 'static,
    ) -> Fut<Result<()>> {
        if self.kept().held_writes.is_none() {
            return ready(self.change(id, apply));
        }
        let id = id.to_string();
        self.write(
            move |kept| {
                let _ = apply(kept.servers.entry(id).or_default());
            },
            || Ok(()),
        )
    }

    pub(super) fn shown_app(&self) -> bool {
        !self.kept().hidden
    }

    pub(super) fn asked(&self, id: &str) -> Fut<Vec<Asked>> {
        let mut kept = self.kept();
        kept.asked_reads += 1;
        let asked = kept.asked.get(id).cloned().unwrap_or_default();
        past(
            kept.held_asked.as_ref().map(watch::Sender::subscribe),
            asked,
        )
    }

    pub(super) fn forget(&self, id: &str, name: &str) -> Option<Asked> {
        let mut kept = self.kept();
        let asked = kept.asked.get_mut(id)?;
        let at = asked.iter().position(|one| one.name == name)?;
        Some(asked.remove(at))
    }

    pub(super) fn restore(&self, id: &str, one: Asked) {
        let mut kept = self.kept();
        let asked = kept.asked.entry(id.to_string()).or_default();
        if asked.iter().all(|other| other.name != one.name) {
            asked.push(one);
            asked.sort_by_key(|one| std::cmp::Reverse(one.at));
        }
    }

    pub(super) fn cut_off(&self) -> HashSet<Who> {
        self.playing.lock().unwrap().clone()
    }

    pub(super) fn let_games_in(&self, may: bool) {
        self.shut.store(!may, Ordering::SeqCst);
    }

    pub(super) fn trouble(&self) -> Option<Error> {
        self.kept().trouble.take()
    }
}

impl DemoBackend {
    /// Whether a friend can get into a game now.
    pub fn lets_games_in(&self) -> bool {
        !self.friends.shut.load(Ordering::SeqCst)
    }

    /// So many play now whom the end of the app cuts off, and their launchers are on.
    pub fn set_playing(&self, friends: usize) {
        let names: Vec<String> = (1..=friends).map(|ix| format!("Friend{ix}")).collect();
        self.set_players(&names.iter().map(String::as_str).collect::<Vec<_>>());
    }

    /// The same, by their names.
    pub fn set_players(&self, names: &[&str]) {
        let friends = names.len();
        *self.friends.playing.lock().unwrap() = names.iter().map(|name| Who::named(name)).collect();
        self.friends.count.send_if_modified(|on| {
            let more = friends > *on;
            *on = friends.max(*on);
            more
        });
    }

    /// So many launchers are on now.
    pub fn set_friends(&self, friends: usize) {
        self.friends.count.send_replace(friends);
    }

    /// Who came to the server and is not on its whitelist.
    pub fn set_asked(&self, id: &str, asked: Vec<Asked>) {
        self.friends.kept().asked.insert(id.to_string(), asked);
    }

    /// How often who came was read.
    pub fn asked_reads(&self) -> usize {
        self.friends.kept().asked_reads
    }

    /// From now on who came is not given until it is let go.
    pub fn hold_asked(&self) {
        self.friends.kept().held_asked = Some(watch::Sender::new(true));
    }

    pub fn release_asked(&self) {
        if let Some(gate) = self.friends.kept().held_asked.take() {
            gate.send_replace(false);
        }
    }

    /// The link that was made cannot be read.
    pub fn set_link_trouble(&self, error: Error) {
        self.friends.kept().trouble = Some(error);
    }

    /// The app shows nothing of the launcher from now on, as a real build does.
    pub fn hide_launcher(&self) {
        self.friends.kept().hidden = true;
    }

    pub fn set_friends_shown(&self, id: &str, shown: bool) {
        self.friends.server(id, |server| server.hidden = !shown);
    }

    pub fn friends_shown(&self, id: &str) -> bool {
        self.friends.server(id, |server| !server.hidden)
    }

    pub fn set_in_the_way(&self, id: &str, way: InTheWay) {
        self.friends.server(id, |server| server.way = way);
    }

    /// What the server itself has for friends, with the names of what changes at
    /// the next start.
    pub fn set_server_files(&self, id: &str, files: Vec<File>, next_start: &[&str]) {
        self.friends.server(id, |server| {
            server.server = files;
            server.next_start = next_start.iter().map(|name| name.to_lowercase()).collect();
        });
    }

    pub fn set_own_for_friends(&self, id: &str, own: Vec<Added>) {
        self.friends.server(id, |server| server.own = own);
    }

    pub fn own_for_friends(&self, id: &str) -> Vec<Added> {
        self.friends.server(id, |server| server.own.clone())
    }

    pub fn friends_defaults(&self, id: &str) -> Defaults {
        self.friends.server(id, |server| server.defaults.clone())
    }

    /// The next change of what is chosen for friends fails.
    pub fn fail_next_choice(&self, error: Error) {
        self.friends.kept().fails = Some(error);
    }

    /// Nothing of `project` fits friends from now on.
    pub fn set_friends_unfit(&self, project: &str) {
        self.friends.kept().unfit.insert(project.to_string());
    }

    /// What friends get is not answered until it is let go.
    pub fn hold_friends_lists(&self) {
        self.friends.kept().held_lists = Some(watch::Sender::new(true));
    }

    pub fn release_friends_lists(&self) {
        if let Some(held) = self.friends.kept().held_lists.take() {
            held.send_replace(false);
        }
    }

    /// How many servers friends see is not answered until it is let go.
    pub fn hold_friends_count(&self) {
        self.friends.kept().held_count = Some(watch::Sender::new(true));
    }

    pub fn release_friends_count(&self) {
        if let Some(held) = self.friends.kept().held_count.take() {
            held.send_replace(false);
        }
    }

    /// Writes of what is chosen, and of a new link, wait to be let through.
    pub fn hold_friends_writes(&self) {
        self.friends.kept().held_writes = Some(Vec::new());
    }

    /// Lets the latest of the writes that wait through. `false` if none does.
    pub fn release_latest_friends_write(&self) -> bool {
        let mut kept = self.friends.kept();
        let Some((apply, gate)) = kept.held_writes.as_mut().and_then(Vec::pop) else {
            return false;
        };
        apply(&mut kept);
        gate.send_replace(false);
        true
    }

    /// The choices of a server, as they are when asked for, are answered only
    /// when each reading is let go.
    pub fn hold_friends_choices(&self) {
        self.friends.kept().held_choices = Some(VecDeque::new());
    }

    /// Lets the oldest reading of the choices that waits go.
    pub fn release_oldest_friends_choices(&self) {
        let mut kept = self.friends.kept();
        if let Some(gate) = kept.held_choices.as_mut().and_then(VecDeque::pop_front) {
            gate.send_replace(false);
        }
    }

    /// A file for friends only that is not sent.
    pub fn set_friends_unsent(&self, id: &str, name: &str, why: NotSent) {
        self.friends.server(id, |server| {
            server.unsent.insert(name.to_string(), why);
        });
    }

    /// Something of the server or its modpack that friends do not get.
    pub fn add_friends_lacking(&self, id: &str, of: OfWhat, name: &str, title: &str, why: NotSent) {
        self.friends.server(id, |server| {
            server.lacking.push(Unsent {
                of,
                place: Place::Mod,
                name: name.to_string(),
                title: title.to_string(),
                sha512: hash(name).0,
                why,
            });
        });
    }

    /// How often what friends get was asked for.
    pub fn friends_lists_read(&self) -> usize {
        self.friends.kept().listed
    }

    fn loader_of(&self, id: &str, own: &[Added]) -> Option<Loader> {
        let config = self.with_server_mut(id, |server| server.config.clone())?;
        let kind = match config.kind {
            ServerKind::Fabric => LoaderKind::Fabric,
            ServerKind::Quilt => LoaderKind::Quilt,
            ServerKind::Forge => LoaderKind::Forge,
            ServerKind::NeoForge => LoaderKind::NeoForge,
            _ if own.iter().any(|one| one.place == Place::Mod) => LoaderKind::Fabric,
            _ => return None,
        };
        let defaults = self.friends_defaults(id);
        let version = defaults.loader_of(kind, &config.game).unwrap_or(LOADER);
        Some(Loader {
            kind,
            version: Some(version.to_string()),
        })
    }

    pub(super) fn choices_of(&self, id: &str) -> Fut<Result<Choices>> {
        let mut friends = self.friends.server(id, |server| server.clone());
        // As the core reads it: a shader is never required.
        for one in &mut friends.own {
            one.must &= one.place != Place::Shader;
        }
        let loader = self.loader_of(id, &friends.own);
        let gate = self.friends.kept().held_choices.as_mut().map(|held| {
            let gate = watch::Sender::new(true);
            let shut = gate.subscribe();
            held.push_back(gate);
            shut
        });
        past(
            gate,
            Ok(Choices {
                shown: !friends.hidden,
                own: friends.own,
                defaults: friends.defaults,
                loader,
                way: friends.way,
            }),
        )
    }

    pub(super) fn sent_of(&self, id: &str) -> Fut<Result<Sent>> {
        let (friends, gate) = {
            let mut kept = self.friends.kept();
            kept.listed += 1;
            let gate = kept.held_lists.as_ref().map(watch::Sender::subscribe);
            (
                kept.servers.entry(id.to_string()).or_default().clone(),
                gate,
            )
        };
        let mut files = friends.server;
        let mut unsent = friends.lacking;
        for added in friends.own {
            let there = files.iter().any(|file| file.sha512 == added.sha512.0);
            let why = friends.unsent.get(&added.name).copied();
            if let Some(why) = why.or(there.then_some(NotSent::OnServer)) {
                unsent.push(Unsent {
                    of: OfWhat::Own,
                    place: added.place,
                    name: added.name.clone(),
                    title: added.title.clone(),
                    sha512: added.sha512.0,
                    why,
                });
                if !why.is_listed() {
                    continue;
                }
            }
            files.push(File {
                place: added.place,
                name: added.name,
                title: added.title,
                number: added.number,
                size: added.size,
                sha512: added.sha512.0,
                must: added.must,
                from: match added.from {
                    AddedFrom::Host { .. } => Source::Host,
                    AddedFrom::Modrinth {
                        url,
                        project,
                        version,
                    } => Source::Modrinth {
                        url,
                        project,
                        version,
                    },
                    AddedFrom::Web { page } => Source::Web {
                        page: page.unwrap_or_default(),
                    },
                },
            });
        }
        let memory = friends.defaults.memory_mb;
        let memory = memory.unwrap_or(6144);
        let pack = Pack {
            list: 1,
            memory_mb: memory,
            jvm: Vec::new(),
            modpack: None,
            files,
            left_out: 0,
            left_out_needed: false,
            needed_out: 0,
            unread_out: 0,
        };
        let sent = Sent {
            pack,
            next_start: friends.next_start,
            unsent,
        };
        super::past(gate, Ok(sent))
    }

    pub(super) fn shown_count(&self) -> Fut<usize> {
        let ids = self.server_ids();
        let count = ids.iter().filter(|id| self.friends_shown(id)).count();
        let gate = self
            .friends
            .kept()
            .held_count
            .as_ref()
            .map(watch::Sender::subscribe);
        past(gate, count)
    }

    pub(super) fn show(&self, id: &str, shown: bool) -> Fut<Result<()>> {
        self.friends.choose(id, move |server| {
            server.hidden = !shown;
            Ok(())
        })
    }

    pub(super) fn put_own_file(&self, id: &str, place: Place, file: &Path) -> Fut<Result<Put>> {
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let ending = match place {
            Place::Mod => ".jar",
            Place::ResourcePack | Place::Shader => ".zip",
        };
        if !name.to_lowercase().ends_with(ending) {
            return ready(Err(Error::NotContent));
        }
        let added = Added {
            place,
            name: name.to_string(),
            title: name.to_string(),
            number: Some("1.0".to_string()),
            size: MB,
            sha512: hash(name),
            must: place != Place::Shader,
            from: AddedFrom::Host { modified: 0 },
            mod_id: None,
        };
        if self.friends.kept().held_writes.is_none() {
            let put = |server: &mut DemoFriends| Ok(put_over(server, added));
            return ready(self.friends.change(id, put));
        }
        let id = id.to_string();
        let put = Put {
            added: added.clone(),
            replaced: Vec::new(),
        };
        self.friends.write(
            move |kept| {
                put_over(kept.servers.entry(id).or_default(), added);
            },
            move || Ok(put),
        )
    }

    pub(super) fn put_found(
        &self,
        id: &str,
        place: Place,
        project: String,
        title: String,
    ) -> Fut<Result<Vec<Put>>> {
        if self.friends.kept().unfit.contains(&project) {
            return ready(Ok(Vec::new()));
        }
        let mut added = demo_added(place, &format!("{project}.jar"), &title, "1.0", 2, true);
        if place != Place::Mod {
            added.name = format!("{project}.zip");
            added.sha512 = hash(&added.name);
            added.must = place != Place::Shader;
        }
        added.from = AddedFrom::Modrinth {
            url: format!("https://cdn.modrinth.com/data/{project}/{}", added.name),
            project,
            version: "1.0".to_string(),
        };
        ready(
            self.friends
                .change(id, |server| Ok(vec![put_over(server, added)])),
        )
    }

    /// By the rule of the core, of what was set of the file's name. A file of
    /// which nothing was set says nothing of itself. What it replaces is known by
    /// its name alone.
    pub(super) fn asks_of_own_file(
        &self,
        id: &str,
        place: Place,
        file: &Path,
    ) -> Fut<Result<Option<AskFirst>>> {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let looked = self.looked_of(&name);
        let own = self.friends.server(id, |server| server.own.clone());
        let replaces = own.iter();
        let replaces = replaces.filter(|one| one.place == place && one.name == name);
        let replaces: Vec<Added> = replaces.cloned().collect();
        let named = name.to_string();
        let loader = self.loader_of(id, &own);
        let kind = loader.map_or(LoaderKind::Fabric, |loader| loader.kind);
        let game = self.with_server_mut(id, |server| server.config.game.clone());
        let game = game.unwrap_or_default();
        Box::pin(async move {
            let looked = looked.await;
            let unfit = looked
                .filter(|one| not_for_friends(place, kind, &game, &one.facts, one.known.as_ref()));
            let asks = unfit.is_some() || !replaces.is_empty();
            Ok(asks.then(|| AskFirst {
                unfit: unfit.is_some(),
                title: unfit.map_or(named, |one| one.title),
                replaces,
            }))
        })
    }

    pub(super) fn unput(&self, id: &str, puts: Vec<Put>) -> Fut<Result<()>> {
        ready(self.friends.change(id, |server| {
            for put in puts.into_iter().rev() {
                server.own.retain(|one| one.sha512 != put.added.sha512);
                server.own.extend(put.replaced);
            }
            Ok(())
        }))
    }

    pub(super) fn take(&self, id: &str, place: Place, name: &str) -> Fut<Result<Added>> {
        ready(self.friends.change(id, |server| {
            let at = position(server, place, name)?;
            Ok(server.own.remove(at))
        }))
    }

    pub(super) fn give_back(&self, id: &str, gone: Added) -> Fut<Result<()>> {
        ready(self.friends.change(id, |server| {
            if server.own.iter().all(|one| one.name != gone.name) {
                server.own.push(gone);
            }
            Ok(())
        }))
    }

    pub(super) fn set_must(
        &self,
        id: &str,
        place: Place,
        name: &str,
        must: bool,
    ) -> Fut<Result<()>> {
        let name = name.to_string();
        self.friends.choose(id, move |server| {
            let at = position(server, place, &name)?;
            server.own[at].must = must && place != Place::Shader;
            Ok(())
        })
    }

    pub(super) fn set_defaults(&self, id: &str, defaults: Defaults) -> Fut<Result<()>> {
        self.friends.choose(id, move |server| {
            server.defaults = defaults;
            Ok(())
        })
    }

    pub(super) fn lift_proxies(&self, id: &str) -> Fut<Result<()>> {
        ready(self.friends.change(id, |server| {
            server.way.refuses_proxies = false;
            Ok(())
        }))
    }

    pub(super) fn forgot_asked(&self, id: &str, name: &str) -> Fut<Result<Option<WayBack>>> {
        let gone = self.friends.forget(id, name);
        ready(Ok(gone.map(WayBack::DemoAsked)))
    }

    pub(super) fn restored_asked(&self, id: &str, one: Asked) {
        self.friends.restore(id, one);
    }
}

fn put_over(server: &mut DemoFriends, added: Added) -> Put {
    let (replaced, mut stay): (Vec<Added>, Vec<Added>) = std::mem::take(&mut server.own)
        .into_iter()
        .partition(|old| old.place == added.place && old.name == added.name);
    stay.push(added.clone());
    server.own = stay;
    Put { added, replaced }
}

fn position(server: &DemoFriends, place: Place, name: &str) -> Result<usize> {
    let found = server
        .own
        .iter()
        .position(|one| one.place == place && one.name == name);
    found.ok_or_else(|| Error::BadName(PathBuf::from(name).display().to_string()))
}

impl DemoBackend {
    /// The data of the draft of the page of the launcher: "참나무 마을" and
    /// "모드 실험실", a Fabric server that sends four files, with two mods, a
    /// resource pack and a shader for friends only.
    pub fn launcher_mockup() -> DemoBackend {
        let demo = DemoBackend::new();
        demo.add(config("oak", "참나무 마을", ServerKind::Paper, 0));
        let mut lab = config("lab", "모드 실험실", ServerKind::Fabric, 1);
        lab.game = "26.4.1".to_string();
        lab.build = LOADER.to_string();
        demo.add(lab);
        demo.lock().auto = true;
        let since = SystemTime::now() - Duration::from_secs(3 * 3600 + 12 * 60);
        demo.set_state("oak", RunState::Running { since });
        demo.set_state("lab", RunState::Running { since });
        demo.set_server_files("lab", draft_server_files(), &[]);
        let shader = demo_added(
            Place::Shader,
            "complementary.zip",
            "Complementary",
            "5.5",
            14,
            false,
        );
        demo.set_own_for_friends(
            "lab",
            vec![
                demo_added(Place::Mod, "sodium.jar", "Sodium", "0.8.2", 1, true),
                demo_added(Place::Mod, "modmenu.jar", "Mod Menu", "15.0.0", 1, false),
                demo_added(
                    Place::ResourcePack,
                    "fresh-animations.zip",
                    "Fresh Animations",
                    "1.10",
                    142,
                    true,
                ),
                shader,
            ],
        );
        demo
    }
}

/// What the server of [`DemoBackend::launcher_mockup`] sends by itself.
pub fn draft_server_files() -> Vec<File> {
    vec![
        demo_server_file("winter.jar", "겨울도우미.jar", "1.2", 2, "host"),
        demo_server_file("fabric-api.jar", "Fabric API", "0.141.0", 2, "modrinth"),
        demo_server_file("create.jar", "Create", "6.2.1", 18, "modrinth"),
        demo_server_file("voicechat.jar", "Simple Voice Chat", "2.6.6", 4, "modrinth"),
    ]
}

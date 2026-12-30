//! The order of the listed servers and the folders that group them, kept in
//! `state/layout.json` apart from `servers.json`.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::paths::Paths;
use crate::store::{read_json, write_json};
use crate::{Error, Result};

const LAYOUT_FILE: &str = "layout.json";
const NEW_GROUP_NAME: &str = "새 폴더";
const MAX_GROUP_NAME: usize = 64;

/// The most servers, and the most places, that are read from the file. Nobody has as many:
/// a file with more was not written by us.
pub const MAX_PLACES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Item {
    Server(String),
    Group(Group),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub open: bool,
    pub servers: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub items: Vec<Item>,
}

/// Where something is dropped: named by the id beside it rather than an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spot {
    Before(String),
    After(String),
    /// Moves into `target` (a folder or a top-level server). `group_id` is used
    /// only when dropping onto a top-level server creates a new folder.
    Into {
        target: String,
        group_id: String,
    },
    First,
    Last,
}

impl Spot {
    /// Drops into `target`, with a fresh id for the folder if one is made.
    pub fn into(target: impl Into<String>) -> Spot {
        Spot::Into {
            target: target.into(),
            group_id: new_group_id(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutChange {
    Move { id: String, to: Spot },
    NewGroup { server: String, id: String },
    Rename { group: String, name: String },
    Open { group: String, open: bool },
    Ungroup { group: String },
}

impl LayoutChange {
    /// Puts `server` into a new folder with a fresh id.
    pub fn new_group(server: impl Into<String>) -> LayoutChange {
        LayoutChange::NewGroup {
            server: server.into(),
            id: new_group_id(),
        }
    }

    /// Moves `id` into `target`, with a fresh id if a new folder is made.
    pub fn move_into(id: impl Into<String>, target: impl Into<String>) -> LayoutChange {
        LayoutChange::Move {
            id: id.into(),
            to: Spot::into(target),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loc {
    TopServer(usize),
    TopGroup(usize),
    InGroup(usize, usize),
}

fn new_group_id() -> String {
    format!("group-{}", Uuid::new_v4())
}

fn clean_group_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    // U+2028 and U+2029 break a line without being control characters.
    if trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(Error::BadValue {
            key: "group_name".to_string(),
            reason: "it has a line break or a control character",
        });
    }
    if trimmed.is_empty() {
        return Err(Error::BadValue {
            key: "group_name".to_string(),
            reason: "it is empty",
        });
    }
    if trimmed.chars().count() > MAX_GROUP_NAME {
        return Err(Error::BadValue {
            key: "group_name".to_string(),
            reason: "it is longer than 64 characters",
        });
    }
    Ok(trimmed.to_string())
}

/// Checks whether a change is valid before applying or saving it.
pub fn check_change(change: &LayoutChange) -> Result<()> {
    match change {
        LayoutChange::Rename { name, .. } => {
            clean_group_name(name)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

impl Layout {
    /// Removes servers not in `listed`, keeps only the first mention of any
    /// duplicate, appends newly listed servers at the end, and drops empty
    /// groups. A folder whose id is that of a server or of an earlier folder
    /// gets another, the same one at every read of the same file.
    pub fn fit(&mut self, listed: &[String]) {
        let known: HashSet<&str> = listed.iter().map(String::as_str).collect();
        let mut seen: HashSet<String> = HashSet::with_capacity(listed.len());
        let mut folders: HashSet<String> = HashSet::new();
        let mut items = Vec::with_capacity(self.items.len());
        for item in std::mem::take(&mut self.items) {
            match item {
                Item::Server(id) => {
                    if known.contains(id.as_str()) && seen.insert(id.clone()) {
                        items.push(Item::Server(id));
                    }
                }
                Item::Group(mut group) => {
                    group
                        .servers
                        .retain(|id| known.contains(id.as_str()) && seen.insert(id.clone()));
                    if !group.servers.is_empty() {
                        let (id, mut nth) = (group.id.clone(), 1);
                        while known.contains(group.id.as_str()) || !folders.insert(group.id.clone())
                        {
                            nth += 1;
                            group.id = format!("{id}-{nth}");
                        }
                        items.push(Item::Group(group));
                    }
                }
            }
        }
        for id in listed {
            if seen.insert(id.clone()) {
                items.push(Item::Server(id.clone()));
            }
        }
        self.items = items;
    }

    /// Puts the servers that have no place yet at the end, in this order.
    pub fn add(&mut self, new: &[String]) {
        let all = self.servers().into_iter().map(str::to_string);
        let all: Vec<String> = all.chain(new.iter().cloned()).collect();
        self.fit(&all);
    }

    /// Keeps the first [`MAX_PLACES`] servers and places. `true` if there were more.
    fn cut(&mut self) -> bool {
        let mut cut = self.items.len() > MAX_PLACES;
        self.items.truncate(MAX_PLACES);
        let mut left = MAX_PLACES;
        self.items.retain_mut(|item| {
            let of = match item {
                Item::Server(_) => 1,
                Item::Group(group) => group.servers.len(),
            };
            if of <= left {
                left -= of;
                return true;
            }
            cut = true;
            let Item::Group(group) = item else {
                return false;
            };
            group.servers.truncate(left);
            left = 0;
            !group.servers.is_empty()
        });
        cut
    }

    /// Applies `change` and reports whether anything changed. Unknown ids or
    /// invalid values leave the layout as it was and return `false`.
    pub fn apply(&mut self, change: &LayoutChange) -> bool {
        match change {
            LayoutChange::Move { id, to } => {
                let Some(src) = self.locate(id) else {
                    return false;
                };
                match src {
                    Loc::TopServer(_) | Loc::InGroup(_, _) => self.move_server(id, src, to),
                    Loc::TopGroup(src_idx) => self.move_group(id, src_idx, to),
                }
            }
            LayoutChange::NewGroup { server, id } => {
                if id.trim().is_empty()
                    || id.chars().any(char::is_control)
                    || self.locate(id).is_some()
                {
                    return false;
                }
                let Some(loc) = self.locate(server) else {
                    return false;
                };
                let made = Item::Group(Group {
                    id: id.clone(),
                    name: NEW_GROUP_NAME.to_string(),
                    open: true,
                    servers: vec![server.clone()],
                });
                match loc {
                    Loc::TopServer(i) => {
                        self.items[i] = made;
                        true
                    }
                    Loc::InGroup(gi, si) => {
                        if let Item::Group(group) = &mut self.items[gi] {
                            group.servers.remove(si);
                        }
                        self.items.insert(gi + 1, made);
                        self.prune_empty_groups();
                        true
                    }
                    Loc::TopGroup(_) => false,
                }
            }
            LayoutChange::Rename { group, name } => {
                let Ok(cleaned) = clean_group_name(name) else {
                    return false;
                };
                let Some(Loc::TopGroup(i)) = self.locate(group) else {
                    return false;
                };
                let Item::Group(g) = &mut self.items[i] else {
                    return false;
                };
                if g.name == cleaned {
                    return false;
                }
                g.name = cleaned;
                true
            }
            LayoutChange::Open { group, open } => {
                let Some(Loc::TopGroup(i)) = self.locate(group) else {
                    return false;
                };
                let Item::Group(g) = &mut self.items[i] else {
                    return false;
                };
                if g.open == *open {
                    return false;
                }
                g.open = *open;
                true
            }
            LayoutChange::Ungroup { group } => {
                let Some(Loc::TopGroup(i)) = self.locate(group) else {
                    return false;
                };
                let Item::Group(g) = self.items.remove(i) else {
                    return false;
                };
                for (offset, server) in g.servers.into_iter().enumerate() {
                    self.items.insert(i + offset, Item::Server(server));
                }
                true
            }
        }
    }

    /// Every server id in visible order.
    pub fn servers(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for item in &self.items {
            match item {
                Item::Server(id) => out.push(id.as_str()),
                Item::Group(group) => {
                    out.extend(group.servers.iter().map(String::as_str));
                }
            }
        }
        out
    }

    fn locate(&self, id: &str) -> Option<Loc> {
        for (i, item) in self.items.iter().enumerate() {
            match item {
                Item::Server(s) if s == id => return Some(Loc::TopServer(i)),
                Item::Group(g) if g.id == id => return Some(Loc::TopGroup(i)),
                Item::Group(g) => {
                    if let Some(j) = g.servers.iter().position(|s| s == id) {
                        return Some(Loc::InGroup(i, j));
                    }
                }
                Item::Server(_) => {}
            }
        }
        None
    }

    fn prune_empty_groups(&mut self) {
        self.items
            .retain(|item| !matches!(item, Item::Group(group) if group.servers.is_empty()));
    }

    fn move_server(&mut self, id: &str, src: Loc, to: &Spot) -> bool {
        if let Spot::Before(target) | Spot::After(target) | Spot::Into { target, .. } = to
            && (target == id || self.locate(target).is_none())
        {
            return false;
        }
        let before = self.items.clone();
        // Do not prune empty groups until after placement: `target` may be the
        // group this server is being moved inside of or beside.
        match src {
            Loc::TopServer(i) => {
                self.items.remove(i);
            }
            Loc::InGroup(gi, si) => {
                if let Item::Group(group) = &mut self.items[gi] {
                    group.servers.remove(si);
                }
            }
            Loc::TopGroup(_) => return false,
        }
        let moved = id.to_string();
        match to {
            Spot::First => self.items.insert(0, Item::Server(moved)),
            Spot::Last => self.items.push(Item::Server(moved)),
            Spot::Before(target) | Spot::After(target) => {
                let after = matches!(to, Spot::After(_));
                let Some(loc) = self.locate(target) else {
                    self.items = before;
                    return false;
                };
                match loc {
                    Loc::TopServer(ti) | Loc::TopGroup(ti) => {
                        let at = if after { ti + 1 } else { ti };
                        self.items.insert(at, Item::Server(moved));
                    }
                    Loc::InGroup(gi, si) => {
                        if let Item::Group(group) = &mut self.items[gi] {
                            let at = if after { si + 1 } else { si };
                            group.servers.insert(at, moved);
                        }
                    }
                }
            }
            Spot::Into { target, group_id } => {
                let Some(loc) = self.locate(target) else {
                    self.items = before;
                    return false;
                };
                match loc {
                    Loc::TopGroup(gi) => {
                        if let Item::Group(group) = &mut self.items[gi] {
                            group.servers.push(moved);
                        }
                    }
                    Loc::TopServer(ti) => {
                        if group_id.trim().is_empty()
                            || group_id.chars().any(char::is_control)
                            || group_id == id
                            || self.locate(group_id).is_some()
                        {
                            self.items = before;
                            return false;
                        }
                        self.items[ti] = Item::Group(Group {
                            id: group_id.clone(),
                            name: NEW_GROUP_NAME.to_string(),
                            open: true,
                            servers: vec![target.clone(), moved],
                        });
                    }
                    Loc::InGroup(gi, si) => {
                        if let Item::Group(group) = &mut self.items[gi] {
                            group.servers.insert(si + 1, moved);
                        }
                    }
                }
            }
        }
        self.prune_empty_groups();
        self.items != before
    }

    fn move_group(&mut self, id: &str, src_idx: usize, to: &Spot) -> bool {
        let target_place = match to {
            Spot::First => None,
            Spot::Last => None,
            Spot::Before(target) | Spot::After(target) => {
                if target == id {
                    return false;
                }
                let Some(loc) = self.locate(target) else {
                    return false;
                };
                let ti = match loc {
                    Loc::TopServer(i) | Loc::TopGroup(i) => i,
                    Loc::InGroup(gi, _) => {
                        if gi == src_idx {
                            return false;
                        }
                        gi
                    }
                };
                Some((ti, matches!(to, Spot::After(_))))
            }
            Spot::Into { target, .. } => {
                if target == id {
                    return false;
                }
                let Some(loc) = self.locate(target) else {
                    return false;
                };
                let ti = match loc {
                    Loc::TopServer(i) | Loc::TopGroup(i) => i,
                    Loc::InGroup(gi, _) => {
                        if gi == src_idx {
                            return false;
                        }
                        gi
                    }
                };
                // Groups never nest: moving Into anything lands behind it.
                Some((ti, true))
            }
        };
        let before = self.items.clone();
        let group = self.items.remove(src_idx);
        let at = match (to, target_place) {
            (Spot::First, _) => 0,
            (Spot::Last, _) => self.items.len(),
            (_, Some((mut ti, after))) => {
                if src_idx < ti {
                    ti -= 1;
                }
                if after { ti + 1 } else { ti }
            }
            (_, None) => unreachable!(),
        };
        self.items.insert(at, group);
        self.items != before
    }
}

/// What a later version wrote into the file that this one does not know. It is written
/// again with the rest.
#[derive(Debug, Default)]
struct Unknown {
    of_all: Map<String, Value>,
    /// By the id of the folder.
    of_groups: HashMap<String, Map<String, Value>>,
}

impl Unknown {
    fn of(file: &Value) -> Unknown {
        let without = |value: Option<&Value>, known: &[&str]| {
            let all = value.and_then(Value::as_object).into_iter().flatten();
            let rest = all.filter(|(key, _)| !known.contains(&key.as_str()));
            rest.map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Map<_, _>>()
        };
        let items = file.get("items").and_then(Value::as_array);
        let groups = items.into_iter().flatten().filter_map(|item| {
            let group = item.get("group")?;
            let rest = without(Some(group), &["id", "name", "open", "servers"]);
            let id = group.get("id")?.as_str()?.to_string();
            (!rest.is_empty()).then_some((id, rest))
        });
        Unknown {
            of_all: without(Some(file), &["items"]),
            of_groups: groups.collect(),
        }
    }

    /// The layout with what is not known. `None` if there is no such thing.
    fn with(&self, layout: &Layout) -> Option<Value> {
        if self.of_all.is_empty() && self.of_groups.is_empty() {
            return None;
        }
        let mut all = serde_json::to_value(layout).ok()?;
        let items = all.get_mut("items").and_then(Value::as_array_mut);
        for item in items.into_iter().flatten() {
            let Some(group) = item.get_mut("group").and_then(Value::as_object_mut) else {
                continue;
            };
            let id = group.get("id").and_then(Value::as_str);
            if let Some(rest) = id.and_then(|id| self.of_groups.get(id)) {
                group.extend(rest.clone());
            }
        }
        all.as_object_mut()?.extend(self.of_all.clone());
        Some(all)
    }
}

#[derive(Debug, Default)]
struct Kept {
    layout: Layout,
    unknown: Unknown,
    /// There is a file that could not be read. It is kept beside the first one that is
    /// written in its place.
    unread: bool,
}

pub struct LayoutStore {
    file: PathBuf,
    kept: Mutex<Kept>,
}

impl LayoutStore {
    /// Opens `state/layout.json`. If the file cannot be read or understood,
    /// starts empty and logs a warning without touching the file on disk.
    pub fn open(paths: &Paths) -> LayoutStore {
        let file = paths.state.join(LAYOUT_FILE);
        let read = read_json::<Value>(&file).and_then(|value| {
            let Some(value) = value else {
                return Ok(Kept::default());
            };
            let unknown = Unknown::of(&value);
            let layout = serde_json::from_value(value).map_err(|source| Error::Json {
                path: file.clone(),
                source,
            })?;
            Ok(Kept {
                layout,
                unknown,
                unread: false,
            })
        });
        let mut kept = read.unwrap_or_else(|error| {
            tracing::warn!(kind = error.kind(), "cannot read the layout");
            Kept {
                unread: true,
                ..Kept::default()
            }
        });
        if kept.layout.cut() {
            tracing::warn!(
                most = MAX_PLACES,
                "the layout has too much in it and is cut"
            );
        }
        LayoutStore {
            file,
            kept: Mutex::new(kept),
        }
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, kept: &mut Kept, next: &Layout) -> Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).map_err(|source| match source.kind() {
                ErrorKind::StorageFull => Error::DiskFull { need: None },
                _ => Error::Io {
                    path: dir.to_path_buf(),
                    source,
                },
            })?;
        }
        if kept.unread {
            let beside = self.file.with_extension("unread");
            match std::fs::copy(&self.file, &beside) {
                Err(source) if source.kind() != ErrorKind::NotFound => {
                    return Err(Error::Io {
                        path: beside,
                        source,
                    });
                }
                _ => {}
            }
        }
        match kept.unknown.with(next) {
            Some(whole) => write_json(&self.file, &whole)?,
            None => write_json(&self.file, next)?,
        }
        kept.unread = false;
        kept.layout = next.clone();
        Ok(())
    }

    pub fn get(&self, listed: &[String]) -> Layout {
        let mut layout = self.all();
        layout.fit(listed);
        layout
    }

    /// As it is kept, also with what is not listed now.
    pub fn all(&self) -> Layout {
        self.kept().layout.clone()
    }

    /// Takes out the servers that are `gone`, and tells what is left. Nothing is written
    /// if there are none.
    pub fn forget(&self, gone: impl Fn(&str) -> bool) -> Result<Layout> {
        let mut kept = self.kept();
        let mut next = kept.layout.clone();
        let all = next.servers().into_iter();
        let left: Vec<String> = all.filter(|id| !gone(id)).map(str::to_string).collect();
        if left.len() < next.servers().len() {
            next.fit(&left);
            self.write(&mut kept, &next)?;
        }
        Ok(next)
    }

    /// Puts servers that have no place yet at the end, in this order, and tells what there
    /// is then. Nothing is written if all have one. Nobody asked for this, so a file that
    /// cannot be read stays as it is, and one that cannot be written is only logged: they
    /// have their places until the end, and are written with the next change.
    pub fn add(&self, new: &[String]) -> Layout {
        let mut kept = self.kept();
        let mut next = kept.layout.clone();
        next.add(new);
        let any = {
            let had: HashSet<&str> = kept.layout.servers().into_iter().collect();
            new.iter().any(|id| !had.contains(id.as_str()))
        };
        if any {
            if !kept.unread
                && let Err(error) = self.write(&mut kept, &next)
            {
                tracing::warn!(kind = error.kind(), "places of new servers are not kept");
            }
            kept.layout = next.clone();
        }
        next
    }

    pub fn change(&self, listed: &[String], change: &LayoutChange) -> Result<Layout> {
        check_change(change)?;
        let mut kept = self.kept();
        let mut next = kept.layout.clone();
        next.fit(listed);
        if next.apply(change) {
            self.write(&mut kept, &next)?;
        }
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::Error;
    use crate::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
    use crate::store::Store;

    fn sandbox() -> (TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&tmp.path().join("home"), &tmp.path().join("local"));
        (tmp, paths)
    }

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_string()).collect()
    }

    fn group(id: &str, name: &str, open: bool, servers: &[&str]) -> Item {
        Item::Group(Group {
            id: id.to_string(),
            name: name.to_string(),
            open,
            servers: ids(servers),
        })
    }

    fn server(id: &str) -> Item {
        Item::Server(id.to_string())
    }

    fn config(id: &str) -> ServerConfig {
        ServerConfig {
            schema: 1,
            id: id.into(),
            name: format!("server {id}"),
            kind: ServerKind::Vanilla,
            loader: None,
            game: "26.4.1".into(),
            build: "26.4.1".into(),
            java: JavaChoice::Auto,
            java_major: 25,
            memory_mb: 2048,
            jvm_args: String::new(),
            launch: LaunchSpec::Jar {
                file: "server.jar".into(),
            },
            color: 0,
            settings_ready: false,
        }
    }

    #[test]
    fn what_is_forgotten_is_written_and_nothing_else_is() {
        let (_tmp, paths) = sandbox();
        std::fs::create_dir_all(&paths.state).unwrap();
        let file = paths.state.join(LAYOUT_FILE);
        std::fs::write(&file, "{").unwrap();
        // One that cannot be read stays as it is until something is changed.
        let store = LayoutStore::open(&paths);
        assert_eq!(store.forget(|_| true).unwrap(), Layout::default());
        assert_eq!(std::fs::read(&file).unwrap(), b"{");

        let listed = ids(&["a", "b", "c"]);
        let change = LayoutChange::new_group("a");
        store.change(&listed, &change).unwrap();
        let before = std::fs::read(&file).unwrap();
        store.forget(|id| id == "gone").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), before);
        // The folder goes with the last one in it.
        let left = store.forget(|id| id == "a").unwrap();
        assert_eq!(left.items, [server("b"), server("c")]);
        assert_eq!(store.all(), left);
        assert_eq!(LayoutStore::open(&paths).all(), left);
    }

    #[test]
    fn new_servers_are_kept_in_the_order_they_came() {
        let (_tmp, paths) = sandbox();
        let file = paths.state.join(LAYOUT_FILE);
        let store = LayoutStore::open(&paths);
        store.add(&ids(&["b", "c"]));
        store.add(&ids(&["a", "c"]));
        let now = LayoutStore::open(&paths).all();
        assert_eq!(now.servers(), ["b", "c", "a"]);
        assert_eq!(store.all(), now);
        // With nothing new there is nothing to write.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(store.add(&ids(&["a", "b"])), now);
        assert!(!file.exists());
    }

    /// One of a later version, say. What the user changes is written all the same.
    #[test]
    fn a_file_that_cannot_be_read_is_kept_beside_the_new_one() {
        let (_tmp, paths) = sandbox();
        std::fs::create_dir_all(&paths.state).unwrap();
        let file = paths.state.join(LAYOUT_FILE);
        let later = r#"{"items":[{"server":"b"},{"shelf":{"of":["a"]}}]}"#;
        std::fs::write(&file, later).unwrap();
        let store = LayoutStore::open(&paths);
        assert_eq!(store.add(&ids(&["a", "b"])).servers(), ["a", "b"]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), later);
        for (id, to) in [("b", Spot::First), ("b", Spot::Last)] {
            let change = LayoutChange::Move { id: id.into(), to };
            store.change(&ids(&["a", "b"]), &change).unwrap();
        }
        let beside = std::fs::read_to_string(file.with_extension("unread"));
        assert_eq!(beside.unwrap(), later);
        assert_eq!(LayoutStore::open(&paths).all().servers(), ["a", "b"]);
    }

    #[test]
    fn what_a_later_version_wrote_more_is_written_again() {
        let (_tmp, paths) = sandbox();
        std::fs::create_dir_all(&paths.state).unwrap();
        let file = paths.state.join(LAYOUT_FILE);
        let later = r#"{"schema":2,"items":[{"group":{"id":"g","name":"하나","open":true,
            "servers":["a"],"color":3}},{"server":"b"}],"sort":{"by":"name"}}"#;
        std::fs::write(&file, later).unwrap();
        let store = LayoutStore::open(&paths);
        let change = LayoutChange::Rename {
            group: "g".into(),
            name: "둘".into(),
        };
        store.change(&ids(&["a", "b"]), &change).unwrap();
        store.add(&ids(&["c"]));
        let now: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let group = serde_json::json!({
            "id": "g", "name": "둘", "open": true, "servers": ["a"], "color": 3,
        });
        let whole = serde_json::json!({
            "schema": 2,
            "items": [{"group": group}, {"server": "b"}, {"server": "c"}],
            "sort": {"by": "name"},
        });
        assert_eq!(now, whole);
    }

    #[test]
    fn a_file_is_read_up_to_ten_thousand_servers() {
        let (_tmp, paths) = sandbox();
        std::fs::create_dir_all(&paths.state).unwrap();
        let many = |from: usize, to: usize| -> Vec<String> {
            (from..to).map(|number| format!("s{number}")).collect()
        };
        let read = |servers: usize| {
            let group = Item::Group(Group {
                id: "g".into(),
                name: "폴더".into(),
                open: true,
                servers: many(1, servers),
            });
            let whole = Layout {
                items: vec![server("s0"), group],
            };
            write_json(&paths.state.join(LAYOUT_FILE), &whole).unwrap();
            (LayoutStore::open(&paths).all(), whole)
        };
        let (all, whole) = read(MAX_PLACES);
        assert_eq!(all, whole);
        let (all, _) = read(MAX_PLACES + 5);
        assert_eq!(all.servers(), many(0, MAX_PLACES));
        // Folders with nothing in them are places as well.
        let empty = group("g", "빈 것", true, &[]);
        let items = vec![empty; MAX_PLACES + 5];
        write_json(&paths.state.join(LAYOUT_FILE), &Layout { items }).unwrap();
        assert_eq!(LayoutStore::open(&paths).all().items.len(), MAX_PLACES);
    }

    #[test]
    fn a_new_server_comes_last_and_a_gone_one_goes() {
        let mut layout = Layout {
            items: vec![server("b"), group("g1", "작업", true, &["a", "gone"])],
        };
        layout.fit(&ids(&["a", "b", "c", "d"]));
        assert_eq!(
            layout.items,
            vec![
                server("b"),
                group("g1", "작업", true, &["a"]),
                server("c"),
                server("d"),
            ]
        );
        assert_eq!(layout.servers(), vec!["b", "a", "c", "d"]);
    }

    #[test]
    fn a_server_named_twice_is_kept_once() {
        let mut layout = Layout {
            items: vec![
                server("a"),
                group("g1", "첫째", true, &["a", "b", "b"]),
                group("g2", "둘째", false, &["b", "c"]),
                server("c"),
            ],
        };
        layout.fit(&ids(&["a", "b", "c"]));
        assert_eq!(
            layout.items,
            vec![
                server("a"),
                group("g1", "첫째", true, &["b"]),
                group("g2", "둘째", false, &["c"]),
            ]
        );
        assert_eq!(layout.servers(), vec!["a", "b", "c"]);
    }

    #[test]
    fn one_server_onto_another_makes_an_open_group() {
        let mut layout = Layout {
            items: vec![server("a"), server("b"), server("c")],
        };
        let change = LayoutChange::move_into("a", "b");
        let LayoutChange::Move {
            to: Spot::Into {
                group_id: expected_id,
                ..
            },
            ..
        } = &change
        else {
            unreachable!()
        };
        assert!(layout.apply(&change));
        assert_eq!(layout.items.len(), 2);
        let Item::Group(made) = &layout.items[0] else {
            panic!("expected a group at b's place: {:?}", layout.items);
        };
        assert!(made.id.starts_with("group-"), "{}", made.id);
        assert_eq!(made.id, *expected_id);
        assert_eq!(made.name, "새 폴더");
        assert!(made.open);
        assert_eq!(made.servers, ids(&["b", "a"]));
        assert_eq!(layout.items[1], server("c"));

        // Moving into a server already in a group places it behind that server.
        assert!(layout.apply(&LayoutChange::move_into("c", "b")));
        let Item::Group(made) = &layout.items[0] else {
            panic!("{:?}", layout.items);
        };
        assert_eq!(made.servers, ids(&["b", "c", "a"]));

        // Moving a server into a group appends it to the end of that group.
        let gid = made.id.clone();
        assert!(layout.apply(&LayoutChange::move_into("b", gid)));
        let Item::Group(made) = &layout.items[0] else {
            panic!("{:?}", layout.items);
        };
        assert_eq!(made.servers, ids(&["c", "a", "b"]));
    }

    #[test]
    fn a_group_with_no_server_left_goes() {
        let mut layout = Layout {
            items: vec![group("g1", "하나", true, &["a"]), server("b")],
        };
        assert!(layout.apply(&LayoutChange::Move {
            id: "a".to_string(),
            to: Spot::After("b".to_string()),
        }));
        assert_eq!(layout.items, vec![server("b"), server("a")]);

        // Also via fit when all servers of a group vanish.
        let mut layout = Layout {
            items: vec![group("g1", "없음", false, &["gone"]), server("b")],
        };
        layout.fit(&ids(&["b"]));
        assert_eq!(layout.items, vec![server("b")]);
    }

    #[test]
    fn a_group_never_lies_in_a_group() {
        let mut layout = Layout {
            items: vec![
                group("g1", "첫째", true, &["a"]),
                group("g2", "둘째", true, &["b", "c"]),
                server("d"),
            ],
        };
        // Moving g1 Into g2 lands behind g2.
        assert!(layout.apply(&LayoutChange::move_into("g1", "g2")));
        assert_eq!(
            layout.items,
            vec![
                group("g2", "둘째", true, &["b", "c"]),
                group("g1", "첫째", true, &["a"]),
                server("d"),
            ]
        );

        // Moving g1 Before a server inside g2 lands before g2.
        assert!(layout.apply(&LayoutChange::Move {
            id: "g1".to_string(),
            to: Spot::Before("c".to_string()),
        }));
        assert_eq!(
            layout.items,
            vec![
                group("g1", "첫째", true, &["a"]),
                group("g2", "둘째", true, &["b", "c"]),
                server("d"),
            ]
        );

        // Moving g1 Into a server inside g2 lands behind g2.
        assert!(layout.apply(&LayoutChange::move_into("g1", "b")));
        assert_eq!(
            layout.items,
            vec![
                group("g2", "둘째", true, &["b", "c"]),
                group("g1", "첫째", true, &["a"]),
                server("d"),
            ]
        );

        // Moving g2 Into a loose server lands behind that server.
        assert!(layout.apply(&LayoutChange::move_into("g2", "d")));
        assert_eq!(
            layout.items,
            vec![
                group("g1", "첫째", true, &["a"]),
                server("d"),
                group("g2", "둘째", true, &["b", "c"]),
            ]
        );
    }

    #[test]
    fn a_move_beside_what_is_gone_changes_nothing() {
        let before = Layout {
            items: vec![server("a"), group("g1", "폴더", true, &["b", "c"])],
        };
        let mut layout = before.clone();
        for change in [
            LayoutChange::Move {
                id: "a".to_string(),
                to: Spot::Before("gone".to_string()),
            },
            LayoutChange::Move {
                id: "a".to_string(),
                to: Spot::After("gone".to_string()),
            },
            LayoutChange::move_into("a", "gone"),
            LayoutChange::Move {
                id: "gone".to_string(),
                to: Spot::First,
            },
            LayoutChange::Move {
                id: "a".to_string(),
                to: Spot::Before("a".to_string()),
            },
            LayoutChange::Move {
                id: "a".to_string(),
                to: Spot::After("a".to_string()),
            },
            LayoutChange::move_into("a", "a"),
            LayoutChange::move_into("g1", "g1"),
            LayoutChange::Move {
                id: "g1".to_string(),
                to: Spot::Before("b".to_string()),
            },
            LayoutChange::move_into("g1", "c"),
            // Already in that spot.
            LayoutChange::Move {
                id: "a".to_string(),
                to: Spot::First,
            },
            LayoutChange::Move {
                id: "a".to_string(),
                to: Spot::Before("g1".to_string()),
            },
            LayoutChange::move_into("c", "g1"),
            LayoutChange::move_into("c", "b"),
        ] {
            assert!(!layout.apply(&change), "{change:?}");
            assert_eq!(layout, before, "{change:?}");
        }
    }

    #[test]
    fn ungroup_leaves_the_servers_where_the_group_was() {
        let mut layout = Layout {
            items: vec![
                server("a"),
                group("g1", "묶음", false, &["b", "c"]),
                server("d"),
            ],
        };
        assert!(layout.apply(&LayoutChange::Ungroup {
            group: "g1".to_string(),
        }));
        assert_eq!(
            layout.items,
            vec![server("a"), server("b"), server("c"), server("d")]
        );
    }

    #[test]
    fn new_group_from_a_folder_lands_behind_the_old_one() {
        let mut layout = Layout {
            items: vec![group("g1", "옛 폴더", true, &["a", "b"]), server("c")],
        };
        assert!(layout.apply(&LayoutChange::new_group("a")));
        assert_eq!(layout.items.len(), 3);
        assert_eq!(layout.items[0], group("g1", "옛 폴더", true, &["b"]));
        let Item::Group(made) = &layout.items[1] else {
            panic!("{:?}", layout.items);
        };
        assert!(made.id.starts_with("group-"));
        assert_eq!(made.name, "새 폴더");
        assert!(made.open);
        assert_eq!(made.servers, ids(&["a"]));
        assert_eq!(layout.items[2], server("c"));

        // NewGroup on a sole member drops the now-empty old group.
        let mut solo = Layout {
            items: vec![group("g1", "혼자", false, &["a"]), server("b")],
        };
        assert!(solo.apply(&LayoutChange::new_group("a")));
        assert_eq!(solo.items.len(), 2);
        let Item::Group(made) = &solo.items[0] else {
            panic!("{:?}", solo.items);
        };
        assert_ne!(made.id, "g1");
        assert_eq!(made.name, "새 폴더");
        assert!(made.open);
        assert_eq!(made.servers, ids(&["a"]));
    }

    #[test]
    fn a_group_id_that_is_already_used_is_refused() {
        let before = Layout {
            items: vec![group("g1", "폴더", true, &["a"]), server("b"), server("c")],
        };
        let mut layout = before.clone();
        for bad_id in ["", "   ", "g1", "a", "b", "c", "g\n1"] {
            assert!(
                !layout.apply(&LayoutChange::NewGroup {
                    server: "b".to_string(),
                    id: bad_id.to_string(),
                }),
                "NewGroup with {bad_id:?}"
            );
            assert_eq!(layout, before);

            assert!(
                !layout.apply(&LayoutChange::Move {
                    id: "b".to_string(),
                    to: Spot::Into {
                        target: "c".to_string(),
                        group_id: bad_id.to_string(),
                    },
                }),
                "Move Into with {bad_id:?}"
            );
            assert_eq!(layout, before);
        }
        // Also when moving the sole member of g1 onto c with g1's own id.
        assert!(!layout.apply(&LayoutChange::Move {
            id: "a".to_string(),
            to: Spot::Into {
                target: "c".to_string(),
                group_id: "g1".to_string(),
            },
        }));
        assert_eq!(layout, before);

        // Moving into an existing group ignores `group_id` even if it matches an existing id.
        assert!(layout.apply(&LayoutChange::Move {
            id: "b".to_string(),
            to: Spot::Into {
                target: "g1".to_string(),
                group_id: "g1".to_string(),
            },
        }));
        assert_eq!(
            layout.items,
            vec![group("g1", "폴더", true, &["a", "b"]), server("c")]
        );
    }

    #[test]
    fn a_group_name_is_trimmed_and_checked() {
        let (_tmp, paths) = sandbox();
        let store = LayoutStore::open(&paths);
        let listed = ids(&["a"]);
        let made = store
            .change(&listed, &LayoutChange::new_group("a"))
            .unwrap();
        let Item::Group(g) = &made.items[0] else {
            panic!("{made:?}");
        };
        let gid = g.id.clone();

        for bad in [
            "",
            "   ",
            &"가".repeat(65),
            "한 줄\n두 줄",
            "한 줄\u{2028}두 줄",
            "한 줄\u{2029}두 줄",
            "탭\t이름",
        ] {
            let err = store.change(
                &listed,
                &LayoutChange::Rename {
                    group: gid.clone(),
                    name: bad.to_string(),
                },
            );
            assert!(
                matches!(err, Err(Error::BadValue { .. })),
                "{bad:?}: {err:?}"
            );
        }

        let renamed = store
            .change(
                &listed,
                &LayoutChange::Rename {
                    group: gid.clone(),
                    name: "\t  생존 서버  \r\n".to_string(),
                },
            )
            .unwrap();
        let Item::Group(g) = &renamed.items[0] else {
            panic!("{renamed:?}");
        };
        assert_eq!(g.name, "생존 서버");

        // Closing and reopening a group persists and skips no-op toggles.
        let closed = store
            .change(
                &listed,
                &LayoutChange::Open {
                    group: gid.clone(),
                    open: false,
                },
            )
            .unwrap();
        let Item::Group(g) = &closed.items[0] else {
            panic!("{closed:?}");
        };
        assert!(!g.open);
    }

    #[test]
    fn folders_with_one_id_are_told_apart_when_the_file_is_read() {
        let (_tmp, paths) = sandbox();
        let file = paths.state.join(LAYOUT_FILE);
        std::fs::create_dir_all(&paths.state).unwrap();
        // Two folders of one id, and one with the id of a server.
        let written = Layout {
            items: vec![
                group("g", "첫째", true, &["a"]),
                group("g", "둘째", true, &["b"]),
                group("c", "셋째", true, &["d"]),
                server("c"),
            ],
        };
        write_json(&file, &written).unwrap();
        let before = std::fs::read(&file).unwrap();

        let store = LayoutStore::open(&paths);
        let listed = ids(&["a", "b", "c", "d"]);
        let read = store.get(&listed);
        assert_eq!(read.servers(), ["a", "b", "d", "c"]);
        let folders: Vec<&str> = read
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Group(group) => Some(group.id.as_str()),
                Item::Server(_) => None,
            })
            .collect();
        assert_eq!(folders.len(), 3);
        assert_eq!(folders[0], "g");
        assert_ne!(folders[1], "g");
        assert!(!listed.contains(&folders[2].to_string()), "{folders:?}");
        assert_eq!(store.get(&listed), read, "the same at every read");
        assert_eq!(std::fs::read(&file).unwrap(), before);

        let renamed = store
            .change(
                &listed,
                &LayoutChange::Rename {
                    group: folders[1].to_string(),
                    name: "새 이름".to_string(),
                },
            )
            .unwrap();
        let names: Vec<&str> = renamed
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Group(group) => Some(group.name.as_str()),
                Item::Server(_) => None,
            })
            .collect();
        assert_eq!(names, ["첫째", "새 이름", "셋째"]);
        assert_eq!(LayoutStore::open(&paths).get(&listed), renamed);
    }

    #[test]
    fn an_unreadable_file_gives_the_order_of_the_list() {
        for raw in ["{", r#"{"items":[{"unknown":1},{"server":"b"}]}"#] {
            let (_tmp, paths) = sandbox();
            std::fs::create_dir_all(&paths.state).unwrap();
            let file = paths.state.join("layout.json");
            std::fs::write(&file, raw).unwrap();

            let store = LayoutStore::open(&paths);
            let listed = ids(&["a", "b"]);
            assert_eq!(store.get(&listed).items, vec![server("a"), server("b")]);
            // The file is untouched until the user changes something.
            assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);

            let changed = store
                .change(
                    &listed,
                    &LayoutChange::Move {
                        id: "b".to_string(),
                        to: Spot::First,
                    },
                )
                .unwrap();
            assert_eq!(changed.items, vec![server("b"), server("a")]);
            // Now the file holds the new layout and can be read back.
            let reopened = LayoutStore::open(&paths);
            assert_eq!(reopened.get(&listed).items, vec![server("b"), server("a")]);
        }
    }

    #[test]
    fn the_list_of_servers_is_never_written() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        store.add(&tmp.path().join("a"), &config("a")).unwrap();
        store.add(&tmp.path().join("b"), &config("b")).unwrap();
        let list_file = paths.state.join("servers.json");
        let before = std::fs::read(&list_file).unwrap();

        let layout = LayoutStore::open(&paths);
        let listed = store.ids();
        layout
            .change(
                &listed,
                &LayoutChange::Move {
                    id: "b".to_string(),
                    to: Spot::First,
                },
            )
            .unwrap();
        assert_eq!(std::fs::read(&list_file).unwrap(), before);
    }

    #[test]
    fn a_failed_save_keeps_the_previous_layout() {
        let (_tmp, paths) = sandbox();
        let store = LayoutStore::open(&paths);
        let listed = ids(&["a", "b"]);
        store
            .change(
                &listed,
                &LayoutChange::Move {
                    id: "b".to_string(),
                    to: Spot::First,
                },
            )
            .unwrap();

        let file = paths.state.join("layout.json");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();

        let failed = store.change(
            &listed,
            &LayoutChange::Move {
                id: "a".to_string(),
                to: Spot::First,
            },
        );
        assert!(failed.is_err());
        assert_eq!(store.get(&listed).items, vec![server("b"), server("a")]);
    }
}

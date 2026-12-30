//! The order of the servers and their folders, kept in `state\core\layout.json` apart
//! from the list of them. A change shows at once and is written after those before it. One
//! that could not be written goes back, and none that came after it.
//!
//! A server has its place from the moment it is seen first, and keeps it while its owner
//! hides it or its manager is away, until [`Order::forgot`]. All that are shown have one.

use std::collections::{HashMap, HashSet, VecDeque};

use mcsm_core::{
    Result,
    layout::{Layout, LayoutChange, LayoutStore},
};

use crate::shown::Id;

/// Above so many places those of servers that are nowhere go at the next start: a manager can
/// list ever new ones.
const MANY: usize = 10_000;

/// The servers that lose their places so that no more than `most` are left. Only of those
/// that are not `held`, from the end, and first of the manager that has the most of them.
fn over(kept: &Layout, most: usize, held: impl Fn(&str) -> bool) -> HashSet<String> {
    let all = kept.servers();
    let mut left = all.len().saturating_sub(most);
    let mut free: HashMap<&str, Vec<&str>> = HashMap::new();
    if left > 0 {
        for key in all.into_iter().filter(|key| !held(key)) {
            let host = key.split_once('-').map_or("", |(host, _)| host);
            free.entry(host).or_default().push(key);
        }
    }
    let mut over = HashSet::new();
    while left > 0 {
        let most = free
            .iter_mut()
            .max_by_key(|(host, keys)| (keys.len(), **host));
        let Some(key) = most.and_then(|(_, keys)| keys.pop()) else {
            break;
        };
        over.insert(key.to_string());
        left -= 1;
    }
    over
}

/// Clears the places above [`MANY`], once at the start: those of servers that no manager
/// names. Waits for the disk.
pub(crate) fn clear(store: &LayoutStore, named: &HashSet<Id>, is_out: impl Fn(&Id) -> bool) {
    clear_above(MANY, store, named, is_out);
}

/// Of each manager one place stays of a server that is not out, or it would be taken for one
/// of which the friend has deleted all.
fn clear_above(
    most: usize,
    store: &LayoutStore,
    named: &HashSet<Id>,
    is_out: impl Fn(&Id) -> bool,
) {
    let kept = store.all();
    let mut held: HashSet<String> = named.iter().map(Id::key).collect();
    let mut hosts = HashSet::new();
    for id in kept.servers().into_iter().filter_map(Id::from_key) {
        if !is_out(&id) && hosts.insert(id.host) {
            held.insert(id.key());
        }
    }
    let over = over(&kept, most, |key| held.contains(key));
    if over.is_empty() {
        return;
    }
    tracing::warn!(most, "places of servers that are not there go");
    if let Err(error) = store.forget(|key| over.contains(key)) {
        tracing::warn!(kind = error.kind(), "places of servers are not forgotten");
    }
}

/// What is to be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Servers that were seen for the first time, by their keys.
    Came(Vec<String>),
    Change(LayoutChange),
}

impl Step {
    pub(crate) fn write(&self, store: &LayoutStore) -> Result<Layout> {
        match self {
            Step::Came(new) => Ok(store.add(new)),
            Step::Change(change) => {
                let all = store.all();
                let all: Vec<String> = all.servers().into_iter().map(str::to_string).collect();
                store.change(&all, change)
            }
        }
    }
}

pub(crate) struct Order {
    /// As it was written last.
    kept: Layout,
    /// What is not written yet, the oldest first.
    pending: VecDeque<Step>,
}

impl Order {
    pub(crate) fn of(store: &LayoutStore) -> Order {
        let mut kept = store.all();
        // Nothing twice, as it is in all that is written.
        kept.add(&[]);
        Order {
            kept,
            pending: VecDeque::new(),
        }
    }

    /// Takes in the servers that are listed now. Those without a place get the last ones,
    /// in this order. `false` if all have one.
    pub(crate) fn came(&mut self, listed: Vec<String>) -> bool {
        let new: Vec<String> = {
            let mut placed: HashSet<&str> = self.kept.servers().into_iter().collect();
            for step in &self.pending {
                if let Step::Came(new) = step {
                    placed.extend(new.iter().map(String::as_str));
                }
            }
            let new = listed.iter().filter(|id| !placed.contains(id.as_str()));
            new.cloned().collect()
        };
        let any = !new.is_empty();
        if any {
            self.pending.push_back(Step::Came(new));
        }
        any
    }

    /// As it is with all that was asked for.
    pub(crate) fn now(&self) -> Layout {
        let mut now = self.kept.clone();
        for step in &self.pending {
            match step {
                Step::Came(new) => now.add(new),
                Step::Change(change) => {
                    now.apply(change);
                }
            }
        }
        now
    }

    pub(crate) fn ask(&mut self, change: LayoutChange) {
        self.pending.push_back(Step::Change(change));
    }

    /// The oldest that is not written.
    pub(crate) fn next(&self) -> Option<Step> {
        self.pending.front().cloned()
    }

    /// The oldest was written, or could not be.
    pub(crate) fn wrote(&mut self, kept: Option<Layout>) {
        self.pending.pop_front();
        if let Some(kept) = kept {
            self.kept = kept;
        }
    }

    pub(crate) fn forgot(&mut self, kept: Layout) {
        self.kept = kept;
    }
}

#[cfg(test)]
mod tests {
    use mcsm_core::layout::{Item, Spot};

    use super::*;
    use crate::paths::Paths;

    fn ids(all: &[&str]) -> Vec<String> {
        all.iter().map(|id| id.to_string()).collect()
    }

    fn write_all(order: &mut Order, store: &LayoutStore) {
        while let Some(step) = order.next() {
            order.wrote(step.write(store).ok());
        }
    }

    /// Its owner hides it before the change is written, and the friend changes more.
    #[test]
    fn a_server_that_is_hidden_before_it_is_written_keeps_its_new_place() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let store = LayoutStore::open(&paths.core());
        let mut order = Order::of(&store);
        assert!(order.came(ids(&["lab", "oak", "elm"])));
        order.ask(LayoutChange::new_group("lab"));
        // From here on it is hidden.
        assert!(!order.came(ids(&["oak", "elm"])));
        let to = Spot::Before("oak".into());
        order.ask(LayoutChange::Move {
            id: "elm".into(),
            to,
        });
        let shown = order.now();
        write_all(&mut order, &store);
        assert_eq!(order.now(), shown);
        let kept = LayoutStore::open(&paths.core()).all();
        assert_eq!(kept, shown);
        assert_eq!(kept.servers(), ["lab", "elm", "oak"]);
        assert!(matches!(&kept.items[0], Item::Group(group) if group.servers == ["lab"]));
    }

    /// Also while nothing of it is written yet.
    #[test]
    fn servers_that_come_one_after_the_other_stay_in_that_order() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let store = LayoutStore::open(&paths.core());
        let mut order = Order::of(&store);
        assert!(order.came(ids(&["a", "b"])));
        let to = Spot::First;
        order.ask(LayoutChange::Move { id: "b".into(), to });
        assert!(order.came(ids(&["a", "b", "z"])));
        assert!(order.came(ids(&["a", "m", "n", "b", "z"])));
        // What came together is written together.
        assert_eq!(order.pending.back(), Some(&Step::Came(ids(&["m", "n"]))));
        assert!(!order.came(ids(&["a", "m", "n", "b", "z"])));
        let shown = order.now();
        assert_eq!(shown.servers(), ["b", "a", "z", "m", "n"]);
        write_all(&mut order, &store);
        assert_eq!(LayoutStore::open(&paths.core()).all(), shown);
    }

    #[test]
    fn places_of_servers_that_are_nowhere_go_first_where_there_are_most() {
        let keys = ["a-1", "b-1", "a-2", "b-2", "a-3", "a-4", "b-3", "a-5"];
        let mut kept = Layout::default();
        kept.add(&ids(&keys));
        let gone = |most: usize, held: &[&str]| {
            let over = over(&kept, most, |key| held.contains(&key));
            let mut over: Vec<String> = over.into_iter().collect();
            over.sort();
            over
        };
        assert!(gone(8, &[]).is_empty());
        assert_eq!(gone(6, &[]), ["a-4", "a-5"]);
        assert_eq!(gone(4, &[]), ["a-3", "a-4", "a-5", "b-3"]);
        // What is held stays, also if there are too many then.
        assert_eq!(gone(6, &["a-5", "a-4", "a-3"]), ["b-2", "b-3"]);
        assert_eq!(gone(1, &["a-1", "a-5", "b-1", "b-2"]).len(), 4);
    }

    /// A manager stays for a server that its owner hides, see `Work`. One that is out does
    /// not count for that.
    #[test]
    fn of_each_manager_a_place_stays_that_is_not_out() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let store = LayoutStore::open(&paths.core());
        let id = |host: u8, server: &str| Id {
            host: [host; 32],
            server: server.into(),
        };
        let listed: Vec<Id> = (0..5).map(|n| id(1, &format!("s{n}"))).collect();
        let (out, kept, over) = (id(2, "out"), id(2, "kept"), id(2, "over"));
        let all = [&listed[..], &[out.clone(), kept.clone(), over]].concat();
        store.add(&all.iter().map(Id::key).collect::<Vec<_>>());
        clear_above(3, &store, &listed.iter().cloned().collect(), |id| {
            *id == out
        });
        let left = LayoutStore::open(&paths.core()).all();
        let stay = [&listed[..], &[kept]].concat();
        assert_eq!(left.servers(), stay.iter().map(Id::key).collect::<Vec<_>>());
    }

    /// Servers of a manager that is away for now, say.
    #[test]
    fn a_change_leaves_all_that_is_not_shown_its_place() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let store = LayoutStore::open(&paths.core());
        let many: Vec<String> = (0..700).map(|number| format!("s{number}")).collect();
        store.add(&many);
        let mut order = Order::of(&store);
        order.came(ids(&["s0", "s1"]));
        let to = Spot::After("s1".into());
        order.ask(LayoutChange::Move {
            id: "s0".into(),
            to,
        });
        write_all(&mut order, &store);
        let mut moved = many;
        moved.swap(0, 1);
        assert_eq!(LayoutStore::open(&paths.core()).all().servers(), moved);
    }
}

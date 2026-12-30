//! The order of the servers and their folders, kept in `state\core\layout.json` apart
//! from the list of them. A change shows at once and is written after those before it. One
//! that could not be written goes back, and none that came after it.
//!
//! A server has its place from the moment it is seen first, and keeps it while its owner
//! hides it or its manager is away, until [`Order::forgot`].

use std::collections::{HashSet, VecDeque};

use mcsm_core::{
    Result,
    layout::{Layout, LayoutChange, LayoutStore, MAX_PLACES},
};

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
    /// in this order. `false` if all have one. A manager can list what it likes: no more
    /// get one than are read again.
    pub(crate) fn came(&mut self, listed: Vec<String>) -> bool {
        let new: Vec<String> = {
            let mut placed: HashSet<&str> = self.kept.servers().into_iter().collect();
            for step in &self.pending {
                if let Step::Came(new) = step {
                    placed.extend(new.iter().map(String::as_str));
                }
            }
            let new = listed.iter().filter(|id| !placed.contains(id.as_str()));
            new.take(MAX_PLACES.saturating_sub(placed.len()))
                .cloned()
                .collect()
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
    fn no_more_servers_get_a_place_than_are_read_again() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let store = LayoutStore::open(&paths.core());
        let mut order = Order::of(&store);
        let many: Vec<String> = (0..MAX_PLACES + 5).map(|one| format!("s{one}")).collect();
        assert!(order.came(many.clone()));
        assert!(!order.came(many.clone()));
        write_all(&mut order, &store);
        assert!(!order.came(many.clone()));
        // As it is written: what is read again is cut.
        assert_eq!(store.all().servers(), many[..MAX_PLACES]);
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

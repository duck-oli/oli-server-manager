//! The order of the servers and their folders, kept in `state\core\layout.json` apart
//! from the list of them. A change shows at once and is written after those before it. One
//! that could not be written goes back, and none that came after it.

use std::collections::{HashSet, VecDeque};

use mcsm_core::layout::{Layout, LayoutChange, LayoutStore};

/// The most servers that have a place without being shown.
const UNSEEN: usize = 500;

pub(crate) struct Order {
    /// As it was written last.
    kept: Layout,
    /// What is not written yet, the oldest first, each with the servers that had a place
    /// when it was asked for.
    pending: VecDeque<(LayoutChange, Vec<String>)>,
}

impl Order {
    pub(crate) fn of(store: &LayoutStore) -> Order {
        Order {
            kept: store.all(),
            pending: VecDeque::new(),
        }
    }

    /// Which servers have a place: those that are shown, and those `known` without being
    /// so now. A server is hidden by its owner for a time, and has its place again after.
    pub(crate) fn listed(&self, shown: Vec<String>, known: impl Fn(&str) -> bool) -> Vec<String> {
        let seen: HashSet<&str> = shown.iter().map(String::as_str).collect();
        let kept = self.kept.servers().into_iter();
        let unseen = kept.filter(|id| !seen.contains(id) && known(id));
        let mut all: Vec<String> = unseen.take(UNSEEN).map(str::to_string).collect();
        all.extend(shown);
        all
    }

    /// As it is with all that was asked for.
    pub(crate) fn now(&self, listed: &[String]) -> Layout {
        let mut now = self.kept.clone();
        // Nothing is added before it is changed: a new server has the place it has in the
        // list until then.
        if !self.pending.is_empty() {
            now.fit(listed);
        }
        for (change, _) in &self.pending {
            now.apply(change);
        }
        now
    }

    pub(crate) fn ask(&mut self, change: LayoutChange, listed: Vec<String>) {
        self.pending.push_back((change, listed));
    }

    /// The oldest change, and the servers it is written with: those of the time it was
    /// asked for, of which one can be hidden by now and still has its place, and those
    /// that are `listed` since.
    pub(crate) fn next(&self, listed: Vec<String>) -> Option<(LayoutChange, Vec<String>)> {
        let (change, before) = self.pending.front()?;
        let mut all = before.clone();
        all.extend(listed.into_iter().filter(|id| !before.contains(id)));
        Some((change.clone(), all))
    }

    /// The oldest change was written, or could not be.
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

    /// Its owner hides it before the change is written, and the friend changes more.
    #[test]
    fn a_server_that_is_hidden_before_it_is_written_keeps_its_new_place() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let store = LayoutStore::open(&paths.core());
        let mut order = Order::of(&store);
        let ids = |all: &[&str]| all.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let listed = order.listed(ids(&["lab", "oak", "elm"]), |_| true);
        order.ask(LayoutChange::new_group("lab"), listed);
        // From here on it is hidden.
        let listed = order.listed(ids(&["oak", "elm"]), |_| true);
        let to = Spot::Before("oak".into());
        let id = "elm".into();
        order.ask(LayoutChange::Move { id, to }, listed);
        for _ in 0..2 {
            let listed = order.listed(ids(&["oak", "elm"]), |_| true);
            let (change, listed) = order.next(listed).unwrap();
            order.wrote(Some(store.change(&listed, &change).unwrap()));
        }
        assert!(order.next(Vec::new()).is_none());
        let kept = LayoutStore::open(&paths.core()).all();
        assert_eq!(kept.servers(), ["lab", "elm", "oak"]);
        assert!(matches!(&kept.items[0], Item::Group(group) if group.servers == ["lab"]));
    }
}

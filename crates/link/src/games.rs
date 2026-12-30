//! Who has a game open through the host, and whether more may come: in one place, so
//! that who ends the app sees at that moment whom it cuts off, and nobody comes after.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The number of a friend's end.
type Id = [u8; 32];

#[derive(Default)]
pub struct Games(Mutex<Now>);

#[derive(Default)]
struct Now {
    shut: bool,
    /// How many connections to its game each friend has of a server.
    open: HashMap<(String, Id), usize>,
}

impl Games {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a new connection to a game is let in from now on. Those that are open
    /// go on.
    pub fn let_in(&self, may: bool) {
        self.now().shut = !may;
    }

    /// The friends who have a connection to the game of the server open. One of them
    /// may only ask how the server is, and need not play.
    pub fn of(&self, server: &str) -> HashSet<Id> {
        let now = self.now();
        let of = now.open.keys().filter(|(on, _)| on == server);
        of.map(|(_, friend)| *friend).collect()
    }

    /// The friends who have a connection to a game of any server open.
    pub fn friends(&self) -> HashSet<Id> {
        self.now().open.keys().map(|(_, friend)| *friend).collect()
    }

    /// `None` if no more are let in.
    pub(crate) fn begin(self: &Arc<Self>, server: &str, friend: Id) -> Option<Game> {
        let mut now = self.now();
        if now.shut {
            return None;
        }
        let of = (server.to_string(), friend);
        *now.open.entry(of.clone()).or_default() += 1;
        Some(Game {
            games: self.clone(),
            of,
        })
    }
}

/// One such connection, which is open as long as this lives.
pub(crate) struct Game {
    games: Arc<Games>,
    of: (String, Id),
}

impl Drop for Game {
    fn drop(&mut self) {
        let mut now = self.games.now();
        if let Some(count) = now.open.get_mut(&self.of) {
            *count -= 1;
            if *count == 0 {
                now.open.remove(&self.of);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_friend_is_one_on_each_server_until_the_last_connection_is_gone() {
        let games = Arc::new(Games::default());
        let first = games.begin("a", [1; 32]).unwrap();
        let second = games.begin("a", [1; 32]).unwrap();
        let other = games.begin("b", [1; 32]).unwrap();
        assert_eq!((games.of("a").len(), games.of("b").len()), (1, 1));
        assert_eq!(games.friends().len(), 1);
        drop(first);
        assert_eq!(games.of("a").len(), 1);
        drop((second, other));
        assert!(games.of("a").is_empty() && games.of("b").is_empty());
    }

    #[test]
    fn nobody_comes_while_it_is_shut_and_who_is_in_stays() {
        let games = Arc::new(Games::default());
        let _in = games.begin("a", [1; 32]).unwrap();
        games.let_in(false);
        assert!(games.begin("a", [2; 32]).is_none());
        assert_eq!(games.of("a").len(), 1);
        games.let_in(true);
        assert!(games.begin("a", [2; 32]).is_some());
    }
}

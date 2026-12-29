//! The friends of the demo, which no connection leads to: how many are on is what
//! a test says.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use mcsm_core::{Error, friends::Asked};
use mcsm_link::{Invite, Secret};
use tokio::sync::watch;

use super::DemoBackend;

#[derive(Default)]
pub(super) struct DemoLink {
    pub(super) count: watch::Sender<usize>,
    kept: Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    /// How often the link was made anew.
    renewed: u8,
    asked: HashMap<String, Vec<Asked>>,
    trouble: Option<Error>,
}

impl DemoLink {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn link(&self) -> String {
        let invite = Invite {
            host: [1; 32],
            secret: Secret::new([self.kept().renewed; 32]),
        };
        invite.link()
    }

    pub(super) fn renew(&self) -> String {
        self.kept().renewed += 1;
        self.link()
    }

    pub(super) fn asked(&self, id: &str) -> Vec<Asked> {
        self.kept().asked.get(id).cloned().unwrap_or_default()
    }

    pub(super) fn forget(&self, id: &str, name: &str) {
        if let Some(asked) = self.kept().asked.get_mut(id) {
            asked.retain(|one| one.name != name);
        }
    }

    pub(super) fn trouble(&self) -> Option<Error> {
        self.kept().trouble.take()
    }
}

impl DemoBackend {
    /// So many friends are on now.
    pub fn set_friends(&self, friends: usize) {
        self.friends.count.send_replace(friends);
    }

    /// Who came to the server and is not on its whitelist.
    pub fn set_asked(&self, id: &str, asked: Vec<Asked>) {
        self.friends.kept().asked.insert(id.to_string(), asked);
    }

    /// The link that was made cannot be read.
    pub fn set_link_trouble(&self, error: Error) {
        self.friends.kept().trouble = Some(error);
    }
}

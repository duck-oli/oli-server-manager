//! The states of the draft, for `--demo` and tests: no disk, no network and no
//! server.

use async_trait::async_trait;
use mcsm_link::{Invite, Kind, ServerCard, State, Who};
use tokio::sync::watch;

use crate::{
    Result,
    backend::{Added, Backend, Manager, Reach, Server},
};

/// The demo of a variant of `--demo`. All but those named show the two servers of
/// the draft, there.
pub struct Demo {
    shown: watch::Sender<Vec<Manager>>,
    set_aside: bool,
}

impl Demo {
    pub fn new(variant: &str) -> Demo {
        let set_aside = variant == "set-aside";
        let managers = match variant {
            "empty" | "set-aside" => Vec::new(),
            _ => vec![manager(match variant {
                "relayed" => Reach::There { relayed: true },
                "connecting" => Reach::Connecting,
                "away" => Reach::Away,
                "refused" => Reach::Refused,
                "outdated" => Reach::Outdated(Who::Launcher),
                _ => Reach::There { relayed: false },
            })],
        };
        Demo {
            shown: watch::Sender::new(managers),
            set_aside,
        }
    }
}

/// The servers of the draft, of which something is said now only while there.
fn manager(reach: Reach) -> Manager {
    let server = |id: &str, name: &str, kind, color, state, online| {
        let card = ServerCard {
            id: id.into(),
            name: name.into(),
            kind,
            game: "26.4.1".into(),
            loader: None,
            state,
            online,
            address: None,
            ports: Vec::new(),
            list: 1,
        };
        Server {
            id: card.id.clone(),
            name: card.name.clone(),
            kind,
            game: card.game.clone(),
            color: Some(color),
            card: matches!(reach, Reach::There { .. }).then_some(card),
            let_in: None,
            max: 20,
        }
    };
    Manager {
        host: [1; 32],
        reach,
        unsaved: false,
        servers: vec![
            server("lab", "모드 실험실", Kind::Fabric, 1, State::On, 3),
            server("oak", "참나무 마을", Kind::Paper, 0, State::Off, 0),
        ],
    }
}

#[async_trait]
impl Backend for Demo {
    fn managers(&self) -> watch::Receiver<Vec<Manager>> {
        self.shown.subscribe()
    }

    fn list_set_aside(&self) -> bool {
        self.set_aside
    }

    async fn add(&self, invite: Invite) -> Result<Added> {
        self.shown.send_modify(
            |list| match list.iter_mut().find(|one| one.host == invite.host) {
                Some(one) => one.reach = Reach::Connecting,
                None => list.push(Manager {
                    host: invite.host,
                    reach: Reach::Connecting,
                    servers: Vec::new(),
                    unsaved: false,
                }),
            },
        );
        Ok(Added::New)
    }

    async fn again(&self, _: [u8; 32]) {}

    fn tell_me(&self, _: Option<crate::account::Player>) {}

    async fn remove(&self, host: [u8; 32]) -> Result<()> {
        self.shown
            .send_modify(|list| list.retain(|one| one.host != host));
        Ok(())
    }

    async fn close(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::servers::tests::invite;

    fn shown(demo: &Demo) -> Vec<Manager> {
        demo.managers().borrow().clone()
    }

    fn names(demo: &Demo) -> Vec<String> {
        let all = shown(demo).into_iter().flat_map(|one| one.servers);
        all.map(|server| server.name).collect()
    }

    #[test]
    fn the_demo_has_the_two_servers_of_the_draft() {
        let demo = Demo::new("");
        assert_eq!(names(&demo), ["모드 실험실", "참나무 마을"]);
        let servers = &shown(&demo)[0].servers;
        let state = |at: usize| servers[at].card.as_ref().unwrap().state;
        assert_eq!((state(0), state(1)), (State::On, State::Off));
        assert!(!demo.list_set_aside());
    }

    #[test]
    fn each_state_of_the_draft_has_its_variant() {
        for (variant, reach) in [
            ("", Reach::There { relayed: false }),
            ("relayed", Reach::There { relayed: true }),
            ("connecting", Reach::Connecting),
            ("away", Reach::Away),
            ("refused", Reach::Refused),
            ("outdated", Reach::Outdated(Who::Launcher)),
        ] {
            let demo = Demo::new(variant);
            assert_eq!(shown(&demo)[0].reach, reach, "{variant}");
            // What was told is there while it is not, without what is said of it now.
            assert_eq!(names(&demo).len(), 2, "{variant}");
            let live = shown(&demo)[0].servers.iter().all(|one| one.card.is_some());
            assert_eq!(live, matches!(reach, Reach::There { .. }), "{variant}");
        }
        assert!(shown(&Demo::new("empty")).is_empty());
        let aside = Demo::new("set-aside");
        assert!(aside.list_set_aside() && shown(&aside).is_empty());
    }

    #[tokio::test]
    async fn a_link_and_taking_a_manager_out_work_as_with_the_real_one() {
        let demo = Demo::new("empty");
        demo.add(invite(1, 2)).await.unwrap();
        demo.add(invite(1, 3)).await.unwrap();
        assert_eq!(shown(&demo).len(), 1);
        assert_eq!(shown(&demo)[0].reach, Reach::Connecting);
        demo.remove([1; 32]).await.unwrap();
        assert!(shown(&demo).is_empty());
        demo.close().await;
    }
}

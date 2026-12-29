//! The launcher of friends, as the model has it: whether anything of it is
//! shown, and who came to the chosen server and is not on its whitelist. Names
//! of them go to no log.

use std::time::Duration;

use gpui_kit::Context;
use mcsm_core::friends::Asked;

use super::{Act, AppModel, Line};
use crate::{messages::explain, messages::kind_of};

/// Whether the launcher is out. Until the user releases it, the app shows
/// nothing of it: no "런처" in the menu, and none of those who came to a server
/// and are not on its whitelist. This is the one switch for all of it; `--demo`
/// shows it all.
pub(crate) const RELEASED: bool = false;

/// How often the list of those who came is read, which a friend can get onto at
/// any time.
const EVERY: Duration = Duration::from_secs(5);

/// What `--demo` has the page of the launcher do once, for a picture of it
/// without a clipboard being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FriendsDemo {
    /// The notice of a copied link.
    Copied,
}

#[derive(Default)]
pub(super) struct FriendsState {
    demo: Option<FriendsDemo>,
    /// Who came to the server `of`.
    asked: Vec<Asked>,
    of: Option<String>,
    /// The number of the latest reading: an answer to an earlier one is dropped.
    number: u64,
}

impl AppModel {
    pub fn set_friends_demo(&mut self, demo: FriendsDemo) {
        self.friends.demo = Some(demo);
    }

    pub(crate) fn take_friends_demo(&mut self) -> Option<FriendsDemo> {
        self.friends.demo.take()
    }

    pub(crate) fn launcher_shown(&self) -> bool {
        self.backend.launcher_shown()
    }

    /// Those who came to the chosen server and are not on its whitelist, the
    /// latest first. None while the launcher is not out.
    pub(crate) fn asked(&self) -> &[Asked] {
        match self.friends.of == self.selected {
            true => &self.friends.asked,
            false => &[],
        }
    }

    /// Reads who came to the chosen server.
    pub(crate) fn refresh_asked(&mut self, cx: &mut Context<Self>) {
        if !self.launcher_shown() {
            return;
        }
        let Some(server) = self.selected.clone() else {
            return;
        };
        self.friends.number += 1;
        let number = self.friends.number;
        let asked = self.backend.asked(&server);
        cx.spawn(async move |model, cx| {
            let asked = asked.await;
            let _ = model.update(cx, |model, cx| {
                if model.friends.number != number {
                    return;
                }
                let new = Some(server);
                if model.friends.of != new || model.friends.asked != asked {
                    model.friends.of = new;
                    model.friends.asked = asked;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads that list again and again, and when a friend comes or goes.
    pub(super) fn watch_asked(&mut self, cx: &mut Context<Self>) {
        if !self.launcher_shown() {
            return;
        }
        let mut friends = self.backend.friends();
        cx.spawn(async move |model, cx| {
            loop {
                let due = cx.background_executor().timer(EVERY);
                tokio::select! {
                    changed = friends.changed() => if changed.is_err() {
                        return;
                    },
                    () = due => {}
                }
                let read = model.update(cx, |model, cx| {
                    // Nothing shows it while there is no window.
                    if model.window.is_some() {
                        model.refresh_asked(cx);
                    }
                });
                if read.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Puts one who came on the whitelist, as one who is typed in by hand: the
    /// number is looked up by the name, and what their launcher told is only
    /// held against it.
    pub(crate) fn admit(&mut self, server: &str, one: &Asked, cx: &mut Context<Self>) {
        let act = Act::Admit {
            name: one.name.clone(),
            claimed: one.claimed,
        };
        self.change_player(server, act, cx);
    }

    /// Takes one off the list of those who came.
    pub(crate) fn turn_away(&mut self, server: &str, name: &str, cx: &mut Context<Self>) {
        let gone = self.backend.forget_asked(server, name);
        let (server, name) = (server.to_string(), name.to_string());
        cx.spawn(async move |model, cx| {
            let gone = gone.await;
            let _ = model.update(cx, |model, cx| {
                match gone {
                    Ok(Some(back)) => {
                        let words = format!("{name}님을 지웠습니다");
                        model.say(server, Some(words), Line::Player(name), vec![back]);
                        model.people.changes += 1;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot take off who came");
                        model.fail("지우지 못했습니다", vec![explain(&error)], cx);
                    }
                }
                model.refresh_asked(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

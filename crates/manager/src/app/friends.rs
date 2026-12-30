//! The launcher of friends, as the model has it: whether anything of it is
//! shown, who came to the chosen server and is not on its whitelist, and what of
//! its page is on its way to the disk. Names of those who came go to no log.

use std::{collections::VecDeque, mem::discriminant, time::Duration};

use gpui_kit::{ClipboardItem, Context, Task};
use mcsm_core::friends::{Asked, Defaults};
use mcsm_link::Place;

use super::{Act, AppModel, Line, Question};
use crate::{messages::explain, messages::kind_of};

/// Whether the launcher is out: it is from 1.2.0 on. Without it the app shows
/// nothing of it: no "런처" in the menu, and none of those who came to a server
/// and are not on its whitelist. This is the one switch for all of it.
pub(crate) const RELEASED: bool = true;

/// How often the list of those who came is read, which a friend can get onto at
/// any time.
const EVERY: Duration = Duration::from_secs(5);

/// What `--demo` has the page of the launcher do once, for a picture of it
/// without a clipboard being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FriendsDemo {
    /// The notice of a copied link.
    Copied,
    /// The finding of mods with CurseForge chosen, waited at.
    Web,
}

/// What was changed on the page, to be saved: a switch, or what is recommended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Press {
    Shown(bool),
    Must {
        place: Place,
        name: String,
        must: bool,
    },
    Defaults(Defaults),
}

impl Press {
    /// Whether both are of one switch of one server.
    fn same(&self, other: &Press) -> bool {
        match (self, other) {
            (
                Press::Must { place, name, .. },
                Press::Must {
                    place: of_place,
                    name: of_name,
                    ..
                },
            ) => place == of_place && name == of_name,
            _ => discriminant(self) == discriminant(other),
        }
    }
}

#[derive(Default)]
pub(super) struct FriendsState {
    /// Reads who came again and again, while a window is seen.
    ticking: Option<Task<()>>,
    demo: Option<FriendsDemo>,
    /// Who came to the server `of`.
    asked: Vec<Asked>,
    of: Option<String>,
    /// That is being read, and once more after that if it may be another by then.
    reading: bool,
    again: bool,
    /// What was pressed and waits to be saved, by server, the oldest first.
    pressed: VecDeque<(String, Press)>,
    /// The server of the one that is being saved: they are saved one at a time,
    /// in the order pressed.
    saving: Option<String>,
    /// How often something was pressed or saved.
    changes: u64,
    /// How often an exchange of the link began: what was asked for of the old
    /// one before is not given out after.
    exchanges: u64,
    /// A new link is being made.
    renewing: bool,
    /// One was made, which the page has yet to say.
    renewed: bool,
}

impl FriendsState {
    /// Whether nothing of the page is on its way.
    pub(super) fn settled(&self) -> bool {
        self.pressed.is_empty() && self.saving.is_none() && !self.renewing
    }

    pub(super) fn renewing(&self) -> bool {
        self.renewing
    }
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

    /// Saves what was changed, also once the page is gone. What is pressed later
    /// for the same switch takes the place of what still waits.
    pub(crate) fn press_switch(&mut self, server: &str, press: Press, cx: &mut Context<Self>) {
        let waits = &mut self.friends.pressed;
        waits.retain(|(of, waiting)| of != server || !waiting.same(&press));
        waits.push_back((server.to_string(), press));
        self.friends.changes += 1;
        self.save_presses(cx);
        cx.notify();
    }

    fn save_presses(&mut self, cx: &mut Context<Self>) {
        if self.friends.saving.is_some() {
            return;
        }
        let Some((server, press)) = self.friends.pressed.pop_front() else {
            return;
        };
        self.friends.saving = Some(server.clone());
        let failed = match press {
            Press::Defaults(_) => "저장하지 못했습니다",
            Press::Shown(_) | Press::Must { .. } => "바꾸지 못했습니다",
        };
        let made = match press {
            Press::Shown(on) => self.backend.show_to_friends(&server, on),
            Press::Must { place, name, must } => {
                self.backend.friends_must(&server, place, name, must)
            }
            Press::Defaults(defaults) => self.backend.set_friends_defaults(&server, defaults),
        };
        cx.spawn(async move |model, cx| {
            let made = made.await;
            let _ = model.update(cx, |model, cx| {
                model.friends.saving = None;
                model.friends.changes += 1;
                if let Err(error) = made {
                    tracing::warn!(kind = kind_of(&error), "cannot change what friends get");
                    model.fail(failed, vec![explain(&error)], cx);
                }
                model.save_presses(cx);
                model.leave(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Changes with every press and every saving of one.
    pub(crate) fn friends_changes(&self) -> u64 {
        self.friends.changes
    }

    /// Whether a press of this server is not saved yet: what is read of it
    /// meanwhile can be older.
    pub(crate) fn friends_saving(&self, server: &str) -> bool {
        let mut waiting = self.friends.pressed.iter();
        self.friends.saving.as_deref() == Some(server) || waiting.any(|(of, _)| of == server)
    }

    /// Whether a new link is asked about or being made.
    pub(crate) fn new_link_pending(&self) -> bool {
        let asked = |(_, question): &(u64, Question)| *question == Question::NewLink;
        self.friends.renewing || self.questions.iter().any(asked)
    }

    /// Asks whether to make a new link, which cuts off who came by this one.
    pub(crate) fn ask_new_link(&mut self, cx: &mut Context<Self>) {
        if !self.new_link_pending() {
            self.friends.exchanges += 1;
            self.ask(Question::NewLink, cx);
        }
    }

    /// Changes each time an exchange of the link begins.
    pub(crate) fn link_exchanges(&self) -> u64 {
        self.friends.exchanges
    }

    /// Makes it and puts it on the clipboard.
    pub(super) fn renew_link(&mut self, cx: &mut Context<Self>) {
        self.friends.renewing = true;
        let made = self.backend.renew_link();
        cx.spawn(async move |model, cx| {
            let made = made.await;
            let _ = model.update(cx, |model, cx| {
                model.friends.renewing = false;
                match made {
                    Ok(link) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(link));
                        model.friends.renewed = model.window.is_some();
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot make a new link");
                        model.fail("링크를 만들지 못했습니다", vec![explain(&error)], cx);
                    }
                }
                model.leave(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether a new link was made that is not said yet.
    pub(crate) fn take_renewed(&mut self) -> bool {
        std::mem::take(&mut self.friends.renewed)
    }

    /// Those who came to the chosen server and are not on its whitelist, the
    /// latest first. None while the launcher is not out.
    pub(crate) fn asked(&self) -> &[Asked] {
        match self.friends.of == self.selected {
            true => &self.friends.asked,
            false => &[],
        }
    }

    /// Whether somebody can see who came.
    fn asked_is_seen(&self) -> bool {
        self.window.is_some() && self.window_seen() && self.launcher_shown()
    }

    /// Reads who came to the chosen server, if that is seen: else it is read when it is.
    pub(crate) fn refresh_asked(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.selected.clone().filter(|_| self.asked_is_seen()) else {
            return;
        };
        if self.friends.reading {
            self.friends.again = true;
            return;
        }
        self.friends.reading = true;
        let asked = self.backend.asked(&server);
        cx.spawn(async move |model, cx| {
            let asked = asked.await;
            let _ = model.update(cx, |model, cx| {
                model.friends.reading = false;
                let new = Some(server);
                if std::mem::take(&mut model.friends.again) {
                    // What came may be older than what it is to be read again for.
                    model.refresh_asked(cx);
                } else if model.friends.of != new || model.friends.asked != asked {
                    model.friends.of = new;
                    model.friends.asked = asked;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads that list again and again as long as somebody can see it, and at once when
    /// that is so again.
    pub(super) fn tick_asked(&mut self, cx: &mut Context<Self>) {
        if !self.asked_is_seen() {
            self.friends.ticking = None;
        } else if self.friends.ticking.is_none() {
            self.refresh_asked(cx);
            self.friends.ticking = Some(cx.spawn(async move |model, cx| {
                loop {
                    cx.background_executor().timer(EVERY).await;
                    if model
                        .update(cx, |model, cx| model.refresh_asked(cx))
                        .is_err()
                    {
                        return;
                    }
                }
            }));
        }
    }

    /// Reads that list when a friend comes or goes.
    pub(super) fn watch_asked(&mut self, cx: &mut Context<Self>) {
        if !self.launcher_shown() {
            return;
        }
        let mut friends = self.backend.friends();
        cx.spawn(async move |model, cx| {
            while friends.changed().await.is_ok() {
                if model
                    .update(cx, |model, cx| model.refresh_asked(cx))
                    .is_err()
                {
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

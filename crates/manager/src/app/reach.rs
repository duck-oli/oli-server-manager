//! What the page of the connection has done: asking outside whether friends can
//! reach a server, keeping the answer, letting its Java through the firewall
//! and changing what is kept. Only an answer that is still of what the user
//! looks at counts: one that comes after the server stopped or started anew,
//! another one was chosen or the page was left is dropped. The wait the site
//! asks for is held to through all of that. Addresses, domains and ports go to
//! no log.

use std::{collections::HashMap, time::Duration};

use gpui_kit::{Context, Task};
use mcsm_core::{Error, reach::NotAllowed, run::RunState};

use super::{AppModel, Page, PeopleDemo};
use crate::{
    backend::ConnectionChange,
    messages::{explain, kind_of},
};

/// What `--demo` has the page of the connection do once, for a picture of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReachDemo {
    /// The question before anything is asked outside.
    Ask,
    /// How a port is opened.
    Guide,
    /// The window of the user's domain.
    Domain,
    /// The window that adds a port.
    AddPort,
    /// The menu of the second port.
    Menu,
    /// The question before a web map is opened.
    WebMap,
    /// The question before a blocking rule is switched off.
    Block,
    /// Windows asks, and has not answered.
    Allowing,
}

/// What a page is to say or ask once it has been told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Told {
    /// The user said no to Windows.
    Cancelled,
    /// A rule blocks the Java, which was not seen before the user pressed.
    RuleBlocks,
}

/// A check that is under way.
struct Asking {
    server: String,
    /// The run it was asked of.
    run: Option<u64>,
    /// Lets it go when it is dropped.
    _task: Task<()>,
}

/// The seconds until a server is asked about once more. The site has its answer
/// until then, whatever the user does here meanwhile.
struct Waiting {
    left: u64,
    _task: Task<()>,
}

#[derive(Default)]
pub(super) struct ReachState {
    asking: Option<Asking>,
    waiting: HashMap<String, Waiting>,
    /// The server for which Windows asks the user now. One at a time.
    allowing: Option<String>,
    /// Counts what was changed of what is shown.
    changes: u64,
    told: Option<(String, Told)>,
    demo: Option<ReachDemo>,
}

impl AppModel {
    /// Whether what was asked of the run `run` of a server is still of what the
    /// user looks at.
    fn is_looked_at(&self, server: &str, run: Option<u64>) -> bool {
        self.in_front(server) && self.run_of(server) == run && self.can_check(server)
    }

    /// Whether the page of the connection of a server is in front.
    fn in_front(&self, server: &str) -> bool {
        self.window.is_some()
            && self.page == Page::Connection
            && self.selected.as_deref() == Some(server)
            && !self.removing(server)
    }

    /// The run of a server, which tells one start of it from the next.
    pub(crate) fn run_of(&self, server: &str) -> Option<u64> {
        let item = self.servers().iter().find(|item| item.id == server);
        item.and_then(|item| item.view()).and_then(|view| view.run)
    }

    /// Only a server that is on can be reached from anywhere.
    pub(crate) fn can_check(&self, server: &str) -> bool {
        matches!(
            self.status_of(server),
            Some(RunState::Running { .. } | RunState::Left { .. })
        )
    }

    pub(crate) fn reach_checking(&self, server: &str) -> bool {
        let asking = self.reach.asking.as_ref();
        asking
            .is_some_and(|asking| asking.server == server && self.is_looked_at(server, asking.run))
    }

    /// The seconds until the server is asked about once more.
    pub(crate) fn reach_waits(&self, server: &str) -> Option<u64> {
        let waiting = self.reach.waiting.get(server);
        waiting
            .filter(|_| self.can_check(server))
            .map(|waiting| waiting.left)
    }

    /// Whether Windows asks the user for this server now.
    pub(crate) fn reach_allowing(&self, server: &str) -> bool {
        self.reach.allowing.as_deref() == Some(server)
    }

    /// Whether Windows asks the user for any server now.
    pub(crate) fn reach_any_allowing(&self) -> bool {
        self.reach.allowing.is_some()
    }

    pub(crate) fn reach_changes(&self) -> u64 {
        self.reach.changes
    }

    /// Whether the user said once that it may be asked outside.
    pub(crate) fn asked_outside(&self) -> bool {
        self.settings()
            .is_some_and(|settings| settings.asked_outside)
    }

    pub(crate) fn take_told_of_reach(&mut self) -> Option<(String, Told)> {
        self.reach.told.take()
    }

    pub fn set_reach_demo(&mut self, demo: ReachDemo) {
        self.reach.demo = Some(demo);
    }

    pub(crate) fn take_reach_demo(&mut self) -> Option<ReachDemo> {
        self.reach.demo.take()
    }

    /// The user agreed once to the two services being asked.
    pub(crate) fn agree_and_check(&mut self, server: &str, cx: &mut Context<Self>) {
        self.change_settings(|settings| settings.asked_outside = true, cx);
        self.check_reach(server, false, cx);
    }

    /// Asks outside. `once_more` for the one that follows an answer the site had
    /// already, which is not waited on again.
    pub(crate) fn check_reach(&mut self, server: &str, once_more: bool, cx: &mut Context<Self>) {
        let under_way = self.reach_checking(server);
        let waited = !once_more && self.reach_waits(server).is_some();
        if under_way || waited || !self.can_check(server) {
            return;
        }
        self.reach.waiting.remove(server);
        let run = self.run_of(server);
        let check = self.backend.check_outside(server);
        let of = server.to_string();
        let task = cx.spawn(async move |this, cx| {
            let found = check.await;
            let noted = this.update(cx, |model, cx| {
                if !model.is_looked_at(&of, run) {
                    return None;
                }
                match found {
                    Ok(found) => {
                        let again_in = found.checked.again_in;
                        Some((model.backend.note_check(&of, found), again_in))
                    }
                    Err(error) => {
                        model.reach.asking = None;
                        model.not_checked(&of, &error, cx);
                        None
                    }
                }
            });
            let Ok(Some((noted, again_in))) = noted else {
                return;
            };
            let noted = noted.await;
            let _ = this.update(cx, |model, cx| {
                model.reach.asking = None;
                model.reach.changes += 1;
                match noted {
                    Ok(()) => {
                        model.read_address(cx);
                        if let Some(wait) = again_in.filter(|_| !once_more) {
                            model.wait_to_ask(&of, wait, cx);
                        }
                    }
                    // Removed meanwhile: nothing to keep it of.
                    Err(Error::UnknownServer(_)) => {}
                    Err(error) => model.not_checked(&of, &error, cx),
                }
                cx.notify();
            });
        });
        self.reach.asking = Some(Asking {
            server: server.to_string(),
            run,
            _task: task,
        });
        cx.notify();
    }

    fn not_checked(&mut self, server: &str, error: &Error, cx: &mut Context<Self>) {
        tracing::warn!(server = %server, kind = kind_of(error), "cannot check the connection");
        self.fail("확인하지 못했습니다", vec![explain(error)], cx);
    }

    /// Counts down to the one time it is asked again, when the site looks anew.
    /// Asked only if the server is in front and on by then.
    fn wait_to_ask(&mut self, server: &str, wait: Duration, cx: &mut Context<Self>) {
        let left = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
        let of = server.to_string();
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let over = this.update(cx, |model, cx| {
                    let Some(waiting) = model.reach.waiting.get_mut(&of) else {
                        return true;
                    };
                    waiting.left = waiting.left.saturating_sub(1);
                    let over = waiting.left == 0;
                    if over {
                        model.reach.waiting.remove(&of);
                        if model.in_front(&of) {
                            model.check_reach(&of, true, cx);
                        }
                    }
                    cx.notify();
                    over
                });
                if over.unwrap_or(true) {
                    break;
                }
            }
        });
        self.reach.waiting.insert(
            server.to_string(),
            Waiting {
                left: left.max(1),
                _task: task,
            },
        );
    }

    /// Lets go of what was asked: the user is not looking at it any more.
    pub(crate) fn leave_reach(&mut self) {
        self.reach.asking = None;
    }

    pub(crate) fn change_connection(
        &mut self,
        server: &str,
        change: ConnectionChange,
        cx: &mut Context<Self>,
    ) {
        // What was asked of the address before says nothing of the new one.
        if matches!(change, ConnectionChange::Domain(_)) {
            self.leave_reach();
            self.reach.waiting.remove(server);
        }
        let done = self.backend.change_connection(server, change);
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |model, cx| {
                model.reach.changes += 1;
                match done {
                    Ok(()) => model.read_address(cx),
                    Err(error) => {
                        tracing::warn!(
                            server = %server,
                            kind = kind_of(&error),
                            "cannot change a connection"
                        );
                        model.fail("바꾸지 못했습니다", vec![explain(&error)], cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Has Windows asked for the rules. A press while it asks does nothing.
    pub(crate) fn allow_in_firewall(
        &mut self,
        server: &str,
        over_block: bool,
        owner: Option<isize>,
        cx: &mut Context<Self>,
    ) {
        if self.reach.allowing.is_some() {
            return;
        }
        self.reach.allowing = Some(server.to_string());
        let allowed = self.backend.allow_in_firewall(server, over_block, owner);
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let allowed = allowed.await;
            let _ = this.update(cx, |model, cx| {
                model.reach.allowing = None;
                model.reach.changes += 1;
                match allowed {
                    Ok(()) => {}
                    Err(Error::Cancelled) => model.reach.told = Some((server, Told::Cancelled)),
                    Err(Error::Firewall(NotAllowed::ThisJava)) if !over_block => {
                        model.reach.told = Some((server, Told::RuleBlocks));
                    }
                    Err(error) => {
                        tracing::warn!(
                            server = %server,
                            kind = kind_of(&error),
                            "cannot allow through the firewall"
                        );
                        model.fail("허용하지 못했습니다", vec![explain(&error)], cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Opens the page of players at the tab of the whitelist. It takes the tab
    /// the way `--demo` hands it over: the page of players keeps the choice.
    pub(crate) fn open_whitelist(&mut self, cx: &mut Context<Self>) {
        self.set_people_demo(PeopleDemo::Whitelist);
        self.open(Page::Users, cx);
    }
}

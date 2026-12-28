//! What is done to a player of a server, from the page of players or from who is
//! there on the overview. It is seen through here, whatever page is in front by
//! then: a line is changed by one thing at a time, what was done is kept for a
//! page to say, and what did not work is told at once. Names and addresses go to
//! no log.

use std::collections::HashMap;

use gpui_kit::Context;
use mcsm_core::{
    Error,
    people::{Account, Found, lists::Edit},
};

use super::AppModel;
use crate::{
    backend::{Changed, WayBack},
    messages::{Notice, explain, kind_of},
};

/// What `--demo` has the page of players do once, for a picture of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeopleDemo {
    /// The tab of the whitelist is chosen.
    Whitelist,
    /// The tab of the bans.
    Banned,
    /// The tab of the operators.
    Ops,
    /// The menu of the second line is open.
    Menu,
    /// An operator was just taken away.
    Deopped,
    /// The menu of a player on the overview is open.
    Overview,
}

/// The line of a player or of a banned address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Line {
    Player(String),
    Address(String),
}

/// A change that is asked for.
#[derive(Debug, Clone)]
pub(crate) enum Act {
    Deop(Account),
    /// With the account only if its number is one that can be trusted: else
    /// the name is looked up first.
    Allow {
        name: String,
        known: Option<Account>,
    },
    Disallow(Account),
    Kick(String),
    Pardon(Account),
    PardonIp(String),
}

impl Act {
    pub(crate) fn line(&self) -> Line {
        match self {
            Act::Deop(who) | Act::Disallow(who) | Act::Pardon(who) => {
                Line::Player(who.name.clone())
            }
            Act::Allow { name, .. } | Act::Kick(name) => Line::Player(name.clone()),
            Act::PardonIp(ip) => Line::Address(ip.clone()),
        }
    }

    /// What is said once it is done. Nothing of a kick, which has no way back
    /// and shows on its line.
    fn done(&self) -> Option<String> {
        let name = match self.line() {
            Line::Player(name) | Line::Address(name) => name,
        };
        Some(match self {
            Act::Deop(_) => format!("{name}: OP를 뺐습니다"),
            Act::Allow { .. } => format!("{name}: 화이트리스트에 넣었습니다"),
            Act::Disallow(_) => format!("{name}: 화이트리스트에서 뺐습니다"),
            Act::Pardon(_) | Act::PardonIp(_) => format!("{name} 밴을 풀었습니다"),
            Act::Kick(_) => return None,
        })
    }
}

/// What goes on with a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Doing {
    Changing,
    SendingAway,
}

/// What was done, for a page to say with the way back.
pub(crate) struct Said {
    pub(crate) server: String,
    pub(crate) words: String,
    pub(crate) back: Option<(Line, WayBack)>,
}

/// What came of what was asked.
enum Came {
    Back(Changed),
    NoSuchPlayer,
    /// The number of the name could not be found out.
    NoNumber,
    Failed(Error),
}

#[derive(Default)]
pub(super) struct PeopleState {
    /// The lines that are being changed, by server.
    busy: HashMap<(String, Line), Doing>,
    /// Counts what was done, for pages that show people.
    changes: u64,
    /// The latest of what was done, until a page takes it.
    said: Option<Said>,
    demo: Option<PeopleDemo>,
}

/// Which of the three a failure is of, for the words it is told in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Change,
    Kick,
    Undo,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Change => "바꾸지 못했습니다",
            Kind::Kick => "내보내지 못했습니다",
            Kind::Undo => "되돌리지 못했습니다",
        }
    }
}

impl AppModel {
    pub(crate) fn player_doing(&self, server: &str, line: &Line) -> Option<Doing> {
        let key = (server.to_string(), line.clone());
        self.people.busy.get(&key).copied()
    }

    pub(crate) fn people_changes(&self) -> u64 {
        self.people.changes
    }

    pub(crate) fn take_said_of_people(&mut self) -> Option<Said> {
        self.people.said.take()
    }

    pub fn set_people_demo(&mut self, demo: PeopleDemo) {
        self.people.demo = Some(demo);
    }

    pub(crate) fn people_demo(&self) -> Option<PeopleDemo> {
        self.people.demo
    }

    pub(crate) fn take_people_demo(&mut self) -> Option<PeopleDemo> {
        self.people.demo.take()
    }

    /// Marks the line as being changed. `false` if it is already: then nothing is
    /// to be done.
    fn begin(&mut self, server: &str, line: &Line, doing: Doing, cx: &mut Context<Self>) -> bool {
        let key = (server.to_string(), line.clone());
        if self.people.busy.contains_key(&key) {
            return false;
        }
        self.people.busy.insert(key, doing);
        cx.notify();
        true
    }

    fn end(&mut self, server: &str, line: &Line, cx: &mut Context<Self>) {
        self.people.busy.remove(&(server.to_string(), line.clone()));
        self.people.changes += 1;
        cx.notify();
    }

    pub(crate) fn change_player(&mut self, server: &str, act: Act, cx: &mut Context<Self>) {
        let (line, kind) = (act.line(), matches!(act, Act::Kick(_)));
        let (doing, kind) = match kind {
            true => (Doing::SendingAway, Kind::Kick),
            false => (Doing::Changing, Kind::Change),
        };
        if !self.begin(server, &line, doing, cx) {
            return;
        }
        let backend = self.backend.clone();
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let words = act.done();
            let came = match act {
                Act::Kick(name) => back(backend.kick(&server, name, None).await),
                Act::Allow { name, known } => {
                    let found = match known {
                        Some(who) => Ok(Found::Account(who)),
                        None => backend.find_player(&server, name).await,
                    };
                    match found {
                        Ok(Found::Account(who)) => {
                            back(backend.edit_people(&server, Edit::Allow(who)).await)
                        }
                        Ok(Found::NoSuchPlayer) => Came::NoSuchPlayer,
                        Ok(Found::StartFirst) => Came::NoNumber,
                        Err(error) => Came::Failed(error),
                    }
                }
                Act::Deop(who) => back(backend.edit_people(&server, Edit::Deop(who)).await),
                Act::Disallow(who) => back(backend.edit_people(&server, Edit::Disallow(who)).await),
                Act::Pardon(who) => back(backend.edit_people(&server, Edit::Pardon(who)).await),
                Act::PardonIp(ip) => back(backend.edit_people(&server, Edit::PardonIp(ip)).await),
            };
            let _ = this.update(cx, |model, cx| {
                model.end(&server, &line, cx);
                if let Came::Back(Changed::Done(way)) = came {
                    model.people.said = words.map(|words| Said {
                        server,
                        words,
                        back: way.map(|way| (line, way)),
                    });
                } else {
                    model.not_done(&server, kind, came, cx);
                }
            });
        })
        .detach();
    }

    /// Takes back what was done to a line.
    pub(crate) fn take_back_player(
        &mut self,
        server: &str,
        line: Line,
        way: WayBack,
        cx: &mut Context<Self>,
    ) {
        if !self.begin(server, &line, Doing::Changing, cx) {
            return;
        }
        let undone = self.backend.undo_people(server, way);
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let came = back(undone.await);
            let _ = this.update(cx, |model, cx| {
                model.end(&server, &line, cx);
                if !matches!(came, Came::Back(Changed::Done(_))) {
                    model.not_done(&server, Kind::Undo, came, cx);
                }
            });
        })
        .detach();
    }

    /// Tells what did not work, by the name of its server if another one is in
    /// front by now.
    fn not_done(&mut self, server: &str, kind: Kind, came: Came, cx: &mut Context<Self>) {
        let mut title = kind.title();
        let off = self.view_of(server).is_some_and(|view| view.state.is_off());
        let notices = match came {
            // The server's own words, as they are.
            Came::Back(Changed::NotTaken { said }) if !said.is_empty() => {
                if kind != Kind::Undo {
                    title = "서버가 받아들이지 않았습니다";
                }
                said.into_iter().map(|line| Notice::new(line, "")).collect()
            }
            // Nothing was sent. A change of the files does it; a kick has none.
            Came::Back(_) => match kind {
                Kind::Kick => Vec::new(),
                _ => vec![Notice::new(
                    "서버가 켜져 있는 동안에는 할 수 없습니다.",
                    "서버를 끈 뒤 다시 시도하세요.",
                )],
            },
            Came::NoSuchPlayer => vec![Notice::new(
                "그런 이름의 유저가 없습니다.",
                "이름을 확인하세요.",
            )],
            Came::NoNumber => vec![Notice::new(
                "계정 번호를 알 수 없습니다.",
                match off {
                    true => "서버를 켜고 다시 하세요.",
                    false => "인터넷 연결을 확인하고 다시 시도하세요.",
                },
            )],
            Came::Failed(error) => {
                tracing::warn!(
                    server = %server,
                    kind = kind_of(&error),
                    "cannot change the players"
                );
                vec![match error {
                    Error::BadValue { .. } => Notice::new("이 이름은 바꿀 수 없습니다.", ""),
                    error => explain(&error),
                }]
            }
        };
        let title = match self.selected.as_deref() == Some(server) {
            true => title.to_string(),
            false => format!("'{}'에서 {title}", self.name_of(server)),
        };
        self.fail(&title, notices, cx);
    }
}

fn back(changed: mcsm_core::Result<Changed>) -> Came {
    match changed {
        Ok(changed) => Came::Back(changed),
        Err(error) => Came::Failed(error),
    }
}

//! What is done to a player of a server, from the page of players or from who is
//! there on the overview. It is seen through here, whatever page is in front by
//! then: a line is changed by one thing at a time, what was done is kept for a
//! page to say, and what did not work is told at once. What ends while no window
//! is open is told to no one. Names and addresses go to no log.

use std::collections::HashMap;

use gpui_kit::Context;
use mcsm_core::{
    Error,
    people::{Account, Found, lists::Edit},
    run::RunState,
};

use super::AppModel;
use crate::{
    backend::{Changed, WayBack},
    messages::{Notice, explain, kind_of},
    pages::{overview::plain, people::text},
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

/// Why nothing of the players of a server can be changed now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Held {
    Starting,
    Stopping,
    Elsewhere,
    Unknown,
}

impl Held {
    /// As it is said where something is greyed out.
    pub(crate) fn why(self) -> &'static str {
        match self {
            Held::Starting => "서버를 켜는 중입니다",
            Held::Stopping => "서버를 끄는 중입니다",
            Held::Elsewhere => "구동기 밖에서 켜져 있습니다",
            Held::Unknown => "확인하고 있습니다",
        }
    }

    /// What to do about it, for a press that came too late. A way back is gone
    /// by then, so what it would have done is to be done by hand.
    fn what_to_do(self, kind: Kind) -> &'static str {
        let by_hand = kind == Kind::Undo;
        match (self, by_hand) {
            (Held::Starting, false) => "다 켜진 뒤 다시 하세요.",
            (Held::Starting, true) => "다 켜진 뒤에 직접 바꾸세요.",
            (Held::Stopping, false) => "다 꺼진 뒤 다시 하세요.",
            (Held::Stopping, true) => "다 꺼진 뒤에 직접 바꾸세요.",
            (Held::Elsewhere, false) => "서버를 끈 뒤 다시 시도하세요.",
            (Held::Elsewhere, true) => "서버를 끈 뒤에 직접 바꾸세요.",
            (Held::Unknown, false) => "잠시 뒤 다시 하세요.",
            (Held::Unknown, true) => "잠시 뒤에 직접 바꾸세요.",
        }
    }

    fn notice(self, kind: Kind) -> Notice {
        Notice::new(format!("{}.", self.why()), self.what_to_do(kind))
    }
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

impl Came {
    /// What the log calls it, if it did not work.
    fn failure(&self) -> Option<&'static str> {
        match self {
            Came::Back(Changed::Done(_)) => None,
            Came::Back(Changed::NotTaken { .. }) => Some("not taken"),
            Came::NoSuchPlayer => Some("no such player"),
            Came::NoNumber => Some("no number"),
            Came::Failed(error) => Some(kind_of(error)),
        }
    }
}

#[derive(Default)]
pub(super) struct PeopleState {
    /// The lines that are being changed, by server.
    busy: HashMap<(String, Line), Doing>,
    /// Counts what was begun for each server: a way back that is offered is of
    /// the change before the latest one only until that one is begun.
    begun: HashMap<String, u64>,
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

    pub(crate) fn people_begun(&self, server: &str) -> u64 {
        self.people.begun.get(server).copied().unwrap_or_default()
    }

    pub(crate) fn people_held(&self, server: &str) -> Option<Held> {
        let item = self.servers().iter().find(|item| item.id == server)?;
        match item.view()?.state {
            RunState::Starting { .. } => Some(Held::Starting),
            RunState::Stopping { .. } => Some(Held::Stopping),
            RunState::Left { .. } => Some(Held::Elsewhere),
            RunState::Unknown => Some(Held::Unknown),
            _ if self.busy_starting(server) => Some(Held::Starting),
            _ => None,
        }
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

    /// Marks the line as being changed. `false` if nothing is to be done, which
    /// is told: what was pressed can be from before the server or the line
    /// stopped taking it.
    fn begin(
        &mut self,
        server: &str,
        line: &Line,
        doing: Doing,
        kind: Kind,
        cx: &mut Context<Self>,
    ) -> bool {
        let refused = self
            .people_held(server)
            .map(|held| held.notice(kind))
            .or_else(|| {
                let under_way = self.player_doing(server, line)?;
                let fix = match kind {
                    Kind::Undo => "끝난 뒤에 직접 바꾸세요.",
                    _ => "끝난 뒤 다시 하세요.",
                };
                Some(Notice::new(format!("{}.", text::doing(under_way)), fix))
            });
        if let Some(notice) = refused {
            self.tell_of_people(server, kind.title(), vec![notice], cx);
            return false;
        }
        let key = (server.to_string(), line.clone());
        self.people.busy.insert(key, doing);
        *self.people.begun.entry(server.to_string()).or_default() += 1;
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
        if !self.begin(server, &line, doing, kind, cx) {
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
                if model.unseen(&server, &came) {
                    return;
                }
                if let Came::Back(Changed::Done(way)) = came {
                    model.people.said = words.map(|words| Said {
                        server,
                        words,
                        back: way.map(|way| (line, way)),
                    });
                } else {
                    model.not_done(&server, &line, kind, came, cx);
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
        if !self.begin(server, &line, Doing::Changing, Kind::Undo, cx) {
            return;
        }
        let undone = self.backend.undo_people(server, way);
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let came = back(undone.await);
            let _ = this.update(cx, |model, cx| {
                model.end(&server, &line, cx);
                if !model.unseen(&server, &came) && came.failure().is_some() {
                    model.not_done(&server, &line, Kind::Undo, came, cx);
                }
            });
        })
        .detach();
    }

    /// Whether there is no window for what came: nothing is left for the next
    /// one, and only the log says what did not work.
    fn unseen(&self, server: &str, came: &Came) -> bool {
        if self.window.is_some() {
            return false;
        }
        if let Some(kind) = came.failure() {
            tracing::warn!(server = %server, kind, "cannot change the players");
        }
        true
    }

    fn tell_of_people(
        &mut self,
        server: &str,
        title: &str,
        notices: Vec<Notice>,
        cx: &mut Context<Self>,
    ) {
        let title = match self.selected.as_deref() == Some(server) {
            true => title.to_string(),
            false => format!("'{}'에서 {title}", self.name_of(server)),
        };
        self.fail(&title, notices, cx);
    }

    /// Tells what did not work, by the name of its server if another one is in
    /// front by now.
    fn not_done(
        &mut self,
        server: &str,
        line: &Line,
        kind: Kind,
        came: Came,
        cx: &mut Context<Self>,
    ) {
        let mut title = kind.title();
        let off = self.view_of(server).is_some_and(|view| view.state.is_off());
        let notices = match came {
            Came::Back(Changed::Done(_)) => return,
            Came::Back(Changed::NotTaken { said, sent }) => {
                let said = said.iter().map(|line| plain(line));
                let said: Vec<Notice> = said
                    .filter(|line| !line.trim().is_empty())
                    .map(|line| Notice::new(line, ""))
                    .collect();
                if !said.is_empty() {
                    // The server's own words.
                    if kind != Kind::Undo {
                        title = "서버가 받아들이지 않았습니다";
                    }
                    said
                } else if sent {
                    vec![Notice::new(
                        "서버가 답하지 않았습니다.",
                        "잠시 뒤 목록을 확인하세요.",
                    )]
                } else if kind == Kind::Kick {
                    vec![Notice::new("이미 나갔을 수 있습니다.", "")]
                } else {
                    // A change of the files does it.
                    vec![Notice::new(
                        "서버가 켜져 있는 동안에는 할 수 없습니다.",
                        "서버를 끈 뒤 다시 시도하세요.",
                    )]
                }
            }
            Came::NoSuchPlayer => vec![Notice::new(
                "그런 이름의 유저가 없습니다.",
                "이름을 확인하세요.",
            )],
            Came::NoNumber => {
                // A name of a bridge is asked of no one outside.
                let bridged = matches!(line, Line::Player(name) if name.starts_with('.'));
                let fix = match (off, bridged) {
                    (true, _) => "서버를 켜고 다시 하세요.",
                    (false, true) => "그 사람이 한 번 접속한 뒤 다시 시도하세요.",
                    (false, false) => {
                        "인터넷 연결을 확인하거나 그 사람이 한 번 접속한 뒤 다시 시도하세요."
                    }
                };
                vec![Notice::new("계정 번호를 알 수 없습니다.", fix)]
            }
            Came::Failed(error) => {
                tracing::warn!(
                    server = %server,
                    kind = kind_of(&error),
                    "cannot change the players"
                );
                let held = self.people_held(server);
                vec![match error {
                    Error::BadValue { key, .. } if key == "ip" => {
                        Notice::new("이 주소는 바꿀 수 없습니다.", "")
                    }
                    Error::BadValue { .. } => Notice::new("이 이름은 바꿀 수 없습니다.", ""),
                    // It is not off: it has begun to start or to stop.
                    Error::NotRunning(_) if held.is_some() => {
                        held.map_or_else(|| explain(&error), |held| held.notice(kind))
                    }
                    error => explain(&error),
                }]
            }
        };
        self.tell_of_people(server, title, notices, cx);
    }
}

fn back(changed: mcsm_core::Result<Changed>) -> Came {
    match changed {
        Ok(changed) => Came::Back(changed),
        Err(error) => Came::Failed(error),
    }
}

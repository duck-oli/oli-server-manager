//! What is done to a player of a server, from the page of players or from who is
//! there on the overview, and to the switch of its whitelist. It is seen through
//! here, whatever page is in front by then: a line is changed by one thing at a
//! time, what was done is kept for a page to say, and what did not work is told
//! at once. What ends while no window is open is told to no one. Names and
//! addresses go to no log.

use std::{collections::HashMap, net::IpAddr, rc::Rc};

use gpui_kit::Context;
use mcsm_core::{
    Error,
    people::{Account, Found, lists::Edit, offline_uuid},
    run::RunState,
};

use uuid::Uuid;

use super::{AppModel, Page};
use crate::{
    backend::{Backend, Changed, WayBack},
    messages::{Notice, explain, kind_of},
    pages::{self, overview::plain, people::text},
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
    /// The window to add a player is open.
    Add,
    /// The same with a name that cannot be one.
    AddWrong,
    /// The window to add a ban is open.
    AddBan,
    /// The window that bans one who is there.
    Ban,
    /// The question before OP is given.
    OpQuestion,
    /// The question before the whitelist is turned on.
    WhitelistQuestion,
}

/// What is changed at a time: the line of a player or of a banned address, or
/// the switch of the whitelist.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Line {
    Player(String),
    Address(String),
    Whitelist,
}

/// A change that is asked for. Rights are given only to an account whose number
/// can be trusted.
#[derive(Debug, Clone)]
pub(crate) enum Act {
    Op(Account),
    Deop(Account),
    /// With the account only if its number is one that can be trusted: else
    /// the name is looked up first.
    Allow {
        name: String,
        known: Option<Account>,
    },
    Disallow(Account),
    /// What the window to add a player was asked for, which is one of the two
    /// at least.
    Add {
        who: Account,
        allow: bool,
        op: bool,
    },
    Ban {
        who: Account,
        reason: Option<String>,
        /// The address they are connected from too.
        ip: bool,
    },
    BanIp {
        ip: IpAddr,
        reason: Option<String>,
    },
    /// Puts one on the whitelist who came and is not on it. `claimed` is the
    /// number their launcher told, which is never put on a list.
    Admit {
        name: String,
        claimed: Uuid,
    },
    Kick(String),
    Pardon(Account),
    PardonIp(String),
    WhitelistOn(bool),
}

impl Act {
    pub(crate) fn line(&self) -> Line {
        match self {
            Act::Op(who)
            | Act::Deop(who)
            | Act::Disallow(who)
            | Act::Add { who, .. }
            | Act::Ban { who, .. }
            | Act::Pardon(who) => Line::Player(who.name.clone()),
            Act::Allow { name, .. } | Act::Admit { name, .. } | Act::Kick(name) => {
                Line::Player(name.clone())
            }
            Act::BanIp { ip, .. } => Line::Address(ip.to_string()),
            Act::PardonIp(ip) => Line::Address(ip.clone()),
            Act::WhitelistOn(_) => Line::Whitelist,
        }
    }

    /// What is said once it is done. Nothing of a kick, which has no way back
    /// and shows on its line.
    fn done(&self) -> Option<String> {
        let name = match self.line() {
            Line::Player(name) | Line::Address(name) => name,
            Line::Whitelist => String::new(),
        };
        Some(match self {
            Act::Op(_) | Act::Add { allow: false, .. } => format!("{name}: OP를 줬습니다"),
            Act::Deop(_) => format!("{name}: OP를 뺐습니다"),
            Act::Add { op: true, .. } => {
                format!("{name}: 화이트리스트에 넣고 OP를 줬습니다")
            }
            Act::Allow { .. } | Act::Add { .. } => {
                format!("{name}: 화이트리스트에 넣었습니다")
            }
            Act::Admit { .. } => format!("{name}님을 화이트리스트에 넣었습니다"),
            Act::Disallow(_) => format!("{name}: 화이트리스트에서 뺐습니다"),
            Act::Ban { .. } | Act::BanIp { .. } => format!("{name}: 밴했습니다"),
            Act::Pardon(_) | Act::PardonIp(_) => format!("{name} 밴을 풀었습니다"),
            Act::WhitelistOn(true) => TURNED_ON.to_string(),
            Act::WhitelistOn(false) => "화이트리스트를 껐습니다".to_string(),
            Act::Kick(_) => return None,
        })
    }
}

const TURNED_ON: &str = "화이트리스트를 켰습니다";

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

/// What was done, for a page to say with the way back: that of each change that
/// was made for it, in their order.
pub(crate) struct Said {
    pub(crate) server: String,
    pub(crate) words: String,
    pub(crate) back: Option<(Line, Vec<WayBack>)>,
}

/// What came of what was asked.
enum Came {
    Back(Changed),
    NoSuchPlayer,
    /// The name of the row is that of another account by now.
    OtherAccount,
    /// The number of the name could not be found out.
    NoNumber,
    /// The number of the name is not the one that was told.
    ToldAnother,
    Failed(Error),
}

impl Came {
    /// What the log calls it, if it did not work.
    fn failure(&self) -> Option<&'static str> {
        match self {
            Came::Back(Changed::Done(_)) => None,
            Came::Back(Changed::NotTaken { .. }) => Some("not taken"),
            Came::Back(Changed::NewName) => Some("new name"),
            Came::NoSuchPlayer => Some("no such player"),
            Came::OtherAccount => Some("another account"),
            Came::NoNumber => Some("no number"),
            Came::ToldAnother => Some("another number than told"),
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
    pub(super) changes: u64,
    /// The latest of what was done, until a page takes it.
    said: Option<Said>,
    demo: Option<PeopleDemo>,
    /// The page is to choose the tab of the whitelist.
    whitelist_asked: bool,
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

    /// Opens the page of players at the tab of the whitelist.
    pub(crate) fn open_whitelist(&mut self, cx: &mut Context<Self>) {
        self.people.whitelist_asked = true;
        self.open(Page::Users, cx);
    }

    /// Whether the tab of the whitelist was asked for, which the page does once.
    pub(crate) fn take_whitelist_asked(&mut self) -> bool {
        std::mem::take(&mut self.people.whitelist_asked)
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

    /// Marks the lines as being changed. `false` if nothing is to be done, which
    /// is told: what was pressed can be from before the server or a line stopped
    /// taking it.
    fn begin(
        &mut self,
        server: &str,
        lines: &[Line],
        doing: Doing,
        kind: Kind,
        cx: &mut Context<Self>,
    ) -> bool {
        let refused = self
            .people_held(server)
            .map(|held| held.notice(kind))
            .or_else(|| {
                let mut busy = lines
                    .iter()
                    .filter_map(|line| self.player_doing(server, line));
                let under_way = busy.next()?;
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
        for line in lines {
            let key = (server.to_string(), line.clone());
            self.people.busy.insert(key, doing);
        }
        *self.people.begun.entry(server.to_string()).or_default() += 1;
        cx.notify();
        true
    }

    fn end(&mut self, server: &str, lines: &[Line], cx: &mut Context<Self>) {
        for line in lines {
            self.people.busy.remove(&(server.to_string(), line.clone()));
        }
        self.people.changes += 1;
        cx.notify();
    }

    pub(crate) fn change_player(&mut self, server: &str, act: Act, cx: &mut Context<Self>) {
        let (line, kind) = (act.line(), matches!(act, Act::Kick(_)));
        let (doing, kind) = match kind {
            true => (Doing::SendingAway, Kind::Kick),
            false => (Doing::Changing, Kind::Change),
        };
        let lines = [line.clone()];
        if !self.begin(server, &lines, doing, kind, cx) {
            return;
        }
        let backend = self.backend.clone();
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let words = act.done();
            let (ways, came) = make(&backend, &server, act).await;
            let _ = this.update(cx, |model, cx| {
                model.end(&server, &lines, cx);
                model.refresh_asked(cx);
                if model.unseen(&server, &came) {
                    return;
                }
                if came.failure().is_none() {
                    model.say(server, words, line, ways);
                } else {
                    model.not_done(&server, &line, kind, came, cx);
                }
            });
        })
        .detach();
    }

    /// Puts `people` on the whitelist and turns it on once every one of them is
    /// seen on it. With one who cannot be put there it stays off. Each of them
    /// comes with the account if its number can be trusted.
    pub(crate) fn turn_whitelist_on_with(
        &mut self,
        server: &str,
        people: Vec<(String, Option<Account>)>,
        cx: &mut Context<Self>,
    ) {
        let names = people.iter().map(|(name, _)| Line::Player(name.clone()));
        let lines: Vec<Line> = std::iter::once(Line::Whitelist).chain(names).collect();
        if !self.begin(server, &lines, Doing::Changing, Kind::Change, cx) {
            return;
        }
        let backend = self.backend.clone();
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let mut ways = Vec::new();
            // Who could not be put there, and whether for a number that is not
            // known.
            let (mut left, mut no_number) = (Vec::new(), false);
            for (name, known) in people {
                let act = Act::Allow {
                    name: name.clone(),
                    known,
                };
                let (made, came) = make(&backend, &server, act).await;
                ways.extend(made);
                if let Some(kind) = came.failure() {
                    tracing::warn!(server = %server, kind, "cannot put a player on the whitelist");
                    no_number |= matches!(came, Came::NoNumber);
                    left.push(name);
                }
            }
            let came = if left.is_empty() {
                let (made, came) = make(&backend, &server, Act::WhitelistOn(true)).await;
                ways.extend(made);
                Some(came)
            } else {
                None
            };
            let _ = this.update(cx, |model, cx| {
                model.end(&server, &lines, cx);
                match came {
                    Some(came) if model.unseen(&server, &came) => {}
                    Some(came) if came.failure().is_none() => {
                        let words = Some(TURNED_ON.to_string());
                        model.say(server, words, Line::Whitelist, ways);
                    }
                    Some(came) => {
                        model.not_done(&server, &Line::Whitelist, Kind::Change, came, cx);
                    }
                    None if model.window.is_some() => {
                        model.not_turned_on(&server, &left, no_number, cx);
                    }
                    None => {}
                }
            });
        })
        .detach();
    }

    pub(super) fn say(
        &mut self,
        server: String,
        words: Option<String>,
        line: Line,
        ways: Vec<WayBack>,
    ) {
        self.people.said = words.map(|words| Said {
            server,
            words,
            back: (!ways.is_empty()).then_some((line, ways)),
        });
    }

    /// Tells by name who could not be put on the whitelist, for which it stays
    /// off.
    fn not_turned_on(
        &mut self,
        server: &str,
        left: &[String],
        no_number: bool,
        cx: &mut Context<Self>,
    ) {
        let names = left.join(", ");
        let what = format!("{names}{} 넣지 못했습니다.", pages::object(&names));
        let off = self.view_of(server).is_some_and(|view| view.state.is_off());
        let fix = match off && no_number {
            true => no_number_fix(true, false),
            false => "",
        };
        let notices = vec![Notice::new(what, fix)];
        self.tell_of_people(server, "화이트리스트를 켜지 않았습니다", notices, cx);
    }

    /// Takes back what was done to a line, the last change first.
    pub(crate) fn take_back_player(
        &mut self,
        server: &str,
        line: Line,
        ways: Vec<WayBack>,
        cx: &mut Context<Self>,
    ) {
        let lines = [line.clone()];
        if !self.begin(server, &lines, Doing::Changing, Kind::Undo, cx) {
            return;
        }
        let backend = self.backend.clone();
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let mut came = Came::Back(Changed::Done(None));
            for way in ways.into_iter().rev() {
                came = back(backend.undo_people(&server, way).await);
                if came.failure().is_some() {
                    break;
                }
            }
            let _ = this.update(cx, |model, cx| {
                model.end(&server, &lines, cx);
                model.refresh_asked(cx);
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
            // In one line: what the server printed tells no one what to do.
            Came::Back(Changed::NewName) => match kind {
                Kind::Undo => vec![Notice::new(NEW_NAME, "")],
                _ => {
                    title = NEW_NAME;
                    Vec::new()
                }
            },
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
            Came::OtherAccount => {
                title = OTHER_ACCOUNT;
                Vec::new()
            }
            Came::ToldAnother => {
                title = TOLD_ANOTHER;
                Vec::new()
            }
            Came::NoSuchPlayer => vec![Notice::new(
                format!("{NO_SUCH_PLAYER}."),
                "이름을 확인하세요.",
            )],
            Came::NoNumber => {
                let bridged = matches!(line, Line::Player(name) if name.starts_with('.'));
                let fix = no_number_fix(off, bridged);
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

const NEW_NAME: &str = "처음 들어오는 이름은 서버를 끈 뒤 추가할 수 있습니다";

/// Said where what a row gives would go to another one than the row shows.
pub(crate) const OTHER_ACCOUNT: &str = "이 이름은 이제 다른 계정입니다. 이름으로 다시 추가하세요";

/// Said where the number of a name is not the one the launcher of who came
/// told.
const TOLD_ANOTHER: &str = "알려 준 번호와 달라 넣지 않았습니다";

pub(crate) const NO_SUCH_PLAYER: &str = "그런 이름의 계정이 없습니다";

/// What to do where the number of a name cannot be found out.
pub(crate) fn no_number_fix(off: bool, bridged: bool) -> &'static str {
    // A name of a bridge is asked of no one outside.
    match (off, bridged) {
        (true, _) => "서버를 켜고 다시 하세요.",
        (false, true) => "그 사람이 한 번 접속한 뒤 다시 시도하세요.",
        (false, false) => "인터넷 연결을 확인하거나 그 사람이 한 번 접속한 뒤 다시 시도하세요.",
    }
}

/// Makes the change, one step after the other until one does not work. Gives the
/// way back of those that were made: what was so already has none.
async fn make(backend: &Rc<dyn Backend>, server: &str, act: Act) -> (Vec<WayBack>, Came) {
    let edits = match act {
        Act::Kick(name) => return (Vec::new(), back(backend.kick(server, name, None).await)),
        Act::Ban {
            who,
            reason,
            ip: true,
        } => {
            let came = back(backend.ban_with_ip(server, who, reason).await);
            let way = match &came {
                Came::Back(Changed::Done(way)) => way.clone(),
                _ => None,
            };
            return (way.into_iter().collect(), came);
        }
        Act::Allow { name, known } => {
            let found = match known {
                Some(row) => match backend.player_anew(server, row.clone()).await {
                    Ok(Found::Account(who)) if who.uuid != row.uuid => {
                        return (Vec::new(), Came::OtherAccount);
                    }
                    found => found,
                },
                None => backend.find_player(server, name).await,
            };
            match found {
                Ok(Found::Account(who)) => vec![Edit::Allow(who)],
                Ok(Found::NoSuchPlayer) => return (Vec::new(), Came::NoSuchPlayer),
                Ok(Found::StartFirst) => return (Vec::new(), Came::NoNumber),
                Err(error) => return (Vec::new(), Came::Failed(error)),
            }
        }
        Act::Admit { name, claimed } => {
            let found = backend.find_player(server, name.clone()).await;
            let who = match found {
                Ok(Found::Account(who)) => who,
                Ok(Found::NoSuchPlayer) => return (Vec::new(), Came::NoSuchPlayer),
                Ok(Found::StartFirst) => return (Vec::new(), Came::NoNumber),
                Err(error) => return (Vec::new(), Came::Failed(error)),
            };
            // A server without accounts makes the number of the name, which no
            // account has.
            let of_name = [offline_uuid(&who.name), offline_uuid(&name)];
            if who.uuid != claimed && !of_name.contains(&who.uuid) {
                return (Vec::new(), Came::ToldAnother);
            }
            // Off the list first: on the whitelist they would be dropped from it,
            // with no way to bring them back.
            let waited = match backend.forget_asked(server, &name).await {
                Ok(waited) => waited,
                Err(error) => return (Vec::new(), Came::Failed(error)),
            };
            let (ways, came) = put_on(backend, server, vec![Edit::Allow(who)]).await;
            return match came.failure() {
                None => (waited.into_iter().chain(ways).collect(), came),
                Some(_) => {
                    if let Some(waited) = waited {
                        let _ = backend.undo_people(server, waited).await;
                    }
                    (ways, came)
                }
            };
        }
        Act::Add { who, allow, op } => {
            let allow = allow.then(|| Edit::Allow(who.clone()));
            let op = op.then_some(Edit::Op(who));
            allow.into_iter().chain(op).collect()
        }
        Act::Ban { who, reason, .. } => vec![Edit::Ban { who, reason }],
        Act::Op(who) => vec![Edit::Op(who)],
        Act::Deop(who) => vec![Edit::Deop(who)],
        Act::Disallow(who) => vec![Edit::Disallow(who)],
        Act::BanIp { ip, reason } => vec![Edit::BanIp { ip, reason }],
        Act::Pardon(who) => vec![Edit::Pardon(who)],
        Act::PardonIp(ip) => vec![Edit::PardonIp(ip)],
        Act::WhitelistOn(on) => vec![Edit::WhitelistOn(on)],
    };
    put_on(backend, server, edits).await
}

/// Makes these changes of the lists, one after the other until one does not
/// work.
async fn put_on(backend: &Rc<dyn Backend>, server: &str, edits: Vec<Edit>) -> (Vec<WayBack>, Came) {
    let mut ways = Vec::new();
    for edit in edits {
        match back(backend.edit_people(server, edit).await) {
            Came::Back(Changed::Done(way)) => ways.extend(way),
            came => return (ways, came),
        }
    }
    (ways, Came::Back(Changed::Done(None)))
}

fn back(changed: mcsm_core::Result<Changed>) -> Came {
    match changed {
        Ok(changed) => Came::Back(changed),
        Err(error) => Came::Failed(error),
    }
}

//! What stands in the way of playing on a server, and what comes next: the table of the
//! design, in its order. Of all that stands in the way only the first is told, in one
//! line, and the big button says what comes next.

use std::time::Duration;

use mcsm_link::{LoaderKind, State, Who};
use mcsm_ui::bar::format_size;

use crate::{
    account::Out,
    backend::{Manager, Reach, Server},
    fit::{Ask, Plan, Web},
    shown::{Bytes, Failed, Files, Id, Login, Shown, Stage, Step, Update},
};

/// The big button of a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Big {
    SignIn,
    /// It is also the consent to what is fetched.
    Get {
        /// Only fetched, as nobody can play now.
        early: bool,
    },
    Play,
    /// What is done now. It cannot be pressed.
    Busy(&'static str),
    /// Something else comes first.
    Dead,
}

impl Big {
    pub fn word(self) -> &'static str {
        match self {
            Big::SignIn => "로그인",
            Big::Get { early: true } => "미리 받기",
            Big::Get { early: false } => "받고 플레이",
            Big::Play | Big::Dead => "플레이",
            Big::Busy(word) => word,
        }
    }

    pub fn can_be_pressed(self) -> bool {
        matches!(self, Big::SignIn | Big::Get { .. } | Big::Play)
    }
}

/// A button in the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Update,
    /// The launcher has no way to update itself yet.
    CannotUpdate,
    AddLink,
    Again,
    Cancel,
    OpenBrowser,
    StopSignIn,
    OtherAccount,
    OpenProfile,
    OpenXbox,
    CopyName,
    AskAgain,
    OpenPage,
    PutIn,
    PickFile,
    OpenFolder,
    OpenServer(Id),
    CopyLog,
    ShowLog,
    /// Turns the mods of the friend's off, and plays.
    PlayWithout,
}

impl Act {
    pub fn word(&self) -> &'static str {
        match self {
            Act::Update | Act::CannotUpdate => "업데이트",
            Act::AddLink => "링크로 추가",
            Act::Again => "다시 시도",
            Act::Cancel | Act::StopSignIn => "취소",
            Act::OpenBrowser => "다시 열기",
            Act::OtherAccount => "다른 계정으로 로그인",
            Act::OpenProfile => "열기",
            Act::OpenXbox => "Xbox 열기",
            Act::CopyName => "닉네임 복사",
            Act::AskAgain => "다시 확인",
            Act::OpenPage => "CurseForge 열기",
            Act::PutIn => "넣기",
            Act::PickFile => "파일 고르기",
            Act::OpenFolder => "폴더 열기",
            Act::OpenServer(_) => "서버 열기",
            Act::CopyLog => "기록 복사",
            Act::ShowLog => "기록 보기",
            Act::PlayWithout => "내 모드 끄고 플레이",
        }
    }
}

/// What is before the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    None,
    Fail,
    /// Something is waited for.
    Turns,
    /// The text says how many play.
    Players,
    /// So much of all is there, and stands in place of the text.
    Bar(Bytes),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub big: Big,
    pub mark: Mark,
    pub text: String,
    /// How much of the text, from its beginning, is a name: that is cut where there is no
    /// room, and not what is said of it.
    pub name: usize,
    /// At the right, before the buttons.
    pub aside: String,
    pub acts: Vec<Act>,
}

impl Line {
    fn new(big: Big, text: impl Into<String>) -> Line {
        Line {
            big,
            mark: Mark::None,
            text: text.into(),
            name: 0,
            aside: String::new(),
            acts: Vec::new(),
        }
    }

    /// The text begins with this name, which may be in quotes.
    fn named(mut self, name: &str) -> Line {
        let end = self.text.find(name).map_or(0, |at| at + name.len());
        let quote = self.text[end..].starts_with('\'') && self.text.starts_with('\'');
        self.name = end + usize::from(quote);
        self
    }

    fn mark(mut self, mark: Mark) -> Line {
        self.mark = mark;
        self
    }

    fn aside(mut self, aside: impl Into<String>) -> Line {
        self.aside = aside.into();
        self
    }

    fn acts(mut self, acts: impl IntoIterator<Item = Act>) -> Line {
        self.acts = acts.into_iter().collect();
        self
    }

    /// Whether the first button of the line is the one to press: where the big one is
    /// of no use.
    pub fn first_is_main(&self) -> bool {
        let main = |act: &Act| !matches!(act, Act::CannotUpdate | Act::OpenServer(_));
        self.big == Big::Dead && self.mark != Mark::Turns && self.acts.first().is_some_and(main)
    }
}

/// The line of a server that is shown.
pub fn line(shown: &Shown, id: &Id) -> Line {
    match shown.find(id) {
        Some((manager, server)) => At {
            shown,
            id,
            manager,
            server,
        }
        .line(),
        None => Line::new(Big::Dead, ""),
    }
}

struct At<'a> {
    shown: &'a Shown,
    id: &'a Id,
    manager: &'a Manager,
    server: &'a Server,
}

impl At<'_> {
    fn line(&self) -> Line {
        // What is done here goes before all that could be done.
        None.or_else(|| self.playing())
            .or_else(|| self.doing())
            .or_else(|| self.outdated())
            .or_else(|| self.reached())
            .or_else(|| self.signed_in())
            .or_else(|| self.let_in())
            .or_else(|| self.by_hand())
            .or_else(|| self.fetched())
            .or_else(|| self.elsewhere())
            .or_else(|| self.last_time())
            .unwrap_or_else(|| self.calm(self.can_play()))
    }

    fn can_play(&self) -> Big {
        match self.state() {
            Some(State::On) => Big::Play,
            _ => Big::Dead,
        }
    }

    fn state(&self) -> Option<State> {
        self.server.card.as_ref().map(|card| card.state)
    }

    /// Nothing stands in the way, or only the server itself.
    fn calm(&self, big: Big) -> Line {
        let line = match (&self.server.card, self.state()) {
            (Some(card), Some(State::On)) => {
                let players = match card.max {
                    0 => card.online.to_string(),
                    max => format!("{} / {max}", card.online),
                };
                Line::new(big, players).mark(Mark::Players)
            }
            (_, Some(State::Starting)) => Line::new(big, "서버가 켜지는 중입니다"),
            (_, Some(State::Off)) => Line::new(big, "서버가 꺼져 있습니다"),
            // Only while its manager is there it is said to be off.
            _ => Line::new(big, "연결 안 됨"),
        };
        line.aside(kind_and_version(self.server))
    }

    fn playing(&self) -> Option<Line> {
        let playing = self.shown.playing.as_ref()?;
        if playing.id.as_ref() != Some(self.id) {
            return None;
        }
        let big = Big::Busy("게임 중");
        Some(if self.state() == Some(State::Off) {
            Line::new(big, "서버가 꺼졌습니다").mark(Mark::Fail)
        } else if playing.shut_out {
            // It can be tried again once this one has ended.
            Line::new(big, SHUT_OUT).mark(Mark::Fail)
        } else if let Some(by) = &playing.taken {
            let by = by.clone().unwrap_or_default();
            Line::new(big, "음성 채팅이 안 될 수 있습니다").aside(by)
        } else {
            let calm = self.calm(big);
            match self.manager.reach {
                Reach::There { relayed: true } if playing.by_door => calm.aside("중계로 접속 중"),
                _ => calm,
            }
        })
    }

    fn doing(&self) -> Option<Line> {
        let doing = self.shown.doing.as_ref()?;
        if doing.id != *self.id {
            return None;
        }
        Some(match doing.step {
            Step::Checking => Line::new(Big::Busy("확인하는 중"), "바뀐 파일이 있는지 확인하는 중")
                .mark(Mark::Turns)
                .acts([Act::Cancel]),
            Step::Fetching(Bytes { total: 0, .. }) => Line::new(Big::Busy("받는 중"), SIZE)
                .mark(Mark::Turns)
                .acts([Act::Cancel]),
            Step::Fetching(bytes) => Line::new(Big::Busy("받는 중"), so_far(bytes))
                .mark(Mark::Bar(bytes))
                .aside(bytes.left.map(left).unwrap_or_default())
                .acts([Act::Cancel]),
            Step::Preparing | Step::Starting => {
                let text = format!("{} 준비하는 중", self.what_starts());
                let line = Line::new(Big::Busy("켜는 중"), text).mark(Mark::Turns);
                match doing.step {
                    Step::Preparing => line.acts([Act::Cancel]),
                    _ => line,
                }
            }
        })
    }

    fn what_starts(&self) -> &'static str {
        let of = self.shown.of.get(self.id);
        let card = self.server.card.as_ref();
        let card = card.map(|card| match of {
            Some(of) => of.mine.dress(card),
            None => card.clone(),
        });
        match card.and_then(|card| card.loader) {
            Some(loader) => match loader.kind {
                LoaderKind::Fabric => "Fabric",
                LoaderKind::Quilt => "Quilt",
                LoaderKind::Forge => "Forge",
                LoaderKind::NeoForge => "NeoForge",
            },
            None => "마인크래프트",
        }
    }

    /// The launcher itself is too old.
    fn outdated(&self) -> Option<Line> {
        if self.manager.reach != Reach::Outdated(Who::Launcher) {
            return None;
        }
        Some(match &self.shown.update {
            // Nothing is worked on while the game is waited for.
            Update::Fetched(_) if self.shown.playing.is_some() => {
                Line::new(Big::Dead, AFTER_THE_GAME)
            }
            Update::Fetching(_) | Update::Fetched(_) => {
                Line::new(Big::Dead, "업데이트 받는 중").mark(Mark::Turns)
            }
            Update::Failed(_) => Line::new(Big::Dead, "업데이트를 받지 못했습니다")
                .mark(Mark::Fail)
                .acts([Act::Update]),
            Update::Never => Line::new(Big::Dead, OLD_LAUNCHER).acts([Act::CannotUpdate]),
            _ => Line::new(Big::Dead, OLD_LAUNCHER).acts([Act::Update]),
        })
    }

    /// The link, and the PC of the server's owner.
    fn reached(&self) -> Option<Line> {
        Some(match self.manager.reach {
            Reach::There { .. } => return None,
            Reach::Refused => Line::new(Big::Dead, REFUSED).acts([Act::AddLink]),
            Reach::Outdated(_) => Line::new(Big::Dead, OLD_MANAGER).acts([Act::Again]),
            Reach::Away if self.shown.offline => Line::new(Big::Dead, OFFLINE).acts([Act::Again]),
            Reach::Away => Line::new(Big::Dead, AWAY).acts([Act::Again]),
            Reach::Connecting => Line::new(Big::Dead, "연결하는 중").mark(Mark::Turns),
        })
    }

    fn signed_in(&self) -> Option<Line> {
        // Signing in comes next once the page that helps was opened.
        let big = match self.shown.helped {
            true => Big::SignIn,
            false => Big::Dead,
        };
        let out = match self.shown.login {
            Login::In => return None,
            Login::Asking => {
                let line = Line::new(Big::Busy("로그인 중"), "브라우저에서 로그인하세요");
                return Some(
                    line.mark(Mark::Turns)
                        .acts([Act::OpenBrowser, Act::StopSignIn]),
                );
            }
            Login::Out(out) => out,
        };
        Some(match out {
            None | Some(Out::Expired) => {
                Line::new(Big::SignIn, "마이크로소프트 계정으로 로그인하세요")
            }
            Some(Out::NotSignedIn | Out::Broken) => {
                Line::new(Big::SignIn, "로그인하지 못했습니다").mark(Mark::Fail)
            }
            // It is told so too of one that has the game by Game Pass and was never
            // in the official launcher.
            Some(Out::NotOwned) => Line::new(Big::Dead, NOT_OWNED).acts([Act::OtherAccount]),
            Some(Out::NoName) => {
                Line::new(big, "마인크래프트 닉네임을 먼저 정하세요").acts([Act::OpenProfile])
            }
            Some(Out::XboxRefused) => {
                Line::new(big, "Xbox에서 이 계정을 막았습니다").acts([Act::OpenXbox])
            }
            Some(Out::NoNet) => {
                Line::new(Big::Dead, "로그인을 확인할 수 없습니다").acts([Act::Again])
            }
        })
    }

    fn let_in(&self) -> Option<Line> {
        let card = self.server.card.as_ref()?;
        (card.let_in == Some(false)).then(|| {
            Line::new(
                Big::Dead,
                "아직 화이트리스트에 없습니다. 서버 주인에게 닉네임을 알려 주세요",
            )
            .acts([Act::CopyName, Act::AskAgain])
        })
    }

    fn plan(&self) -> Option<&Plan> {
        match &self.shown.of.get(self.id)?.files {
            Files::Known(known) => Some(&known.plan),
            _ => None,
        }
    }

    fn by_hand(&self) -> Option<Line> {
        let web = first_by_hand(self.plan()?)?;
        let hand = self.shown.of.get(self.id)?.hand.as_ref();
        let stage = hand.filter(|hand| hand.sha512 == web.sha512);
        let title = &web.title;
        Some(match stage.map(|hand| &hand.stage) {
            None => {
                let text = format!("{} 웹 페이지에서 받아야 합니다", with(title, "은", "는"));
                Line::new(Big::Dead, text)
                    .named(title)
                    .acts([Act::OpenPage])
            }
            Some(Stage::Waiting) => {
                let text = format!("{} 기다리는 중", with(title, "을", "를"));
                Line::new(Big::Dead, text)
                    .named(title)
                    .mark(Mark::Turns)
                    .acts([Act::OpenPage])
            }
            Some(Stage::Came(file)) => {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                Line::new(Big::Dead, name)
                    .aside("방금 받음")
                    .acts([Act::PutIn])
            }
            Some(Stage::Missing) => Line::new(Big::Dead, "받은 파일을 찾을 수 없습니다")
                .acts([Act::PickFile, Act::OpenPage]),
        })
    }

    /// What is still to come, and why it did not the last time.
    fn fetched(&self) -> Option<Line> {
        let of = self.shown.of.get(self.id)?;
        let early = self.state() != Some(State::On) || self.shown.playing.is_some();
        let get = Big::Get { early };
        // One that was fitted is looked at again by [플레이].
        let next = match (&of.files, of.fitted) {
            // What was agreed to and did not come goes on.
            _ if matches!(of.failed, Some(Failed::Broken(_) | Failed::Disk(_))) => get,
            (Files::Known(known), _) if !known.asks() => self.can_play(),
            (Files::Unknown | Files::Failed, true) => self.can_play(),
            _ => get,
        };
        // One at a time: what is fetched next waits.
        if next == get
            && let Some(other) = self.doing_elsewhere()
        {
            return Some(other);
        }
        // Nobody agrees to a size that is not told, also where only the game itself is still
        // to come.
        let broke = matches!(of.failed, Some(Failed::Broken(_) | Failed::Disk(_)));
        let game = match &of.files {
            Files::Known(_) if self.shown.playing.is_some() => Some(0),
            Files::Known(known) => known.game_bytes,
            _ => None,
        };
        let lacks = match &of.files {
            Files::Failed if broke => Some(unchecked()),
            _ if broke && game.is_none() => Some(Line::new(Big::Dead, SIZE)),
            _ => self.asks(get).filter(|line| line.big == Big::Dead),
        };
        let lacks = lacks.filter(|_| next == get);
        let next = lacks.as_ref().map_or(next, |line| line.big);
        let failed = |text: String| Line::new(next, text).mark(Mark::Fail);
        if let Some(why) = &of.failed {
            // Where nothing else tells how much is to come.
            let all = match (&of.files, game) {
                (Files::Known(known), Some(_)) => whole(&known.plan, game).unwrap_or_default(),
                _ => String::new(),
            };
            let mut line = match why {
                Failed::Broken(bytes) => {
                    let line = failed("받다가 끊겼습니다".into());
                    match bytes.total {
                        0 => line.aside(all),
                        _ => line.aside(so_far(*bytes)),
                    }
                }
                Failed::Disk(Some(need)) => {
                    let need = format_size(*need);
                    failed(format!("디스크 공간이 {need} 모자랍니다")).acts([Act::OpenFolder])
                }
                Failed::Disk(None) => {
                    let line = failed("디스크 공간이 모자랍니다".into()).aside(all);
                    line.acts([Act::OpenFolder])
                }
                Failed::Files => unchecked(),
                Failed::LoaderTooOld => failed("이 버전의 Forge는 런처로 켤 수 없습니다".into()),
                Failed::Differs(name) => {
                    let text = format!("{} 달라서 켤 수 없습니다", with(name, "이", "가"));
                    failed(text).named(name).acts([Act::OpenFolder])
                }
                Failed::Folder => failed("이 폴더 이름으로는 게임을 켤 수 없습니다".into()),
                Failed::FolderTaken => {
                    failed("이 폴더는 쓸 수 없습니다. 다른 폴더를 고르세요".into())
                }
                Failed::TooLong => {
                    failed("게임에 넘길 내용이 너무 깁니다. JVM 옵션을 줄여 주세요".into())
                }
                Failed::GameOpen => failed("게임이 이미 켜져 있습니다".into()),
                // Of a server that was fitted it is told last, see `last_time`.
                Failed::Way if self.state() == Some(State::On) && self.asks(get).is_some() => {
                    failed(NO_WAY.into()).acts([Act::Again])
                }
                // The manager is there by now. The others are told only once nothing else
                // stands in the way.
                Failed::Away | Failed::Way | Failed::Crash | Failed::ShutOut => {
                    return self.asks(get);
                }
            };
            for act in lacks.map(|line| line.acts).unwrap_or_default() {
                if !line.acts.contains(&act) {
                    line.acts.push(act);
                }
            }
            return Some(line);
        }
        self.asks(get)
    }

    fn asks(&self, get: Big) -> Option<Line> {
        let of = self.shown.of.get(self.id)?;
        let known = match &of.files {
            Files::Known(known) => known,
            Files::Failed if !of.fitted => return Some(unchecked()),
            Files::Unknown if !of.fitted => {
                return Some(Line::new(Big::Dead, SIZE).mark(Mark::Turns));
            }
            _ => return None,
        };
        match &known.plan.ask {
            Ask::Nothing => None,
            Ask::First => {
                // The files of the game cannot be had while one runs.
                let game = match self.shown.playing {
                    Some(_) => Some(0),
                    None => known.game_bytes,
                };
                let size = game.map(|_| whole(&known.plan, game).unwrap_or(format_size(0)));
                let size = size.unwrap_or(SIZE.to_string());
                let sent = match known.plan.from_host.len() {
                    0 => String::new(),
                    many => format!("{many}개는 서버 주인이 보냄, "),
                };
                // Nobody agrees to a size that is not told.
                let big = match game {
                    Some(_) => get,
                    None => Big::Dead,
                };
                Some(Line::new(big, "처음 받는 서버입니다").aside(format!("{sent}{size}")))
            }
            Ask::NewFromHost(names) => {
                let game = match self.shown.playing {
                    Some(_) => Some(0),
                    None => known.game_bytes,
                };
                let size = whole(&known.plan, game);
                let size = size.map(|size| format!(", {size}")).unwrap_or_default();
                let text = format!("새 모드 {}개", names.len());
                Some(Line::new(get, text).aside(format!("서버 주인이 보냄{size}")))
            }
        }
    }

    /// Another server has the game or the work.
    fn elsewhere(&self) -> Option<Line> {
        if let Some(playing) = &self.shown.playing {
            let big = Big::Busy("게임 중");
            return Some(match &playing.id {
                Some(id) => Line::new(big, format!("'{}'에서 게임 중", self.shown.name(id)))
                    .named(self.shown.name(id))
                    .acts([Act::OpenServer(id.clone())]),
                None => Line::new(big, "다른 서버에서 게임 중"),
            });
        }
        self.doing_elsewhere()
    }

    fn doing_elsewhere(&self) -> Option<Line> {
        let doing = self.shown.doing.as_ref()?;
        let (big, what) = match doing.step {
            Step::Checking => ("확인하는 중", "확인 중"),
            Step::Fetching(_) => ("받는 중", "받는 중"),
            Step::Preparing | Step::Starting => ("켜는 중", "게임 켜는 중"),
        };
        let name = self.shown.name(&doing.id);
        let line = Line::new(Big::Busy(big), format!("'{name}' {what}")).named(name);
        Some(line.acts([Act::OpenServer(doing.id.clone())]))
    }

    /// How the game ended.
    fn last_time(&self) -> Option<Line> {
        if self.state() != Some(State::On) {
            return None;
        }
        let of = self.shown.of.get(self.id)?;
        let without = of.mine.has_mods_on().then_some(Act::PlayWithout);
        Some(match of.failed {
            Some(Failed::Crash) => Line::new(Big::Play, "게임이 오류로 끝났습니다")
                .mark(Mark::Fail)
                .acts(without.into_iter().chain([Act::CopyLog, Act::ShowLog])),
            Some(Failed::Way) => Line::new(Big::Play, NO_WAY)
                .mark(Mark::Fail)
                .acts([Act::Again]),
            Some(Failed::ShutOut) => Line::new(Big::Play, SHUT_OUT)
                .mark(Mark::Fail)
                .acts([Act::Again]),
            _ => return None,
        })
    }
}

const SIZE: &str = "파일 크기 확인 중";
const SHUT_OUT: &str = "서버에 들어가지 못했습니다";
const NO_WAY: &str = "서버에 연결하지 못했습니다";
pub const AWAY: &str = "서버 주인의 PC에 연결할 수 없습니다";
pub const OFFLINE: &str = "인터넷에 연결되어 있지 않습니다";
pub const REFUSED: &str = "이 링크는 더 쓸 수 없습니다. 새 링크를 받으세요";
pub const OLD_LAUNCHER: &str = "런처를 업데이트해야 합니다";
/// A new version is fetched, and takes this one's place with the end of the game.
pub const AFTER_THE_GAME: &str = "게임이 끝나면 업데이트합니다";
pub const OLD_MANAGER: &str = "서버 주인이 업데이트해야 합니다";
pub const NOT_KEPT: &str = "저장하지 못했습니다. 디스크의 남은 공간을 확인해 주세요.";
const NOT_OWNED: &str = "이 계정에는 마인크래프트가 없습니다. Game Pass면 기본 런처를 한 번 켜세요";

fn unchecked() -> Line {
    Line::new(Big::Dead, "파일을 확인하지 못했습니다")
        .mark(Mark::Fail)
        .acts([Act::Again])
}

/// The first file the game may not be without that the friend has to download.
pub fn first_by_hand(plan: &Plan) -> Option<&Web> {
    plan.by_hand.iter().find(|web| web.must)
}

/// How much comes in all, with these bytes of the game itself: what is known of it, and
/// that it is more where not all is known. `None` where nothing is known to come.
fn whole(plan: &Plan, game: Option<u64>) -> Option<String> {
    let known = plan.bytes + game.unwrap_or(0);
    let size = (known > 0).then(|| format_size(known))?;
    Some(match plan.more || game.is_none() {
        true => format!("{size} 이상"),
        false => format!("모두 {size}"),
    })
}

/// The kind of a server and its version of the game, such as `Fabric 26.4.1`.
pub fn kind_and_version(server: &Server) -> String {
    format!("{:?} {}", server.kind, server.game)
}

/// "228 / 598 MB"
pub fn so_far(bytes: Bytes) -> String {
    let mb = |bytes: u64| (bytes as f64 / 1048576.).round() as u64;
    let total = mb(bytes.total).max(1);
    format!("{} / {total} MB", mb(bytes.done).min(total))
}

fn left(time: Duration) -> String {
    match time.as_secs() {
        0..20 => "곧 끝남".to_string(),
        seconds => format!("{}분 남음", seconds.div_ceil(60)),
    }
}

/// A name with the particle that says to or as whom.
pub fn to(name: &str) -> String {
    let read = name.trim_end_matches(|c: char| !c.is_alphanumeric());
    let flows = match read.chars().last() {
        Some(last @ '가'..='힣') => (last as u32 - '가' as u32) % 28 == 8,
        Some(last) => "lrLR178".contains(last),
        None => false,
    };
    match flows {
        true => format!("{name}로"),
        false => with(name, "으로", "로"),
    }
}

/// A name with the particle that fits its end. An ending that is not read aloud, and
/// letters of no script the rule is for, are taken as they are commonly read.
pub fn with(name: &str, closed: &str, open: &str) -> String {
    let read = name.trim_end_matches(|c: char| !c.is_alphanumeric());
    let is_closed = match read.chars().last() {
        Some(last @ '가'..='힣') => (last as u32 - '가' as u32) % 28 != 0,
        Some(last) => "lmnrLMNR013678".contains(last),
        None => false,
    };
    format!("{name}{}", if is_closed { closed } else { open })
}

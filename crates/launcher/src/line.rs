//! What stands in the way of playing on a server, and what comes next: the table of the
//! design, in its order. Of all that stands in the way only the first is told, in one
//! line, and the big button says what comes next.

use std::time::Duration;

use mcsm_link::{State, Who};
use mcsm_ui::bar::format_size;

use crate::{
    account::Out,
    backend::{Manager, Reach, Server},
    fit::{Ask, Lacks, Plan, Web},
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
    /// [`Big::Get`], once it is known how much that is. It cannot be pressed.
    Sizing {
        early: bool,
    },
    /// What is done now. It cannot be pressed.
    Busy(&'static str),
    /// Something else comes first.
    Dead,
}

impl Big {
    pub fn word(self) -> &'static str {
        match self {
            Big::SignIn => "로그인",
            Big::Get { early: true } | Big::Sizing { early: true } => "미리 받기",
            Big::Get { early: false } | Big::Sizing { early: false } => "받고 플레이",
            Big::Play | Big::Dead => "플레이",
            Big::Busy(word) => word,
        }
    }

    /// Whether it says that it plays.
    pub fn plays(self) -> bool {
        match self {
            Big::Play | Big::Dead => true,
            Big::Get { early } | Big::Sizing { early } => !early,
            Big::SignIn | Big::Busy(_) => false,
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
    /// The same, after it did not work.
    UpdateAgain,
    StopUpdate,
    /// The launcher cannot update itself: the page with its setup.
    GetSetup,
    AddLink,
    Again,
    Cancel,
    OpenBrowser,
    StopSignIn,
    OtherAccount,
    OpenProfile,
    OpenXbox,
    /// Where a parent allows the account of a child.
    OpenFamily,
    /// Says what to do for who has the game by Game Pass.
    GamePass,
    CopyName,
    OpenPage,
    PutIn,
    PickFile,
    OpenFolder,
    ChangeFolder,
    /// The page of Windows for its updates, among them the graphics driver.
    UpdateWindows,
    /// The page of Windows that tells what takes the room.
    FreeSpace,
    OpenServer(Id),
    CopyLog,
    ShowLog,
    /// Turns the mods of the friend's off, and plays.
    PlayWithout,
}

impl Act {
    /// For the id of its button: of two with the same word each has its own, so that a press
    /// that began on one does nothing on the other. `why` is the text it stands with, as
    /// what is tried again is what that tells of.
    pub fn key(&self, why: &str) -> String {
        match self {
            Act::Again => format!("{self:?}-{why}"),
            Act::OpenServer(id) => format!("OpenServer-{}", id.server),
            _ => format!("{self:?}"),
        }
    }

    pub fn word(&self) -> &'static str {
        match self {
            Act::Update => "업데이트",
            Act::GetSetup => "설치 파일 받기",
            Act::AddLink => "링크로 추가",
            Act::Again | Act::UpdateAgain => "다시 시도",
            Act::Cancel | Act::StopSignIn | Act::StopUpdate => "취소",
            Act::OpenBrowser => "다시 열기",
            Act::OtherAccount => "다른 계정으로 로그인",
            Act::OpenProfile => "minecraft.net 열기",
            Act::OpenXbox => "Xbox 열기",
            Act::OpenFamily => "가족 설정 열기",
            Act::GamePass => "Game Pass",
            Act::CopyName => "닉네임 복사",
            Act::OpenPage => "CurseForge 열기",
            Act::PutIn => "넣기",
            Act::PickFile => "파일 고르기",
            Act::OpenFolder => "폴더 열기",
            Act::ChangeFolder => "폴더 바꾸기",
            Act::UpdateWindows => "Windows 업데이트 열기",
            Act::FreeSpace => "저장 공간 정리",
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
        let main = |act: &Act| {
            let beside = matches!(act, Act::OpenServer(_) | Act::CopyLog | Act::StopUpdate);
            !beside
        };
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

/// What a manager that is not reached stands in the way with: this launcher that is too old,
/// the link, or the PC of the server's owner.
pub fn of_manager(shown: &Shown, reach: Reach) -> Option<Line> {
    let fault = |text| Line::new(Big::Dead, text).mark(Mark::Fail);
    Some(match reach {
        Reach::There { .. } => return None,
        Reach::Outdated(Who::Launcher) => outdated(shown),
        Reach::Refused => fault(REFUSED).acts([Act::AddLink]),
        Reach::Outdated(Who::Manager) => {
            Line::new(Big::Dead, "서버 주인에게 업데이트하라고 알려 주세요").acts([Act::Again])
        }
        Reach::Away if shown.offline => fault("인터넷에 연결되어 있지 않습니다").acts([Act::Again]),
        Reach::Away => fault("서버 주인의 PC에 연결할 수 없습니다").acts([Act::Again]),
        Reach::Connecting => Line::new(Big::Dead, "서버 주인의 PC에 연결하는 중").mark(Mark::Turns),
    })
}

/// What a new version that is fetched waits for.
pub fn waits_for(shown: &Shown) -> Option<&'static str> {
    if shown.playing.is_some() {
        Some("게임이 끝나면 업데이트합니다")
    } else if shown.doing.is_some() {
        Some("받은 뒤 업데이트합니다")
    } else if matches!(shown.login, Login::Asking | Login::Checking) {
        Some("로그인이 끝나면 업데이트합니다")
    } else if shown.writes > 0 {
        Some("저장이 끝나면 업데이트합니다")
    } else if shown.covered {
        Some("창을 닫으면 업데이트합니다")
    } else if shown.typed {
        Some("입력한 내용이 저장되면 업데이트합니다")
    } else {
        None
    }
}

/// The launcher itself is too old.
fn outdated(shown: &Shown) -> Line {
    match &shown.update {
        Update::Fetched(_) => match waits_for(shown) {
            Some(waits) => Line::new(Big::Dead, waits).acts([Act::StopUpdate]),
            None => Line::new(Big::Dead, SOON_BACK).mark(Mark::Turns),
        },
        Update::Fetching(_, bytes) if bytes.total > 0 => Line::new(Big::Dead, so_far(*bytes))
            .mark(Mark::Bar(*bytes))
            .aside(FETCHES_UPDATE)
            .acts([Act::StopUpdate]),
        Update::Fetching(..) => Line::new(Big::Dead, FETCHES_UPDATE)
            .mark(Mark::Turns)
            .acts([Act::StopUpdate]),
        Update::Failed(_) => Line::new(Big::Dead, NOT_UPDATED)
            .mark(Mark::Fail)
            .acts([Act::UpdateAgain]),
        // [업데이트] was pressed and could not even look: said, so that the press
        // is not taken to have done nothing.
        Update::NotFound => Line::new(Big::Dead, NOT_LOOKED)
            .mark(Mark::Fail)
            .acts([Act::UpdateAgain]),
        Update::Never => Line::new(Big::Dead, SET_UP_ANEW).acts([Act::GetSetup]),
        _ => Line::new(Big::Dead, "런처를 업데이트해야 합니다").acts([Act::Update]),
    }
}

/// What the account stands in the way with.
pub fn of_account(shown: &Shown) -> Option<Line> {
    // Signing in comes next once the page that helps was opened.
    let big = match shown.helped {
        true => Big::SignIn,
        false => Big::Dead,
    };
    let out = match shown.login {
        Login::In => return None,
        Login::Asking => {
            let line = Line::new(Big::Busy("로그인 중"), "브라우저에서 로그인하세요");
            return Some(
                line.mark(Mark::Turns)
                    .acts([Act::OpenBrowser, Act::StopSignIn]),
            );
        }
        Login::Checking => {
            let line = Line::new(Big::Busy("확인하는 중"), "로그인 확인하는 중");
            return Some(line.mark(Mark::Turns).acts([Act::StopSignIn]));
        }
        Login::Out(out) => out,
    };
    Some(match out {
        None | Some(Out::Expired) => {
            Line::new(Big::SignIn, "마인크래프트를 산 계정으로 로그인하세요")
        }
        Some(Out::NotSignedIn | Out::Broken) => {
            Line::new(Big::SignIn, "로그인하지 못했습니다").mark(Mark::Fail)
        }
        // One that has the game by Game Pass has it only once its app was opened.
        Some(Out::NotOwned) if shown.helped => Line::new(
            Big::SignIn,
            "마인크래프트 앱을 한 번 켠 뒤 다시 로그인하세요",
        ),
        Some(Out::NotOwned) => Line::new(Big::Dead, NOT_OWNED)
            .mark(Mark::Fail)
            .acts([Act::OtherAccount, Act::GamePass]),
        Some(Out::NoName) => {
            Line::new(big, "마인크래프트 닉네임을 먼저 정하세요").acts([Act::OpenProfile])
        }
        Some(Out::NoXbox) => Line::new(big, "Xbox 프로필을 먼저 만드세요").acts([Act::OpenXbox]),
        Some(Out::Child) => {
            Line::new(big, "보호자가 이 계정을 허락해야 합니다").acts([Act::OpenFamily])
        }
        Some(Out::Age) => Line::new(big, "Xbox에서 나이를 확인해 주세요").acts([Act::OpenXbox]),
        Some(Out::XboxRefused) => Line::new(big, "Xbox에서 이 계정을 막았습니다")
            .mark(Mark::Fail)
            .acts([Act::OpenXbox]),
        Some(Out::NoNet) => Line::new(Big::Dead, "인터넷이 안 돼 로그인을 확인할 수 없습니다")
            .mark(Mark::Fail)
            .acts([Act::Again]),
        Some(Out::NotNow) => Line::new(Big::Dead, "로그인을 확인할 수 없습니다")
            .mark(Mark::Fail)
            .acts([Act::Again]),
    })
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
            .or_else(|| of_manager(self.shown, self.manager.reach))
            .or_else(|| of_account(self.shown))
            .or_else(|| self.let_in())
            .or_else(|| self.by_hand())
            .or_else(|| self.fetched())
            .or_else(|| self.elsewhere())
            .or_else(|| self.last_time())
            .or_else(|| self.left_out())
            .or_else(|| self.lacking(self.can_play()))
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

    /// The game goes without a file. Said once, as nothing is to be done about it.
    fn left_out(&self) -> Option<Line> {
        let left_out = self.shown.of.get(self.id)?.left_out.as_ref()?;
        let list = self.server.card.as_ref()?.list;
        let first = left_out.files.first()?;
        if left_out.told || left_out.list != list {
            return None;
        }
        let text = match left_out.files.len() - 1 {
            0 => gone(first),
            more => format!(
                "{} 외 {more}개를 더 이상 받을 수 없습니다",
                shown_name(first)
            ),
        };
        Some(Line::new(self.can_play(), text).named(shown_name(first)))
    }

    /// Something is needed and does not come. It may be tried all the same, as the
    /// friend can have it among their own mods.
    fn lacking(&self, big: Big) -> Option<Line> {
        match self.plan()?.lacking {
            Lacks::Nothing => None,
            Lacks::Newer => Some(Line {
                big,
                ..outdated(self.shown)
            }),
            Lacks::Owner(many) => {
                let many = many.map(|many| format!(" {many}개")).unwrap_or_default();
                // "파일을", and "파일 3개를".
                let of = if many.is_empty() { "을" } else { "를" };
                let text =
                    format!("필요한 파일{many}{of} 받을 수 없습니다. 서버 주인에게 알려 주세요");
                Some(Line::new(big, text).mark(Mark::Fail))
            }
        }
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
            // That it is off is said beside its name.
            (_, Some(State::Off)) => Line::new(big, "서버 주인이 켜면 들어갈 수 있습니다"),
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
            let named = by.is_some();
            let by = by.as_deref().unwrap_or("다른 프로그램");
            let text = format!("{by} 때문에 음성 채팅이 안 될 수 있습니다");
            // One without a name cannot be ended.
            let text = match named {
                true => format!("{text}. 끄고 다시 플레이하세요"),
                false => text,
            };
            Line::new(big, text).named(by)
        } else {
            let calm = self.calm(big);
            match self.manager.reach {
                Reach::There { relayed: true } if playing.by_door => calm.aside("느릴 수 있습니다"),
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
            Step::Preparing => {
                let line = Line::new(Big::Busy("켜는 중"), "게임 준비하는 중").mark(Mark::Turns);
                line.acts([Act::Cancel])
            }
            Step::Starting => {
                let text = match doing.slow {
                    true => "게임 켜는 중. 처음에는 몇 분 걸립니다",
                    false => "게임 켜는 중",
                };
                Line::new(Big::Busy("켜는 중"), text).mark(Mark::Turns)
            }
        })
    }

    fn let_in(&self) -> Option<Line> {
        let card = self.server.card.as_ref()?;
        (card.let_in == Some(false)).then(|| {
            Line::new(
                Big::Dead,
                "서버 주인이 아직 들여보내지 않았습니다. 닉네임을 알려 주세요",
            )
            // Nothing asks again by hand: the work does, see `Inner::ask_who`.
            .acts([Act::CopyName])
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
                // It can be there already, in another folder.
                Line::new(Big::Dead, "CurseForge에서 Download를 누르세요")
                    .mark(Mark::Turns)
                    .acts([Act::PickFile, Act::OpenPage])
            }
            Some(Stage::Came(file)) => {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                // It goes in by itself.
                Line::new(Big::Dead, shown_name(&name))
                    .aside("방금 받음")
                    .mark(Mark::Turns)
            }
            Some(Stage::Missing) => Line::new(Big::Dead, "받은 파일을 찾을 수 없습니다")
                .mark(Mark::Fail)
                .acts([Act::PickFile, Act::OpenPage]),
            // The same one is put in once there is room.
            Some(Stage::NotStored(_)) => Line::new(Big::Dead, NOT_KEPT)
                .mark(Mark::Fail)
                .acts([Act::PutIn, Act::PickFile]),
            Some(Stage::Wrong) => {
                let pack = self.shown.of.get(self.id)?.pack.as_ref();
                let file = pack.and_then(|pack| {
                    let mut files = pack.files.iter();
                    files.find(|file| file.sha512 == web.sha512)
                });
                let name = file.map_or(&**title, |file| shown_name(&file.name));
                Line::new(Big::Dead, format!("{name} 파일이 아닙니다"))
                    .named(name)
                    .mark(Mark::Fail)
                    .acts([Act::PickFile, Act::OpenPage])
            }
        })
    }

    /// What is still to come, and why it did not the last time.
    fn fetched(&self) -> Option<Line> {
        let of = self.shown.of.get(self.id)?;
        let early = self.state() != Some(State::On) || self.shown.playing.is_some();
        let get = Big::Get { early };
        let sizing = Big::Sizing { early };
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
            _ if broke && game.is_none() => Some(Line::new(sizing, SIZE)),
            _ => self.asks(get).filter(|line| !line.big.can_be_pressed()),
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
                    failed(format!("디스크 공간이 {need} 모자랍니다")).acts([Act::FreeSpace])
                }
                Failed::Disk(None) => {
                    let line = failed("디스크 공간이 모자랍니다".into()).aside(all);
                    line.acts([Act::FreeSpace])
                }
                Failed::Gone(file, _) => failed(gone(file)).named(shown_name(file)).aside(all),
                Failed::Files => again(OF_THE_SERVER),
                Failed::Game => again(NOT_READY),
                Failed::Blocked => again(BLOCKED),
                // It ends the same way each time, whatever the friend does.
                Failed::LoaderTooOld => {
                    return Some(Line::new(Big::Dead, NOT_BY_US).mark(Mark::Fail));
                }
                Failed::UserName => {
                    failed("Windows 사용자 이름 때문에 게임을 켤 수 없습니다".into())
                }
                Failed::Differs(file) => {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    let text = format!("{} 지우고 다시 플레이하세요", with(&name, "을", "를"));
                    failed(text).named(&name).acts([Act::OpenFolder])
                }
                // Only another folder helps.
                Failed::Folder | Failed::FolderTaken => {
                    let text = match why {
                        Failed::Folder => "이 폴더 이름으로는 게임을 켤 수 없습니다",
                        _ => "이 폴더는 쓸 수 없습니다. 다른 폴더를 고르세요",
                    };
                    let line = Line::new(Big::Dead, text).mark(Mark::Fail);
                    return Some(line.acts([Act::ChangeFolder]));
                }
                Failed::TooLong => {
                    let help = match of.own.jvm {
                        Some(_) => "JVM 옵션을 줄여 주세요",
                        None => "서버 주인에게 알려 주세요",
                    };
                    failed(format!("게임에 넘길 내용이 너무 깁니다. {help}"))
                }
                Failed::GameOpen => failed("켜져 있는 게임을 끄고 다시 누르세요".into()),
                // Of a server that was fitted it is told last, see `last_time`.
                Failed::Way if self.state() == Some(State::On) && self.asks(get).is_some() => {
                    failed(NO_WAY.into())
                }
                // The manager is there by now. The others are told only once nothing else
                // stands in the way.
                Failed::Away
                | Failed::Way
                | Failed::Crash
                | Failed::Graphics
                | Failed::Memory
                | Failed::ShutOut => {
                    return self.asks(get);
                }
            };
            for act in lacks.map(|line| line.acts).unwrap_or_default() {
                if !line.acts.contains(&act) {
                    line.acts.push(act);
                }
            }
            // Why the big button cannot be pressed for now.
            if matches!(line.big, Big::Sizing { .. }) {
                line.aside = SIZE.into();
            }
            return Some(line);
        }
        self.asks(get)
    }

    fn asks(&self, get: Big) -> Option<Line> {
        let of = self.shown.of.get(self.id)?;
        let sizing = match get {
            Big::Get { early } => Big::Sizing { early },
            other => other,
        };
        let known = match &of.files {
            Files::Known(known) => known,
            Files::Failed if !of.fitted => return Some(unchecked()),
            Files::Unknown if !of.fitted => {
                return Some(Line::new(sizing, SIZE).mark(Mark::Turns));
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
                let (big, mark) = match game {
                    Some(_) => (get, Mark::None),
                    None => (sizing, Mark::Turns),
                };
                let line = match self.lacking(big) {
                    // The update is on its way, and what is asked is asked after it.
                    Some(line) if !matches!(line.mark, Mark::None | Mark::Fail) => {
                        return Some(Line {
                            big: Big::Dead,
                            ..line
                        });
                    }
                    Some(line) if mark == Mark::None => line,
                    Some(line) => line.mark(mark),
                    None => Line::new(big, "처음 받는 서버입니다").mark(mark),
                };
                // What is agreed to is told in any case.
                Some(line.aside(format!("{sent}{size}")))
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
        // One that is listed no more has no name, and no page to lead to.
        if self.shown.find(&doing.id).is_none() {
            return Some(Line::new(Big::Busy(big), what));
        }
        let name = self.shown.name(&doing.id);
        let line = Line::new(Big::Busy(big), format!("'{name}' {what}")).named(name);
        Some(line.acts([Act::OpenServer(doing.id.clone())]))
    }

    /// How the game ended.
    fn last_time(&self) -> Option<Line> {
        let is_on = self.state() == Some(State::On);
        let of = self.shown.of.get(self.id)?;
        let without = is_on && of.mine.has_mods_on();
        let ended = |text| Line::new(self.can_play(), text).mark(Mark::Fail);
        // The big button tries it again.
        Some(match of.failed {
            // Often it ends so because the server went off. The friend's own mods come
            // before the owner, who can do nothing about them.
            Some(Failed::Crash) if without => {
                ended(BROKE).acts([Act::PlayWithout, Act::CopyLog, Act::ShowLog])
            }
            Some(Failed::Crash) => {
                ended("게임이 오류로 끝났습니다. 서버 주인에게 기록을 보내 주세요")
                    .acts([Act::CopyLog, Act::ShowLog])
            }
            Some(Failed::Graphics) => {
                ended("그래픽 드라이버를 업데이트하세요").acts([Act::UpdateWindows])
            }
            Some(Failed::Memory) => {
                ended("메모리가 모자랍니다. 다른 프로그램을 닫고 다시 플레이하세요")
                    .acts(without.then_some(Act::PlayWithout))
            }
            _ if !is_on => return None,
            Some(Failed::Way) => ended(NO_WAY),
            // What is lacking says why, if something is.
            Some(Failed::ShutOut) if self.plan().is_none_or(|it| it.lacking == Lacks::Nothing) => {
                ended(SHUT_OUT)
            }
            _ => return None,
        })
    }
}

pub(crate) const SIZE: &str = "파일 크기 확인 중";
const BROKE: &str = "게임이 오류로 끝났습니다";
const OF_THE_SERVER: &str = "서버 파일에 문제가 있습니다. 서버 주인에게 알려 주세요";
const NOT_READY: &str = "게임을 준비하지 못했습니다";
const BLOCKED: &str = "다른 프로그램이 파일을 막았습니다. 백신을 확인하세요";
const NOT_BY_US: &str = "이 서버는 런처로 들어갈 수 없습니다. 서버 주인에게 알려 주세요";
const SHUT_OUT: &str = "서버에 들어가지 못했습니다";
const NO_WAY: &str = "서버에 연결하지 못했습니다";
pub const REFUSED: &str = "이 링크는 더 쓸 수 없습니다. 서버 주인에게 새 링크를 받으세요";
/// The launcher is none that its setup has put in place.
pub const SET_UP_ANEW: &str = "런처를 다시 설치해야 합니다";
pub const FETCHES_UPDATE: &str = "업데이트 받는 중";
pub const NOT_UPDATED: &str = "업데이트를 받지 못했습니다";
pub const NOT_LOOKED: &str = "새 버전을 확인하지 못했습니다";
/// It ends for the new version in a moment, which then opens.
pub const SOON_BACK: &str = "곧 런처가 다시 켜집니다";
pub const NOT_KEPT: &str = "저장하지 못했습니다. 디스크의 남은 공간을 확인해 주세요.";
const NOT_OWNED: &str = "이 계정에는 자바 에디션이 없습니다. 게임을 산 계정으로 로그인하세요";

/// A file that Modrinth has no more.
pub fn gone(file: &str) -> String {
    let file = with(shown_name(file), "을", "를");
    format!("{file} 더 이상 받을 수 없습니다")
}

fn unchecked() -> Line {
    again("파일을 확인하지 못했습니다")
}

/// What can only be tried again.
fn again(text: &str) -> Line {
    Line::new(Big::Dead, text)
        .mark(Mark::Fail)
        .acts([Act::Again])
}

/// The name of a file as it is shown: what it ends in says nothing to a friend.
pub fn shown_name(name: &str) -> &str {
    let is_mod = |end: &str| end.eq_ignore_ascii_case(".jar");
    let at = name.len().saturating_sub(4);
    match name.get(at..).is_some_and(is_mod) && at > 0 {
        true => &name[..at],
        false => name,
    }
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

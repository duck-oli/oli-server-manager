//! The table of the design: what stands in the way of playing, in its order, and what
//! the big button then says.

use std::{path::PathBuf, sync::Arc, time::Duration};

use mcsm_launcher::{
    account::{Out, Player},
    backend::{Manager, Reach, Server},
    fit::{Ask, Lacks, Plan, Web},
    line::{Act, Big, Line, Mark, line},
    own::{At, Mine},
    shown::{
        Bytes, Doing, Failed, Files, Hand, Id, Known, LeftOut, Login, Of, Playing, Shown, Stage,
        Step, Update,
    },
};
use mcsm_link::{File, Kind, Loader, LoaderKind, Pack, Place, ServerCard, Source, State, Who};

const MB: u64 = 1 << 20;

fn id(server: &str) -> Id {
    Id {
        host: [1; 32],
        server: server.into(),
    }
}

fn server(id: &str, name: &str, state: State) -> Server {
    Server {
        id: id.into(),
        name: name.into(),
        kind: Kind::Fabric,
        game: "26.4.1".into(),
        color: None,
        card: Some(ServerCard {
            id: id.into(),
            name: name.into(),
            kind: Kind::Fabric,
            game: "26.4.1".into(),
            loader: Some(Loader {
                kind: LoaderKind::Fabric,
                version: None,
            }),
            state,
            online: 3,
            address: None,
            forward: None,
            ports: Vec::new(),
            list: 1,
            let_in: Some(true),
            max: 20,
        }),
    }
}

fn plan(ask: Ask) -> Plan {
    Plan {
        fetch: Vec::new(),
        bytes: 0,
        gone: Vec::new(),
        by_hand: Vec::new(),
        ask,
        from_host: Vec::new(),
        lacking: Lacks::Nothing,
        more: false,
        settled: false,
    }
}

/// Two servers that are on, one of which can be played on right away.
fn ready() -> Shown {
    let mut shown = Shown {
        managers: vec![Manager {
            host: [1; 32],
            reach: Reach::There { relayed: false },
            servers: vec![
                server("lab", "모드 실험실", State::On),
                server("oak", "참나무 마을", State::On),
            ],
            told_for: None,
            unsaved: false,
        }],
        player: Some(Player {
            name: "oli_friend".into(),
            id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
        }),
        login: Login::In,
        ..Shown::default()
    };
    for name in ["lab", "oak"] {
        let of = Of {
            fitted: true,
            files: files(plan(Ask::Nothing)),
            pack: Some(Arc::new(pack())),
            ..Of::default()
        };
        shown.of.insert(id(name), of);
    }
    shown
}

fn pack() -> Pack {
    Pack {
        list: 1,
        memory_mb: 4096,
        jvm: Vec::new(),
        modpack: None,
        files: Vec::new(),
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    }
}

fn files(plan: Plan) -> Files {
    Files::Known(Known {
        plan: Arc::new(plan),
        game_bytes: Some(428 * MB),
    })
}

fn my_mod() -> Mine {
    Mine {
        at: At::new(Place::Mod, "a.jar"),
        place: Place::Mod,
        name: "a.jar".into(),
        title: "a".into(),
        number: None,
        project: None,
        on: true,
        bad: None,
        doubt: None,
    }
}

fn web() -> Web {
    Web {
        title: "BossArena".into(),
        page: "https://www.curseforge.com/x".into(),
        sha512: [7; 64],
        size: 3,
        must: true,
    }
}

/// Where the server that is looked at stands.
struct Put(Shown);

impl Put {
    fn reach(mut self, reach: Reach) -> Put {
        self.0.managers[0].reach = reach;
        if !matches!(reach, Reach::There { .. }) {
            for server in &mut self.0.managers[0].servers {
                server.card = None;
            }
        }
        self
    }

    fn login(mut self, login: Login) -> Put {
        self.0.login = login;
        self
    }

    fn state(mut self, state: State) -> Put {
        self.card().state = state;
        self
    }

    fn lab(&mut self) -> &mut Server {
        &mut self.0.managers[0].servers[0]
    }

    fn card(&mut self) -> &mut ServerCard {
        self.lab().card.as_mut().unwrap()
    }

    fn stranger(mut self) -> Put {
        self.card().let_in = Some(false);
        self
    }

    fn of(mut self, change: impl FnOnce(&mut Of)) -> Put {
        change(self.0.of.get_mut(&id("lab")).unwrap());
        self
    }

    fn failed(self, failed: Failed) -> Put {
        self.of(|of| of.failed = Some(failed))
    }

    fn first(self) -> Put {
        self.of(|of| {
            of.fitted = false;
            of.files = files(Plan {
                bytes: 170 * MB,
                ..plan(Ask::First)
            });
        })
    }

    fn by_hand(self) -> Put {
        self.of(|of| {
            of.files = files(Plan {
                by_hand: vec![web()],
                ..plan(Ask::Nothing)
            });
        })
    }

    fn hand(self, stage: Stage) -> Put {
        self.by_hand().of(|of| {
            of.hand = Some(Hand {
                sha512: [7; 64],
                stage,
            });
        })
    }

    fn doing(mut self, server: &str, step: Step) -> Put {
        self.0.doing = Some(Doing {
            id: id(server),
            step,
            plays: true,
            by_door: false,
            slow: false,
        });
        self
    }

    fn playing(mut self, server: &str) -> Put {
        self.0.playing = Some(Playing {
            id: Some(id(server)),
            by_door: true,
            ..Playing::default()
        });
        self
    }

    fn play(mut self, change: impl FnOnce(&mut Playing)) -> Put {
        change(self.0.playing.as_mut().unwrap());
        self
    }

    fn update(mut self, update: Update) -> Put {
        self.0.update = update;
        self
    }

    fn line(&self) -> Line {
        line(&self.0, &id("lab"))
    }

    /// The text, what is at its right, and the words of the buttons.
    fn says(&self, big: Big, text: &str, aside: &str, acts: &[&str]) -> &Put {
        let line = self.line();
        let words: Vec<&str> = line.acts.iter().map(Act::word).collect();
        assert_eq!(
            (line.big, &*line.text, &*line.aside, &*words),
            (big, text, aside, acts)
        );
        self
    }

    /// Whether the first button of the line is the blue one.
    fn main(&self, first: bool) {
        assert_eq!(self.line().first_is_main(), first);
    }
}

fn put() -> Put {
    Put(ready())
}

const GET: Big = Big::Get { early: false };
const EARLY: Big = Big::Get { early: true };

#[test]
fn nothing_in_the_way_tells_who_plays() {
    put().says(Big::Play, "3 / 20", "Fabric 26.4.1", &[]);
    assert_eq!(put().line().mark, Mark::Players);
    let mut unsaid = put();
    unsaid.card().max = 0;
    unsaid.says(Big::Play, "3", "Fabric 26.4.1", &[]);
}

#[test]
fn an_old_launcher_is_to_be_updated() {
    let old = || put().reach(Reach::Outdated(Who::Launcher));
    let text = "런처를 업데이트해야 합니다";
    let new = old().update(Update::New("0.4.0".into()));
    new.says(Big::Dead, text, "", &["업데이트"]).main(true);
    // It could not even be looked for one: the press did something, and is told so.
    let unseen = old().update(Update::NotFound);
    let text = "새 버전을 확인하지 못했습니다";
    unseen.says(Big::Dead, text, "", &["다시 시도"]).main(true);
    assert_eq!(unseen.line().mark, Mark::Fail);
    // One that cannot do that is to be set up anew.
    old()
        .says(
            Big::Dead,
            "런처를 다시 설치해야 합니다",
            "",
            &["설치 파일 받기"],
        )
        .main(true);
    let fetching = |total| {
        let bytes = Bytes {
            done: 22 * MB,
            total,
            left: None,
        };
        old().update(Update::Fetching("0.4.0".into(), bytes))
    };
    let fetches = "업데이트 받는 중";
    fetching(0).says(Big::Dead, fetches, "", &["취소"]);
    let far = fetching(55 * MB);
    far.says(Big::Dead, "22 / 55 MB", fetches, &["취소"])
        .main(false);
    assert!(matches!(far.line().mark, Mark::Bar(_)));
    // Fetched, it waits for the end of a game, and nothing turns meanwhile.
    let fetched = || old().update(Update::Fetched("0.4.0".into()));
    let ends = fetched();
    ends.says(Big::Dead, "곧 런처가 다시 켜집니다", "", &[]);
    assert_eq!(ends.line().mark, Mark::Turns);
    let waits = fetched().playing("oak");
    waits
        .says(Big::Dead, "게임이 끝나면 업데이트합니다", "", &["취소"])
        .main(false);
    assert_eq!(waits.line().mark, Mark::None);
    let waits = fetched().doing("oak", Step::Checking);
    waits.says(Big::Dead, "받은 뒤 업데이트합니다", "", &["취소"]);
    // Whatever else holds it.
    for login in [Login::Asking, Login::Checking] {
        let text = "로그인이 끝나면 업데이트합니다";
        let waits = fetched().login(login);
        waits.says(Big::Dead, text, "", &["취소"]);
    }
    let mut waits = fetched();
    waits.0.writes = 1;
    waits.says(Big::Dead, "저장이 끝나면 업데이트합니다", "", &["취소"]);
    let mut waits = fetched();
    waits.0.covered = true;
    waits.says(Big::Dead, "창을 닫으면 업데이트합니다", "", &["취소"]);
    let mut waits = fetched();
    waits.0.typed = true;
    let text = "입력한 내용이 저장되면 업데이트합니다";
    waits.says(Big::Dead, text, "", &["취소"]);
    let failed = old().update(Update::Failed("0.4.0".into()));
    failed
        .says(Big::Dead, "업데이트를 받지 못했습니다", "", &["다시 시도"])
        .main(true);
}

#[test]
fn an_old_manager_is_for_the_owner_to_update() {
    let text = "서버 주인에게 업데이트하라고 알려 주세요";
    let old = put().reach(Reach::Outdated(Who::Manager));
    old.says(Big::Dead, text, "", &["다시 시도"]).main(true);
}

#[test]
fn a_link_that_was_changed_asks_for_the_new_one() {
    let text = "이 링크는 더 쓸 수 없습니다. 서버 주인에게 새 링크를 받으세요";
    let refused = put().reach(Reach::Refused);
    refused
        .says(Big::Dead, text, "", &["링크로 추가"])
        .main(true);
}

#[test]
fn the_pc_of_the_owner_and_the_net_are_told_apart() {
    let mut away = put().reach(Reach::Away);
    let text = "서버 주인의 PC에 연결할 수 없습니다";
    away.says(Big::Dead, text, "", &["다시 시도"]).main(true);
    away.0.offline = true;
    let text = "인터넷에 연결되어 있지 않습니다";
    away.says(Big::Dead, text, "", &["다시 시도"]);
    let connecting = put().reach(Reach::Connecting);
    connecting.says(Big::Dead, "서버 주인의 PC에 연결하는 중", "", &[]);
}

#[test]
fn signing_in_has_a_line_for_each_way_it_can_end() {
    let out = |out| put().login(Login::Out(out));
    let sign_in = "마인크래프트를 산 계정으로 로그인하세요";
    out(None).says(Big::SignIn, sign_in, "", &[]);
    out(Some(Out::Expired)).says(Big::SignIn, sign_in, "", &[]);
    for why in [Out::NotSignedIn, Out::Broken] {
        out(Some(why)).says(Big::SignIn, "로그인하지 못했습니다", "", &[]);
    }
    let asking = put().login(Login::Asking);
    let text = "브라우저에서 로그인하세요";
    asking.says(Big::Busy("로그인 중"), text, "", &["다시 열기", "취소"]);
    let text = "이 계정에는 자바 에디션이 없습니다. 게임을 산 계정으로 로그인하세요";
    let mut not_owned = out(Some(Out::NotOwned));
    not_owned
        .says(Big::Dead, text, "", &["다른 계정으로 로그인", "Game Pass"])
        .main(true);
    // Who has it by Game Pass is told what makes the account one that has it.
    not_owned.0.helped = true;
    let text = "마인크래프트 앱을 한 번 켠 뒤 다시 로그인하세요";
    not_owned.says(Big::SignIn, text, "", &[]);
    assert_eq!(not_owned.line().mark, Mark::None);
    let text = "마인크래프트 닉네임을 먼저 정하세요";
    let mut no_name = out(Some(Out::NoName));
    let open = &["minecraft.net 열기"];
    no_name.says(Big::Dead, text, "", open).main(true);
    // Once the page was opened, signing in is next.
    no_name.0.helped = true;
    no_name.says(Big::SignIn, text, "", open).main(false);
    let text = "Xbox에서 이 계정을 막았습니다";
    out(Some(Out::XboxRefused)).says(Big::Dead, text, "", &["Xbox 열기"]);
    // Each has words and a page of its own where something can be done.
    for (why, text, open) in [
        (Out::NoXbox, "Xbox 프로필을 먼저 만드세요", "Xbox 열기"),
        (
            Out::Child,
            "보호자가 이 계정을 허락해야 합니다",
            "가족 설정 열기",
        ),
        (Out::Age, "Xbox에서 나이를 확인해 주세요", "Xbox 열기"),
    ] {
        let mut to_do = out(Some(why));
        to_do.says(Big::Dead, text, "", &[open]).main(true);
        assert_eq!(to_do.line().mark, Mark::None);
        to_do.0.helped = true;
        to_do.says(Big::SignIn, text, "", &[open]);
    }
    let text = "인터넷이 안 돼 로그인을 확인할 수 없습니다";
    out(Some(Out::NoNet)).says(Big::Dead, text, "", &["다시 시도"]);
    let asks = put().login(Login::Checking);
    let text = "로그인 확인하는 중";
    asks.says(Big::Busy("확인하는 중"), text, "", &["취소"]);
    // The net is there, and the service has no time.
    let text = "로그인을 확인할 수 없습니다";
    out(Some(Out::NotNow)).says(Big::Dead, text, "", &["다시 시도"]);
}

#[test]
fn who_is_not_on_the_whitelist_is_told_what_to_do() {
    let text = "서버 주인이 아직 들여보내지 않았습니다. 닉네임을 알려 주세요";
    let stranger = put().stranger();
    stranger
        .says(Big::Dead, text, "", &["닉네임 복사"])
        .main(true);
    let mut unsaid = put();
    unsaid.card().let_in = None;
    unsaid.says(Big::Play, "3 / 20", "Fabric 26.4.1", &[]);
}

#[test]
fn a_file_by_hand_is_waited_for_and_put_in() {
    let page = "CurseForge 열기";
    let text = "BossArena는 웹 페이지에서 받아야 합니다";
    put()
        .by_hand()
        .says(Big::Dead, text, "", &[page])
        .main(true);
    let waiting = put().hand(Stage::Waiting);
    waiting
        .says(
            Big::Dead,
            "CurseForge에서 Download를 누르세요",
            "",
            &["파일 고르기", page],
        )
        .main(false);
    // It goes in by itself.
    let name = "BossArena-26.4.1-3.2.jar";
    let came = put().hand(Stage::Came(PathBuf::from("X:/Downloads").join(name)));
    came.says(Big::Dead, "BossArena-26.4.1-3.2", "방금 받음", &[]);
    assert_eq!(came.line().mark, Mark::Turns);
    let text = "받은 파일을 찾을 수 없습니다";
    let missing = put().hand(Stage::Missing);
    missing
        .says(Big::Dead, text, "", &["파일 고르기", page])
        .main(true);
    // Another file is told by the name of the one that is wanted.
    let wrong = put().hand(Stage::Wrong);
    let picks = &["파일 고르기", page];
    wrong
        .says(Big::Dead, "BossArena 파일이 아닙니다", "", picks)
        .main(true);
    let named = put().hand(Stage::Wrong).of(|of| {
        let mut pack = pack();
        pack.files.push(File {
            place: Place::Mod,
            name: "BossArena-26.4.1-3.2.jar".into(),
            title: "BossArena".into(),
            number: None,
            size: 3,
            sha512: [7; 64],
            must: true,
            from: Source::Host,
        });
        of.pack = Some(Arc::new(pack));
    });
    let text = "BossArena-26.4.1-3.2 파일이 아닙니다";
    named.says(Big::Dead, text, "", picks);
    // What the game may be without stands in nobody's way.
    let optional = put().by_hand().of(|of| {
        let Files::Known(known) = &mut of.files else {
            unreachable!()
        };
        Arc::make_mut(&mut known.plan).by_hand[0].must = false;
    });
    optional.says(Big::Play, "3 / 20", "Fabric 26.4.1", &[]);
}

#[test]
fn the_first_time_tells_what_comes() {
    let text = "처음 받는 서버입니다";
    put().first().says(GET, text, "모두 598 MB", &[]);
    let sent = put().first().of(|of| {
        let Files::Known(known) = &mut of.files else {
            unreachable!()
        };
        Arc::make_mut(&mut known.plan).from_host = vec![[1; 64], [2; 64]];
        known.game_bytes = None;
    });
    assert_eq!(sent.line().mark, Mark::Turns);
    sent.says(
        Big::Sizing { early: false },
        text,
        "2개는 서버 주인이 보냄, 파일 크기 확인 중",
        &[],
    );
    let unknown = put().first().of(|of| of.files = Files::Unknown);
    let sizing = Big::Sizing { early: false };
    unknown.says(sizing, "파일 크기 확인 중", "", &[]);
    // It says what it will do, and cannot be pressed yet.
    assert_eq!(sizing.word(), GET.word());
    assert!(!sizing.can_be_pressed());
    let early = put().first().state(State::Off);
    let early = early.of(|of| of.files = Files::Unknown).line().big;
    assert_eq!((early.word(), early.can_be_pressed()), ("미리 받기", false));
    put()
        .first()
        .state(State::Off)
        .says(EARLY, text, "모두 598 MB", &[]);
}

#[test]
fn new_mods_of_the_owners_are_asked_about() {
    let new = put().of(|of| {
        of.files = files(Plan {
            bytes: 3 * MB,
            fetch: vec![File {
                place: Place::Mod,
                name: "눈싸움.jar".into(),
                title: "눈싸움".into(),
                number: None,
                size: 3 * MB,
                sha512: [9; 64],
                must: true,
                from: Source::Host,
            }],
            from_host: vec![[9; 64]],
            ..plan(Ask::NewFromHost(vec!["눈싸움.jar".into()]))
        });
    });
    // With the game's own files, which a new version of it has.
    new.says(GET, "새 모드 1개", "서버 주인이 보냄, 모두 431 MB", &[]);
}

/// Nobody is told a part as if it were all.
#[test]
fn the_size_that_is_agreed_to_is_the_whole_one_as_far_as_it_is_known() {
    let of_pack = |ask: Ask, more, game_bytes| {
        put().of(move |of| {
            of.fitted = !matches!(ask, Ask::First);
            of.files = Files::Known(Known {
                game_bytes,
                plan: Arc::new(Plan {
                    // The archive of the pack is none of the list's files.
                    bytes: 170 * MB,
                    from_host: vec![[9; 64]],
                    more,
                    ..plan(ask)
                }),
            });
        })
    };
    let new = || Ask::NewFromHost(vec!["겨울 모드팩".into()]);
    let said = |ask, more, game, size: &str| {
        let (text, sent) = match ask {
            Ask::First => ("처음 받는 서버입니다", "1개는 서버 주인이 보냄, "),
            _ => ("새 모드 1개", "서버 주인이 보냄, "),
        };
        of_pack(ask, more, game).says(GET, text, &format!("{sent}{size}"), &[]);
    };
    said(new(), false, Some(0), "모두 170 MB");
    said(new(), true, Some(0), "170 MB 이상");
    said(new(), true, Some(30 * MB), "200 MB 이상");
    said(new(), false, None, "170 MB 이상");
    said(Ask::First, false, Some(0), "모두 170 MB");
    said(Ask::First, true, Some(0), "170 MB 이상");
}

#[test]
fn what_did_not_come_goes_on_where_it_was() {
    let bytes = Bytes {
        done: 228 * MB,
        total: 598 * MB,
        left: None,
    };
    let broken = put().first().failed(Failed::Broken(bytes));
    broken.says(GET, "받다가 끊겼습니다", "228 / 598 MB", &[]);
    let disk = |need| put().first().failed(Failed::Disk(need));
    let text = "디스크 공간이 1.2 GB 모자랍니다";
    disk(Some(1229 * MB)).says(GET, text, "", &["저장 공간 정리"]);
    disk(None).says(
        GET,
        "디스크 공간이 모자랍니다",
        "모두 598 MB",
        &["저장 공간 정리"],
    );
    let text = "파일을 확인하지 못했습니다";
    let again = &["다시 시도"];
    let unchecked = put().first().of(|of| of.files = Files::Failed);
    unchecked.says(Big::Dead, text, "", again).main(true);
    // Only the owner can help with what is wrong with the files of the server.
    let text = "서버 파일에 문제가 있습니다. 서버 주인에게 알려 주세요";
    let wrong = put().failed(Failed::Files);
    wrong.says(Big::Dead, text, "", again).main(true);
    let text = "다른 프로그램이 파일을 막았습니다. 백신을 확인하세요";
    for blocked in [put(), put().first().of(|of| of.files = Files::Failed)] {
        let blocked = blocked.failed(Failed::Blocked);
        blocked.says(Big::Dead, text, "", again).main(true);
    }
}

#[test]
fn each_other_reason_has_words_of_its_own() {
    // No other folder for the game helps there.
    let line = put().failed(Failed::UserName).line();
    assert_eq!(
        line.text,
        "Windows 사용자 이름 때문에 게임을 켤 수 없습니다"
    );
    assert!(!line.acts.contains(&Act::ChangeFolder));

    let mut texts = Vec::new();
    for failed in [
        Failed::UserName,
        Failed::Differs("a.jar".into()),
        Failed::TooLong,
        Failed::GameOpen,
    ] {
        let line = put().failed(failed).line();
        assert_eq!((line.big, line.mark), (Big::Play, Mark::Fail));
        assert!(!texts.contains(&line.text) && !line.text.is_empty());
        texts.push(line.text);
    }
    assert_eq!(texts[1], "a.jar을 지우고 다시 플레이하세요");
    assert_eq!(texts[3], "켜져 있는 게임을 끄고 다시 누르세요");
    // Only who set the options can shorten them.
    let text = "게임에 넘길 내용이 너무 깁니다. 서버 주인에게 알려 주세요";
    assert_eq!(texts[2], text);
    let set = put().of(|of| of.own.jvm = Some("-Da=b".into()));
    let text = "게임에 넘길 내용이 너무 깁니다. JVM 옵션을 줄여 주세요";
    assert_eq!(set.failed(Failed::TooLong).line().text, text);
}

/// The friend can change nothing about it, and pressing again ends the same way.
#[test]
fn a_loader_that_cannot_be_started_is_for_the_owner_to_change() {
    let text = "이 서버는 런처로 들어갈 수 없습니다. 서버 주인에게 알려 주세요";
    for put in [put(), put().first()] {
        let old = put.failed(Failed::LoaderTooOld);
        old.says(Big::Dead, text, "", &[]);
        assert_eq!(old.line().mark, Mark::Fail);
    }
}

#[test]
fn a_folder_that_cannot_be_used_is_changed_from_the_line() {
    for (failed, text) in [
        (Failed::Folder, "이 폴더 이름으로는 게임을 켤 수 없습니다"),
        (
            Failed::FolderTaken,
            "이 폴더는 쓸 수 없습니다. 다른 폴더를 고르세요",
        ),
    ] {
        for put in [
            put(),
            put().first(),
            put().of(|of| of.files = Files::Failed),
        ] {
            let put = put.failed(failed.clone());
            put.says(Big::Dead, text, "", &["폴더 바꾸기"]).main(true);
            assert_eq!(put.line().mark, Mark::Fail);
        }
    }
}

/// None is for what is only to be done.
#[test]
fn all_that_did_not_work_has_the_same_mark() {
    let out = |out| put().login(Login::Out(Some(out)));
    let mut offline = put().reach(Reach::Away);
    offline.0.offline = true;
    for failed in [
        put().reach(Reach::Away),
        offline,
        put().reach(Reach::Refused),
        out(Out::NotSignedIn),
        out(Out::NotOwned),
        out(Out::XboxRefused),
        out(Out::NoNet),
        put().hand(Stage::Missing),
        put().hand(Stage::Wrong),
    ] {
        let line = failed.line();
        assert_eq!(line.mark, Mark::Fail, "{}", line.text);
    }
    for to_do in [
        put().reach(Reach::Outdated(Who::Launcher)),
        put().reach(Reach::Outdated(Who::Manager)),
        put().login(Login::Out(None)),
        out(Out::NoName),
        put().stranger(),
        put().by_hand(),
    ] {
        let line = to_do.line();
        assert_eq!(line.mark, Mark::None, "{}", line.text);
    }
}

#[test]
fn a_server_that_is_off_or_begins_says_so() {
    let aside = "Fabric 26.4.1";
    let off = put().state(State::Off);
    let text = "서버 주인이 켜면 들어갈 수 있습니다";
    off.says(Big::Dead, text, aside, &[]);
    let starts = put().state(State::Starting);
    starts.says(Big::Dead, "서버가 켜지는 중입니다", aside, &[]);
}

#[test]
fn what_is_done_is_told_and_can_be_stopped_until_the_game_starts() {
    let checking = put().doing("lab", Step::Checking);
    let text = "바뀐 파일이 있는지 확인하는 중";
    checking.says(Big::Busy("확인하는 중"), text, "", &["취소"]);
    let fetching = |total, left| {
        let left = Some(Duration::from_secs(left));
        let done = 228 * MB;
        put().doing("lab", Step::Fetching(Bytes { done, total, left }))
    };
    let big = Big::Busy("받는 중");
    fetching(598 * MB, 110).says(big, "228 / 598 MB", "2분 남음", &["취소"]);
    fetching(598 * MB, 30).says(big, "228 / 598 MB", "1분 남음", &["취소"]);
    fetching(598 * MB, 5).says(big, "228 / 598 MB", "곧 끝남", &["취소"]);
    fetching(0, 5).says(big, "파일 크기 확인 중", "", &["취소"]);
    let big = Big::Busy("켜는 중");
    let preparing = put().doing("lab", Step::Preparing);
    preparing.says(big, "게임 준비하는 중", "", &["취소"]);
    let mut starting = put().doing("lab", Step::Starting);
    starting.says(big, "게임 켜는 중", "", &[]);
    starting.0.doing.as_mut().unwrap().slow = true;
    let text = "게임 켜는 중. 처음에는 몇 분 걸립니다";
    starting.says(big, text, "", &[]);
}

#[test]
fn the_work_for_another_server_is_named_and_leads_there() {
    for (step, big, text) in [
        (Step::Checking, "확인하는 중", "'참나무 마을' 확인 중"),
        (
            Step::Fetching(Bytes::default()),
            "받는 중",
            "'참나무 마을' 받는 중",
        ),
        (Step::Preparing, "켜는 중", "'참나무 마을' 게임 켜는 중"),
        (Step::Starting, "켜는 중", "'참나무 마을' 게임 켜는 중"),
    ] {
        for there in [put(), put().first()] {
            let line = there.doing("oak", step).line();
            assert_eq!((line.big, &*line.text), (Big::Busy(big), text));
            assert_eq!(line.acts, [Act::OpenServer(id("oak"))]);
        }
    }
}

#[test]
fn the_work_for_a_server_that_is_listed_no_more_leads_nowhere() {
    let line = put().doing("gone", Step::Checking).line();
    assert_eq!(
        (line.big, &*line.text),
        (Big::Busy("확인하는 중"), "확인 중")
    );
    assert_eq!(line.acts, []);
}

#[test]
fn a_game_on_another_server_is_named_and_files_can_be_had_early() {
    let playing = put().playing("oak");
    let text = "'참나무 마을'에서 게임 중";
    playing.says(Big::Busy("게임 중"), text, "", &["서버 열기"]);
    let text = "처음 받는 서버입니다";
    let first = put().first().playing("oak");
    first.says(EARLY, text, "모두 170 MB", &[]);
}

#[test]
fn the_game_that_runs_tells_what_is_wrong_with_it() {
    let big = Big::Busy("게임 중");
    let aside = "Fabric 26.4.1";
    put().playing("lab").says(big, "3 / 20", aside, &[]);
    let relayed = put().reach(Reach::There { relayed: true });
    relayed
        .playing("lab")
        .says(big, "3 / 20", "느릴 수 있습니다", &[]);
    let taken = put()
        .playing("lab")
        .play(|it| it.taken = Some(Some("Discord.exe".into())));
    let text = "Discord.exe 때문에 음성 채팅이 안 될 수 있습니다. 끄고 다시 플레이하세요";
    taken.says(big, text, "", &[]);
    let unnamed = put().playing("lab").play(|it| it.taken = Some(None));
    let text = "다른 프로그램 때문에 음성 채팅이 안 될 수 있습니다";
    unnamed.says(big, text, "", &[]);
    let text = "서버에 들어가지 못했습니다";
    let shut_out = put().playing("lab").play(|it| it.shut_out = true);
    // One game at a time: it can be tried again once this one has ended.
    shut_out.says(big, text, "", &[]);
    let off = put().playing("lab").state(State::Off);
    off.says(big, "서버가 꺼졌습니다", "", &[]);
}

#[test]
fn how_a_game_ended_is_told_last() {
    let crash = put().failed(Failed::Crash);
    let tell = "게임이 오류로 끝났습니다. 서버 주인에게 기록을 보내 주세요";
    crash.says(Big::Play, tell, "", &["기록 복사", "기록 보기"]);
    // The friend's own mods come before the owner.
    let own = put().failed(Failed::Crash).of(|of| {
        let mine = Arc::make_mut(&mut of.mine);
        mine.files.push(my_mod());
    });
    let acts = &["내 모드 끄고 플레이", "기록 복사", "기록 보기"];
    own.says(Big::Play, "게임이 오류로 끝났습니다", "", acts);
    let text = "그래픽 드라이버를 업데이트하세요";
    let graphics = put().failed(Failed::Graphics);
    graphics.says(Big::Play, text, "", &["Windows 업데이트 열기"]);
    let text = "메모리가 모자랍니다. 다른 프로그램을 닫고 다시 플레이하세요";
    let memory = put().failed(Failed::Memory);
    memory.says(Big::Play, text, "", &[]);
    for why in [Failed::Graphics, Failed::Memory] {
        assert_eq!(put().failed(why).line().mark, Mark::Fail);
    }
    // The big button does it, and no other does the same.
    let text = "서버에 들어가지 못했습니다";
    let shut_out = put().failed(Failed::ShutOut);
    shut_out.says(Big::Play, text, "", &[]);
    // Also while the server is off, which may be why.
    let off = put().failed(Failed::Crash).state(State::Off);
    off.says(Big::Dead, tell, "", &["기록 복사", "기록 보기"])
        .main(false);
    let off = put().failed(Failed::ShutOut).state(State::Off);
    let text = "서버 주인이 켜면 들어갈 수 있습니다";
    off.says(Big::Dead, text, "Fabric 26.4.1", &[]);
}

#[test]
fn of_all_that_stands_in_the_way_the_first_is_told() {
    // Each of these takes the first thing away.
    let all = || {
        put()
            .first()
            .failed(Failed::Crash)
            .stranger()
            .login(Login::Out(None))
    };
    let text = |put: Put| put.line().text;
    let first = "처음 받는 서버입니다";
    assert_eq!(
        text(all().reach(Reach::Outdated(Who::Launcher))),
        "런처를 다시 설치해야 합니다"
    );
    assert_eq!(
        text(all().reach(Reach::Refused)),
        "이 링크는 더 쓸 수 없습니다. 서버 주인에게 새 링크를 받으세요"
    );
    assert_eq!(text(all()), "마인크래프트를 산 계정으로 로그인하세요");
    let signed_in = all().login(Login::In);
    assert!(text(signed_in).contains("들여보내지"));
    let mut let_in = all().login(Login::In).by_hand();
    let_in.card().let_in = Some(true);
    assert!(text(let_in).contains("웹 페이지에서"));
    assert_eq!(text(put().first().failed(Failed::Crash)), first);
    assert_eq!(
        text(put().failed(Failed::Crash)),
        "게임이 오류로 끝났습니다. 서버 주인에게 기록을 보내 주세요"
    );
}

#[test]
fn a_name_at_the_beginning_is_told_apart_from_what_is_said_of_it() {
    for (put, name) in [
        (put().playing("oak"), "'참나무 마을'"),
        (put().doing("oak", Step::Checking), "'참나무 마을'"),
        (put().by_hand(), "BossArena"),
        (put().failed(Failed::Differs("a.jar".into())), "a.jar"),
        (put().state(State::Off), ""),
    ] {
        let line = put.line();
        assert_eq!(&line.text[..line.name], name);
    }
}

#[test]
fn nobody_agrees_to_a_size_that_is_not_told_also_after_a_fault() {
    let bytes = Bytes {
        done: 228 * MB,
        total: 598 * MB,
        left: None,
    };
    for (failed, text) in [
        (Failed::Broken(bytes), "받다가 끊겼습니다"),
        (Failed::Disk(None), "디스크 공간이 모자랍니다"),
    ] {
        let unsized_ = put().first().failed(failed.clone()).of(|of| {
            let Files::Known(known) = &mut of.files else {
                unreachable!()
            };
            known.game_bytes = None;
        });
        let line = unsized_.line();
        let sizing = Big::Sizing { early: false };
        assert_eq!((line.big, &*line.text), (sizing, text));
        // Why the button cannot be pressed for now.
        assert_eq!(line.aside, "파일 크기 확인 중");
        assert!(!line.acts.contains(&Act::Again));
        // It cannot be had at all.
        let without = put()
            .first()
            .failed(failed)
            .of(|of| of.files = Files::Failed);
        let line = without.line();
        assert_eq!((line.big, &*line.text), (Big::Dead, text));
        assert_eq!(line.acts.last(), Some(&Act::Again));
    }
}

#[test]
fn a_manager_that_is_there_is_not_said_to_be_away() {
    put()
        .failed(Failed::Away)
        .says(Big::Play, "3 / 20", "Fabric 26.4.1", &[]);
}

#[test]
fn a_way_that_failed_is_told_where_the_server_is_on() {
    let text = "서버에 연결하지 못했습니다";
    let failed = || put().failed(Failed::Way);
    failed().says(Big::Play, text, "", &[]);
    put().first().failed(Failed::Way).says(GET, text, "", &[]);
    assert_eq!(
        failed().state(State::Off).line().text,
        "서버 주인이 켜면 들어갈 수 있습니다"
    );
    assert!(failed().playing("oak").line().text.contains("게임 중"));
}

/// The files are there but for what is needed and does not come.
fn lacks(lacks: Lacks) -> Put {
    put().of(|of| {
        of.files = files(Plan {
            lacking: lacks,
            ..plan(Ask::Nothing)
        });
    })
}

#[test]
fn what_is_needed_and_does_not_come_is_told_and_playing_stays_possible() {
    let text = "필요한 파일 3개를 받을 수 없습니다. 서버 주인에게 알려 주세요";
    let three = || lacks(Lacks::Owner(Some(3)));
    three().says(Big::Play, text, "", &[]);
    assert_eq!(three().line().mark, Mark::Fail);
    three().state(State::Off).says(Big::Dead, text, "", &[]);
    // Not how many, where that is not known.
    let some = "필요한 파일을 받을 수 없습니다. 서버 주인에게 알려 주세요";
    lacks(Lacks::Owner(None)).says(Big::Play, some, "", &[]);
    // Why the server did not let the game in; what broke otherwise comes first.
    three()
        .failed(Failed::ShutOut)
        .says(Big::Play, text, "", &[]);
    let crash = "게임이 오류로 끝났습니다. 서버 주인에게 기록을 보내 주세요";
    let acts = ["기록 복사", "기록 보기"];
    three()
        .failed(Failed::Crash)
        .says(Big::Play, crash, "", &acts);

    // Before the first time, what is agreed to is told with it.
    let first = |lacks| {
        put().first().of(|of| {
            of.files = files(Plan {
                bytes: 170 * MB,
                from_host: vec![[1; 64]],
                lacking: lacks,
                ..plan(Ask::First)
            });
        })
    };
    let aside = "1개는 서버 주인이 보냄, 모두 598 MB";
    first(Lacks::Owner(Some(3))).says(GET, text, aside, &[]);
    let update = "런처를 업데이트해야 합니다";
    let new = first(Lacks::Newer).update(Update::New("0.4.0".into()));
    new.says(GET, update, aside, &["업데이트"]);
    // It is there in a moment.
    let soon = first(Lacks::Newer).update(Update::Fetched("0.4.0".into()));
    soon.says(Big::Dead, "곧 런처가 다시 켜집니다", "", &[]);
}

#[test]
fn what_only_a_newer_launcher_reads_is_mended_by_the_update() {
    let new = lacks(Lacks::Newer).update(Update::New("0.4.0".into()));
    let text = "런처를 업데이트해야 합니다";
    new.says(Big::Play, text, "", &["업데이트"]).main(false);
}

#[test]
fn a_file_that_modrinth_has_no_more_is_named() {
    let gone = |name: &str| put().failed(Failed::Gone(name.into(), 1));
    let text = "sodium-0.8을 더 이상 받을 수 없습니다";
    gone("sodium-0.8.jar").says(Big::Play, text, "모두 428 MB", &[]);
    let line = gone("sodium-0.8.jar").line();
    assert_eq!((line.mark, line.name), (Mark::Fail, "sodium-0.8".len()));
    let text = "지도를 더 이상 받을 수 없습니다";
    let first = gone("지도.jar")
        .first()
        .failed(Failed::Gone("지도.jar".into(), 1));
    first.says(GET, text, "모두 598 MB", &[]);
}

#[test]
fn what_the_game_goes_without_is_told_until_the_next_press() {
    let left_out = |files: &[&str], list, told| {
        put().of(|of| {
            of.left_out = Some(LeftOut {
                files: files.iter().map(|file| file.to_string()).collect(),
                list,
                told,
            });
        })
    };
    let one = left_out(&["지도.jar"], 1, false);
    one.says(Big::Play, "지도를 더 이상 받을 수 없습니다", "", &[]);
    assert_eq!(one.line().mark, Mark::None);
    let text = "지도 외 2개를 더 이상 받을 수 없습니다";
    left_out(&["지도.jar", "b.jar", "c.jar"], 1, false).says(Big::Play, text, "", &[]);
    // It was told, or the server has another list by now.
    for calm in [
        left_out(&["지도.jar"], 1, true),
        left_out(&["지도.jar"], 2, false),
    ] {
        calm.says(Big::Play, "3 / 20", "Fabric 26.4.1", &[]);
    }
}

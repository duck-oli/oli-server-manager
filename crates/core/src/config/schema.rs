//! Names, explanations and kinds of the `server.properties` entries.

/// How a value is edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Bool,
    Int {
        min: i64,
        max: i64,
    },
    /// Stored value and label of each choice.
    Choice(&'static [(&'static str, &'static str)]),
    Text,
    Secret,
}

/// A known entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: FieldKind,
}

/// Why a value cannot be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    NotANumber,
    OutOfRange { min: i64, max: i64 },
}

use FieldKind::{Bool, Choice, Int, Secret, Text};

/// Largest whole number the server reads into most of its settings.
const MAX: i64 = i32::MAX as i64;
const MIN: i64 = i32::MIN as i64;
const PORT: FieldKind = Int { min: 1, max: 65535 };
const DISTANCE: FieldKind = Int { min: 3, max: 32 };
/// Zero and up.
const COUNT: FieldKind = Int { min: 0, max: MAX };
/// Any whole number, where a negative one turns the feature off.
const ANY: FieldKind = Int { min: MIN, max: MAX };

/// Difficulty and game mode are listed in the order of the numbers that
/// versions before 1.14 store.
const DIFFICULTY: FieldKind = Choice(&[
    ("peaceful", "평화로움"),
    ("easy", "쉬움"),
    ("normal", "보통"),
    ("hard", "어려움"),
]);
const GAMEMODE: FieldKind = Choice(&[
    ("survival", "서바이벌"),
    ("creative", "크리에이티브"),
    ("adventure", "모험"),
    ("spectator", "관전"),
]);
/// Stored as 1.19 and later write them; [`OLD_LEVEL_TYPES`] are the words of
/// the versions before, in the same order.
const LEVEL_TYPE: FieldKind = Choice(&[
    ("minecraft:normal", "기본"),
    ("minecraft:flat", "평지"),
    ("minecraft:large_biomes", "넓은 지형"),
    ("minecraft:amplified", "증폭"),
]);
const OLD_LEVEL_TYPES: [&str; 4] = ["default", "flat", "largeBiomes", "amplified"];
const COMPRESSION: FieldKind = Choice(&[
    ("deflate", "기본 (deflate)"),
    ("lz4", "빠르게 (lz4)"),
    ("none", "압축 안 함"),
]);

const fn entry(
    key: &'static str,
    label: &'static str,
    help: &'static str,
    kind: FieldKind,
) -> Field {
    Field {
        key,
        label,
        help,
        kind,
    }
}

#[rustfmt::skip]
static COMMON: [Field; 11] = [
    entry("motd", "서버 소개 문구", "서버 목록에서 이름 아래에 보입니다", Text),
    entry("difficulty", "난이도", "몹의 공격력과 배고픔이 달라집니다", DIFFICULTY),
    entry("gamemode", "게임 방식", "처음 들어온 사람에게 적용됩니다", GAMEMODE),
    entry("max-players", "최대 인원", "동시에 접속할 수 있는 사람 수입니다", Int { min: 1, max: 1000 }),
    entry("view-distance", "시야 거리", "높일수록 CPU와 메모리를 더 씁니다", DISTANCE),
    entry("simulation-distance", "동작 거리", "이 거리 안에서만 몹과 작물이 움직입니다", DISTANCE),
    entry("white-list", "화이트리스트 사용", "허용한 사람만 접속", Bool),
    entry("online-mode", "정품 계정만 접속", "끄면 누구나 다른 사람 이름으로 들어올 수 있습니다", Bool),
    entry("pvp", "플레이어끼리 공격", "켜면 접속한 사람끼리 서로 때릴 수 있습니다", Bool),
    entry("enable-command-block", "명령 블록 사용", "명령어를 담은 블록이 작동합니다", Bool),
    entry("server-port", "포트", "친구가 접속할 때 쓰는 번호입니다", PORT),
];

/// The rest, by key. Includes entries that only older versions or Paper write.
#[rustfmt::skip]
static OTHERS: &[Field] = &[
    entry("accepts-transfers", "다른 서버에서 옮겨 오기", "다른 서버가 보낸 사람의 접속을 받습니다", Bool),
    entry("allow-flight", "비행 허용", "끄면 서바이벌에서 5초 넘게 떠 있는 사람을 내보냅니다. 비행 모드를 쓰면 켜세요", Bool),
    entry("allow-nether", "네더 허용", "끄면 차원문으로 네더에 갈 수 없습니다", Bool),
    entry("allowed-connection-ids", "허용한 접속 이름", "접속 주소에서 @ 앞에 적은 이름이 여기 있을 때만 받습니다. 쉼표로 나눠 적습니다", Text),
    entry("announce-player-achievements", "도전 과제 알림", "누가 도전 과제를 달성하면 채팅창에 알립니다", Bool),
    entry("broadcast-console-to-ops", "콘솔 명령 결과를 관리자에게 알리기", "접속 중인 관리자(OP)의 채팅창에도 보입니다", Bool),
    entry("broadcast-rcon-to-ops", "원격 명령 결과를 관리자에게 알리기", "원격 콘솔(RCON)로 보낸 명령의 결과가 관리자(OP)에게도 보입니다", Bool),
    entry("bug-report-link", "버그 신고 주소", "게임의 서버 링크에 보입니다. 비우면 보이지 않습니다", Text),
    entry("chat-spam-threshold-seconds", "채팅 도배 허용 시간(초)", "채팅을 몰아서 많이 보내면 내보내는 기준입니다. 0이면 내보내지 않습니다", COUNT),
    entry("command-spam-threshold-seconds", "명령어 도배 허용 시간(초)", "명령어를 몰아서 많이 보내면 내보내는 기준입니다. 0이면 내보내지 않습니다", COUNT),
    entry("debug", "디버그 기록", "문제를 찾을 때 쓰는 자세한 기록을 남깁니다", Bool),
    entry("enable-code-of-conduct", "이용 규칙 보여주기", "서버 폴더의 codeofconduct 폴더에 넣은 글을 접속할 때 보여줍니다", Bool),
    entry("enable-jmx-monitoring", "JMX 성능 측정", "감시 도구가 틱 시간을 읽게 합니다. Java 실행 옵션도 필요합니다", Bool),
    entry("enable-legacy-status", "옛 버전에 서버 상태 알리기", "끄면 1.6 이하의 서버 목록에서 꺼진 것으로 보입니다", Bool),
    entry("enable-query", "서버 정보 조회 허용", "다른 프로그램이 접속자 같은 정보를 물어볼 수 있습니다(Query)", Bool),
    entry("enable-rcon", "원격 콘솔 사용", "네트워크로 명령을 보냅니다(RCON). 암호화하지 않으니 인터넷에 열지 마세요", Bool),
    entry("enable-status", "서버 목록에 상태 보이기", "끄면 꺼진 서버처럼 보이지만 접속은 됩니다", Bool),
    entry("enforce-secure-profile", "채팅 서명 키가 있는 사람만 접속", "켜면 Mojang이 서명한 키가 없는 사람은 들어올 수 없습니다", Bool),
    entry("enforce-whitelist", "허용에서 빠지면 바로 내보내기", "화이트리스트를 다시 읽을 때 목록에 없는 접속자를 내보냅니다", Bool),
    entry("entity-broadcast-range-percentage", "몹과 물체가 보이는 거리(%)", "높일수록 멀리서도 보이지만 느려질 수 있습니다", Int { min: 10, max: 1000 }),
    entry("force-gamemode", "접속할 때 게임 방식 맞추기", "켜면 들어올 때마다 정해 둔 게임 방식으로 바꿉니다", Bool),
    entry("function-permission-level", "함수 권한 단계", "데이터 팩의 함수가 쓸 수 있는 명령 범위입니다", Int { min: 1, max: 4 }),
    entry("generate-structures", "구조물 만들기", "새로 만드는 지역에 마을 같은 구조물이 생깁니다", Bool),
    entry("generator-settings", "지형 생성 세부 설정", "평지 같은 월드 종류에서 쓰는 JSON입니다", Text),
    entry("hardcore", "하드코어", "켜고 만든 월드에서는 한 번 죽으면 되살아나지 못합니다", Bool),
    entry("hide-online-players", "접속자 목록 숨기기", "서버 목록에서 누가 접속해 있는지 보여주지 않습니다", Bool),
    entry("initial-disabled-packs", "처음에 끌 데이터 팩", "월드를 만들 때 자동으로 켜지 않을 팩을 쉼표로 나눠 적습니다", Text),
    entry("initial-enabled-packs", "처음에 켤 데이터 팩", "월드를 만들 때 켤 팩을 쉼표로 나눠 적습니다", Text),
    entry("key-rotation-period-seconds", "암호 키 교체 간격(초)", "서버 키를 다시 만드는 최소 간격입니다. 0이면 접속마다 새로 만듭니다", COUNT),
    entry("level-name", "월드 폴더 이름", "이 이름의 월드를 엽니다. 없으면 새로 만듭니다", Text),
    entry("level-seed", "월드 시드", "새 월드의 지형을 정합니다. 비우면 무작위입니다", Text),
    entry("level-type", "월드 종류", "새 월드에 적용됩니다", LEVEL_TYPE),
    entry("log-ips", "접속 IP 기록", "콘솔과 기록 파일에 접속한 사람의 IP 주소를 남깁니다", Bool),
    entry("management-server-allowed-origins", "관리 연결 허용 출처", "관리 프로토콜에 접속할 수 있는 웹 주소(Origin)를 쉼표로 나눠 적습니다", Text),
    entry("management-server-enabled", "관리 연결 사용", "다른 프로그램이 서버를 관리하게 합니다(Server Management Protocol)", Bool),
    entry("management-server-host", "관리 연결 주소", "관리 연결을 받는 주소입니다. localhost면 이 PC에서만 접속합니다", Text),
    entry("management-server-port", "관리 연결 포트", "0이면 빈 번호를 알아서 고릅니다", Int { min: 0, max: 65535 }),
    entry("management-server-secret", "관리 연결 비밀 키", "접속할 때 확인하는 40자 키입니다. 비우면 서버가 만듭니다", Secret),
    entry("management-server-tls-enabled", "관리 연결 암호화", "켜면 TLS로 주고받습니다. 인증서 파일이 필요합니다", Bool),
    entry("management-server-tls-keystore", "관리 연결 인증서 파일", "암호화에 쓰는 keystore 파일의 경로입니다", Text),
    entry("management-server-tls-keystore-password", "관리 연결 인증서 비밀번호", "keystore 파일을 여는 비밀번호입니다", Secret),
    entry("max-build-height", "건축 최대 높이", "이 높이보다 위에는 블록을 놓을 수 없습니다", COUNT),
    entry("max-chained-neighbor-updates", "연쇄 블록 갱신 한도", "넘는 갱신은 건너뜁니다. 음수면 제한하지 않습니다", ANY),
    entry("max-tick-time", "멈춤 감지 시간(ms)", "한 틱이 이보다 오래 걸리면 서버를 끕니다. -1이면 감시하지 않습니다", Int { min: -1, max: i64::MAX }),
    entry("max-world-size", "월드 최대 크기", "월드 중심에서 경계까지의 블록 수입니다", Int { min: 1, max: 29_999_984 }),
    entry("network-compression-threshold", "압축을 시작하는 크기(바이트)", "패킷이 이 크기 이상이면 압축합니다. -1이면 압축하지 않습니다", Int { min: -1, max: MAX }),
    entry("op-permission-level", "관리자 권한 단계", "관리자(OP)가 쓸 수 있는 명령 범위입니다", Int { min: 0, max: 4 }),
    entry("pause-when-empty-seconds", "비었을 때 일시 정지(초)", "이 시간 동안 접속자가 없으면 서버를 잠시 멈춥니다. 음수면 멈추지 않습니다", ANY),
    entry("player-idle-timeout", "자리 비움 내보내기(분)", "이 시간 동안 아무것도 하지 않으면 내보냅니다. 0이면 내보내지 않습니다", COUNT),
    entry("prevent-proxy-connections", "우회 접속 차단", "Mojang 인증 때와 접속 위치가 다르면 내보냅니다. VPN 사용자가 막힐 수 있습니다", Bool),
    entry("previews-chat", "채팅 미리보기", "보내기 전의 채팅을 서버가 꾸며서 보여줍니다", Bool),
    entry("query.port", "정보 조회 포트", "서버 정보 조회(Query)에 쓰는 UDP 번호입니다", PORT),
    entry("rate-limit", "패킷 보내기 제한", "한 사람이 보내는 패킷이 이보다 많으면 내보냅니다. 0이면 제한하지 않습니다", COUNT),
    entry("rcon.password", "원격 콘솔 비밀번호", "비워 두면 원격 콘솔(RCON)이 켜지지 않습니다", Secret),
    entry("rcon.port", "원격 콘솔 포트", "원격 콘솔(RCON)에 접속할 때 쓰는 번호입니다", PORT),
    entry("region-file-compression", "월드 저장 압축 방식", "새로 저장하는 지역부터 적용됩니다", COMPRESSION),
    entry("require-resource-pack", "리소스 팩 필수", "켜면 리소스 팩을 거절한 사람을 내보냅니다", Bool),
    entry("resource-pack", "리소스 팩 주소", "접속할 때 받게 할 파일의 다운로드 주소입니다", Text),
    entry("resource-pack-hash", "리소스 팩 확인값(옛 방식)", "옛 버전에서 받은 파일이 맞는지 확인합니다", Text),
    entry("resource-pack-id", "리소스 팩 ID", "팩을 구분하는 UUID입니다. 비워도 됩니다", Text),
    entry("resource-pack-prompt", "리소스 팩 안내 문구", "리소스 팩을 권할 때 보여줍니다. JSON 글 형식이며 비우면 기본 문구가 나옵니다", Text),
    entry("resource-pack-sha1", "리소스 팩 확인값(SHA-1)", "받은 파일이 맞는지 확인합니다. 소문자 16진수로 적습니다", Text),
    entry("server-ip", "서버 IP", "특정 네트워크 주소로만 받을 때 적습니다. 보통 비워 둡니다", Text),
    entry("snooper-enabled", "사용 통계 보내기", "서버 사용 정보를 Mojang에 보냅니다", Bool),
    entry("spawn-animals", "동물 나타나기", "끄면 동물이 생기지 않습니다", Bool),
    entry("spawn-monsters", "몬스터 나타나기", "끄면 몬스터가 생기지 않습니다", Bool),
    entry("spawn-npcs", "주민 나타나기", "끄면 마을 주민이 생기지 않습니다", Bool),
    entry("spawn-protection", "시작 지점 보호 범위", "관리자가 아니면 이 안의 블록을 바꿀 수 없습니다. 0이면 보호하지 않습니다", COUNT),
    entry("status-contact-details", "운영자 연락처", "서버 운영자에게 연락할 방법을 적습니다", Text),
    entry("status-heartbeat-interval", "관리 연결 상태 신호 간격(초)", "관리 프로그램에 살아 있다고 알리는 간격입니다. 0이면 보내지 않습니다", COUNT),
    entry("sync-chunk-writes", "월드를 바로 저장", "갑자기 꺼져도 덜 손상되지만 느려질 수 있습니다", Bool),
    entry("text-filtering-config", "채팅 필터 설정", "Realms에서 쓰는 설정입니다. 보통 비워 둡니다", Text),
    entry("text-filtering-version", "채팅 필터 설정 형식", "0 또는 1입니다. 보통 바꾸지 않습니다", Int { min: 0, max: 1 }),
    entry("use-native-transport", "Linux 통신 최적화", "Linux에서만 효과가 있습니다", Bool),
];

/// A run of entries under one small heading, if it has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Group {
    pub title: Option<&'static str>,
    pub keys: &'static [&'static str],
}

/// A part of the game settings, listed at the left of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    /// Stays the same when the title is reworded.
    pub id: &'static str,
    pub title: &'static str,
    pub groups: &'static [Group],
}

/// The section of [`common_fields`], which are also in their own section.
pub const COMMON_TITLE: &str = "자주 쓰는 것";
/// Below the last section: the entries that [`field`] does not know, which
/// [`sections`] cannot name.
pub const OTHERS_TITLE: &str = "그 밖의 항목";

const fn group(title: Option<&'static str>, keys: &'static [&'static str]) -> Group {
    Group { title, keys }
}

#[rustfmt::skip]
static SECTIONS: [Section; 5] = [
    Section {
        id: "join",
        title: "접속과 보안",
        groups: &[
            group(Some("접속"), &[
                "server-port", "max-players", "motd", "enable-status", "hide-online-players",
                "player-idle-timeout", "accepts-transfers", "server-ip",
            ]),
            group(Some("보안"), &[
                "white-list", "enforce-whitelist", "online-mode", "enforce-secure-profile",
                "prevent-proxy-connections", "log-ips", "chat-spam-threshold-seconds",
                "command-spam-threshold-seconds", "rate-limit", "enable-code-of-conduct",
            ]),
            group(Some("리소스 팩"), &[
                "resource-pack", "resource-pack-sha1", "require-resource-pack",
                "resource-pack-prompt", "resource-pack-id", "resource-pack-hash",
            ]),
        ],
    },
    Section {
        id: "world",
        title: "월드",
        groups: &[
            // The name is also how a world that is there is chosen.
            group(None, &[
                "allow-nether", "spawn-protection", "max-world-size", "max-build-height",
                "level-name",
            ]),
            group(Some("새 월드"), &[
                "level-seed", "level-type", "generate-structures", "hardcore",
                "generator-settings", "initial-enabled-packs", "initial-disabled-packs",
            ]),
        ],
    },
    Section {
        id: "play",
        title: "몹과 플레이",
        groups: &[
            group(Some("플레이"), &[
                "difficulty", "gamemode", "force-gamemode", "pvp", "allow-flight",
                "announce-player-achievements", "enable-command-block",
            ]),
            group(Some("몹"), &["spawn-monsters", "spawn-animals", "spawn-npcs"]),
            group(Some("권한"), &["op-permission-level", "function-permission-level"]),
        ],
    },
    Section {
        id: "speed",
        title: "성능",
        groups: &[group(None, &[
            "view-distance", "simulation-distance", "entity-broadcast-range-percentage",
            "pause-when-empty-seconds", "sync-chunk-writes", "region-file-compression",
            "network-compression-threshold", "max-chained-neighbor-updates", "max-tick-time",
            "use-native-transport",
        ])],
    },
    Section {
        id: "more",
        title: "고급",
        groups: &[
            group(Some("원격 콘솔"), &[
                "enable-rcon", "rcon.port", "rcon.password", "broadcast-rcon-to-ops",
            ]),
            group(Some("관리 연결"), &[
                "management-server-enabled", "management-server-host", "management-server-port",
                "management-server-secret", "management-server-tls-enabled",
                "management-server-tls-keystore", "management-server-tls-keystore-password",
                "management-server-allowed-origins", "status-heartbeat-interval",
            ]),
            group(Some("정보 조회"), &["enable-query", "query.port"]),
            group(Some("기타"), &[
                "broadcast-console-to-ops", "allowed-connection-ids", "bug-report-link",
                "status-contact-details", "enable-legacy-status", "key-rotation-period-seconds",
                "previews-chat", "text-filtering-config", "text-filtering-version",
                "snooper-enabled", "debug", "enable-jmx-monitoring",
            ]),
        ],
    },
];

/// The game settings by what they are about, in the order of the list.
pub fn sections() -> &'static [Section] {
    &SECTIONS
}

/// The entries shown first, in this order.
pub fn common_fields() -> &'static [Field] {
    &COMMON
}

/// Every known entry, common or not.
pub fn field(key: &str) -> Option<&'static Field> {
    COMMON.iter().chain(OTHERS).find(|field| field.key == key)
}

/// How to edit an entry that [`field`] does not know.
pub fn guess_kind(value: &str) -> FieldKind {
    if value == "true" || value == "false" {
        Bool
    } else if value.parse::<i64>().is_ok() {
        Int {
            min: i64::MIN,
            max: i64::MAX,
        }
    } else {
        Text
    }
}

/// Whether a value may be saved. Only numbers can be wrong: the other kinds
/// are switches, lists or free text.
pub fn validate(kind: &FieldKind, value: &str) -> Result<(), Invalid> {
    let Int { min, max } = *kind else {
        return Ok(());
    };
    // Wider than the range, so that a huge number is out of range too.
    let number: i128 = value.parse().map_err(|_| Invalid::NotANumber)?;
    if (i128::from(min)..=i128::from(max)).contains(&number) {
        Ok(())
    } else {
        Err(Invalid::OutOfRange { min, max })
    }
}

/// Versions before 1.14 store these two as numbers.
fn numbered(field: &Field) -> bool {
    matches!(field.key, "difficulty" | "gamemode")
}

/// The place of the word in the world types of the versions before 1.19.
fn old_level_type(stored: &str) -> Option<usize> {
    OLD_LEVEL_TYPES
        .iter()
        .position(|word| word.eq_ignore_ascii_case(stored))
}

/// The place of the choice a stored value means, if it is one.
fn chosen(field: &Field, stored: &str) -> Option<usize> {
    let Choice(choices) = field.kind else {
        return None;
    };
    if field.key == "level-type" {
        // The server reads a word without `minecraft:` as one with it.
        let bare = |value: &str| value.strip_prefix("minecraft:") == Some(stored);
        return old_level_type(stored).or_else(|| {
            let mut values = choices.iter().map(|(value, _)| *value);
            values.position(|value| value == stored || bare(value))
        });
    }
    match stored.parse::<usize>() {
        Ok(number) if numbered(field) => (number < choices.len()).then_some(number),
        _ => choices.iter().position(|(value, _)| *value == stored),
    }
}

/// The label of the choice a stored value means, if it is one.
pub fn choice_label(field: &Field, stored: &str) -> Option<&'static str> {
    let Choice(choices) = field.kind else {
        return None;
    };
    chosen(field, stored).map(|at| choices[at].1)
}

/// Whether a server of this version of the game goes by the old words for a
/// type of world: the releases before 1.19, and the weekly snapshots before
/// 22w11a.
fn takes_old_words(game: &str) -> bool {
    // A weekly snapshot is its year, a "w", its week and a letter.
    if let Some((year, rest)) = game.split_once('w')
        && let Ok(year) = year.parse::<u32>()
        && let Some(Ok(week)) = rest.get(..2).map(str::parse::<u32>)
    {
        return (year, week) < (22, 11);
    }
    let mut parts = game.split(['.', '-', ' ', '_']);
    let mut number = || parts.next().and_then(|part| part.parse::<u32>().ok());
    matches!(number().zip(number()), Some((1, ..19)))
}

/// The picked type of world, at `at`, in the form `current` has: with its
/// namespace, bare, or as an old word.
fn level_type_to_store(
    field: &Field,
    (at, picked): (usize, &str),
    current: &str,
    game: &str,
) -> String {
    if current.contains(':') {
        return picked.to_string();
    }
    let old = match current {
        // Words of both forms.
        "flat" | "amplified" => takes_old_words(game),
        _ if old_level_type(current).is_some() => true,
        // A bare word of the newer form.
        _ if chosen(field, current).is_some() => false,
        // None of them, or nothing.
        _ => takes_old_words(game),
    };
    if old {
        let word = OLD_LEVEL_TYPES[at];
        let capitals = current.bytes().any(|byte| byte.is_ascii_uppercase())
            && !current.bytes().any(|byte| byte.is_ascii_lowercase());
        return if capitals {
            word.to_ascii_uppercase()
        } else {
            word.to_string()
        };
    }
    let bare = chosen(field, current).is_some();
    let word = picked.strip_prefix("minecraft:").filter(|_| bare);
    word.unwrap_or(picked).to_string()
}

/// What to store for the picked choice, in the form the file already uses.
/// `game` is the version of the server.
pub fn choice_to_stored(field: &Field, picked: &str, current: &str, game: &str) -> String {
    let Choice(choices) = field.kind else {
        return picked.to_string();
    };
    let Some(at) = choices.iter().position(|(value, _)| *value == picked) else {
        return picked.to_string();
    };
    // The same one again is no change of the file.
    if chosen(field, current) == Some(at) {
        return current.to_string();
    }
    if field.key == "level-type" {
        return level_type_to_store(field, (at, picked), current, game);
    }
    if numbered(field) && current.parse::<usize>().is_ok() {
        return at.to_string();
    }
    picked.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version that goes by the newer words.
    const NEW: &str = "26.4.1";

    const KEYS_26_4_1: &str = include_str!("../../tests/fixtures/server-properties-26.4.1.txt");

    fn common(key: &str) -> &'static Field {
        common_fields().iter().find(|f| f.key == key).unwrap()
    }

    #[test]
    fn common_fields_follow_the_table() {
        let got: Vec<(&str, &str)> = common_fields().iter().map(|f| (f.key, f.label)).collect();
        assert_eq!(
            got,
            [
                ("motd", "서버 소개 문구"),
                ("difficulty", "난이도"),
                ("gamemode", "게임 방식"),
                ("max-players", "최대 인원"),
                ("view-distance", "시야 거리"),
                ("simulation-distance", "동작 거리"),
                ("white-list", "화이트리스트 사용"),
                ("online-mode", "정품 계정만 접속"),
                ("pvp", "플레이어끼리 공격"),
                ("enable-command-block", "명령 블록 사용"),
                ("server-port", "포트"),
            ]
        );
        for f in common_fields() {
            assert!(!f.help.is_empty(), "{}", f.key);
            assert_eq!(field(f.key), Some(f));
        }
        assert_eq!(
            common("max-players").kind,
            FieldKind::Int { min: 1, max: 1000 }
        );
        assert_eq!(
            common("view-distance").kind,
            FieldKind::Int { min: 3, max: 32 }
        );
        assert_eq!(
            common("simulation-distance").kind,
            FieldKind::Int { min: 3, max: 32 }
        );
        assert_eq!(
            common("server-port").kind,
            FieldKind::Int { min: 1, max: 65535 }
        );
    }

    #[test]
    fn old_numeric_choices_stay_numeric() {
        let d = common_fields()
            .iter()
            .find(|f| f.key == "difficulty")
            .unwrap();
        assert_eq!(choice_label(d, "1"), Some("쉬움"));
        assert_eq!(choice_label(d, "easy"), Some("쉬움"));
        assert_eq!(choice_to_stored(d, "hard", "1", NEW), "3");
        assert_eq!(choice_to_stored(d, "hard", "easy", NEW), "hard");
        let g = common("gamemode");
        assert_eq!(choice_label(g, "3"), Some("관전"));
        assert_eq!(choice_to_stored(g, "creative", "0", NEW), "1");
    }

    #[test]
    fn only_difficulty_and_gamemode_have_numbers() {
        let compression = field("region-file-compression").unwrap();
        assert_eq!(choice_label(compression, "1"), None);
        assert_eq!(choice_to_stored(compression, "lz4", "1", NEW), "lz4");
        assert_eq!(choice_label(common("difficulty"), "4"), None);
        assert_eq!(choice_label(common("motd"), "1"), None);
    }

    #[test]
    fn the_world_type_is_a_choice_in_the_words_the_file_uses() {
        let field = field("level-type").unwrap();
        let FieldKind::Choice(choices) = field.kind else {
            panic!("no choice: {:?}", field.kind);
        };
        let labels: Vec<&str> = choices.iter().map(|(_, label)| *label).collect();
        assert_eq!(labels, ["기본", "평지", "넓은 지형", "증폭"]);
        // The words of 1.19 and later, and those of the versions before.
        for (stored, label) in [
            ("minecraft:normal", "기본"),
            ("minecraft:flat", "평지"),
            ("minecraft:large_biomes", "넓은 지형"),
            ("minecraft:amplified", "증폭"),
            ("default", "기본"),
            ("DEFAULT", "기본"),
            ("flat", "평지"),
            ("largeBiomes", "넓은 지형"),
            ("LARGEBIOMES", "넓은 지형"),
            ("amplified", "증폭"),
            ("normal", "기본"),
            ("large_biomes", "넓은 지형"),
        ] {
            assert_eq!(choice_label(field, stored), Some(label), "{stored}");
        }
        for stored in ["buffet", "minecraft:single_biome_surface", "mod:sky", ""] {
            assert_eq!(choice_label(field, stored), None, "{stored}");
        }
        for (picked, current, stored) in [
            ("minecraft:flat", "minecraft:normal", "minecraft:flat"),
            ("minecraft:large_biomes", "default", "largeBiomes"),
            ("minecraft:normal", "largeBiomes", "default"),
            ("minecraft:large_biomes", "DEFAULT", "LARGEBIOMES"),
            ("minecraft:amplified", "flat", "amplified"),
            ("minecraft:flat", "buffet", "minecraft:flat"),
            // The same one again is no change of the file.
            ("minecraft:large_biomes", "LargeBiomes", "LargeBiomes"),
            ("minecraft:normal", "normal", "normal"),
        ] {
            let got = choice_to_stored(field, picked, current, NEW);
            assert_eq!(got, stored, "{picked} over {current}");
        }
    }

    #[test]
    fn a_changed_type_of_the_world_keeps_the_form_the_file_has() {
        let field = field("level-type").unwrap();
        // What the file has, what is picked, the version and what is written.
        for (current, picked, game, written) in [
            (
                "minecraft:normal",
                "minecraft:flat",
                "1.20.1",
                "minecraft:flat",
            ),
            ("normal", "minecraft:large_biomes", NEW, "large_biomes"),
            ("large_biomes", "minecraft:normal", NEW, "normal"),
            ("default", "minecraft:flat", "1.16.5", "flat"),
            ("DEFAULT", "minecraft:flat", "1.16.5", "FLAT"),
            ("largeBiomes", "minecraft:normal", "1.16.5", "default"),
            // Words both forms have: the version says which form it is.
            ("flat", "minecraft:normal", "1.16.5", "default"),
            ("flat", "minecraft:normal", NEW, "normal"),
            (
                "amplified",
                "minecraft:large_biomes",
                "1.18.2",
                "largeBiomes",
            ),
            (
                "amplified",
                "minecraft:large_biomes",
                "1.19",
                "large_biomes",
            ),
            // Weekly snapshots go by their year and week, and a trial of a
            // release as the release.
            ("flat", "minecraft:large_biomes", "21w44a", "largeBiomes"),
            ("flat", "minecraft:large_biomes", "22w10a", "largeBiomes"),
            ("flat", "minecraft:large_biomes", "22w11a", "large_biomes"),
            ("flat", "minecraft:large_biomes", "22w24a", "large_biomes"),
            (
                "flat",
                "minecraft:large_biomes",
                "1.18.2-pre1",
                "largeBiomes",
            ),
            // None of the four, or nothing: by the version, but a namespace
            // stays.
            ("", "minecraft:flat", "1.12.2", "flat"),
            ("", "minecraft:flat", NEW, "minecraft:flat"),
            ("buffet", "minecraft:normal", "1.16.5", "default"),
            ("mod:sky", "minecraft:normal", "1.16.5", "minecraft:normal"),
        ] {
            let got = choice_to_stored(field, picked, current, game);
            assert_eq!(got, written, "{picked} over {current:?} of {game}");
        }
    }

    #[test]
    fn the_name_of_the_world_stands_above_what_is_only_for_a_new_one() {
        let world = sections().iter().find(|s| s.id == "world").unwrap();
        let [first, new] = world.groups else {
            panic!("{:?}", world.groups);
        };
        assert_eq!(first.title, None);
        assert!(first.keys.contains(&"level-name"));
        assert_eq!(new.title, Some("새 월드"));
        assert!(!new.keys.contains(&"level-name"));
    }

    #[test]
    fn ranges() {
        assert_eq!(
            validate(&FieldKind::Int { min: 1, max: 65535 }, "70000"),
            Err(Invalid::OutOfRange { min: 1, max: 65535 })
        );
        assert_eq!(
            validate(&FieldKind::Int { min: 1, max: 65535 }, "abc"),
            Err(Invalid::NotANumber)
        );
        let port = FieldKind::Int { min: 1, max: 65535 };
        assert_eq!(validate(&port, "1"), Ok(()));
        assert_eq!(validate(&port, "65535"), Ok(()));
        assert_eq!(validate(&port, ""), Err(Invalid::NotANumber));
        assert_eq!(
            validate(&port, "99999999999999999999"),
            Err(Invalid::OutOfRange { min: 1, max: 65535 })
        );
        assert_eq!(validate(&FieldKind::Text, "abc"), Ok(()));
    }

    #[test]
    fn every_key_of_26_4_1_has_a_label() {
        assert_eq!(KEYS_26_4_1.lines().count(), 73);
        // Paper adds `debug`.
        for key in KEYS_26_4_1.lines().chain(["debug"]) {
            let f = field(key).unwrap_or_else(|| panic!("no field for {key}"));
            assert_eq!(f.key, key);
            assert!(!f.label.is_empty() && !f.help.is_empty(), "{key}");
        }
    }

    #[test]
    fn keys_of_older_versions_have_a_label() {
        for key in [
            "allow-nether",
            "announce-player-achievements",
            "enable-command-block",
            "max-build-height",
            "previews-chat",
            "pvp",
            "resource-pack-hash",
            "snooper-enabled",
            "spawn-animals",
            "spawn-monsters",
            "spawn-npcs",
        ] {
            assert!(field(key).is_some(), "{key}");
        }
        assert_eq!(field("custom.key"), None);
    }

    #[test]
    fn secrets_are_marked() {
        for key in [
            "rcon.password",
            "management-server-secret",
            "management-server-tls-keystore-password",
        ] {
            assert_eq!(field(key).unwrap().kind, FieldKind::Secret, "{key}");
        }
    }

    #[test]
    fn unknown_keys_are_edited_by_the_shape_of_their_value() {
        assert_eq!(guess_kind("true"), FieldKind::Bool);
        assert_eq!(guess_kind("false"), FieldKind::Bool);
        assert_eq!(
            guess_kind("-12"),
            FieldKind::Int {
                min: i64::MIN,
                max: i64::MAX
            }
        );
        assert_eq!(guess_kind("12a"), FieldKind::Text);
        assert_eq!(guess_kind(""), FieldKind::Text);
    }

    #[test]
    fn every_known_field_is_in_one_section_once() {
        let listed: Vec<&str> = sections()
            .iter()
            .flat_map(|section| section.groups)
            .flat_map(|group| group.keys)
            .copied()
            .collect();
        for f in common_fields().iter().chain(OTHERS) {
            let times = listed.iter().filter(|key| **key == f.key).count();
            assert_eq!(times, 1, "{}", f.key);
        }
        for key in &listed {
            assert!(field(key).is_some(), "no field for {key}");
        }
    }

    #[test]
    fn the_sections_come_in_their_order() {
        let got: Vec<(&str, &str)> = sections().iter().map(|s| (s.id, s.title)).collect();
        assert_eq!(
            got,
            [
                ("join", "접속과 보안"),
                ("world", "월드"),
                ("play", "몹과 플레이"),
                ("speed", "성능"),
                ("more", "고급"),
            ]
        );
    }
}

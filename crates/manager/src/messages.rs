//! What the user reads when something goes wrong: what happened and what to do
//! about it. Every `match` here names all its cases, so that a new one does not
//! compile without its text.
//!
//! None of it holds a full path, which could name the user, nor the English
//! text or the type of an error. What the log gets is [`kind_of`].

use mcsm_core::{
    Error, Instead,
    backup::place::BadPlace,
    core_change::Why,
    files::LockReason,
    install::InstallWarning,
    model::JavaVendor,
    places::{self, Kind, Refused, Spot},
    plans::BadSchedule,
    reach::NotAllowed,
    rights::Never,
    run::{Problem, StartError},
};
use mcsm_ui::bar::format_size;

use crate::{
    backend::{BrokenWhy, NoAddress},
    open::{OpenError, Place},
    pages::subject,
};

/// What happened and what to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub what: String,
    pub fix: String,
}

impl Notice {
    pub(crate) fn new(what: impl Into<String>, fix: impl Into<String>) -> Notice {
        Notice {
            what: what.into(),
            fix: fix.into(),
        }
    }
}

/// The name of a file without the folders above it.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn megabytes(mb: u32) -> String {
    format_size(u64::from(mb) * 1024 * 1024)
}

fn vendor(vendor: JavaVendor) -> &'static str {
    match vendor {
        JavaVendor::Mojang => "Mojang",
        JavaVendor::Adoptium => "Adoptium",
    }
}

fn list(names: &[String]) -> String {
    names
        .iter()
        .map(|name| file_name(name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What is told once a folder in which a backup was being put back is as it
/// was before. `kept` is what someone made or wrote there after the backup
/// came, by the names it has now beside what was there before: it is in no
/// backup, so it is named.
pub fn taken_back(kept: &[String]) -> Notice {
    let mut what = "서버 폴더를 되살리기 전으로 돌려놓았습니다.".to_string();
    if !kept.is_empty() {
        let names = list(kept);
        what.push_str(&format!(" 그 뒤에 바뀐 것은 {names}로 남겨 두었습니다."));
    }
    Notice::new(what, "백업 화면에서 다시 되살릴 수 있습니다.")
}

/// The same of a change of the core that was broken off, with the same words
/// for what was kept beside.
pub fn core_taken_back(kept: &[String]) -> Notice {
    // Also of one that was being taken back: that is as before it as well.
    let mut what = "코어를 바꾸다 멈춰 하기 전으로 돌려놓았습니다.".to_string();
    if !kept.is_empty() {
        let names = list(kept);
        what.push_str(&format!(" 그 뒤에 바뀐 것은 {names}로 남겨 두었습니다."));
    }
    Notice::new(what, "서버 설정에서 다시 할 수 있습니다.")
}

pub fn explain(e: &Error) -> Notice {
    let n = |what: &str, fix: &str| Notice::new(what, fix);
    match e {
        Error::MissingEnv(_) => n(
            "Windows에서 사용자 폴더를 알 수 없습니다.",
            "PC를 다시 시작한 뒤 구동기를 다시 켜세요.",
        ),
        Error::Io { source, .. } => match source.kind() {
            std::io::ErrorKind::PermissionDenied => n(
                "파일을 읽거나 쓸 권한이 없습니다.",
                "폴더의 권한을 확인하고, 백신이 막고 있으면 이 구동기를 허용하세요.",
            ),
            std::io::ErrorKind::NotFound => n(
                "필요한 파일이나 폴더를 찾을 수 없습니다.",
                "옮기거나 지우지 않았는지 확인하세요.",
            ),
            std::io::ErrorKind::StorageFull => n(
                "디스크에 공간이 부족합니다.",
                "공간을 비운 뒤 다시 시도하세요.",
            ),
            _ => n(
                "파일을 읽거나 쓰지 못했습니다.",
                "디스크와 폴더를 확인한 뒤 다시 시도하세요.",
            ),
        },
        Error::Json { .. } => n(
            "구동기가 저장해 둔 정보 파일을 읽을 수 없습니다.",
            "파일이 손상되었을 수 있습니다. 구동기 기록 폴더를 확인하세요.",
        ),
        Error::ChangedOnDisk(_) => n(
            "저장하는 사이 다른 곳에서 파일이 바뀌었습니다.",
            "새로 불러온 뒤 다시 바꾸세요.",
        ),
        Error::Parse { file, source } => Notice::new(
            format!(
                "{}의 {}번째 줄 형식이 맞지 않습니다.",
                file_name(file),
                source.line
            ),
            "그 줄을 고친 뒤 다시 시도하세요.",
        ),
        Error::BadValue { key, .. } if key == "group_name" => n(
            "폴더 이름으로 쓸 수 없습니다.",
            "줄 바꿈 없이 64자까지 적어 주세요.",
        ),
        Error::BadValue { key, .. } => Notice::new(
            format!("{key} 값을 바꿀 수 없습니다."),
            "다른 값을 넣어 주세요.",
        ),
        Error::OtherServer(_) => explain_broken(BrokenWhy::OtherServer),
        Error::UnknownServer(_) => n(
            "서버를 목록에서 찾을 수 없습니다.",
            "구동기를 다시 열어 목록을 확인하세요.",
        ),
        Error::AlreadyListed(_) => n(
            "이미 서버 목록에 있는 서버입니다.",
            "목록에서 그 서버를 고르세요.",
        ),
        Error::Nested { .. } => n(
            "다른 서버 폴더와 겹치는 폴더입니다.",
            "서버마다 따로 된 폴더를 고르세요.",
        ),
        Error::ConfigExists(_) => n(
            "이 폴더에는 이미 구동기의 서버 정보가 있습니다.",
            "\"서버 불러오기\"로 다시 넣으세요.",
        ),
        Error::Busy(_) => n(
            "서버를 휴지통으로 보내는 중입니다.",
            "끝날 때까지 기다리세요.",
        ),
        Error::Changing(_) => n(
            "서버의 파일을 바꾸는 중입니다.",
            "잠시 기다린 뒤 다시 하세요.",
        ),
        Error::RunSince(_) => explain_run_since(),
        Error::AlreadyRunning(_) => n("서버가 켜져 있습니다.", "서버를 끈 뒤 다시 시도하세요."),
        Error::RunsElsewhere(_) => explain_elsewhere(),
        Error::NotRunning(_) => n("서버가 꺼져 있습니다.", "서버를 켠 뒤 다시 시도하세요."),
        Error::CommandsWaiting(_) => n(
            "서버가 명령을 제때 읽지 못하고 있습니다.",
            "잠시 기다린 뒤 다시 보내세요.",
        ),
        Error::ConsoleClosed(_) => n(
            "서버가 더 이상 명령을 받지 않습니다.",
            "끄기를 다시 누르고, 그래도 안 되면 강제로 끄세요.",
        ),
        Error::Trash { .. } => n(
            "서버 폴더를 휴지통으로 보내지 못했습니다.",
            "폴더를 쓰는 프로그램을 닫고 다시 시도하세요.",
        ),
        Error::Offline => n(
            "인터넷에 연결하지 못했습니다.",
            "인터넷 연결을 확인하고 다시 시도하세요.",
        ),
        Error::HttpStatus(status) => Notice::new(
            format!("파일을 주는 곳이 요청을 거절했습니다(응답 {status})."),
            "잠시 뒤 다시 시도하세요.",
        ),
        // Only Modrinth answers so, and it counts by the minute.
        Error::TooManyRequests => n(
            "Modrinth에 너무 자주 물었습니다.",
            "1분쯤 뒤에 다시 시도하세요.",
        ),
        Error::Request(_) => n(
            "다운로드 주소로 요청하지 못했습니다.",
            "잠시 뒤 다시 시도하고, 계속되면 다른 버전을 고르세요.",
        ),
        Error::HashMismatch { .. } => n(
            "받은 파일이 원래 파일과 다릅니다.",
            "다시 받아 보고, 계속되면 다른 빌드를 고르세요.",
        ),
        Error::DiskFull { need } => Notice::new(
            "디스크에 공간이 부족합니다.",
            match need {
                Some(need) => format!("{}보다 넉넉히 비운 뒤 다시 시도하세요.", format_size(*need)),
                None => "공간을 비운 뒤 다시 시도하세요.".to_string(),
            },
        ),
        Error::Cancelled => n("작업을 취소했습니다.", "필요하면 다시 시도하세요."),
        Error::ScheduleGoesOn => n(
            "예약이 실행되고 있습니다.",
            "예약이 끝난 뒤 다시 시도하세요.",
        ),
        Error::SchedulesHeld => n(
            "폴더를 옮기는 중입니다.",
            "다 옮기면 구동기가 다시 켜집니다.",
        ),
        Error::UnknownVersion(version) => Notice::new(
            format!("버전 {version}을(를) 찾을 수 없습니다."),
            "버전 목록에서 다시 고르세요.",
        ),
        Error::UnknownBuild { game, build } => Notice::new(
            format!("버전 {game}의 빌드 {build}은(는) 설치할 수 없습니다."),
            "다른 빌드를 고르세요.",
        ),
        Error::NoBuild(game) => Notice::new(
            format!("버전 {game}에는 설치할 수 있는 파일이 없습니다."),
            "다른 버전을 고르세요.",
        ),
        Error::BadAnswer { .. } => n(
            "다운로드 서버의 답을 이해할 수 없습니다.",
            "잠시 뒤 다시 시도하고, 계속되면 구동기를 최신 버전으로 바꾸세요.",
        ),
        Error::BadBundle { .. } => n(
            "구동기에 들어 있는 버전 목록이 잘못되었습니다.",
            "구동기를 다시 설치하세요.",
        ),
        Error::MissingLoader => n(
            "Arclight는 모드 로더를 골라야 합니다.",
            "Forge, NeoForge, Fabric 중 하나를 고르세요.",
        ),
        Error::NoJava { major } => Notice::new(
            format!("받을 수 있는 Java {major}이(가) 없습니다."),
            "Java 제공처를 바꾸거나 이 PC의 Java를 직접 고르세요.",
        ),
        // As the form says it of the same Java.
        Error::JavaTooOld { has, needs } => Notice::new(
            format!(
                "Java {has}입니다. 이 버전에는 Java {needs}{} 필요합니다.",
                subject(needs)
            ),
            "Java를 다시 고르세요.",
        ),
        Error::NotJava(_) => n(
            "고른 파일은 쓸 수 있는 Java가 아닙니다.",
            "java.exe 파일을 다시 고르세요.",
        ),
        Error::BadPack => n(
            "이 모드팩 파일은 쓸 수 없습니다.",
            "파일을 다시 받거나 다른 모드팩을 고르세요.",
        ),
        Error::PackWithoutMods => n(
            "이 파일에는 모드가 들어 있지 않습니다.",
            "서버용 묶음(Server Pack)을 받아 주세요.",
        ),
        Error::PackKindUnknown => n(
            "이 모드팩이 어떤 서버용인지 알 수 없습니다.",
            "서버 종류와 버전을 고르세요.",
        ),
        Error::BuildGone => n(
            "모드팩이 정한 빌드를 이제 받을 수 없습니다.",
            "다른 모드팩 버전을 고르세요.",
        ),
        Error::PackOfAnother => n(
            "고른 것과 다른 모드팩이거나 다른 모드 로더용입니다.",
            "모드팩 버전을 다시 고르세요.",
        ),
        Error::PackUnsettled(_) => n(
            "모드팩은 바뀌었지만 기록하지 못했습니다.",
            "잠시 뒤 다시 하세요. 그때까지 서버를 켜거나 바꿀 수 없습니다.",
        ),
        // Where a button gives the changes up, it is asked there instead.
        Error::ContentWaits(_) => n(
            "다음에 켤 때 바뀔 콘텐츠가 있습니다.",
            "서버를 한 번 켠 뒤 다시 하세요.",
        ),
        Error::BadName(_) => n(
            "Windows에서 쓸 수 없는 이름입니다.",
            "다른 이름을 적으세요.",
        ),
        Error::NameUnkept(name) => Notice::new(
            format!("{name}은(는) 백업할 수 없는 이름입니다."),
            "이름을 바꾸거나 지운 뒤 다시 백업하세요.",
        ),
        Error::WorldLoadsPrograms(name) => Notice::new(
            format!("{name} 폴더는 월드로 쓸 수 없습니다."),
            "서버 설정의 level-name을 다른 이름으로 바꾸세요.",
        ),
        Error::NamesAlike(name) => Notice::new(
            format!("{name}과(와) 같은 이름으로 다뤄지는 파일이 있습니다."),
            "둘 중 하나의 이름을 바꾼 뒤 다시 백업하세요.",
        ),
        Error::RootFolder => n(
            "서버 폴더 자체는 바꿀 수 없습니다.",
            "폴더 안의 파일을 고르세요.",
        ),
        Error::Link { name } => Notice::new(
            format!("{}은(는) 바로가기라서 따라가지 않습니다.", file_name(name)),
            "원본이 있는 폴더에서 여세요.",
        ),
        Error::Exists { name } => Notice::new(
            format!("{}이(가) 이미 있습니다.", file_name(name)),
            "다른 이름을 적으세요.",
        ),
        // With the whole place: it can be deep below the server folder.
        Error::PackBlocked { name } => Notice::new(
            format!("{name}이(가) 이미 있습니다."),
            "이름을 바꾸거나 다른 곳으로 옮긴 뒤 다시 시도하세요.",
        ),
        Error::Locked { name, reason } => {
            let name = file_name(name);
            match reason {
                LockReason::WorldInUse => Notice::new(
                    format!("{name}은(는) 켜진 서버가 쓰는 월드입니다."),
                    "서버를 끈 뒤 다시 시도하세요.",
                ),
                LockReason::NeededToStart => Notice::new(
                    format!("{name}은(는) 서버를 켜는 데 쓰는 파일입니다."),
                    "서버를 끈 뒤 다시 시도하세요.",
                ),
                LockReason::RunsElsewhere => explain_elsewhere(),
                LockReason::ManagerFile => Notice::new(
                    format!("{name}은(는) 구동기가 쓰는 파일입니다."),
                    "그대로 두세요.",
                ),
            }
        }
        Error::Unconfirmed { name } => Notice::new(
            format!("{}은(는) 월드라서 확인이 필요합니다.", file_name(name)),
            "확인 창에서 다시 눌러 주세요.",
        ),
        Error::NoRecycleBin { name } => Notice::new(
            format!("{}은(는) 휴지통으로 보낼 수 없습니다.", file_name(name)),
            "완전히 지우려면 확인 창에서 다시 고르세요.",
        ),
        Error::NoSuchChange => n(
            "이제 되돌릴 수 없습니다.",
            "필요한 버전을 다시 넣어 주세요.",
        ),
        Error::RootChanged(_) => n(
            "서버 폴더가 다른 것으로 바뀌었습니다.",
            "화면을 다시 열어 주세요.",
        ),
        Error::Changed { name } => Notice::new(
            format!("작업하는 사이 {}이(가) 바뀌었습니다.", file_name(name)),
            "새로 불러온 뒤 다시 시도하세요.",
        ),
        Error::OtherFolder => n(
            "다른 서버에서 지운 파일은 여기에 되돌릴 수 없습니다.",
            "그 서버의 파일 화면에서 되돌리세요.",
        ),
        Error::NotTakenBack { names, .. } => Notice::new(
            format!("일부를 원래대로 되돌리지 못했습니다: {}.", list(names)),
            "폴더를 확인하고, 없어진 파일은 휴지통에서 복원하세요.",
        ),
        Error::BinWouldTake { name } => Notice::new(
            format!("{}은(는) 휴지통으로 보낼 수 있습니다.", file_name(name)),
            "완전히 지우지 말고 휴지통으로 보내세요.",
        ),
        Error::NotDeleted { names, .. } => Notice::new(
            format!("일부를 지우지 못했습니다: {}.", list(names)),
            "다른 프로그램이 쓰고 있으면 닫고 다시 시도하세요.",
        ),
        Error::LeftInRecycleBin { names } => Notice::new(
            format!("되돌리지 못한 것이 휴지통에 남았습니다: {}.", list(names)),
            "휴지통에서 직접 복원하세요.",
        ),
        Error::InUse { name } => Notice::new(
            format!("{}을(를) 다른 프로그램이 쓰고 있습니다.", file_name(name)),
            "그 프로그램을 닫고 다시 시도하세요.",
        ),
        Error::NotText { name } => Notice::new(
            format!(
                "{}은(는) 글 파일이 아니라 여기서 고칠 수 없습니다.",
                file_name(name)
            ),
            "Windows에서 정해진 프로그램으로 여세요.",
        ),
        Error::NeedsUtf8 { name } => Notice::new(
            format!(
                "{}에는 CP949로 적을 수 없는 글자가 있습니다.",
                file_name(name)
            ),
            "UTF-8로 저장하세요.",
        ),
        Error::IntoItself { name } => Notice::new(
            format!("{}을(를) 자기 안으로 넣을 수 없습니다.", file_name(name)),
            "다른 폴더를 고르세요.",
        ),
        Error::EulaNotAccepted => n(
            "Minecraft EULA에 동의해야 서버를 만들 수 있습니다.",
            "서버를 만들 때 뜨는 창에서 동의하세요.",
        ),
        Error::FolderNotWritable(_) => n(
            "새 서버를 만들 폴더에 쓸 수 없습니다.",
            "구동기 설정에서 다른 폴더를 고르세요.",
        ),
        Error::PathTooLong(_) => n(
            "서버 폴더의 경로가 너무 깁니다.",
            "폴더를 더 짧은 경로로 옮기세요.",
        ),
        Error::UnsafeFolder(_) => n(
            "이 PC의 다른 계정이 바꿀 수 있는 폴더라 믿을 수 없습니다.",
            "그 폴더의 권한을 확인한 뒤 다시 시도하세요.",
        ),
        Error::InstallerFailed { code, .. } => Notice::new(
            format!("설치 프로그램이 오류로 끝났습니다(코드 {code})."),
            "다시 시도하고, 계속되면 다른 빌드를 고르세요.",
        ),
        Error::StillRunning => n(
            "설치에 쓴 프로그램이 아직 실행 중일 수 있어 폴더를 남겨 두었습니다.",
            "구동기를 다시 켜면 정리됩니다.",
        ),
        Error::NothingToStart => n(
            "서버를 켤 파일을 찾지 못했습니다.",
            "서버 파일이 폴더에 있는지 확인하세요.",
        ),
        Error::NotAServer(_) => n(
            "이 폴더에서 서버를 찾지 못했습니다.",
            "server.properties나 서버 jar가 있는 폴더를 고르세요.",
        ),
        Error::NotContent => n(
            "모드, 플러그인, 데이터팩이 아닙니다.",
            "jar나 zip 파일을 고르세요.",
        ),
        Error::BadAddress => n(
            "받을 수 없는 주소입니다.",
            "https로 시작하는 인터넷 주소를 넣으세요.",
        ),
        Error::UnsuitableFolder(_) => n(
            "이 폴더는 서버로 추가할 수 없습니다.",
            "서버 파일만 들어 있는 폴더를 고르세요.",
        ),
        Error::BackupFolder { holds: false, .. } => n(
            "백업 폴더 안이라 서버로 쓸 수 없습니다.",
            "폴더를 다른 곳으로 옮긴 뒤 추가하세요.",
        ),
        Error::BackupFolder { holds: true, .. } => n(
            "백업 폴더가 들어 있어 서버로 쓸 수 없습니다.",
            "백업 폴더가 없는 폴더를 고르세요.",
        ),
        Error::OwnFolder(_) => n(
            "구동기가 쓰는 폴더라 서버를 둘 수 없습니다.",
            "다른 폴더를 고르세요.",
        ),
        Error::NotSigned => n(
            "새 버전이 이 구동기를 만든 사람의 것인지 확인하지 못했습니다.",
            "받지 않았습니다. 나중에 다시 확인하세요.",
        ),
        Error::PlaceAway(Kind::Java) => n(
            "Java 폴더를 찾을 수 없습니다.",
            "드라이브를 연결하거나 구동기 설정에서 다른 폴더를 고르세요.",
        ),
        Error::PlaceAway(Kind::Cache) => n(
            "캐시 폴더를 찾을 수 없습니다.",
            "드라이브를 연결하거나 구동기 설정에서 다른 폴더를 고르세요.",
        ),
        Error::PlacesDamaged => n(
            "Java와 캐시 폴더의 위치를 적어 둔 파일이 손상되었습니다.",
            "설치 파일을 다시 실행해 위치를 골라 주세요.",
        ),
        Error::BadPlace(why) => explain_place(why),
        Error::HoldsServer(_) => n(
            "구동기가 비우려던 폴더에 서버가 있어 그대로 두고 멈췄습니다.",
            "그 서버의 폴더를 다른 곳으로 옮긴 뒤 다시 시도하세요.",
        ),
        Error::HoldsBackups(_) => n(
            "구동기가 비우려던 폴더에 백업이 있어 그대로 두고 멈췄습니다.",
            "그 서버의 백업 폴더를 다른 곳으로 옮긴 뒤 다시 시도하세요.",
        ),
        Error::BadSchedule(why) => explain_schedule(*why),
        Error::BackupPlace(why) => explain_backup_place(*why),
        Error::NoWorld => n(
            "백업할 월드가 없습니다.",
            "서버를 한 번 켜서 월드를 만든 뒤 백업하세요.",
        ),
        Error::WorldIsLink(name) => Notice::new(
            format!(
                "월드 {}이(가) 바로가기라서 백업하지 못했습니다.",
                file_name(name)
            ),
            "원본 월드 폴더를 서버 폴더 안으로 옮기세요.",
        ),
        Error::WorldChanging(name) => Notice::new(
            format!(
                "백업하는 사이 {}이(가) 계속 바뀌어 백업하지 못했습니다.",
                file_name(name)
            ),
            "잠시 뒤 다시 백업하세요.",
        ),
        Error::BackupDamaged(name) => Notice::new(
            format!("이 백업의 {}이(가) 손상되었습니다.", file_name(name)),
            "다른 백업을 고르세요.",
        ),
        Error::BackupUnsettled(_) => n(
            "백업이 디스크에 다 저장되었는지 확인하지 못했습니다.",
            "백업 폴더가 있는 드라이브를 확인하고 다시 백업하세요.",
        ),
        Error::BackupKept => n(
            "지키기로 한 백업이라 지우지 않았습니다.",
            "지키기를 끈 뒤 지우세요.",
        ),
        Error::UnknownBackup(_) => n(
            "백업을 찾을 수 없습니다.",
            "이미 지웠는지 백업 목록에서 확인하세요.",
        ),
        Error::NoRoom { need, free } => Notice::new(
            format!(
                "백업에 {}가 필요한데 남은 공간이 {}입니다.",
                format_size(*need),
                format_size(*free)
            ),
            "공간을 비우거나 백업 폴더를 다른 드라이브로 바꾸세요.",
        ),
        Error::CannotPauseSaving(_) => n(
            "구동기가 켜지 않은 서버라 백업하지 못했습니다.",
            "서버를 끄고 구동기에서 다시 켠 뒤 백업하세요.",
        ),
        Error::NotSaved(_) => n(
            "서버가 월드를 저장했다고 알리지 않아 백업하지 못했습니다.",
            "잠시 뒤 다시 백업하고, 계속되면 서버를 끄고 백업하세요.",
        ),
        Error::SavingMayBeOff(_) => n(
            "서버가 월드를 저장하지 않는 상태일 수 있습니다.",
            "서버를 다시 시작하세요.",
        ),
        Error::NoWorldInBackup => n("이 백업에는 월드가 없습니다.", "다른 백업을 고르세요."),
        Error::WorldOfOtherKind(instead) => n(
            "서버 종류가 바뀌기 전의 백업이라 월드만 되살릴 수 없습니다.",
            match instead {
                Instead::Whole => "\"서버 전체\"로 되살리세요.",
                // An automatic backup holds only worlds.
                Instead::UndoFirst => "코어 바꾸기를 먼저 되돌리세요.",
                Instead::Export => "zip으로 내보내 쓰세요.",
            },
        ),
        Error::RestoreUnfinished(_) => n(
            "하던 일이 중간에 멈춰 서버 폴더를 처음 상태로 돌려놓지 못했습니다.",
            "서버 폴더를 쓰는 프로그램을 닫고 구동기를 다시 켜세요. 그래도 같으면 서버 폴더의 .mcsm-restore 폴더를 다른 곳으로 옮기세요.",
        ),
        Error::CoreChangeRefused(why) => match why {
            Why::SpigotWorld => n(
                "Spigot이 26.1부터 저장한 월드는 다른 종류로 옮길 수 없습니다.",
                "지금 종류를 그대로 쓰세요.",
            ),
            Why::NotTried => n(
                "이 종류로 바꾸는 것은 아직 확인하지 못했습니다.",
                "다른 종류를 고르세요.",
            ),
            Why::InTheWay(at) => Notice::new(
                format!("월드를 옮길 자리에 이미 파일이 있습니다: {at}."),
                "둘 중 쓰지 않는 것을 다른 곳으로 옮긴 뒤 다시 시도하세요.",
            ),
            Why::FolderInTheWay(at) => Notice::new(
                format!("새 코어의 파일이 놓일 자리에 폴더가 있습니다: {at}."),
                "그 폴더의 이름을 바꾸거나 다른 곳으로 옮긴 뒤 다시 시도하세요.",
            ),
            Why::NoWayBack(at) => Notice::new(
                format!("서버를 켜는 파일이 서버 폴더에 없거나 링크입니다: {at}."),
                "그 파일을 서버 폴더에 넣은 뒤 다시 시도하세요.",
            ),
            Why::UnknownVersion => n(
                "월드를 저장한 버전을 확인할 수 없어 종류를 바꿀 수 없습니다.",
                "인터넷 연결을 확인하고 버전 목록을 새로 받은 뒤 다시 시도하세요.",
            ),
        },
        Error::CoreUnsettled(_) => n(
            "지난 코어 바꾸기의 기록을 읽지 못해 마무리하지 못했습니다.",
            "구동기를 다시 켜면 다시 시도합니다. 그때까지 이 서버의 코어는 바꾸거나 되돌릴 수 없습니다.",
        ),
        // The core is downloaded anew instead, so this is not seen.
        Error::CoreDamaged => n("보관한 코어가 손상되었습니다.", "다시 시도하세요."),
        Error::BadLevelFile(_) => n(
            "월드의 level.dat 파일을 읽을 수 없습니다.",
            "백업에서 월드를 되살리세요.",
        ),
        Error::ListUnreadable { file } => Notice::new(
            format!("{file} 명단을 읽을 수 없어 바꾸지 않았습니다."),
            "파일을 확인하세요. 옛 형식(.txt)의 명단이면 서버를 한 번 켰다 끄세요.",
        ),
        Error::WorldInUse => n(
            "쓰는 중인 월드는 지울 수 없습니다.",
            "서버를 끄거나 다른 월드로 바꾼 뒤 지우세요.",
        ),
        Error::BadArchive(name) => Notice::new(
            format!("{}의 압축을 풀 수 없습니다.", file_name(name)),
            "파일을 다시 받거나 다시 압축해 주세요.",
        ),
        Error::Firewall(why) => explain_firewall(*why),
        // The three of the design, word for word.
        Error::NeedsRights { .. } | Error::RightsDeclined => n(
            "관리자 권한을 허용하지 않아 이 폴더를 쓸 수 없습니다.",
            "다시 시도하거나 다른 폴더를 고르세요.",
        ),
        Error::NoRights(Never::Server) => n(
            "이 폴더에는 쓸 수 없습니다.",
            "서버를 다른 폴더로 옮긴 뒤 불러오세요.",
        ),
        Error::NoRights(_) => n("Windows가 쓰는 폴더입니다.", "다른 폴더를 고르세요."),
        Error::RightsNotTaken | Error::RightsNotPutBack => n(
            "이 폴더의 권한을 바꾸지 못했습니다.",
            "다른 폴더를 고르세요.",
        ),
    }
}

fn explain_firewall(why: NotAllowed) -> Notice {
    let n = |what: &str, fix: &str| Notice::new(what, fix);
    match why {
        NotAllowed::Managed => n(
            "이 PC의 방화벽은 회사나 학교에서 관리해 규칙을 바꿀 수 없습니다.",
            "PC를 관리하는 곳에 물어보세요.",
        ),
        NotAllowed::AllBlocked => n(
            "Windows 방화벽이 들어오는 연결을 모두 막고 있습니다.",
            "Windows 방화벽 설정에서 들어오는 연결을 모두 차단하는 것을 끈 뒤 다시 시도하세요.",
        ),
        NotAllowed::OtherRule => n(
            "Windows 방화벽의 다른 규칙이 이 포트를 막고 있습니다.",
            "Windows 방화벽의 인바운드 규칙에서 그 규칙을 끈 뒤 다시 시도하세요.",
        ),
        NotAllowed::ThisJava => n(
            "Windows 방화벽에 이 서버의 Java를 막는 규칙이 있습니다.",
            "막는 규칙을 끄고 허용하세요.",
        ),
        NotAllowed::JavaPlace => n(
            "이 서버의 Java가 있는 곳은 방화벽 규칙에 넣을 수 없습니다.",
            "이 PC의 드라이브에 있고 폴더 이름에 %가 없는 Java로 바꾼 뒤 다시 시도하세요.",
        ),
        // The page shows it anew and says nothing.
        NotAllowed::Changed => n(
            "그동안 서버의 Java나 포트가 바뀌었습니다.",
            "다시 시도하세요.",
        ),
        NotAllowed::Failed => n(
            "Windows 방화벽 규칙을 바꾸지 못했습니다.",
            "잠시 뒤 다시 시도하세요.",
        ),
    }
}

fn explain_schedule(why: BadSchedule) -> Notice {
    let n = |what: &str, fix: &str| Notice::new(what, fix);
    match why {
        BadSchedule::Name => n(
            "예약 이름이 비었거나 너무 길거나 한 줄이 아닙니다.",
            "이름을 64자까지 한 줄로 적으세요.",
        ),
        BadSchedule::Minutes => n("쓸 수 없는 간격입니다.", "목록에 있는 간격을 고르세요."),
        BadSchedule::Time => n(
            "시각이 올바르지 않습니다.",
            "0:00부터 23:59 사이로 정하세요.",
        ),
        BadSchedule::Day => n("날짜가 올바르지 않습니다.", "1일부터 31일 사이로 고르세요."),
        BadSchedule::NoDays => n("고른 요일이 없습니다.", "요일을 하나 이상 고르세요."),
        BadSchedule::NoSteps => n(
            "단계가 없는 예약은 켤 수 없습니다.",
            "단계를 먼저 추가하세요.",
        ),
        BadSchedule::Text => n(
            "메시지나 명령어가 비었거나 너무 길거나 한 줄이 아닙니다.",
            "256자까지 한 줄로 적으세요.",
        ),
        BadSchedule::Wait => n(
            "기다리는 시간이 올바르지 않습니다.",
            "1초에서 2시간 사이로 정하세요.",
        ),
        BadSchedule::Reserved => n(
            "자동 백업 예약은 때만 바꿀 수 있습니다.",
            "이름과 단계는 그대로 두세요.",
        ),
        BadSchedule::Id => n("예약의 id가 올바르지 않습니다.", "예약을 새로 만드세요."),
        BadSchedule::TooMany => n(
            "예약이나 단계가 너무 많습니다.",
            "32개까지만 되니 필요 없는 것을 지우세요.",
        ),
    }
}

fn explain_backup_place(why: BadPlace) -> Notice {
    let n = |what: &str, fix: &str| Notice::new(what, fix);
    match why {
        BadPlace::InServer => n(
            "서버 폴더 안에는 백업을 둘 수 없습니다.",
            "서버 폴더 밖의 폴더를 고르세요.",
        ),
        BadPlace::HoldsServer => n(
            "서버가 들어 있는 폴더에는 백업을 둘 수 없습니다.",
            "백업만 담을 폴더를 고르세요.",
        ),
        BadPlace::AppFolder => n(
            "구동기가 쓰는 폴더에는 백업을 둘 수 없습니다.",
            "다른 폴더를 고르세요.",
        ),
        BadPlace::DriveRoot => n(
            "드라이브 전체는 백업 폴더로 고를 수 없습니다.",
            "드라이브 안에 폴더를 만들어 고르세요.",
        ),
        BadPlace::OtherServer => n(
            "다른 서버의 백업이 있는 폴더입니다.",
            "다른 폴더를 고르세요.",
        ),
        BadPlace::Missing => n(
            "백업 폴더를 찾을 수 없습니다.",
            "드라이브를 연결하거나 백업 설정에서 폴더를 다시 고르세요.",
        ),
        BadPlace::NotWritable => n(
            "백업 폴더에 쓸 수 없습니다.",
            "폴더의 권한을 확인하거나 다른 폴더를 고르세요.",
        ),
        BadPlace::Link => n(
            "바로가기 폴더에는 백업을 둘 수 없습니다.",
            "원본 폴더를 고르세요.",
        ),
    }
}

fn spot(spot: Spot) -> &'static str {
    match spot {
        Spot::Program => "구동기",
        Spot::Servers => "서버",
        Spot::Java => "Java",
        Spot::Cache => "캐시 파일",
        Spot::App => "구동기 정보",
        Spot::Server => "등록된 서버",
        Spot::Backups => "백업",
    }
}

/// Why a place the user chose cannot be taken.
fn explain_place(why: &Refused) -> Notice {
    let of = |what: Spot, said: &str, fix: &str| Notice::new(format!("{} {said}", spot(what)), fix);
    match why {
        Refused::NotFull(what) => of(
            *what,
            "위치가 올바르지 않습니다.",
            r"C:\처럼 드라이브부터 적어 주세요.",
        ),
        Refused::Root(what) => of(
            *what,
            "위치로 드라이브 자체는 쓸 수 없습니다.",
            "드라이브 안의 폴더를 고르세요.",
        ),
        Refused::NoDrive(what) => of(
            *what,
            "위치의 드라이브를 찾을 수 없습니다.",
            "드라이브를 연결하거나 다른 폴더를 고르세요.",
        ),
        Refused::Locked(what) => of(
            *what,
            "위치에 쓸 수 없거나 관리자 권한이 필요합니다.",
            "다른 폴더를 고르세요.",
        ),
        Refused::Nested(inner, outer) => Notice::new(
            format!("{} 위치가 {} 위치와 겹칩니다.", spot(*inner), spot(*outer)),
            "서로의 안에 들어가지 않는 폴더를 고르세요.",
        ),
        Refused::Taken(what) => {
            let name = match what {
                Spot::Java => places::JAVA_FOLDER,
                _ => places::CACHE_FOLDER,
            };
            of(
                *what,
                &format!("위치에 {name} 폴더가 이미 있습니다."),
                "다른 폴더를 고르세요.",
            )
        }
        Refused::Runs(server) => Notice::new(
            format!("'{server}' 서버가 켜져 있습니다."),
            "서버를 끈 뒤 다시 하세요.",
        ),
    }
}

pub fn explain_problem(p: &Problem) -> Notice {
    match p {
        Problem::PortBusy { port } => Notice::new(
            format!("{port} 포트를 다른 프로그램이 쓰고 있습니다."),
            "그 프로그램을 끄거나 설정에서 포트를 바꾸세요.",
        ),
        Problem::PortUsedBy { port, server } => Notice::new(
            format!("{port} 포트를 '{server}'{} 쓰고 있습니다.", subject(server)),
            "그 서버를 끄거나 설정에서 포트를 바꾸세요.",
        ),
        Problem::LowMemory { need_mb, free_mb } => Notice::new(
            format!(
                "서버가 쓸 메모리 {}가 남은 메모리 {}보다 많습니다.",
                megabytes(*need_mb),
                megabytes(*free_mb)
            ),
            "다른 프로그램을 끄거나 서버 메모리를 줄이세요.",
        ),
        Problem::JavaMissing { .. } => Notice::new(
            "고른 Java를 찾을 수 없습니다.",
            "서버 설정에서 Java를 다시 고르세요.",
        ),
        Problem::FilesMissing { file } => Notice::new(
            format!("서버를 켜는 데 필요한 {} 파일이 없습니다.", file_name(file)),
            "파일을 되돌려 놓거나 서버를 새로 만드세요.",
        ),
        Problem::Log4jFile { file } => Notice::new(
            format!(
                "Log4j 보안 구멍을 막는 {} 파일을 만들지 못해 서버를 켜지 않았습니다.",
                file_name(file)
            ),
            "서버 폴더에 쓸 수 있는지 확인하고, 같은 이름의 파일이나 폴더가 있으면 지우세요.",
        ),
        Problem::EulaNotAccepted => Notice::new(
            "Minecraft EULA에 동의하지 않아 서버를 켤 수 없습니다.",
            "켜기를 누르면 뜨는 창에서 동의하세요.",
        ),
    }
}

/// All that is in the way of a start.
pub fn explain_start(e: &StartError) -> Vec<Notice> {
    match e {
        StartError::Problems(problems) => problems.iter().map(explain_problem).collect(),
        StartError::Other(error) => vec![explain(error)],
    }
}

pub fn explain_warning(w: &InstallWarning) -> Notice {
    match w {
        InstallWarning::SpigotHashDiffers => Notice::new(
            "이 PC에서 만든 Spigot이 Spigot이 만든 것과 다릅니다.",
            "문제가 있으면 다시 만들어 보세요.",
        ),
        InstallWarning::JavaFromOtherVendor(other) => Notice::new(
            format!(
                "고른 곳에 없는 Java라서 {}의 것을 받았습니다.",
                vendor(*other)
            ),
            "따로 할 일은 없습니다.",
        ),
        InstallWarning::NoBackupPlan => Notice::new(
            "백업 설정을 저장하지 못해 자동 백업이 꺼져 있습니다.",
            "백업 화면에서 자동 백업을 켜세요.",
        ),
        InstallWarning::NotVerified => Notice::new(
            "배포하는 곳이 확인값을 주지 않아 파일을 확인하지 못했습니다.",
            "믿을 수 있는 곳인지 확인하세요.",
        ),
        InstallWarning::OldLog4j => Notice::new(
            "오래된 빌드라면 Log4j 보안 구멍이 있을 수 있습니다.",
            "이 버전의 최신 빌드를 쓰세요.",
        ),
        InstallWarning::LinksLeftOut(count) => Notice::new(
            format!("링크 {count}개를 빼고 복사했습니다."),
            "필요하면 새 서버 폴더에 직접 넣으세요.",
        ),
        InstallWarning::FilesLeftOut(count) => Notice::new(
            format!("잠긴 파일 {count}개를 빼고 복사했습니다."),
            "서버를 끄고 복사하면 모두 담깁니다.",
        ),
    }
}

/// Why a copy of a server failed. Some of what [`explain`] says is about a
/// backup or about opening a file, which a copy is neither.
pub fn explain_copy(error: &Error) -> Notice {
    match error {
        Error::CannotPauseSaving(_) => Notice::new(
            "구동기가 켜지 않은 서버라 복사하지 못했습니다.",
            "서버를 끄고 구동기에서 다시 켠 뒤 복사하세요.",
        ),
        Error::NotSaved(_) => Notice::new(
            "서버가 월드를 저장했다고 알리지 않아 복사하지 못했습니다.",
            "잠시 뒤 다시 복사하고, 계속되면 서버를 끄고 복사하세요.",
        ),
        Error::WorldIsLink(name) => Notice::new(
            format!(
                "월드 {}이(가) 바로가기라서 복사하지 못했습니다.",
                file_name(name)
            ),
            "원본 월드 폴더를 서버 폴더 안으로 옮기세요.",
        ),
        Error::WorldChanging(name) => Notice::new(
            format!(
                "복사하는 사이 {}이(가) 계속 바뀌어 복사하지 못했습니다.",
                file_name(name)
            ),
            "잠시 뒤 다시 복사하세요.",
        ),
        Error::Link { name } => Notice::new(
            format!(
                "{}은(는) 바로가기라서 복사하지 못했습니다.",
                file_name(name)
            ),
            "바로가기 대신 원본을 그 자리에 넣으세요.",
        ),
        Error::NameUnkept(name) => Notice::new(
            format!("{name}은(는) 복사할 수 없는 이름입니다."),
            "이름을 바꾸거나 지운 뒤 다시 복사하세요.",
        ),
        _ => explain(error),
    }
}

/// A listed server that cannot be read: `missing` if its folder is not there.
pub fn explain_broken(why: BrokenWhy) -> Notice {
    match why {
        BrokenWhy::Missing => Notice::new(
            "서버 폴더를 찾을 수 없습니다.",
            "폴더를 원래 자리에 되돌려 놓거나 드라이브를 연결하세요.",
        ),
        BrokenWhy::Unreadable => Notice::new(
            "서버 정보 파일(server.json)을 읽을 수 없습니다.",
            "서버 폴더 안의 server.json 파일을 확인하세요.",
        ),
        BrokenWhy::Hangs => Notice::new(
            "서버 폴더가 응답하지 않습니다.",
            "드라이브 연결을 확인하세요.",
        ),
        BrokenWhy::OtherServer => Notice::new(
            "이 폴더에 다른 서버가 있습니다.",
            "원래 폴더를 되돌려 놓거나, 목록에서 빼고 이 폴더를 새로 추가하세요.",
        ),
    }
}

/// Why a command was not taken, in words for the user.
pub fn explain_command(e: &Error) -> String {
    match e {
        Error::BadValue { .. } => {
            "명령어에 탭이나 제어 문자를 넣을 수 없습니다. 지우고 다시 보내세요.".to_string()
        }
        e => {
            let notice = explain(e);
            format!("{} {}", notice.what, notice.fix)
        }
    }
}

/// Something of a server's folder that could not be opened.
pub fn explain_open(e: OpenError, place: &Place) -> Notice {
    let moved = "옮기거나 지우지 않았는지 확인하세요.";
    match e {
        OpenError::Gone => match place {
            Place::Logs => Notice::new(
                "기록 폴더를 찾을 수 없습니다.",
                "서버를 한 번 켜면 생깁니다.",
            ),
            Place::CrashReports => Notice::new("오류 보고서 폴더를 찾을 수 없습니다.", moved),
            Place::CrashReport(_) => Notice::new("오류 보고서를 찾을 수 없습니다.", moved),
            Place::Folder(_) | Place::Show(_) | Place::File(_) => {
                Notice::new("파일을 찾을 수 없습니다.", moved)
            }
        },
        OpenError::Link => Notice::new(
            "바로가기라서 열지 않았습니다.",
            "원본이 있는 폴더에서 여세요.",
        ),
        OpenError::NotText => Notice::new(
            "글 파일이 아니라서 열지 않았습니다.",
            "보고서 폴더를 열어 확인하세요.",
        ),
        OpenError::Runs => Notice::new(
            "실행될 수 있는 파일이라 열지 않았습니다.",
            "탐색기에서 확인하세요.",
        ),
        OpenError::Failed => Notice::new(
            "Windows가 열지 못했습니다.",
            "탐색기에서 서버 폴더를 열어 확인하세요.",
        ),
    }
}

/// A file or folder of a server that the files page could not open or show.
pub fn explain_open_entry(e: OpenError, place: &Place) -> Notice {
    // Only a report has to be text.
    let e = if e == OpenError::NotText {
        OpenError::Failed
    } else {
        e
    };
    explain_open(e, place)
}

/// A change was given up: `name` is not the one the user chose any more.
pub(crate) fn explain_changed_since(name: &str) -> Notice {
    Notice::new(
        format!("{}이(가) 그사이 바뀌어 그만두었습니다.", file_name(name)),
        "확인하고 다시 하세요.",
    )
}

fn explain_elsewhere() -> Notice {
    Notice::new(
        "서버가 다른 곳에서 켜져 있습니다.",
        "그쪽에서 서버를 끈 뒤 다시 시도하세요.",
    )
}

/// The same, for the server was started or stopped meanwhile.
pub(crate) fn explain_run_since() -> Notice {
    Notice::new(
        "서버가 켜지거나 꺼져서 그만두었습니다.",
        "확인하고 다시 하세요.",
    )
}

/// A file was not read anew, for its text was changed while it was read.
pub(crate) fn explain_edited_since() -> Notice {
    Notice::new(
        "그사이 글이 바뀌어 새로 불러오지 않았습니다.",
        "다시 눌러 주세요.",
    )
}

/// What of an import is in the folder, and what is not.
pub(crate) fn explain_half_import(added: &[String], missed: &[String]) -> Notice {
    Notice::new(
        format!("넣은 것: {}", added.join(", ")),
        format!("넣지 못한 것: {}", missed.join(", ")),
    )
}

/// Why there is no address to copy.
pub fn explain_no_address(e: NoAddress) -> &'static str {
    match e {
        NoAddress::NoNetwork => "네트워크에 연결되어 있지 않아 주소를 알 수 없습니다",
        NoAddress::RandomPort => "서버 포트가 0이라 켤 때마다 바뀌어 주소를 알 수 없습니다",
        NoAddress::Unknown => "서버 설정 파일을 읽지 못해 주소를 알 수 없습니다",
        NoAddress::OnlyThisPc => "이 PC에서만 접속하도록 설정되어 있습니다",
        NoAddress::NotThisPc => {
            "서버 설정의 server-ip가 이 PC에 없는 주소입니다. 값을 비우면 접속할 수 있습니다"
        }
        NoAddress::Name => {
            "서버 설정의 server-ip가 숫자로 된 주소가 아닙니다. 값을 비우면 접속할 수 있습니다"
        }
        NoAddress::OnlyThisLink => {
            "서버 설정의 server-ip가 친구가 쓸 수 없는 주소입니다. 값을 비우면 접속할 수 있습니다"
        }
    }
}

/// What the log gets of an error: never its text, which can hold a path.
pub fn kind_of(e: &Error) -> &'static str {
    e.kind()
}

/// Why a step of a schedule failed, from the variant name stored in `RunResult::Failed`.
pub fn explain_run_failure(kind: &str) -> &'static str {
    match kind {
        "NotRunning" => "서버가 꺼져 있음",
        "RunsElsewhere" | "CannotPauseSaving" => "다른 곳에서 켜져 있음",
        "CommandsWaiting" => "서버가 명령을 읽지 못함",
        "ConsoleClosed" => "서버가 명령을 받지 않음",
        "NoRoom" | "DiskFull" => "디스크 공간 부족",
        "NoWorld" => "백업할 월드 없음",
        "WorldIsLink" => "월드가 바로가기임",
        "WorldChanging" => "월드가 계속 바뀜",
        "BackupPlace" => "백업 폴더 문제",
        "NeedsRights" => "관리자 권한 필요",
        "NoRights" => "쓸 수 없는 폴더",
        "BackupDamaged" => "백업 손상",
        "BackupUnsettled" => "백업 저장 확인 못 함",
        "NotSaved" => "월드 저장 확인 못 함",
        "SavingMayBeOff" => "월드 저장이 꺼져 있을 수 있음",
        "RestoreUnfinished" => "되살리기가 끝나지 않음",
        "WorldOfOtherKind" => "서버 종류가 다른 백업",
        "NameUnkept" => "백업할 수 없는 이름이 있음",
        "NamesAlike" => "같은 이름으로 다뤄지는 파일이 있음",
        "EulaNotAccepted" => "EULA 미동의",
        "PortBusy" | "PortUsedBy" => "포트 사용 중",
        "LowMemory" => "메모리 부족",
        "JavaMissing" | "PlaceAway" => "Java를 찾을 수 없음",
        "FilesMissing" | "NothingToStart" => "서버 파일 없음",
        "Log4jFile" => "보안 파일 만들기 실패",
        "Io" => "파일 읽기/쓰기 실패",
        "Json" | "BadSchedule" => "예약 파일 오류",
        "UnknownServer" => "서버를 찾을 수 없음",
        _ => "오류가 생겼습니다",
    }
}

# 2단계: 백업과 예약 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 월드가 저절로 백업되고 언제든 그때로 돌아갈 수 있으며, 서버가 정한 때에 정한 단계대로 움직이게 한다.

**Architecture:** `mcsm-core`에 `plans`(서버마다의 백업 설정과 예약), `backup`(자동 백업의 조각 저장소, 수동 백업의 zip, 켜진 서버와의 차례, 되살리기), `schedule`(때 계산과 단계 실행)을 더한다. 파일만 다루는 부분은 서버를 모르고, `Backups`가 `Supervisor`와 `Store`를 이어 서버마다 한 번에 한 가지 일만 하게 한다. 화면은 `Backend`를 거쳐서만 이것들을 쓴다.

**Tech Stack:** Rust 2024, tokio, `sha2`, `flate2`(zlib-rs, 이미 `zip`이 쓰는 것), `zip`, `windows-sys`(시각, 레지스트리), `gpui-kit` 1.1.0

**Spec:** `docs/superpowers/specs/2026-12-27-backup-schedule-design.md`, 시안 `docs/design/backup-schedule.html`, `DESIGN.md`

## Global Constraints

- Windows 10과 11, 64비트. 크레이트는 `mcsm-core`, `mcsm-ui`, `mcsm-manager`이고 `mcsm-core`는 `gpui-kit`에 의존하지 않는다. UI 의존성은 `gpui-kit = "=1.1.0"` 하나다.
- 화면 코드에 색 값, 글자 크기, 모서리 값을 직접 쓰지 않고 `mcsm-ui`의 이름만 쓴다. 테두리, 구분선, 그림자 없음. 예외는 키보드 초점 표시다.
- 화면 문구는 한국어이고 `DESIGN.md`의 말투다. 꼭 필요하지 않은 설명은 쓰지 않는다. 오류에는 무슨 일이 생겼고 무엇을 하면 되는지 적는다.
- `Error`에 항목을 더하면 같은 커밋에서 `messages.rs`의 `explain`, `kind_of`와 `crates/manager/tests/shell.rs`의 `every_error()`에도 더한다.
- 서버를 저절로 강제 종료하지 않는다. EULA에 대신 동의하지 않는다.
- 로그에는 파일 이름과 종류만 적는다. 폴더 경로, 명령어와 메시지의 내용, 메모는 적지 않는다.
- 백업 설정과 예약은 `Paths::state`의 `plans\<서버 id>.json`에만 둔다. 서버 폴더에 두지 않는다.
- 조각은 256 KB(262144바이트), 이름은 압축 전 내용의 SHA-256(소문자 16진수). 1 GB는 1024³바이트.
- 저장이 끝났는지 기다리는 시간 2분, 바뀐 파일을 다시 읽는 횟수 3번, 모두 다시 읽는 간격 7일, 놓친 것으로 보는 늦음 5분.
- 기본값: 오래된 것 14일, 용량 제한 20 GB, 폴더 `<새 서버를 만들 폴더>\_backups\<서버 이름>`. 새로 만든 서버만 3시간마다와 끌 때 백업이 켜져 있다.
- 테스트는 임시 폴더와 `127.0.0.1`만 쓴다. 사용자의 레지스트리 `Run`, 휴지통, 진짜 프로필에 아무것도 남기지 않는다. `eula=true`를 쓰지 않는다.

## 계획을 쓰면서 정한 것

- **되살릴 때 쓰는 임시 폴더는 서버 폴더 안의 `.mcsm-restore`다.** 같은 드라이브인 것이 확실하고, 서버 폴더 자체를 옮기지 않아도 된다. 파일 화면과 백업에서는 보이지 않는다.
- **서버 전체를 되살릴 때 `server.json`은 합친다.** 종류, 게임 버전, 빌드, 실행 파일은 백업의 것을 쓰고, 이름, id, 메모리, 색, Java 고르기, JVM 옵션은 지금 것을 쓴다. `eula.txt`도 지금 것을 쓴다.
- **월드만 되살릴 때 `level-name`도 백업한 때의 월드로 맞춘다.** 아니면 되살린 월드가 열리지 않는다.
- **"되살리기 직전" 백업 뒤에는 오래된 것을 지우지 않는다.** 방금 되살린 백업이 지워질 수 있기 때문이다.
- **7일마다 모두 다시 읽을 때 저장된 조각도 확인한다.** 내용이 이름과 다르면 다시 쓴다.
- **어느 목록도 쓰지 않던 조각은 내용을 확인한 뒤에만 다시 쓴다.** 전원이 나가 비어 버린 조각일 수 있다.
- **끌 때 백업은 서버가 정상으로 꺼졌을 때만 한다.** 다시 시작과 되살리기를 위해 끌 때는 하지 않는다.
- **시계가 1시간 안으로 뒤로 가면** 이미 지난 때는 다시 하지 않는다.

## Review Focus

1. 채팅으로 `Saved the game`을 치는 사람 → 저장이 끝난 것으로 보지 않는다. (Task 4)
2. 백업 중에 서버가 꺼지거나 사용자가 서버를 끔 → 꺼진 서버로 처음부터 다시 담고, 다음에 켠 서버에는 `save-on`도 명령도 잘못 가지 않는다. (Task 4)
3. 되살리는 도중 월드 파일 하나를 다른 프로그램이 잡고 있음 → 처음 상태로 돌아오고 월드는 그대로 열린다. (Task 5)
4. 백업 폴더가 다른 서버의 것이거나 서버 폴더를 통째로 복사해 온 것 → 남의 백업에 섞어 쓰거나 지우지 않는다. (Task 1)
5. 예약을 고치거나 지우거나 끄는 순간 그 예약이 도는 중 → 지운 예약의 다시 시작이 뒤늦게 일어나지 않는다. (Task 6)

## 파일 구조

```
crates/core/src/
  plans.rs            Plans, BackupPlan, Schedule, When, Step, PlanStore
  backup.rs           BackupInfo, Cause, Listing, 모듈 공개
  backup/place.rs     백업 폴더: 기본 자리, 확인, 열기(backup.json)
  backup/pieces.rs    조각 쓰기, 읽기, 지우기
  backup/auto.rs      목록 파일, 자동 백업 만들기, 읽기, 지우기, 정리
  backup/world.rs     월드 폴더 찾기와 그 안의 파일 훑기
  backup/keep.rs      무엇을 지울지(날짜, 용량) 정하는 계산
  backup/full.rs      수동 백업 zip, 내보내기 zip, zip 읽기
  backup/live.rs      save-off, flush, save-on과 남겨 두는 표시
  backup/restore.rs   확인하며 풀기, 바꿔 놓기, 되돌리기
  backup/service.rs   Backups: 서버마다 한 번에 하나, 진행, 취소
  schedule.rs         Schedules, 모듈 공개
  schedule/when.rs    다음 때 계산
  schedule/run.rs     단계 실행
  schedule/revive.rs  비정상 종료되면 다시 켜기
crates/manager/src/
  app/backup.rs, app/schedule.rs   모델의 두 부분
  pages/backup.rs, pages/backup/settings.rs, pages/schedule.rs
  autostart.rs        Windows를 켤 때 켜기
```

## 순서와 담당

브랜치 `feature/stage-2`. 나란히 가는 것은 작업 폴더를 나눈다.

| Task | 앞서 필요한 것 | 만드는 모델 | 검토 |
|---|---|---|---|
| 1 설정 기록과 백업 폴더 | 없음 | Sonnet high | Sol high |
| 2 자동 백업 저장소 | 1 | Opus high | Astra high |
| 3 수동 백업과 내보내기 | 1, 내보내기는 2 | Sonnet high | Sol high |
| 4 켜진 서버와 백업 진행 | 2, 3 | Opus medium | Sol high |
| 5 되살리기 | 4 | Opus high | Astra high |
| 6 예약 | 1 | Opus medium | Sol high |
| 7 앱에 잇기 | 5, 6 | Opus medium | Sol high |
| 8 백업 화면 | 7 | Sonnet high | Sol high |
| 9 예약 화면과 매니저 설정 | 7 | Sonnet high | Sol high |
| 10 1단계 화면의 설명 줄이기 | 없음 | Sonnet high | 시안과 비교해 직접 확인 |
| 11 진짜 서버로 확인 | 전부 | Opus medium | 전체 검토에 포함 |

Task 1과 10이 먼저 나란히 가고, 그다음 2와 6, 그다음 3이 간다. 검토는 월드를 잃는 일, 보안, 서버가 켜지지 않는 일을 막는 데 쓴다. 드물고 피해가 작은 것은 적어 두었다가 끝에 한 번 처리한다.

---

### Task 1: 설정 기록과 백업 폴더

**Files:**
- Create: `crates/core/src/{plans,backup}.rs`, `crates/core/src/backup/place.rs`
- Modify: `crates/core/src/{lib,error,paths,install}.rs`, `crates/manager/src/messages.rs`, `crates/manager/tests/shell.rs`
- Test: `crates/core/tests/plans.rs`, 단위 테스트는 각 파일 안

**Interfaces:**
- Consumes: `store::{write_atomic, read_json, check_not_ours, folder_key}`, `paths::dir_name`, `model::Server`
- Produces:

```rust
// plans.rs
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plans { pub backup: BackupPlan, pub schedules: Vec<Schedule> }   // Default: 자동 백업 없음, on_stop false
impl Plans {
    pub fn for_new_server() -> Plans;                       // 3시간마다의 자동 백업 예약, on_stop true
    pub fn auto_backup(&self) -> Option<&Schedule>;         // id == AUTO_BACKUP
    /// None은 "안 함": 자동 백업 예약을 지운다. 이름은 "자동 백업", 단계는 [Step::Backup].
    pub fn set_auto_backup(&mut self, when: Option<When>);
}
pub struct BackupPlan { pub dir: Option<PathBuf>, pub on_stop: bool, pub keep_days: Option<u32>, pub limit_gb: Option<u32> }
pub const AUTO_BACKUP: &str = "auto-backup";
pub struct Schedule { pub id: String, pub name: String, pub on: bool, pub when: When, pub steps: Vec<Step>, pub only_running: bool, pub last: Option<LastRun> }
pub enum When { Every { minutes: u32 }, Daily { at: TimeOfDay }, Weekly { days: Days, at: TimeOfDay }, Monthly { day: u8, at: TimeOfDay } }
pub struct TimeOfDay { pub hour: u8, pub minute: u8 }
pub struct Days(pub u8);                                    // 비트 0 = 월요일
pub enum Step { Say { text: String }, Command { text: String }, Wait { seconds: u32 }, Power { action: Power }, Backup }
pub enum Power { Start, Stop, Restart }
pub struct LastRun { pub at: SystemTime, pub result: RunResult }
pub enum RunResult { Done, SkippedOff, SkippedNobody, Missed, Stopped, Failed { step: u32, kind: String } }
impl Schedule { pub fn check(&self) -> Result<()>; }        // Error::BadSchedule(BadSchedule)
pub enum BadSchedule { Name, Minutes, Time, Day, NoDays, NoSteps, Text, Wait, TooMany }

pub struct PlanStore;
impl PlanStore {
    pub fn open(paths: &Paths) -> PlanStore;
    pub fn get(&self, id: &str) -> Result<Plans>;           // 파일이 없으면 Default, 읽을 수 없으면 오류
    pub fn change(&self, id: &str, change: impl FnOnce(&mut Plans) -> Result<()>) -> Result<Plans>;
    pub fn changed(&self) -> watch::Receiver<u64>;
}

// backup/place.rs
pub enum BadPlace { InServer, HoldsServer, AppFolder, OtherServer, Missing, NotWritable, Link }   // Error::BackupPlace(BadPlace)
pub fn default_dir(servers_dir: &Path, name: &str) -> PathBuf;      // <servers_dir>\_backups\<dir_name>, 있으면 " (2)"
pub fn check(paths: &Paths, servers: &[Server], dir: &Path) -> Result<()>;
pub struct Home;                                                    // 여는 동안 다른 프로그램이 같은 폴더를 쓰지 못한다
impl Home {
    pub fn create(dir: &Path, server: &Server) -> Result<Home>;     // backup.json을 만든다
    pub fn open(dir: &Path, server_id: &str) -> Result<Home>;       // 폴더가 없으면 Missing, 만들지 않는다
    pub fn dir(&self) -> &Path;
}
```

- `CoreCtx`에 `pub plans: Arc<PlanStore>`를 더한다. 설치가 끝난 서버에만 `for_new_server()`를 적는다. 추가하거나 다시 등록한 폴더에는 적지 않는다.
- `backup.json`: `{"schema":1,"server":"<id>","name":"<이름>"}`. 여는 동안 이 파일을 쓰기 공유 없이 연 채로 둔다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[test] fn a_server_without_a_file_has_nothing_switched_on()   // get("a") == Plans::default(); keep_days Some(14), limit_gb Some(20)
#[test] fn a_new_server_is_backed_up_every_three_hours_and_when_it_stops()
    // auto_backup().when == Every{minutes:180}, on, only_running, steps == [Backup]; backup.on_stop
#[test] fn plans_survive_a_restart_and_are_not_in_the_server_folder()
#[test] fn an_unreadable_file_is_an_error_and_is_never_overwritten()  // "{" → get Err, change Err, 파일 내용 그대로
#[test] fn an_id_that_is_a_path_is_refused()                   // "..\\x", "a/b", "", "con"
#[test] fn two_changes_at_once_are_both_kept()                 // 8 스레드가 예약을 하나씩 더함 → 8개
#[test] fn a_schedule_is_checked()                             // 이름 빈칸/65자, 7분마다, 24:00, 31을 넘는 날, 요일 없음, 줄바꿈이 든 명령, 0초/7201초 기다리기, 단계 33개, on인데 단계 없음
#[test] fn setting_the_interval_and_the_schedule_are_one_thing() // set_auto_backup(Some(Every 60)) → 예약의 when이 바뀌고 on은 true, None → 예약이 없어짐
#[test] fn a_backup_folder_cannot_touch_a_server_or_the_app()  // 서버 안, 서버를 품은 폴더, Paths::own 안, 드라이브 뿌리, junction으로 서버 안을 가리킴
#[test] fn a_folder_of_another_server_is_refused_and_untouched() // Home::create/open → OtherServer, 파일 목록 그대로
#[test] fn a_missing_folder_is_not_made_again()                // open → Missing, 폴더가 생기지 않음
#[test] fn an_open_home_keeps_others_out()                     // 두 번째 open → 오류, 첫 번째를 놓으면 열림
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test plans` → 컴파일 오류(`plans` 없음)
- [ ] **Step 3: 위 형과 함수를 만든다.** 분 단위 간격은 15, 30, 60, 180, 360, 720만 받는다. 이름은 1~64자, 글은 1~256자이고 제어 문자가 없다. 예약은 서버마다 32개까지다. `LastRun.at`은 초 단위 유닉스 시각으로 적는다.
- [ ] **Step 4: 테스트가 통과하는지 본다** — `cargo test -p mcsm-core --test plans && cargo test -p mcsm-core place` → PASS
- [ ] **Step 5: 커밋** — `feat(core): plans of a server and the folder of its backups`

### Task 2: 자동 백업 저장소

**Files:**
- Create: `crates/core/src/backup/{pieces,auto,world,keep}.rs`
- Modify: `Cargo.toml`, `crates/core/Cargo.toml`(`flate2`, 기본 기능 끄고 `zlib-rs`), `crates/core/src/{backup,error}.rs`, `files/handles.rs`(필요한 것만 `pub(crate)`)
- Test: `crates/core/tests/backup_auto.rs`, `crates/core/tests/backup_crash.rs`

**Interfaces:**
- Consumes: Task 1의 `Home`, `files::handles`의 핸들로 읽는 `Stamp`, `config::{world, world_path}`
- Produces:

```rust
// backup.rs
pub enum Cause { Every { minutes: u32 }, Schedule { name: String }, OnStop, BeforeRestore, Manual }
pub struct BackupInfo { pub id: String, pub at: SystemTime, pub cause: Cause, pub note: String, pub kind: ServerKind, pub game: String, pub new_bytes: u64, pub whole_bytes: u64, pub kept: bool }
pub struct Listing { pub backups: Vec<BackupInfo>, pub bytes: u64, pub unreadable: usize }     // 새것부터
pub struct Progress<'a> { pub on: &'a (dyn Fn(u64, u64) + Sync), pub cancel: &'a CancellationToken }
/// 백업 하나에서 파일을 꺼내는 길. 내보내기와 되살리기가 함께 쓴다.
pub trait Contents: Send {
    fn worlds(&self) -> &[String];                          // 서버 폴더에서의 자리, "/"로 나눔
    fn level_name(&self) -> &str;
    fn entries(&self) -> &[Entry];                          // Entry { path: String, kind: EntryKind::{File{size, modified}, Dir} }
    fn copy(&mut self, entry: usize, to: &mut dyn Write) -> Result<()>;   // 해시와 크기가 다르면 Error::BackupDamaged(이름)
}

// backup/world.rs
pub struct Worlds { pub level_name: String, pub folders: Vec<String> }
pub fn find(server_dir: &Path, level_name: &str) -> Result<Worlds>;   // 월드가 링크면 Error::WorldIsLink(이름)

// backup/auto.rs
pub struct Made { pub info: BackupInfo, pub changed_while_read: Vec<String> }
impl Home {
    pub fn back_up(&self, server: &Server, worlds: &Worlds, cause: Cause, at: SystemTime, p: &Progress) -> Result<Made>;
    pub fn auto_listing(&self) -> Result<Listing>;
    pub fn auto_contents(&self, id: &str) -> Result<Box<dyn Contents>>;
    pub fn delete_auto(&self, id: &str) -> Result<()>;      // 지킨 것이면 Error::BackupKept
    pub fn keep_auto(&self, id: &str, kept: bool) -> Result<()>;
    pub fn sweep(&self) -> Result<u64>;                     // 아무도 쓰지 않는 조각을 지우고 비운 바이트. 읽을 수 없는 목록이 있으면 0
}
// backup/keep.rs
pub struct Weighed { pub id: String, pub at: SystemTime, pub kept: bool, pub pieces: Vec<(PieceId, u64)> }
pub fn too_old(all: &[Weighed], now: SystemTime, days: u32) -> Vec<String>;
pub fn over_limit(all: &[Weighed], other_bytes: u64, limit: u64) -> Vec<String>;   // 오래된 것부터, 지킨 것과 가장 새것은 뺌
```

**지켜야 할 것:**
- 조각 파일은 첫 바이트가 방식(0 그대로, 1 deflate)이고 줄지 않으면 그대로 둔다. 임시 이름으로 쓰고 디스크에 내린 뒤 이름을 붙인다.
- 목록은 조각이 모두 내려간 뒤 마지막에 나타난다. 첫 부분에 목록 내용의 SHA-256을 둔다. 지킴 표시는 목록 옆의 `<id>.keep`이다.
- 크기와 수정 시각은 폴더 목록이 아니라 연 핸들에서 읽는다. NTFS의 폴더 목록은 열려 있는 파일에서 늦다.
- 읽기 전과 뒤의 크기나 시각이 다르면 그 파일을 다시 읽고, 세 번째에도 다르면 `Error::WorldChanging(이름)`이다.
- 파일은 서버가 쓰는 것을 막지 않게 읽기, 쓰기, 지우기를 모두 공유해 연다. 낮은 우선순위 스레드에서 한다.
- 목록에서 온 경로와 조각 이름은 쓰기 전에 검사한다. `..`, 절대 경로, Windows가 쓸 수 없는 이름은 `BackupDamaged`다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[test] fn what_is_backed_up_comes_back_byte_for_byte()       // 빈 파일, 262143/262144/262145바이트, 빈 폴더, 한글 이름, 수정 시각까지
#[test] fn only_worlds_are_taken()                             // world, world_nether, world_the_end, level.dat가 있는 "섬"; plugins와 server.properties와 session.lock은 없음
#[test] fn a_nested_level_name_and_one_that_is_a_link()        // "maps/a" 담김, 링크면 WorldIsLink
#[test] fn links_in_a_world_are_not_followed()
#[test] fn a_small_change_in_a_region_file_stores_one_piece()  // 8 MB 난수 파일에서 4 KB 변경 → new_bytes < 300 KB
#[test] fn any_backup_can_be_deleted_and_the_rest_stay_whole() // 10개 만들고 첫, 가운데, 마지막을 지움 → 나머지 7개 모두 원본과 같음
#[test] fn a_kept_backup_is_not_deleted()
#[test] fn pieces_stay_while_a_list_cannot_be_read()           // 목록 하나를 깨뜨리고 sweep → 0, 조각 수 그대로, Listing.unreadable == 1
#[test] fn a_damaged_piece_is_named_and_mended_by_the_weekly_look() // copy → BackupDamaged; 7일 뒤 백업 → 다시 읽힘
#[test] fn a_leftover_piece_is_checked_before_it_is_used()     // 이름은 맞고 0바이트인 조각이 있어도 새 백업이 온전함
#[test] fn a_file_that_keeps_changing_fails_and_leaves_no_list()
#[test] fn cancelling_leaves_no_list()
#[test] fn a_list_that_points_outside_is_refused()             // "../x", "C:/x", "a/con", "world/x:y"
#[test] fn old_ones_go_but_never_the_kept_or_the_newest()      // too_old
#[test] fn the_limit_counts_what_is_shared_once()              // over_limit: 같이 쓰는 조각은 마지막 목록이 지워질 때만 빈다
```

`backup_crash.rs`: 자기 자신을 자식으로 띄워 정한 순간(조각 쓰는 중, 조각 이름 붙이기 전, 목록 쓰기 전, 목록 이름 붙이기 전, 지우는 중)에 `std::process::abort()`한다. 다시 열었을 때 앞의 백업이 모두 온전하고, 다음 백업이 성공하고, `sweep` 뒤 쓰이지 않는 조각이 0개인지 본다.

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test backup_auto` → 컴파일 오류
- [ ] **Step 3: 만든다.** 조각을 쓰고 내리는 스레드는 4개까지다. 모두 다시 읽기는 마지막으로 모두 읽은 시각을 목록에 적어 정한다.
- [ ] **Step 4: 통과하는지 본다** — `cargo test -p mcsm-core --test backup_auto --test backup_crash` → PASS
- [ ] **Step 5: 재서 보고서에 적는다.** 2 GB(이미 압축된 것 같은 난수) 월드의 첫 백업, 바뀐 것이 없는 두 번째, 1 %가 바뀐 세 번째의 시간과 크기. `#[ignore]` 테스트로 두고 한 번만 돌린다.
- [ ] **Step 6: 커밋** — `feat(core): automatic backups in pieces`

### Task 3: 수동 백업과 내보내기

**Files:**
- Create: `crates/core/src/backup/full.rs`
- Modify: `crates/core/src/{backup,error}.rs`
- Test: `crates/core/tests/backup_full.rs`

**Interfaces:**
- Consumes: Task 1의 `Home`, Task 2의 `BackupInfo`, `Contents`, `Progress`, `Worlds`
- Produces:

```rust
pub struct FullMade { pub info: BackupInfo, pub links_left_out: Vec<String> }
impl Home {
    pub fn back_up_whole(&self, server: &Server, worlds: &Worlds, note: &str, at: SystemTime, p: &Progress) -> Result<FullMade>;
    pub fn full_listing(&self) -> Result<Listing>;
    pub fn full_contents(&self, id: &str) -> Result<Box<dyn Contents>>;    // 모든 파일. worlds()는 zip의 설명 칸에서
    pub fn delete_full(&self, id: &str) -> Result<()>;
    pub fn set_note(&self, id: &str, note: &str) -> Result<()>;
}
pub fn export(contents: &mut dyn Contents, to: &Path, p: &Progress) -> Result<()>;   // <to>.part → 확인 → 이름
```

- 이름은 `2026-12-27 13.20.05.zip`(PC의 시각), 같은 이름이 있으면 ` (2)`. id는 파일 이름이다.
- zip의 설명 칸은 JSON `{"schema":1,"server","kind","game","at","cause","note","worlds","level_name","bytes"}`이다. 메모는 200자까지이고 고칠 때 zip을 다시 쓰지 않는다. 고치는 중에 꺼져도 zip이 열려야 한다.
- 뺄 것: `session.lock`, `.mcsm-`로 시작하는 앱의 임시 것. 파일이 읽는 동안 바뀌면 Task 2와 같은 규칙이다. `logs\latest.log`처럼 서버가 덧붙이는 기록은 처음 본 크기까지만 담고 바뀐 것으로 치지 않는다.
- 다 쓴 뒤 다시 읽어 CRC와 크기를 확인하고 이름을 붙인다. ZIP64를 쓴다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[test] fn the_whole_folder_comes_back()                       // 라이브러리, 빈 폴더, 한글 이름, 수정 시각; server.json과 eula.txt 포함
#[test] fn session_locks_and_our_own_leftovers_stay_out()
#[test] fn links_are_named_and_left_out()
#[test] fn an_ordinary_program_can_open_it()                   // tar.exe(Windows에 있음) -xf로 풀어 비교
#[test] fn a_note_can_be_changed_and_the_files_stay()          // 메모를 짧게, 길게, 한글로 → 내용의 해시 그대로
#[test] fn a_zip_the_user_put_there_is_not_listed_as_ours()    // 설명 칸이 없거나 다른 서버면 unreadable로 세고 지우지 않음
#[test] fn a_cancelled_or_failed_one_leaves_nothing()          // .part도 없음
#[test] fn a_damaged_zip_is_refused()                          // 가운데 한 바이트 변경 → copy가 BackupDamaged
#[test] fn a_zip_with_bad_paths_is_refused()                   // "..\\x", "/x", "C:x", "a/con.txt", 같은 이름 둘(대소문자만 다름)
#[test] fn an_exported_backup_equals_the_world()               // 자동 백업 → export → tar로 풀어 비교
#[test] fn exporting_never_writes_over_a_file_until_it_is_whole() // 덮어쓰기로 고른 옛 파일은 실패하면 그대로
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test backup_full`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 본다** — 같은 명령 → PASS
- [ ] **Step 5: 커밋** — `feat(core): whole backups and exports as zip files`

### Task 4: 켜진 서버와 백업 진행

**Files:**
- Create: `crates/core/src/backup/{live,service}.rs`
- Modify: `crates/core/src/run/{mod,meter}.rs`, `crates/core/examples/fake_server.rs`, `crates/core/src/{backup,error,lib}.rs`
- Test: `crates/core/tests/backup_live.rs`

**Interfaces:**
- Consumes: `Supervisor::{state, console, send_to, world}`, `Store::{reserve_change, with_server}`, `files::runs_elsewhere`, Task 1~3
- Produces:

```rust
// run
impl Supervisor { pub fn seen_online(&self, id: &str) -> Option<SystemTime>; }  // 이 앱이 켠 뒤 누가 있는 것을 마지막으로 본 때
// backup/service.rs
pub enum Work { Auto, Manual, Restore, Export, Move }
pub enum Stage { Waiting, Saving, Copying, Checking, Tidying, Stopping, Swapping }
pub struct BackupJob { pub id: u64, pub server_id: String, pub work: Work, pub stage: Stage, pub done: u64, pub total: Option<u64>, pub state: JobState }
pub enum Auto { Made(BackupInfo), Nobody }
pub enum Tab { Auto, Manual }
pub struct Overview { pub auto: Listing, pub manual: Listing, pub free: Option<u64>, pub limit: Option<u64> }
pub struct Backups;
impl Backups {
    pub fn new(ctx: CoreCtx, supervisor: Arc<Supervisor>) -> Arc<Backups>;
    pub fn jobs(&self) -> watch::Receiver<Vec<BackupJob>>;
    pub fn cancel(&self, job: u64);
    pub fn busy(&self, id: &str) -> bool;
    pub async fn until_free(&self, id: &str);
    pub async fn auto(&self, id: &str, cause: Cause) -> Result<Auto>;      // Every일 때만 아무도 없었으면 Nobody
    pub async fn manual(&self, id: &str, note: &str) -> Result<FullMade>;
    pub async fn overview(&self, id: &str) -> Result<Overview>;
    pub async fn delete(&self, id: &str, tab: Tab, backup: &str) -> Result<()>;
    pub async fn keep(&self, id: &str, backup: &str, kept: bool) -> Result<()>;
    pub async fn set_note(&self, id: &str, backup: &str, note: &str) -> Result<()>;
    pub async fn export(&self, id: &str, backup: &str, to: &Path) -> Result<()>;
    pub async fn would_delete(&self, id: &str, plan: &BackupPlan) -> Result<usize>;
    pub async fn manual_would_exceed(&self, id: &str) -> Result<bool>;
    pub async fn set_plan(&self, id: &str, plan: BackupPlan, take_along: bool) -> Result<()>;  // 폴더가 바뀌면 옮기기
    pub fn maybe_not_saving(&self) -> Vec<String>;          // save-off가 남았을 수 있는 서버 id
    pub fn changed(&self) -> watch::Receiver<u64>;          // 목록을 다시 읽을 때
}
```

**차례(켜진 서버):** 표시 적기(`state\saving-off.json`: 서버 id, pid, 시작 시각) → `save-off` → 콘솔을 듣기 시작한 뒤 `save-all flush`(게임 1.7보다 앞이면 `save-all`) → 줄 기다리기 → 담기 → `save-on` → 표시 지우기 → 정리.

- 저장이 끝난 줄은 `log.rs`로 머리를 떼어 낸 내용이 정확히 `Saved the game`, `Saved the world`, `Save complete.` 가운데 하나일 때뿐이다.
- 명령은 처음 본 그 실행(`send_to`의 번호)에만 보낸다. `save-on`은 성공, 실패, 취소, 도중의 패닉에도 나간다. 실패하면 `Error::SavingMayBeOff`이고 표시를 남긴다.
- 담는 도중 서버가 꺼지면 꺼진 서버로 처음부터 다시 담는다. 꺼진 서버는 `reserve_change`로 붙잡는다. `Left`와 `Unknown`과 밖에서 켜진 서버는 `Error::CannotPauseSaving`이다.
- 앱을 켤 때 표시의 프로세스가 아직 살아 있으면 `maybe_not_saving`에 넣고, 아니면 표시를 지운다.
- 처음 백업할 때 `plan.dir`이 없으면 기본 자리를 정해 `Plans`에 적는다. 폴더가 이미 정해졌는데 없으면 `BadPlace::Missing`이다.
- 시작 전에 남은 공간을 본다. 자동은 크기나 시각이 달라진 파일의 합, 수동은 모든 파일의 합에 256 MB를 더해 견준다. 모자라면 `Error::NoRoom { need, free }`.
- 정리는 성공한 자동 백업 뒤에만, `too_old` → `sweep` → `over_limit` → `sweep` 순서로 한다. `BeforeRestore` 뒤에는 하지 않는다. 정리의 실패는 백업의 실패가 아니다.
- 서버마다 한 번에 하나, 담기는 앱 전체에서 한 번에 하나다. 내보내기는 다른 서버의 백업을 막지 않는다.
- 폴더 옮기기는 복사, 해시와 CRC 확인, `Plans` 바꾸기, 원래 것 지우기 차례다. 지울 때는 우리가 만든 파일만 지운다.

- [ ] **Step 1: `fake_server`에 `save-off`, `save-all`, `save-on`을 더한다.** `save-off` 뒤에는 월드 파일을 바꾸지 않고, 환경 변수로 늦은 저장, 대답 없음, 저장 중 종료, 1.12식 문장을 고른다.
- [ ] **Step 2: 실패하는 테스트를 쓴다**

```rust
#[tokio::test] async fn a_running_server_is_paused_flushed_copied_and_let_go()   // 콘솔에 들어간 명령이 save-off, save-all flush, save-on 이 순서 이 개수
#[tokio::test] async fn a_player_who_says_it_does_not_end_the_wait()             // "<홍길동> Saved the game", "[Server] Saved the game"
#[tokio::test] async fn no_answer_is_a_failure_and_saving_goes_on()              // 시간을 줄인 옵션으로; 목록 없음, save-on 나감
#[tokio::test] async fn saving_goes_on_after_every_kind_of_end()                 // 취소, 읽기 실패, 공간 부족, 패닉
#[tokio::test] async fn a_server_that_ends_meanwhile_is_backed_up_as_a_stopped_one() // 백업 하나, 다음 실행에 save-on이 가지 않음
#[tokio::test] async fn a_mark_left_behind_names_the_server_only_while_it_runs()
#[tokio::test] async fn a_stopped_server_can_be_neither_started_nor_removed_meanwhile() // start → Changing, until_free 뒤에는 켜짐
#[tokio::test] async fn nobody_online_since_the_last_one_means_no_backup()       // Every만; OnStop과 첫 백업은 함
#[tokio::test] async fn a_server_run_elsewhere_or_left_is_refused()
#[tokio::test] async fn the_limit_takes_old_automatic_ones_only()                // 수동만으로 넘으면 자동은 가장 새것만 남고 Overview가 넘었다고 함
#[tokio::test] async fn would_delete_tells_what_a_lower_limit_takes()            // 말한 수와 다음 정리에서 지운 수가 같음
#[tokio::test] async fn moving_the_folder_takes_all_or_nothing()                 // 중간 실패 → 원래 자리 그대로, plan 그대로; 남의 파일은 남음
#[tokio::test] async fn an_unplugged_drive_is_told_and_nothing_is_made()
```

- [ ] **Step 3: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test backup_live`
- [ ] **Step 4: 만든다**
- [ ] **Step 5: 통과하는지 본다** — `cargo test -p mcsm-core --test backup_live --test run` → PASS
- [ ] **Step 6: 커밋** — `feat(core): back up a server while it runs`

### Task 5: 되살리기

**Files:**
- Create: `crates/core/src/backup/restore.rs`
- Modify: `crates/core/src/backup/service.rs`, `crates/core/src/files.rs`(`.mcsm-restore` 숨기기), `crates/core/src/{store,error}.rs`
- Test: `crates/core/tests/backup_restore.rs`, `crates/core/tests/restore_crash.rs`

**Interfaces:**
- Consumes: `Contents`, `Backups`, `Store::reserve_change`, `config::properties`
- Produces:

```rust
pub enum What { World, Whole }                              // 자동 백업은 World만
impl Backups {
    pub async fn restore(&self, id: &str, tab: Tab, backup: &str, what: What) -> Result<()>;   // 켜져 있으면 끄고 한다
    /// 앱을 켤 때 한 번, 서버를 다루기 전에. 중간에 멈춘 되살리기를 처음 상태로 돌린다.
    pub fn recover(&self) -> Vec<(String, Result<()>)>;
}
pub fn is_newer(backup_game: &str, now_game: &str, catalog: &Catalog) -> bool;   // 모르면 false
```

**차례:** 끄기 → `reserve_change` → `<서버>\.mcsm-restore\new`에 해시를 확인하며 풀기 → 지금 상태 백업(`BeforeRestore`, World는 자동, Whole은 수동) → 기록 `state\restoring\<id>.json`에 바꿀 이름과 지금 있는지를 모두 적고 디스크에 내리기 → 이름마다 지금 것을 `old`로, 새것을 제자리로 → 기록에 끝남 표시 → `old` 지우기 → 기록 지우기.

- 바꾸는 단위: World는 백업의 월드와 지금 월드 폴더(`world::find`), Whole은 서버 폴더 바로 아래의 모든 것에서 `.mcsm-restore`, `server.json`, `eula.txt`를 뺀 것.
- 돌려놓기는 기록만 보고 정한다. 이름마다 `old`에 있으면 제자리의 것을 `new`로 치우고 `old`의 것을 돌려놓는다. 처음에 없던 이름이 제자리에 있으면 `new`로 치운다. 끝남 표시가 있으면 돌려놓지 않고 `old`만 지운다. 돌려놓지 못하면 기록과 `old`를 그대로 두고 서버를 켜지 못하게 한 뒤 알린다.
- `server.json`(Whole)과 `level-name`(World)의 옛 내용은 기록에 담고 함께 돌려놓는다. 백업의 `server.json`은 추가하는 폴더를 볼 때와 같은 검사를 거친다.
- 백업에 `level.dat`가 하나도 없으면 World로 되살리지 않는다(`Error::NoWorldInBackup`).

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[tokio::test] async fn a_world_goes_back_and_plugins_stay()
#[tokio::test] async fn a_world_that_came_later_goes_away_and_is_in_the_backup_before()   // _nether
#[tokio::test] async fn the_whole_server_goes_back_but_for_its_name_memory_and_eula()     // game과 launch는 백업의 것
#[tokio::test] async fn the_level_name_follows_the_world()
#[tokio::test] async fn a_damaged_backup_changes_nothing()          // 폴더 전체의 해시가 전과 같음, .mcsm-restore 없음
#[tokio::test] async fn without_the_backup_before_nothing_is_changed()   // 백업 드라이브가 가득 참을 흉내
#[tokio::test] async fn a_file_held_by_another_program_puts_all_back()   // 두 번째 월드의 파일을 공유 없이 잡음 → 처음과 같음
#[tokio::test] async fn a_running_server_is_stopped_first_and_stays_off() // 끌 때 백업은 하지 않음
#[tokio::test] async fn a_server_with_an_unfinished_restore_does_not_start()
#[test] fn a_world_that_is_a_link_is_refused()
```

`restore_crash.rs`: 자식 프로세스가 단계마다(풀기 중, 기록 전, 기록 뒤, 이름마다 옮기기 앞과 뒤, 끝남 표시 앞과 뒤, 지우는 중) `abort()`한다. `recover()` 뒤 폴더 전체가 되살리기 전과 같거나(끝남 표시 앞) 되살린 것과 같은지(뒤) 해시로 견준다. 섞인 상태는 하나도 없어야 한다. `recover()` 도중 다시 `abort()`한 뒤에도 같다.

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test backup_restore --test restore_crash`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 본다** — 같은 명령 → PASS
- [ ] **Step 5: 커밋** — `feat(core): bring a backup back`

### Task 6: 예약

**Files:**
- Create: `crates/core/src/schedule.rs`, `crates/core/src/schedule/{when,run,revive}.rs`
- Modify: `crates/core/src/{lib,store}.rs`(`AppSettings`에 `#[serde(default)] pub restart_after_crash: bool`), `Cargo.toml`(`Win32_System_Time`)
- Test: `crates/core/tests/schedule.rs`

**Interfaces:**
- Consumes: Task 1의 `PlanStore`, `Schedule`, `When`, `Step`, `run::RunState`
- Produces:

```rust
pub struct Local { pub year: i32, pub month: u8, pub day: u8, pub weekday: u8, pub hour: u8, pub minute: u8, pub second: u8 }  // weekday 0 = 월
pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
    fn local(&self, at: SystemTime) -> Local;
    fn system(&self, local: &Local) -> Option<SystemTime>;   // 없는 시각이면 바로 뒤, 둘이면 앞의 것
}
pub struct WindowsClock;
pub fn next(when: &When, after: SystemTime, clock: &dyn Clock) -> SystemTime;      // after보다 뒤

/// 예약이 서버에 하는 일. 진짜는 Task 7이 Supervisor와 Backups로 만든다.
#[async_trait] pub trait Hands: Send + Sync {
    fn servers(&self) -> Vec<String>;
    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot>;
    fn send(&self, id: &str, run: u64, line: &str) -> Result<()>;
    async fn start(&self, id: &str) -> Result<(), StartError>;      // 켜져서 들어갈 수 있을 때 끝난다
    async fn stop(&self, id: &str) -> Result<()>;
    async fn restart(&self, id: &str) -> Result<(), StartError>;
    async fn backup(&self, id: &str, cause: Cause) -> Result<Auto>;
}
pub struct Running { pub server_id: String, pub schedule_id: String, pub step: usize, pub until: Option<SystemTime> }
pub enum Told { Failed { server_id: String, schedule_id: String }, CrashLoop { server_id: String } }
pub struct Schedules;
impl Schedules {
    pub fn new(plans: Arc<PlanStore>, hands: Arc<dyn Hands>, clock: Arc<dyn Clock>, settings: Arc<dyn Fn() -> AppSettings + Send + Sync>) -> Arc<Schedules>;
    pub async fn work(self: Arc<Self>);                              // 앱이 끝날 때까지 돈다
    pub fn next_of(&self, id: &str, schedule: &str) -> Option<SystemTime>;
    pub fn run_now(&self, id: &str, schedule: &str) -> Result<()>;
    pub fn stop(&self, id: &str, schedule: &str);
    pub fn running(&self) -> watch::Receiver<Vec<Running>>;
    pub fn told(&self) -> broadcast::Receiver<Told>;
    pub fn due_within(&self, span: Duration) -> bool;
    pub fn keeps_app(&self) -> bool;                                 // 서버가 다 꺼져 있어도 알림 영역에 남을 까닭이 있음
}
```

단계의 뜻, 놓친 예약, 겹칠 때, 켜기와 끄기를 건너뛰는 규칙은 spec의 "예약" 표와 목록이 그대로 요구 사항이다. 예약의 백업 단계는 `Cause::Schedule { name }`, `AUTO_BACKUP`이고 간격이면 `Cause::Every { minutes }`다. 메시지는 `say <글>`로 보낸다.

- [ ] **Step 1: 실패하는 테스트를 쓴다.** 시각은 손으로 움직이는 시계(시간대는 +09:00과, 서머타임이 있는 것 하나)로 한다.

```rust
#[test] fn hours_are_counted_from_midnight()                   // Every 180, 18:07 → 21:00, 23:59 → 다음 날 00:00
#[test] fn days_weeks_and_months_turn_over()                   // 일요일 → 월요일, 31일은 2월에 28/29일, 12월 → 1월
#[test] fn an_hour_that_does_not_exist_or_comes_twice_runs_once()
#[tokio::test] async fn steps_go_one_after_the_other()          // Say, Wait 300, Restart: 정확한 줄과 시각; 다음은 앞이 끝난 뒤
#[tokio::test] async fn a_failed_step_ends_the_rest_and_is_told()
#[tokio::test] async fn a_server_that_is_off_is_skipped_only_if_wanted()
#[tokio::test] async fn a_server_the_user_stops_meanwhile_is_not_started_again()   // Say, Wait, Restart 도중 꺼짐, only_running → 그만둠
#[tokio::test] async fn switching_off_deleting_or_stopping_ends_a_run()            // 그 뒤 어떤 Hands 호출도 없음
#[tokio::test] async fn editing_counts_from_the_next_time()
#[tokio::test] async fn six_minutes_late_is_missed_but_the_automatic_backup_runs_once()   // 시계를 8시간 뛰게 함
#[tokio::test] async fn a_clock_set_back_does_not_repeat()      // 06:01 → 05:59 → 06:01, 한 번만
#[tokio::test] async fn a_run_still_going_is_not_started_twice()
#[tokio::test] async fn at_the_same_time_backup_goes_first_and_start_last()
#[tokio::test] async fn a_wait_does_not_hold_up_another_schedule()
#[tokio::test] async fn a_server_whose_plans_cannot_be_read_does_not_stop_the_others()
#[tokio::test] async fn a_crash_is_answered_after_ten_seconds_and_three_times_at_most()   // 10분 창, 켜지다 만 것은 아님, 설정이 꺼지면 안 함, 그 사이 사용자가 켜면 안 함
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test schedule`
- [ ] **Step 3: 만든다.** `restart`와 `Power::Restart`는 꺼진 서버를 켠다. 단, `only_running`인 예약은 단계 앞마다 서버가 켜져 있는지 보고, 앞 단계가 끈 것이 아닌데 꺼져 있으면 `Stopped`로 그만둔다.
- [ ] **Step 4: 통과하는지 본다** — 같은 명령 → PASS
- [ ] **Step 5: 커밋** — `feat(core): schedules made of steps`

### Task 7: 앱에 잇기

**Files:**
- Create: `crates/manager/src/autostart.rs`, `crates/manager/src/app/{backup,schedule}.rs`
- Modify: `crates/manager/src/{backend,demo,app,main,tray,session,messages,downloads}.rs`, `crates/manager/src/app/update.rs`
- Test: `crates/manager/tests/{backup,schedule}.rs`, `crates/manager/tests/update.rs`

**Interfaces:**
- Consumes: Task 4~6의 `Backups`, `Schedules`, `Hands`
- Produces: `Backend`에 아래를 더하고 `CoreBackend`와 `DemoBackend`가 모두 갖춘다. 화면(Task 8, 9)은 이것과 모델만 쓴다.

```rust
fn plans(&self, id: &str) -> Fut<Result<Plans>>;
fn change_schedules(&self, id: &str, change: ScheduleChange) -> Fut<Result<Plans>>;  // Add(Template) | Save(Schedule) | Delete(String) | SetInterval(Option<When>)
fn schedule_next(&self, id: &str) -> HashMap<String, SystemTime>;
fn run_schedule(&self, id: &str, schedule: &str) -> Fut<Result<()>>;
fn stop_schedule(&self, id: &str, schedule: &str);
fn running_schedules(&self) -> watch::Receiver<Vec<Running>>;
fn schedules_told(&self) -> broadcast::Receiver<Told>;
fn schedule_due(&self, within: Duration) -> bool;
fn schedules_keep_app(&self) -> bool;
fn backups(&self, id: &str) -> Fut<Result<backup::Overview>>;
fn backup_jobs(&self) -> watch::Receiver<Vec<BackupJob>>;
fn backups_changed(&self) -> watch::Receiver<u64>;
fn back_up(&self, id: &str, note: String) -> Fut<Result<FullMade>>;
fn back_up_auto(&self, id: &str, cause: Cause) -> Fut<Result<Auto>>;
fn cancel_backup(&self, job: u64);
fn delete_backup(&self, id: &str, tab: Tab, backup: &str) -> Fut<Result<()>>;
fn keep_backup(&self, id: &str, backup: &str, kept: bool) -> Fut<Result<()>>;
fn note_backup(&self, id: &str, backup: &str, note: String) -> Fut<Result<()>>;
fn export_backup(&self, id: &str, backup: &str, to: PathBuf) -> Fut<Result<()>>;
fn restore_backup(&self, id: &str, tab: Tab, backup: &str, what: What) -> Fut<Result<()>>;
fn backup_plan_deletes(&self, id: &str, plan: BackupPlan) -> Fut<Result<usize>>;
fn manual_would_exceed(&self, id: &str) -> Fut<Result<bool>>;
fn set_backup_plan(&self, id: &str, plan: BackupPlan, take_along: bool) -> Fut<Result<()>>;
fn starts_with_windows(&self) -> Fut<Result<bool>>;
fn set_starts_with_windows(&self, on: bool) -> Fut<Result<()>>;
pub enum Template { DailyRestart, Empty }
```

**하는 일:**
- 앱을 켤 때 서버 목록을 쓰기 전에 `recover()`를 부른다. 결과와 `maybe_not_saving()`을 창에 알린다.
- 꺼진 서버를 백업하는 동안 [켜기]를 누르면 기다렸다가 켠다. 상태 글은 "백업이 끝나면 켭니다".
- 서버가 정상으로 꺼지면 `on_stop`인 서버를 백업한다. 다시 시작과 되살리기 때문에 꺼진 것은 뺀다. 매니저를 끝낼 때는 백업이 끝난 뒤 끝난다. Windows가 끝날 때는 하지 않고 `state`에 적어 두었다가 다음에 켤 때 한 번 한다.
- `on_close`에 `schedules_keep_app`을 더한다. 참이면 켜진 서버가 없어도 `HideToTray`다.
- `holds_update`에 순서대로 더한다: 백업이나 되살리기 중이면 "백업이 끝나면 바꿉니다", 예약이 도는 중이거나 5분 안에 있으면 "예약이 끝나면 바꿉니다".
- 예약 실패, 되풀이되는 비정상 종료, 백업 실패는 창이 닫혀 있으면 알림 영역에서, 열려 있으면 창 안에서 알린다.
- `autostart.rs`: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`의 값 `mc-server-manager`에 `"<exe>" --tray`를 적는다. 레지스트리 자리는 인자로 받아 테스트는 `HKCU\Software\mc-server-manager-test-<uuid>`를 쓰고 지운다. 값이 있고 경로가 다르면 켜짐으로 보고 지금 경로로 고친다. `--tray`는 창을 열지 않고 알림 영역에서 켜며, 이미 켜져 있으면 그 창을 앞으로 부르지 않는다.
- `AppSettings`의 `restart_after_crash`가 바뀌면 바로 적용된다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[gpui::test] fn the_app_ends_only_after_the_last_backup()
#[gpui::test] fn closing_the_window_stays_for_a_schedule_that_starts_a_server()
#[gpui::test] fn an_update_waits_for_backups_and_schedules()         // 위 두 글과 순서
#[gpui::test] fn starting_during_a_backup_waits_and_then_starts()
#[gpui::test] fn a_failure_is_told_in_the_tray_only_without_a_window()
#[gpui::test] fn a_stop_for_a_restart_makes_no_backup()
#[test] fn the_end_of_windows_leaves_a_note_and_the_next_start_backs_up_once()
#[test] fn autostart_is_written_mended_and_removed()                 // 테스트 자리에서, 끝에 자리도 지움
#[test] fn tray_start_opens_no_window()
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-manager --test backup --test schedule`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 본다** — `cargo test -p mcsm-manager` → PASS
- [ ] **Step 5: 커밋** — `feat(manager): backups and schedules in the app`

### Task 8: 백업 화면

**Files:**
- Create: `crates/manager/src/pages/backup.rs`, `crates/manager/src/pages/backup/settings.rs`
- Modify: `crates/manager/src/{shell,app,downloads,demo,main}.rs`, `crates/manager/src/pages/{mod,overview,performance}.rs`, `crates/ui/src/icons.rs`과 아이콘 파일
- Test: `crates/manager/tests/backup.rs`

**Interfaces:**
- Consumes: Task 7의 `Backend`, 시안의 `#bak`, `#man`, `#cfg`, `#res`, `#resm`
- Produces: `Page::Backup`, `--demo backup`, `--demo backup-manual`, `--demo backup-running`, `--demo backup-empty`

- 글과 자리는 시안 그대로다. 추가로: 백업이 없을 때 "아직 백업이 없습니다"와 [지금 백업] 또는 자동 백업이 꺼져 있으면 [자동 백업 켜기]. 하는 동안 요약 카드 자리에 단계("저장하는 중", "담는 중", "확인하는 중", "되살리는 중"), 한 줄 막대, [취소]. 용량 제한을 넘었을 때 "용량 제한을 넘었습니다. 필요 없는 백업을 지우거나 제한을 늘리세요".
- 되살리기 창: 월드만과 서버 전체(수동만), "지금 상태는 먼저 백업합니다", 켜져 있으면 단추가 [끄고 되살리기], 꺼져 있으면 [되살리기]. 백업의 게임 버전이 더 새로우면 "월드가 열리지 않을 수 있습니다"를 더한다.
- 묻는 것: 지우기, 제한을 줄여 n개가 지워질 때, 수동 백업이 제한을 넘을 때, 폴더를 바꿀 때 [옮기기]와 [그대로 두기].
- 알리는 것: 고른 폴더가 OneDrive 안일 때, 수동 백업에 담지 못한 링크, 서버를 지운 뒤 백업이 남아 있는 곳.
- 다운로드 단추의 목록에 백업 일도 나온다. 현황 곡선 아래의 표시에 백업을 더한다(`MarkKind::Backup`).
- 다음 백업 때는 `schedule_next`의 `AUTO_BACKUP`이다. 간격은 1, 3, 6시간, 안 함이고 그 밖이면 "예약에서 정함".

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[gpui::test] fn the_two_tabs_show_their_own_backups()
#[gpui::test] fn a_backup_shows_its_step_and_can_be_cancelled()
#[gpui::test] fn restoring_asks_and_names_the_backup()               // 수동: 두 선택지, 자동: 선택지 없음
#[gpui::test] fn a_kept_backup_cannot_be_deleted()
#[gpui::test] fn lowering_the_limit_asks_how_many_go()
#[gpui::test] fn a_manual_backup_over_the_limit_asks_first()
#[gpui::test] fn the_interval_and_the_schedule_show_the_same()
#[gpui::test] fn an_error_says_what_to_do()                          // 드라이브 없음, 공간 부족, 저장이 꺼져 있을 수 있음
#[gpui::test] fn everything_works_with_the_keyboard()
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-manager --test backup`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 보고, 창 1000×740과 가장 작은 크기에서 `--demo`의 네 상태를 찍어 시안과 견준다**
- [ ] **Step 5: 커밋** — `feat(manager): the page of backups`

### Task 9: 예약 화면과 매니저 설정

**Files:**
- Create: `crates/manager/src/pages/schedule.rs`
- Modify: `crates/manager/src/{shell,app,demo,main}.rs`, `crates/manager/src/pages/{mod,app_settings}.rs`, `crates/ui/src/icons.rs`과 아이콘 파일
- Test: `crates/manager/tests/schedule.rs`

**Interfaces:**
- Consumes: Task 7의 `Backend`, 시안의 `#sch`, `#add`, `#when`, `#menu`
- Produces: `Page::Schedule`, `--demo schedule`, `--demo schedule-running`

- 글과 자리는 시안 그대로다. 고친 것은 바로 저장한다. 이름과 글은 Enter나 초점이 떠날 때, 나머지는 누를 때다. 저장에 실패하면 전 값으로 돌리고 알린다.
- 단계의 순서는 끌기와 Alt+위, Alt+아래로 바꾼다. "자동 백업" 예약은 단계를 고칠 수 없고 [단계 추가]와 "켜져 있을 때만"이 없다.
- 도는 중에는 "내일 06:00" 자리에 "기다리는 중 3:12", "다시 시작하는 중", "백업하는 중", 바로 실행 자리에 [멈추기]가 나온다.
- 마지막 결과: "오늘 06:00 완료", "건너뜀, 서버가 꺼져 있음", "건너뜀, 접속한 사람 없음", "늦어서 하지 않음", "멈춤", "실패"와 까닭.
- 메뉴의 숫자는 켜 둔 예약의 수이고 0이면 없다. 예약이 없으면 "예약이 없습니다"와 [예약 추가].
- 매니저 설정에 카드 "서버"를 더한다: "비정상 종료되면 다시 켜기", "Windows를 켤 때 매니저도 켜기"(아래에 "예약은 매니저가 켜져 있어야 동작합니다").

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[gpui::test] fn a_template_makes_the_three_steps()                  // 메시지, 5분, 다시 시작, 매일 06:00, 펼쳐짐
#[gpui::test] fn steps_are_added_edited_moved_and_removed()          // 마우스와 키보드
#[gpui::test] fn a_first_step_that_starts_switches_only_running_off()
#[gpui::test] fn an_empty_schedule_cannot_be_switched_on()
#[gpui::test] fn running_now_and_stopping()
#[gpui::test] fn a_change_that_cannot_be_saved_goes_back()
#[gpui::test] fn the_time_is_checked_before_it_is_saved()            // "25:00", 요일 없음
#[gpui::test] fn both_switches_are_in_the_settings_of_the_app()
#[gpui::test] fn everything_works_with_the_keyboard()
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-manager --test schedule`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 보고 `--demo`의 두 상태와 창 둘, 매니저 설정을 찍어 시안과 견준다**
- [ ] **Step 5: 커밋** — `feat(manager): the page of schedules`

### Task 10: 1단계 화면의 설명 줄이기

**Files:**
- Modify: `crates/manager/src/pages/*.rs`, `crates/manager/src/{shell,downloads,eula}.rs`, `docs/design/manager.html`의 같은 글, 글을 찾는 `crates/manager/tests/*.rs`

- 지우는 것: 제목이나 단추를 되풀이하는 글, 누르면 바로 알 수 있는 것, 동작 원리, 권하는 말.
- 남기는 것: 오류와 고치는 방법, 되돌릴 수 없는 일의 경고, EULA, 값의 단위와 범위, 고르는 데 꼭 필요한 차이(예: Java 공급자의 1.16.5 규칙은 한 줄로), 화면 읽기 프로그램용 이름.
- 글을 지운 뒤 빈 자리가 생기지 않게 간격을 맞춘다. 기능, 순서, 오류 글은 바꾸지 않는다.

- [ ] **Step 1: 설명 글을 모두 찾아 보고서에 표로 적는다** — 파일:줄, 지금 글, 지움/줄임/남김과 까닭
- [ ] **Step 2: 고친다.** 글을 확인하던 테스트는 남는 글로 고치고, 테스트를 지우지 않는다.
- [ ] **Step 3: `cargo test -p mcsm-manager`가 통과하고, 바뀐 화면마다 앞뒤 사진을 찍는다**
- [ ] **Step 4: 커밋** — `style(manager): fewer words on the screens`

### Task 11: 진짜 서버로 확인

**Files:**
- Create: `docs/verification/stage-2.md`
- Modify: `crates/core/tests/live.rs`(`#[ignore]`), `README.md`

EULA 동의는 사용자에게 다시 받은 뒤에만 시작한다. 서버는 `127.0.0.1`에서 한 번에 하나씩 켠다.

- [ ] **Step 1:** Vanilla와 Paper 최신, Forge 하나, 1.12.2 하나를 켠 채 `auto`와 `manual`로 백업한다. 명령의 대답과 걸린 시간을 적는다.
- [ ] **Step 2:** `setblock`과 `data get`으로 표시를 남기고 백업 → 바꾸기 → 되살리기 → 켜서 표시가 백업한 때와 같은지 본다. 네 서버 모두, World와 Whole.
- [ ] **Step 3:** "매일 다시 시작" 틀을 [바로 실행]으로 돌려 메시지, 기다리기, 다시 시작을 본다(기다리기는 5초로).
- [ ] **Step 4:** 비정상 종료 뒤 다시 켜기를 테스트가 켠 Java 프로세스를 끝내서 본다.
- [ ] **Step 5:** 앱을 손으로 확인한다(화면을 쓰기 전에 사용자에게 알린다): 백업, 지키기, 내보내기, 되살리기, 예약 고치기, 창을 닫은 채 예약이 도는 것.
- [ ] **Step 6:** 결과와 확인하지 못한 것을 적고 커밋 — `docs: how stage 2 was checked`

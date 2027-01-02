# 폴더 권한 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 고른 폴더에 관리자 권한이 필요하면 Windows의 권한 창을 바로 띄우고, 허용하면 그 폴더에만 권한을 준 뒤 하던 일을 이어 간다.

**Architecture:** 방화벽을 여는 짧은 실행(`reach/firewall/admin.rs`)에서 "자기 자신을 관리자 권한으로 한 번 켜기"를 떼어 `elevated`에 두고, 폴더에 권한을 주는 일을 두 번째 일로 더한다. 코어는 일을 시작하기 전에 `Error::NeedsRights`로 알리고, 화면이 권한을 받은 뒤 같은 일을 다시 부른다. 앱, 서버, 모드는 일반 권한으로만 돈다.

**Tech Stack:** Rust 2024, windows-sys, GPUI, Inno Setup 6.

**Spec:** `docs/superpowers/specs/2026-12-28-folder-rights-design.md`

## Global Constraints

- 관리자 권한의 실행은 폴더 하나를 만들고(없을 때) 그 안을 지금 사용자가 쓰고 지울 수 있게 하는 일만 한다. 받은 경로, 쓰임, SID를 모르는 사람이 보낸 것처럼 다시 검사한다.
- 줄 수 있는 폴더: 없는 폴더, 빈 폴더, 앱이 만든 폴더(적어 둔 식별자가 같음), 불러오기에서는 서버가 들어 있는 폴더. 이 PC의 드라이브이고 가는 길에 링크가 없을 것.
- 절대 안 되는 폴더: 드라이브 자체, `Windows`와 그 안, `Program Files`·`Program Files (x86)`·`ProgramData`·`Users` 자체, 다른 사용자의 폴더, 다른 프로그램의 파일이 든 폴더.
- 링크를 따라가 권한을 바꾸지 않는다. 고른 폴더 밖의 권한은 하나도 바뀌지 않는다.
- 권한 창은 사용자가 방금 누른 일에서만 뜬다. 예약과 자동 백업은 알림에 [권한 허용]만 둔다.
- 글은 설계의 표 그대로다. 그 밖의 설명을 화면에 더하지 않는다.
- 자동 시험은 임시 폴더에서만 한다. 진짜 권한 창과 `Program Files`는 사용자에게 먼저 묻고 사용자와 함께 해 본다. 작업자는 권한 창을 띄우지 않는다.
- 경로와 SID는 로그에 적지 않는다.

## Review Focus

- 다른 관리자 계정의 암호로 허용함 → 권한은 앱을 쓰던 사용자에게 간다 (Task 2).
- 고른 폴더 안에 밖을 가리키는 정션이 있음 → 가리킨 곳의 권한이 그대로다 (Task 2).
- 창을 띄운 사이에 그 폴더가 다른 것으로 바뀜 → 권한을 주지 않고 실패한다 (Task 2).
- 허용했는데 백신의 "제어된 폴더 액세스"가 막음 → 같은 창이 되풀이해서 뜨지 않는다 (Task 4).
- 권한 창을 취소함 → 적어 둔 이름과 고른 것이 그대로 남는다 (Task 4).

## 맡길 곳과 순서

| 작업 | 앞서야 할 것 | 만드는 모델 | 검토 |
|---|---|---|---|
| 1 짧은 실행을 함께 쓰기 | 4단계 8 | Opus medium | Sol high |
| 2 폴더에 권한 주기 | 1 | Fable medium | Astra high |
| 3 코어의 폴더마다 먼저 확인 | 2 | Sonnet high | Sol high |
| 4 매니저의 화면 | 3, 3단계의 화면 | Sonnet high | Neon high |
| 5 설치 파일 | 2 | Sonnet high | Sol high |
| 6 사용자와 함께 확인 | 모두 | 진행자 | |

---

### Task 1: 짧은 실행을 함께 쓰기

**Files:** Create `crates/core/src/elevated.rs`(와 `elevated/place.rs`); Modify `reach/firewall/{admin,place}.rs`, `reach/firewall.rs`, `crates/manager/src/main.rs`

**Interfaces — Produces:**

```rust
pub fn note_app();                                               // main이 맨 먼저 부른다
pub fn answer(args: impl Iterator<Item = OsString>) -> Option<i32>; // 두 일 모두 여기서 갈라진다
pub(crate) enum Ended { Code(i32), Cancelled, NotStarted, NoAnswer }
pub(crate) fn run(line: &str, wait: Duration) -> Ended;          // 자기 exe를 붙잡고 runas로 켜서 기다린다
```

- `place.rs`의 `Held`, `hold`, `resolved`와 링크를 따라가지 않는 걷기를 `elevated/place.rs`로 옮긴다. `is_java_path`, `hold_java`는 방화벽에 남는다.
- 방화벽이 하는 일과 끝난 값은 하나도 바뀌지 않는다.

- [ ] **Step 1:** 시험을 옮기고 하나 더한다: `an_argument_of_neither_kind_starts_the_app_as_ever`(`answer`가 `None`). 실패를 본다.
- [ ] **Step 2:** 옮긴다. `cargo test -p mcsm-core --lib reach::firewall`과 `elevated`가 통과한다.
- [ ] **Step 3: 커밋** — `refactor(core): the short run with rights can be used for more than the firewall`

### Task 2: 폴더에 권한 주기

**Files:** Create `crates/core/src/rights.rs`, `crates/core/src/rights/{policy,grant}.rs`, `crates/core/tests/rights.rs`; Modify `error.rs`, `messages.rs`, `elevated.rs`

**Interfaces — Consumes:** Task 1. **Produces:**

```rust
pub enum Use { Servers, Import, Backups, Java, Cache, Program, Games }
pub enum Never { Drive, System, OtherUser, OthersFiles, Link, NotThisPc }
pub enum Need { Nothing, Rights, Never(Never) }

pub fn need(paths: &Paths, folder: &Path, what: Use) -> Need;    // 읽고 써 보기만 한다. 창을 띄우지 않는다
pub fn allow(paths: &Paths, folder: &Path, what: Use) -> Result<()>; // 창을 띄우고 기다린다. 그리는 스레드에서 부르지 않는다
pub fn make_private(folder: &Path) -> Result<()>;                // 권한 없이 새 폴더를 이 사용자와 관리자만의 것으로 만든다
// Error::NeedsRights { folder: PathBuf, what: Use }, Error::NoRights(Never), Error::RightsNotTaken
```

- 인자: `--allow-folder <쓰임> <SID> "<경로>"`. SID는 `S-1-5-21-…`이나 `S-1-12-1-…`만 받는다.
- 주는 권한: 그 SID에 고침(Modify), 안쪽으로 물려줌. 전에 있던 것은 그대로 두고 더하기만 한다. 주인은 바꾸지 않는다. 새로 만든 폴더는 그 사용자, 관리자, SYSTEM만이다.
- 이미 있는 안쪽 파일에 권한이 퍼질 때 링크를 만나면 건너뛴다. Windows의 함수가 그렇게 하는지 시험으로 보고, 아니면 직접 걷는다.
- 실패하면 폴더에 있던 권한(전의 것을 읽어 둠)과 새로 만든 빈 폴더를 되돌린다.
- `allow`는 끝난 뒤 `can_write`로 보고, 아니면 `RightsNotTaken`이다. 취소는 `Error::Cancelled`다.
- `need`: 가장 가까운 있는 위 폴더에 쓸 수 있으면 `Nothing`. `C:\` 바로 아래의 새 폴더는 `Nothing`이고 만들 때 `make_private`를 쓴다.

- [ ] **Step 1: 실패하는 시험** (자기 임시 폴더에서는 관리자 권한 없이 같은 함수가 돈다)

```rust
#[test] fn what_belongs_to_windows_or_to_somebody_else_is_never_given()   // 표의 폴더마다, 대소문자, 8.3 이름, 끝의 점, \\?\ 꼴
#[test] fn a_folder_with_files_of_another_program_is_not_given_but_a_new_one_in_it_is()
#[test] fn rights_are_added_and_nothing_that_was_there_goes()             // 앞뒤의 SDDL을 비교
#[test] fn what_a_junction_inside_points_to_stays_as_it_was()
#[test] fn a_folder_that_was_exchanged_meanwhile_is_not_given()
#[test] fn a_failure_gives_back_the_rights_and_takes_a_new_folder_away()
#[test] fn a_new_folder_lets_in_this_user_and_administrators_only()
#[test] fn every_part_of_the_arguments_is_checked()                       // SID의 꼴, 쓰임, 경로, 남는 인자
```

- [ ] **Step 2:** `cargo test -p mcsm-core --test rights`가 없는 이름 때문에 실패하는 것을 본다.
- [ ] **Step 3:** 만든다. 판단(`policy`)은 파일을 보지 않는 함수로 떼어 표로 시험한다.
- [ ] **Step 4:** 통과하고, 오류의 글이 설계의 표와 같은지 `shell.rs`의 시험이 본다.
- [ ] **Step 5: 커밋** — `feat(core): one folder is given to the user by a short run with rights`

### Task 3: 코어의 폴더마다 먼저 확인

**Files:** Modify `install/stage.rs`, `store.rs`(불러오기), `copy`, `packs/make.rs`, `backup/place.rs`, `places.rs`; Test: 각 자리의 시험

**Interfaces — Consumes:** `need`, `make_private`, `Error::NeedsRights`.

- 서버 만들기, 복사, 불러오기, 모드팩, 백업 폴더, Java와 캐시 폴더 바꾸기가 **받거나 끄거나 옮기기 전에** `need`를 묻고 `NeedsRights`나 `NoRights`를 돌려준다. `FolderNotWritable`, `BadPlace::NotWritable`, `Refused::Locked`는 권한이 까닭이 아닐 때만 남는다.
- 새 폴더를 만드는 자리는 `C:\` 바로 아래면 `make_private`로 만든다.
- 예약과 자동 백업은 `NeedsRights`를 알림에 담아 두고 창을 띄우지 않는다.

- [ ] **Step 1: 실패하는 시험:** 자리마다 `…_says_that_rights_are_needed_before_anything_is_fetched`. 쓸 수 없는 폴더는 임시 폴더에서 이 사용자의 쓰기를 막는 권한으로 만들고 끝나면 되돌린다. 가짜 서버가 한 번도 불리지 않은 것을 본다.
- [ ] **Step 2:** 만들고 통과시킨다. **Step 3: 커밋** — `feat(core): what needs rights says so before it begins`

### Task 4: 매니저의 화면

**Files:** Create `crates/manager/src/app/rights.rs`; Modify `backend.rs`, `demo.rs`, 서버 추가·복사·불러오기·백업·매니저 설정의 화면, 알림; Test `crates/manager/tests/rights.rs`

**Interfaces — Consumes:** `rights::allow`. **Produces:** `Backend::allow_folder(folder, Use)`과, `NeedsRights`가 오면 허용을 받고 같은 일을 한 번 다시 부르는 공통 길 하나.

- 다시 부른 일이 또 `NeedsRights`면 창을 다시 띄우지 않고 "이 폴더의 권한을 바꾸지 못했습니다"를 보여준다.
- 창이 떠 있는 동안 누른 버튼은 도는 표시이고 다른 곳은 쓸 수 있다. 화면을 떠났다 와도 일은 하나다.
- 알림의 [권한 허용]은 허용한 뒤 그 백업을 바로 한 번 한다.

- [ ] **Step 1: 실패하는 시험:** 허용하면 이어짐, 취소하면 적은 것이 남음, 두 번째에도 안 되면 창이 하나뿐, 줄 수 없는 폴더의 글, 예약은 창 없이 알림, 두 번 눌러도 하나.
- [ ] **Step 2:** 만들고 통과시킨다. 데모와 1100x720, 940x600의 그림. **Step 3: 커밋** — `feat(manager): the rights for a folder are asked for where they are needed`

### Task 5: 설치 파일

**Files:** Modify `tools/installer.iss`, `crates/manager/src/setup*`(`--setup folder|check|write`), `places.rs`; Test: `--setup`의 시험

- `check`가 권한이 필요하다고 답하면 설치 파일이 `--setup allow`를 부르고, 거기서 권한 창이 뜬다. 허용하면 설치가 이어지고, 취소하면 폴더를 고르는 화면에 남는다. 설치 파일 자체는 일반 권한이다.
- 조용한 설치(`/VERYSILENT`)는 창을 띄우지 않고 전처럼 실패한다.
- 제거하면 우리가 만든 빈 폴더가 `Program Files` 안에서도 없어진다. 스스로 하는 업데이트가 그 폴더에서 된다.

- [ ] **Step 1: 실패하는 시험** (`--setup check`의 답, `allow`의 인자). **Step 2:** 만든다. 임시 폴더에 설치, 업데이트, 제거를 화면 없이 한 번. **Step 3: 커밋** — `feat(installer): a folder that needs rights can be chosen`

### Task 6: 사용자와 함께 확인

사용자에게 먼저 묻는다. 진짜 권한 창이 뜨고 진짜 폴더의 권한이 바뀐다.

- [ ] `C:\Program Files\oli 시험`에 설치, 서버 만들기, 켜기, 백업, 업데이트, 제거. 폴더가 남지 않는다.
- [ ] `C:\oli 시험`에 새 서버: 창이 뜨지 않고, 이 사용자와 관리자만 쓸 수 있다.
- [ ] 취소, 창을 띄운 채 앱 닫기. `Program Files`의 권한이 앞뒤로 같다.

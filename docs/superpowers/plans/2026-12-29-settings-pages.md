# 설정 화면 정리 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 서버 설정과 구동기 설정을 왼쪽 분류로 나누고, 서버가 켜져 있는 동안 PC가 절전에 들어가지 않게 한다.

**Architecture:** 분류는 `mcsm-core`의 `config::schema`에 표로 두고 화면은 그 표만 따른다. 왼쪽 목록은 `mcsm-ui`의 새 부품 하나를 두 화면이 함께 쓴다. 절전 막기는 `Desktop`이 맡고 `AppModel`이 켜고 끈다.

**Tech Stack:** Rust 2024, GPUI(gpui-kit), windows-sys (`Win32_System_Power`).

**Spec:** `docs/superpowers/specs/2026-12-29-settings-pages-design.md`, 시안 `docs/design/settings.html`(브라우저로 열면 눌러 볼 수 있다. `#common`, `#join`, `#more`, `#run`, `#q-접속`, `#app-gen`, `#app-srv`로 바로 연다)

## Global Constraints

- 글은 설계와 시안 그대로다. 그 밖의 설명을 화면에 더하지 않는다. 지금 있는 글(저장 줄, 원문 보기, 알림)은 그대로 둔다.
- `DESIGN.md`를 따른다: 테두리와 구분선 없음, 고른 것은 `raised`, 파란색은 스위치와 주 버튼. 크기와 색은 `mcsm_ui::tokens`의 이름으로만 쓴다.
- 최소 창 940×600에서 글이 잘리거나 겹치지 않는다. 왼쪽 목록도 넘치면 밀린다.
- 저장하지 않은 값은 분류를 바꾸거나, 찾거나, 파일을 다시 읽어도 남는다. 개수와 저장은 지금처럼 모든 파일을 함께 센다.
- 모든 항목은 어딘가에 나온다: 아는 항목은 설계의 표, 모르는 항목은 "그 밖의 항목".
- 지금 있는 시험이 지키던 것은 하나도 빠지지 않는다. 길이 바뀐 시험은 새 길로 고치고, 지운 시험은 이유와 함께 보고서에 적는다.
- `DESIGN.md`에서 바뀐 규칙은 그 규칙을 바꾼 작업이 함께 고친다.

## Review Focus

- `server.properties`가 아직 거의 비어 있음(서버를 한 번도 안 켬) → 빈 분류가 없고 "서버를 처음 켜면 나머지 설정이 나옵니다"가 나온다 (Task 2).
- 연 분류의 항목이 다시 읽은 뒤 모두 없어짐 → 빈 화면 대신 "자주 쓰는 것"이나 "서버 실행"으로 간다 (Task 2).
- "자주 쓰는 것"에서 고친 값을 제 분류와 찾기에서 봄 → 같은 값이고 개수는 1이다 (Task 2).
- 잘못된 값이 다른 분류에 있어 [저장]이 흐림 → 찾을 수 있게 그 분류에 표시가 있다 (Task 2).
- 서버 두 대 중 하나만 끔 → 절전은 계속 막혀 있고, 마지막 하나가 꺼지면 풀린다 (Task 3).

## 맡길 곳과 순서

| 작업 | 앞서야 할 것 | 만드는 모델 | 검토 |
|---|---|---|---|
| 1 왼쪽 목록과 분류표 | 없음 | Sonnet high | Opus medium |
| 2 서버 설정 | 1 | Sonnet high | Opus medium |
| 3 절전 막기와 구동기 설정 | 1 | Sonnet high | Opus medium |

2와 3은 함께 한다. 3은 구동기 설정의 시험을 `tests/settings.rs`에서 새 파일 `tests/app_settings.rs`로 옮기고, 2는 그 시험을 건드리지 않는다.

---

### Task 1: 왼쪽 목록과 분류표

**Files:**
- Modify: `crates/core/src/config/schema.rs`
- Modify: `crates/ui/src/controls.rs`, `crates/ui/src/lib.rs`, `crates/ui/src/tokens.rs`, `crates/ui/examples/gallery.rs`
- Test: `schema.rs` 안의 `tests`, `crates/ui/tests/controls.rs`

**Interfaces:**
- Produces (core):
  - `pub struct Group { pub title: Option<&'static str>, pub keys: &'static [&'static str] }`
  - `pub struct Section { pub id: &'static str, pub title: &'static str, pub groups: &'static [Group] }`
  - `pub const COMMON_TITLE: &str = "자주 쓰는 것"`, `pub const OTHERS_TITLE: &str = "그 밖의 항목"`
  - `pub fn sections() -> &'static [Section]`: 설계의 표, `id`는 `join`, `world`, `play`, `speed`, `more` 순서
- Produces (ui):
  - `SideItem::new(title)`, `.tooltip(text)`, `.marked(Option<SideMark>)`; `enum SideMark { News, Wrong }`
  - `enum SideRow { Item(SideItem), Heading(SharedString) }`
  - `side_list(id, rows: &[SideRow], selected: usize) -> SideList` (`selected`와 `on_select`의 번호는 제목을 빼고 센다), `.name(..)`, `.none_chosen(bool)`, `.track_focus(&FocusHandle)`, `.on_select(Fn(usize, &mut Window, &mut App))`

- [ ] **Step 1: 분류표의 시험.** `every_known_field_is_in_one_section_once`: 모든 아는 항목(`common_fields()`와 나머지)이 `sections()`에 정확히 한 번 있고, 표에 없는 이름은 없다. `the_sections_come_in_their_order`: 제목이 `["접속과 보안", "월드", "몹과 플레이", "성능", "고급"]`.
- [ ] **Step 2: 실패를 보고, 설계의 표를 그대로 옮긴다.** 통과: `cargo test -p mcsm-core schema`
- [ ] **Step 3: 목록의 시험.** `tabs`의 시험과 같은 방식으로: 누르면 그 번호를 알린다. 위아래 화살표가 바로 고르고 제목을 건너뛴다(처음과 끝에서는 `tabs`와 같게). 제목은 고를 수 없고 Tab이 멈추지 않는다. `none_chosen`이면 고른 것이 없고 전에 고른 것도 다시 고를 수 있다. 목록이 자리보다 길면 고른 것이 보이게 밀린다. 화면 낭독기에는 `tabs`와 같은 역할(탭 목록과 탭)에 세로 방향이고, 표시가 있으면 이름 뒤에 "확인 필요"(`Wrong`)나 "새 소식"(`News`)이 붙는다.
- [ ] **Step 4: 부품.** 한 줄 높이 34, 좌우 안쪽 12, 모서리 9, 줄 사이 2, 글은 메뉴와 같은 14/500 `dim`, 마우스를 올리면 `card` 바탕에 `text`, 고르면 `raised`에 `text`. 제목은 12 `dim`, 위 16 아래 4. 표시는 오른쪽에 지름 8의 점, `News`는 `accent`, `Wrong`은 `fail`. `tabs`의 초점과 고르기 코드를 함께 쓴다.
- [ ] **Step 5: 갤러리에 보기를 더하고, `DESIGN.md`의 부품 표에 "왼쪽 목록" 한 줄을 넣는다.**
- [ ] **Step 6: fmt, clippy, `cargo test -p mcsm-core -p mcsm-ui`, 커밋.**

### Task 2: 서버 설정

**Files:**
- Modify: `crates/manager/src/pages/settings.rs`, `settings/{file,list,search,bars,run,raw,save,gone,controls}.rs`, `crates/ui/src/tokens.rs`, `crates/manager/src/demo.rs`(필요한 상태만), `DESIGN.md`, `docs/superpowers/specs/2026-12-26-mc-server-manager-design.md`의 "설정 화면"
- Create: `crates/manager/src/pages/settings/side.rs`
- Test: `crates/manager/tests/settings.rs`, 설정을 지나가는 다른 시험

**Interfaces:**
- Consumes: Task 1의 `schema::{sections, common_fields, COMMON_TITLE, OTHERS_TITLE}`, `mcsm_ui::{side_list, SideRow, SideItem, SideMark}`
- Produces: `enum Open { Run, Common, Section(&'static str), File(String) }` (`SettingsPage::open`), `pub(super) fn section_rows(tab: &FileTab, open: &Open) -> Vec<Item>`

- [ ] **Step 1: 시험(먼저 실패).** 데모의 서버로:
  - `the_settings_are_in_sections`: 왼쪽 이름이 `["자주 쓰는 것", "서버 실행", "접속과 보안", "월드", "몹과 플레이", "성능", "고급", "Paper 전체", "Paper 월드", "명령어"]`이고 "자주 쓰는 것"이 열려 있다.
  - `every_entry_of_the_file_is_somewhere`: 분류들에 나온 항목을 합치면 파일의 항목과 같다. 모르는 `custom.key`는 "고급"의 "그 밖의 항목"에 있다.
  - `a_section_without_entries_is_not_listed`: 항목이 `server-port`와 `motd`뿐이면 "월드", "성능" 등이 없다. 켠 적 없는 서버의 말은 그대로 나온다.
  - `a_section_that_is_gone_after_a_read_is_left`: 연 분류의 항목이 모두 없어지면 "자주 쓰는 것", 그것도 없으면 "서버 실행".
  - `the_same_entry_has_one_value`: "자주 쓰는 것"에서 난이도를 바꾸면 "몹과 플레이"와 찾기에 그 값이고 개수는 1이다.
  - `a_search_names_the_section_and_finds_each_entry_once`: "시야"를 찾으면 제목 "성능" 아래 한 번. Paper의 항목은 "Paper 월드" 아래. 분류를 누르면 찾기가 끝나고 그 분류다.
  - `the_text_of_the_game_settings_stays_in_every_section`: 원문을 보는 중에 다른 분류를 눌러도 원문이고, [목록으로 보기]는 누른 분류로 돌아온다.
  - `a_wrong_value_marks_its_section`: 최대 인원에 `abc`를 적고 "월드"로 가면 "자주 쓰는 것"과 "접속과 보안"에 `Wrong` 표시가 있다. 다른 파일의 잘못된 값은 그 파일에, 서버 실행의 것은 서버 실행에.
  - `without_the_file_of_the_game_the_start_is_open`: 링크로 연결된 `server.properties`면 분류가 없고 "서버 실행"이 열린다.
  - `what_is_gone_from_the_file_is_seen_in_every_section`.
- [ ] **Step 2: `side.rs`와 `Open`.** 첫 화면, 코어와 Java로 바로 가기(`run_settings_asked`)는 설계대로. `file.rs`의 "모든 항목 N개" 묶음은 없앤다.
- [ ] **Step 3: 줄의 모양.** 스위치, 고르기, 숫자, 거리는 오른쪽 176(숫자는 110, 오른쪽 끝에 맞춘다), 글과 비밀번호와 목록과 [원문 보기]뿐인 항목 가운데 글을 적는 것은 이름 아래 카드 폭. "서버 실행"의 Java와 JVM 옵션은 이름 아래 카드 폭, 나머지는 오른쪽. Tab과 Shift+Tab으로 줄 사이를 옮기는 것은 그대로다.
- [ ] **Step 4: 지금 있는 시험을 새 길로 고친다.** "게임" 탭을 누르던 시험은 그 항목이 있는 분류를 누른다. 지키던 내용은 그대로다.
- [ ] **Step 5: 그림.** `--demo`로 자주 쓰는 것, 고급, 찾기, 서버 실행, 잘못된 값, Paper 전체를 1100×720과 940×600에서 찍어 시안과 나란히 본다. 메뉴를 접었을 때도 한 장.
- [ ] **Step 6: `DESIGN.md`의 "설정"과 설계서의 "설정 화면"을 새 모양으로 고친다. fmt, clippy, `cargo test --workspace`, 커밋.**

### Task 3: 절전 막기와 구동기 설정

**Files:**
- Create: `crates/manager/src/awake.rs`, `crates/manager/tests/app_settings.rs`
- Modify: `crates/core/src/store.rs`, `crates/manager/src/{app,main,lib,rail,demo}.rs`, `crates/manager/Cargo.toml`(`Win32_System_Power`), `crates/manager/src/pages/app_settings.rs`, `app_settings/cards.rs`, `DESIGN.md`
- Test: `store.rs`, `awake.rs`, `tests/app_settings.rs`(지금 `tests/settings.rs`에 있는 구동기 설정의 시험을 옮긴다)

**Interfaces:**
- Consumes: Task 1의 `side_list`
- Produces:
  - `AppSettings::keep_awake: bool` (`#[serde(default = "yes")]`), `carry()`에도
  - `Desktop::keep_awake(&self, on: bool)`
  - `awake::Awake::new() -> Awake`, `Awake::set(&self, on: bool)`: `PowerCreateRequest`와 `PowerSetRequest`/`PowerClearRequest(PowerRequestSystemRequired)`, 까닭 글은 "Minecraft 서버가 켜져 있습니다", 놓이면 푼다. 화면은 막지 않는다(`PowerRequestDisplayRequired`를 쓰지 않는다).
  - `enum Part { General, Server, Backup, Java, About }`

- [ ] **Step 1: 시험(먼저 실패).**
  - store: 이 항목이 없는 파일은 켜짐, 끈 것은 남는다.
  - `the_pc_stays_awake_while_a_server_runs` (시험용 `Desktop`이 받은 값을 적는다): 서버가 없으면 부르지 않거나 꺼짐, 켜는 중부터 켜짐, 두 대 중 하나를 꺼도 켜짐, 마지막이 꺼지면 꺼짐, 구동기 밖에서 켜진 서버도 켜짐, 스위치를 끄면 바로 꺼짐이고 다시 켜면 켜짐. 같은 값을 거듭 알리지 않는다.
  - `awake.rs`: 두 번 켜고 한 번 끄면 풀린다. Windows가 거절하면 로그 한 줄이고 멈추지 않는다.
  - 화면: 왼쪽 이름이 `["일반", "서버", "백업", "Java와 폴더", "정보"]`이고 "일반"이 열린다. 각 분류에 설계의 표에 있는 것이 있다. "서버가 켜져 있으면 절전 막기"를 끄면 바로 적히고, 적지 못하면 되돌아온다. 새 버전이 있으면 "정보"에 점이 있고 서버 줄의 버튼으로 들어오면 "정보"가 열린다.
- [ ] **Step 2: `awake.rs`와 모델.** 셈은 `AppModel`의 `in_use`와 같다. `update_live`와 설정이 바뀌는 곳에서 본다.
- [ ] **Step 3: 화면.** 시안의 구동기 설정대로. 카드의 내용과 동작(폴더 바꾸기, 권한, 백업 용량을 줄일 때 묻기, 코어 비우기)은 지금 것을 그대로 옮긴다. 왼쪽 200, 사이 16. 다시 들어오면 "일반"이다(점이 있어 "정보"로 들어온 때 말고는).
- [ ] **Step 4: 그림.** 다섯 분류를 1100×720에서, "Java와 폴더"를 940×600에서.
- [ ] **Step 5: `DESIGN.md`의 구동기 설정, 카드들의 줄을 고친다. fmt, clippy, `cargo test --workspace`, 커밋.**
- [ ] **Step 6: 진짜 앱을 데모가 아닌 채로 켜지 않는다.** `powercfg /requests`는 관리자 권한이 필요해 코디네이터가 나중에 본다.

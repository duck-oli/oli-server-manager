# 서버 목록 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 서버가 30개여도 홈 화면, 폴더, 순서, 오른쪽 클릭으로 바로 찾고 다루게 한다.

**Architecture:** `mcsm-core`에 순서와 폴더의 기록(`layout`)을 더하고, 화면은 `Backend`와 `AppModel`의 새 부분(`app/layout.rs`)으로만 바꾼다. 서버 하나에 하는 일은 `server_menu` 한 곳에 모아 서버 줄과 홈이 같이 쓴다. 포트, 차례로 켜기, 전체 용량 제한은 화면과 상관없는 core의 작은 변경 셋이다.

**Tech Stack:** Rust 2024, `gpui-kit` 1.1.0(`on_drag`, `on_drop`), 새 의존성 없음

**Spec:** `docs/superpowers/specs/2026-12-28-server-list-design.md`, 시안 `docs/design/server-list.html`, `DESIGN.md`

## Global Constraints

- Windows 10과 11, 64비트. `mcsm-core`는 `gpui-kit`에 의존하지 않는다.
- 화면 코드에 색 값, 글자 크기, 모서리 값을 직접 쓰지 않고 `mcsm-ui`의 이름만 쓴다. 테두리, 구분선, 그림자 없음. 예외는 키보드 초점 표시와, 끌 때 놓일 서버를 알리는 `bar` 색 표시다.
- 화면 문구는 한국어이고 `DESIGN.md`의 말투다. 시안과 설계에 없는 설명은 쓰지 않는다.
- `Error`에 항목을 더하면 같은 커밋에서 `messages.rs`의 `explain`, `kind_of`와 `crates/manager/tests/shell.rs`의 `every_error()`에도 더한다.
- `servers.json`의 모양은 바꾸지 않는다. 순서와 폴더는 `Paths::state`의 `layout.json`에만 둔다.
- 꺼진 서버에는 홈 화면 때문에 `Backend::overview`를 부르지 않는다. 처음 부를 때 폴더를 센다.
- 그리는 스레드에서 디스크를 읽거나 쓰지 않는다.
- 로그에는 서버 id와 오류의 종류만 적는다. 이름과 경로는 적지 않는다.
- 테스트는 임시 폴더와 `127.0.0.1`만 쓴다. `eula=true`는 임시 폴더의 가짜 서버에만 쓴다.

## Review Focus

1. 끄는 중이거나 삭제하는 중인 서버를 끌거나 메뉴를 연 채 상태가 바뀜 → 메뉴의 일은 누르는 순간의 상태로 다시 확인한다. (Task 2)
2. 끄는 도중 서버 목록이 바뀜(설치가 끝남, 다른 창에서 삭제) → 놓을 자리는 번호가 아니라 id로 정하고, 없어졌으면 아무것도 바꾸지 않는다. (Task 3)
3. `layout.json`에 같은 서버가 두 번 있거나 폴더 둘에 들어 있음 → 처음 것만 남기고 모두 보인다. (Task 1)
4. 이름을 고치는 중에 그 서버가 지워지거나 화면이 바뀜 → 저장하지 않고 닫으며 다른 서버의 이름을 바꾸지 않는다. (Task 2)
5. 차례를 기다리던 예약이 멈춰지거나 지워짐 → 그 서버를 끄지도 켜지도 않고 다음 서버로 간다. (Task 5)

## 파일 구조

```
crates/core/src/layout.rs               Layout, Item, Group, Spot, LayoutChange, LayoutStore
crates/manager/src/app/layout.rs        모델: 읽기, 바로 보이기, 저장, 되돌리기
crates/manager/src/server_menu.rs       서버와 폴더의 메뉴, 이름 바꾸기 칸, 삭제 창
crates/manager/src/pages/home.rs        홈
crates/manager/src/rail.rs              shell.rs에서 옮긴 서버 줄, 폴더, 끌기
crates/manager/tests/server_list.rs     화면 테스트
```

| Task | 앞서 필요한 것 | 만드는 모델 | 검토 |
|---|---|---|---|
| 1 순서와 폴더의 기록 | 없음 | Neon high | Sol high |
| 2 메뉴와 홈 | 1 | Neon high | Sol high |
| 3 서버 줄, 폴더, 끌기 | 2 | Neon high | Sol high |
| 4 새 서버의 포트 | 없음 | Neon high | Sol high |
| 5 예약을 차례로 켜기 | 2단계의 Task 7 | Neon high | Sol high |
| 6 모든 백업의 용량 제한 | 2단계의 Task 8 | Neon high | Sol high |

---

### Task 1: 순서와 폴더의 기록

**Files:**
- Create: `crates/core/src/layout.rs`, `crates/manager/src/app/layout.rs`
- Modify: `crates/core/src/lib.rs`(`CoreCtx`에 `layout: Arc<LayoutStore>`), `crates/manager/src/{app,backend,demo,lib}.rs`
- Test: `crates/core/src/layout.rs`의 `mod tests`, `crates/manager/tests/server_list.rs`

**Interfaces:**
- Produces:

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Item { Server(String), Group(Group) }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group { pub id: String, pub name: String, pub open: bool, pub servers: Vec<String> }
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout { pub items: Vec<Item> }

/// 놓을 자리. 번호가 아니라 곁에 있는 것의 id로 정한다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spot {
    Before(String), After(String),   // 서버나 폴더의 id 옆. 폴더 안 서버의 옆이면 그 폴더 안
    Into(String),                    // 폴더의 끝, 또는 폴더 밖 서버와 함께 새 폴더
    First, Last,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutChange {
    Move { id: String, to: Spot },          // 서버나 폴더
    NewGroup { server: String },            // 이 서버 하나를 담은 새 폴더를 그 자리에
    Rename { group: String, name: String },
    Open { group: String, open: bool },
    Ungroup { group: String },
}
impl Layout {
    pub fn fit(&mut self, listed: &[String]);          // 없는 것 빼기, 두 번 있는 것은 처음 것만, 새 서버는 끝에, 빈 폴더 없애기
    pub fn apply(&mut self, change: &LayoutChange) -> bool;  // 바뀐 것이 있는지. 없는 id면 false이고 그대로
    pub fn servers(&self) -> Vec<&str>;                // 보이는 순서대로 모두
}
impl LayoutStore {
    pub fn open(paths: &Paths) -> LayoutStore;         // 읽을 수 없으면 비어 있음, 기록에 남김
    pub fn get(&self, listed: &[String]) -> Layout;
    pub fn change(&self, listed: &[String], change: &LayoutChange) -> Result<Layout>;  // write_atomic, 실패하면 전 그대로
}
// Backend
fn layout(&self) -> Fut<Layout>;
fn change_layout(&self, change: LayoutChange) -> Fut<Result<Layout>>;
// AppModel
pub fn layout(&self) -> &Layout;                       // 늘 servers()에 맞춰져 있음
pub fn change_layout(&mut self, change: LayoutChange, cx: &mut Context<Self>);
```

- 폴더의 id는 `group-<uuid>`다. 폴더 안에 폴더는 들어가지 않는다: 폴더를 `Into`나 폴더 안 서버의 옆으로 옮기면 그 폴더의 앞이나 뒤에 놓는다. 새 폴더의 이름은 "새 폴더".
- 폴더 이름은 앞뒤 빈칸을 떼고 1자에서 64자, 줄바꿈 없음. 아니면 `Error::BadValue`.
- 모델은 `app/schedule.rs`처럼 먼저 보이고 차례로 저장한다. 실패하면 그 변경만 되돌리고 `fail("순서를 저장하지 못했습니다", ..)`로 알린다. `servers()`가 바뀌면 `fit`을 다시 한다.
- `AppModel::servers()`의 순서는 그대로 두고, 화면은 `layout()`의 순서를 쓴다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[test] fn a_new_server_comes_last_and_a_gone_one_goes()
#[test] fn a_server_named_twice_is_kept_once()               // 줄과 폴더, 폴더 둘
#[test] fn one_server_onto_another_makes_an_open_group()     // Move a → Into(b): [Group{"새 폴더", open, [b, a]}], b의 자리
#[test] fn a_group_with_no_server_left_goes()
#[test] fn a_group_never_lies_in_a_group()
#[test] fn a_move_beside_what_is_gone_changes_nothing()
#[test] fn ungroup_leaves_the_servers_where_the_group_was()
#[test] fn an_unreadable_file_gives_the_order_of_the_list()  // "{" → 목록 순서, 바꾸기 전에는 파일 그대로
#[test] fn the_list_of_servers_is_never_written()            // change 전후 servers.json 바이트가 같음
#[gpui::test] fn a_layout_that_cannot_be_saved_goes_back()
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core layout`, `cargo test -p mcsm-manager --test server_list`
- [ ] **Step 3: 만든다.** `DemoBackend`는 메모리에 두고, `DemoBackend::many()`는 서버 30개와 폴더 셋을 준다(`--demo many`).
- [ ] **Step 4: 통과하는지 본다**
- [ ] **Step 5: 커밋** — `feat: the order of the servers and their folders are kept`

---

### Task 2: 메뉴와 홈

**Files:**
- Create: `crates/manager/src/server_menu.rs`, `crates/manager/src/pages/home.rs`
- Modify: `crates/manager/src/{app,shell,lib,main}.rs`, `crates/manager/src/pages/mod.rs`, `crates/manager/src/pages/settings/remove.rs`, `crates/ui/src/{icons,tokens,overlay}.rs`, `DESIGN.md`
- Test: `crates/manager/tests/server_list.rs`

**Interfaces:**
- Consumes: Task 1의 `AppModel::layout`, `change_layout`; `AppModel::{start, stop, restart, open_place, select, status, removing}`; `Popup::menu()`
- Produces:

```rust
// server_menu.rs
pub fn server_menu(model: &Entity<AppModel>, id: &str, at: Anchor, rename: Rename, window: &mut Window, cx: &mut App);
pub fn group_menu(model: &Entity<AppModel>, group: &str, at: Anchor, window: &mut Window, cx: &mut App);
/// 어디에서 이름을 고칠지: 홈의 줄이나 아이콘 옆의 작은 칸.
pub enum Rename { InRow(Rc<dyn Fn(&mut Window, &mut App)>), Beside }
pub fn name_field(..) -> ..            // 두 곳이 함께 쓰는 입력: Enter와 초점 떠남은 저장, Esc는 그만
// app.rs
Page::Home                             // of_a_server() == false
```

- 메뉴의 항목, 순서, 아이콘은 시안과 같다. [새 폴더에 넣기]를 더하고 [서버 복사]는 넣지 않는다. 할 수 없는 항목은 흐리게 하고 까닭을 `reason`으로 준다: 삭제하는 중, 상태를 확인하는 중, 매니저 밖에서 켜져 있음, 읽을 수 없는 서버(탐색기로 열기와 삭제만 됨).
- 누르는 순간 `status`를 다시 본다. 메뉴를 연 뒤 상태가 달라져 맞지 않으면 아무것도 하지 않고 닫는다.
- 삭제 창: 제목 "'이름'을 삭제할까요?", 폴더 경로, [취소], [목록에서 빼기], [휴지통으로 보내기]. 그 뒤는 `remove.rs`의 지금 함수를 id로 부르게 하여 같이 쓴다. 저장하지 않은 설정이 있는 서버면 전처럼 그것부터 묻는다.
- 홈의 접속자와 메모리는 `Running`인 서버에만 `overview`를 구독하고, 홈을 떠나거나 창을 숨기면 놓는다. 켜진 시간은 1분마다 다시 그린다.
- 찾기는 `trim`, 소문자, 빈칸 없앤 것으로 이름과 `종류 이름 + 버전`에서 찾는다.
- 홈 아이콘은 서버 줄 맨 위에 둔다(줄의 나머지는 Task 3). 아이콘은 lucide의 `house`다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[gpui::test] fn home_lists_all_servers_in_the_order_of_the_layout()   // 폴더 이름이 제목
#[gpui::test] fn home_finds_by_name_kind_and_version()                 // "생존", "forge", "1.20", "생존1기", 없는 것
#[gpui::test] fn home_shows_only_those_that_run()
#[gpui::test] fn home_never_asks_for_the_overview_of_a_server_that_is_off()   // DemoBackend가 부른 id를 셈
#[gpui::test] fn a_row_starts_and_stops_its_own_server()               // 고른 서버가 아닌 것, EULA 물음도 그 서버의 것
#[gpui::test] fn a_name_is_changed_in_its_row()                        // Enter, 초점 떠남, Esc, 빈칸과 65자
#[gpui::test] fn a_server_that_goes_while_it_is_renamed_changes_no_other()
#[gpui::test] fn the_menu_looks_at_the_state_again_when_it_is_used()   // 메뉴를 연 뒤 꺼짐 → 끄기를 눌러도 켜지거나 꺼지지 않음
#[gpui::test] fn deleting_from_the_menu_asks_as_the_settings_do()
#[gpui::test] fn an_unreadable_server_has_a_row_with_the_reason()
#[gpui::test] fn home_works_with_the_keyboard()                        // Tab, 메뉴 키, Shift+F10, Esc
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-manager --test server_list`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 보고, `--demo many`의 홈, 찾은 결과, 메뉴, 이름 바꾸기, 삭제 창을 1100×720과 940×600에서 찍어 시안과 견준다**
- [ ] **Step 5: 커밋** — `feat(manager): a home page with all servers and a menu for each`

---

### Task 3: 서버 줄, 폴더, 끌기

**Files:**
- Create: `crates/manager/src/rail.rs`(지금 `shell.rs`의 `rail`을 옮긴다)
- Modify: `crates/manager/src/{shell,lib}.rs`, `crates/ui/src/{controls,tokens}.rs`(`group_tile`), `DESIGN.md`
- Test: `crates/manager/tests/server_list.rs`

**Interfaces:**
- Consumes: Task 1의 `LayoutChange`, `Spot`; Task 2의 `server_menu`, `group_menu`, `name_field`

- 끌기는 서버와 폴더의 id를 나른다. 놓을 자리는 마우스 아래 타일의 id와 높이로 정한다: 폴더 밖 타일의 28%에서 72%면 `Into`(끄는 것이 서버일 때만), 그보다 위면 `Before`, 아래면 `After`. 열린 폴더 안의 서버는 반으로 나눠 `Before`와 `After`.
- 놓일 자리: `Into`면 그 타일에 `bar` 색 표시, 아니면 타일 사이에 높이 3의 `bar` 막대.
- 6픽셀 전에는 끌기가 아니다. 위아래 끝에서 24픽셀 안이면 밀린다. Esc, 줄에서 90픽셀 넘게 벗어난 곳에 놓기, 창이 초점을 잃기는 그만두기다.
- 끌고 난 뒤의 놓기는 누르기로 세지 않는다.
- Alt+위, Alt+아래: 줄에서 한 칸. 열린 폴더와 만나면 그 안으로 들어가고, 폴더의 끝에서는 밖으로 나온다. 닫힌 폴더는 건너뛴다. 초점은 옮긴 타일에 남는다.
- 폴더의 이름(화면 낭독기): "지난 시즌 폴더, 서버 3개, 켜짐 1".

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[gpui::test] fn dragging_changes_the_order_and_never_opens_or_starts_a_server()
#[gpui::test] fn dropping_in_the_middle_makes_a_folder()
#[gpui::test] fn a_server_is_dragged_into_and_out_of_a_folder()
#[gpui::test] fn a_folder_is_dragged_as_a_whole()
#[gpui::test] fn a_drag_that_is_given_up_changes_nothing()             // Esc, 밖에 놓기
#[gpui::test] fn a_list_that_changes_during_a_drag_loses_no_server()   // 끄는 중 서버가 지워짐, 하나가 더해짐
#[gpui::test] fn a_closed_folder_shows_the_most_urgent_state()
#[gpui::test] fn the_mark_is_on_the_folder_that_hides_the_chosen_server()
#[gpui::test] fn home_and_the_buttons_below_never_scroll_away()        // 서버 30개, 940×600
#[gpui::test] fn the_order_is_changed_with_the_keyboard()
```

- [ ] **Step 2: 돌려서 실패를 본다**
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 보고, `--demo many`에서 닫힌 폴더, 열린 폴더, 끄는 중 두 가지(막대, 폴더 만들기), 폴더 이름 바꾸기를 찍어 시안과 견준다**
- [ ] **Step 5: 커밋** — `feat(manager): servers are put in order and into folders by dragging`

---

### Task 4: 새 서버의 포트

**Files:**
- Modify: `crates/core/src/install.rs`, `crates/core/src/store.rs`, `crates/core/src/run/preflight.rs`(포트를 읽는 함수를 함께 쓴다)
- Test: `crates/core/tests/install.rs`

**Interfaces:**
- Produces: `Store::free_port(&self) -> PortGuard`(`pub(crate)`. 설치가 끝나거나 실패할 때까지 그 번호를 다른 설치에 주지 않는다. `PortGuard::port() -> u16`)

- 25565부터 65535까지에서, 목록의 서버가 `server.properties`에 적은 `server-port`(없거나 읽을 수 없으면 25565)와 다른 설치가 잡은 번호를 뺀 가장 작은 수. 하나도 없으면 25565.
- 설정 목록을 만든 뒤 `publish` 전에 `config::save_changes`로 적는다. 25565면 쓰지 않는다. 적지 못하면 설치는 실패가 아니라 25565로 남고 기록에 남긴다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[tokio::test] async fn the_first_server_keeps_the_usual_port()
#[tokio::test] async fn a_new_server_gets_the_lowest_port_no_listed_one_has()   // 25565, 25567이 있음 → 25566
#[tokio::test] async fn two_installs_at_once_get_two_ports()
#[tokio::test] async fn the_rest_of_the_settings_stays_as_the_server_made_it()
#[tokio::test] async fn a_folder_that_is_added_keeps_its_port()
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test install port`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 본다**
- [ ] **Step 5: 커밋** — `feat(core): a new server gets a port no other one has`

---

### Task 5: 예약을 차례로 켜기

**Files:**
- Modify: `crates/core/src/schedule.rs`, `crates/core/src/schedule/{run,revive}.rs`
- Test: `crates/core/tests/schedule.rs`(지금 있는 시계와 `Hands`의 대역을 쓴다)

**Interfaces:**
- Consumes: `Hands::{start, stop}`, `RunSnapshot`
- Produces: `const START_TURN: Duration = Duration::from_secs(180);`

- `Power::Start`와 `Power::Restart`, 그리고 `revive`의 켜기는 `Hands`를 부르기 전에 앱 전체의 차례를 얻는다. 꺼 두기(`Power::Stop`)는 얻지 않는다. 이미 켜져 있어 할 일이 없는 켜기도 얻지 않는다.
- 차례는 그 서버가 `Running`이 되거나, 꺼지거나, `START_TURN`이 지나면 놓는다. 단계 자체는 전처럼 `Running`이 될 때 끝난다.
- 차례를 얻은 뒤 `is_wanted`와 서버의 상태를 다시 본다. 다시 시작은 그 뒤에 끈다.
- 기다리는 동안 그 서버의 차례(`Lane`)를 쥐고 있어도 메시지와 그 서버를 사용자가 직접 켜고 끄는 것은 막지 않는다.
- 차례를 기다린 시간은 늦은 것(5분)으로 세지 않는다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[tokio::test] async fn restarts_of_many_servers_go_one_after_the_other()   // 서버 5개, 06:00: 끄기, 켜기의 순서가 겹치지 않음
#[tokio::test] async fn a_server_stays_on_until_its_turn_comes()
#[tokio::test] async fn a_server_that_never_gets_ready_holds_the_others_up_for_three_minutes_only()
#[tokio::test] async fn a_failed_start_lets_the_next_one_go_at_once()
#[tokio::test] async fn a_schedule_stopped_while_it_waits_touches_nothing()  // 멈추기, 끄기, 지우기
#[tokio::test] async fn waiting_for_the_turn_is_not_late()                   // 6분 기다림 → 함
#[tokio::test] async fn servers_that_crashed_together_start_one_after_the_other()
#[tokio::test] async fn a_backup_and_a_stop_do_not_wait_for_a_start()
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test schedule`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 본다**
- [ ] **Step 5: 커밋** — `feat(core): schedules start one server at a time`

---

### Task 6: 모든 백업의 용량 제한

**Files:**
- Modify: `crates/core/src/store.rs`(`AppSettings`에 `#[serde(default)] pub backups_limit_gb: Option<u32>`), `crates/core/src/backup/{keep,service}.rs`, `crates/manager/src/{backend,demo,app}.rs`, `crates/manager/src/pages/app_settings.rs`
- Test: `crates/core/tests/backup_total.rs`, `crates/manager/tests/backup.rs`

**Interfaces:**
- Consumes: `keep::Weighed`, `Backups`의 서버마다의 차례와 `Home`
- Produces:

```rust
pub fn over_total(all: &[(String, Vec<Weighed>)], other_bytes: u64, limit: u64) -> Vec<(String, String)>;  // (서버, 백업), 오래된 것부터
impl Backups {
    pub async fn total_deletes(self: &Arc<Self>, limit_gb: u32) -> Result<usize>;
    pub async fn total_bytes(self: &Arc<Self>) -> u64;
}
// Backend
fn total_backup_deletes(&self, limit_gb: u32) -> Fut<Result<usize>>;
```

- 자동 백업이 성공하고 그 서버의 정리가 끝난 뒤에만 한다. `Error::BackupUnsettled`로 끝났거나 되살리기 직전 백업 뒤에는 하지 않는다.
- 서버마다 그 서버의 차례를 기다리지 않고 바로 얻을 수 있을 때만 지운다. 얻지 못한 서버, 폴더가 없는 서버, 읽을 수 없는 목록이 있는 서버는 세지도 지우지도 않는다.
- 지킨 것, 서버마다 가장 새 자동 백업, 수동 백업, `BeforeRestore`인 가장 새 것은 지우지 않는다.
- 카드 "백업": 스위치와 GB 칸(1에서 100000), 지금 쓰는 크기 "모두 86 GB". 켜거나 줄여서 지워질 것이 있으면 "자동 백업 12개가 지워집니다"로 묻고 [취소]와 [지우고 줄이기].

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
#[test] fn the_oldest_of_all_servers_go_first()
#[test] fn the_newest_of_each_server_the_kept_and_the_manual_stay()
#[tokio::test] async fn a_server_that_is_busy_or_away_is_neither_counted_nor_touched()
#[tokio::test] async fn nothing_goes_after_a_backup_that_failed()
#[tokio::test] async fn total_deletes_tells_what_then_goes()          // 말한 수와 지운 수가 같음
#[tokio::test] async fn without_a_limit_nothing_changes()
#[gpui::test] fn lowering_the_total_asks_how_many_go()
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test backup_total`
- [ ] **Step 3: 만든다**
- [ ] **Step 4: 통과하는지 보고 카드와 물음을 찍는다**
- [ ] **Step 5: 커밋** — `feat: one limit for the backups of all servers`

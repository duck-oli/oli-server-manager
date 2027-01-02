# 유저와 연결 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 명령어와 파일 없이 누가 들어오고 무엇을 할 수 있는지 정하고, 친구가 집 밖에서 접속하게 한다.

**Architecture:** `mcsm-core`에 `people`(명단, 유저 찾기, 켜진 서버의 명령어)과 `reach`(밖에 묻기, 포트, 방화벽, 저장)를 새로 둔다. 서버의 파일이 기준이다. 꺼진 서버는 파일을 고치고, 켜진 서버는 명령어를 보낸 뒤 파일이 바뀐 것으로 되었는지 안다. 화면은 core가 끝나고 3단계의 화면이 합쳐진 뒤에 만든다.

**Tech Stack:** Rust 2024, tokio, `serde_json`(기능 `raw_value`를 켠다), `md-5`, `uuid`, `windows-sys`(모두 이미 있음), `gpui-kit` 1.1.0. 새 의존성 없음

**Spec:** `docs/superpowers/specs/2026-12-28-users-connection-design.md`, 시안 `docs/design/users.html`과 `docs/design/connection.html`, `DESIGN.md`

## Global Constraints

- Windows 10과 11, 64비트. `mcsm-core`는 `gpui-kit`에 의존하지 않는다.
- 화면 코드에 색 값, 글자 크기, 모서리 값을 직접 쓰지 않고 `mcsm-ui`의 이름만 쓴다. 테두리, 구분선, 그림자 없음. 예외는 키보드 초점 표시다.
- 화면 문구는 한국어이고 `DESIGN.md`의 말투다. 시안과 설계에 없는 설명은 쓰지 않는다. 조사는 이미 있는 도우미로 붙인다.
- `Error`에 항목을 더하면 같은 커밋에서 `messages.rs`의 `explain`, `kind_of`와 `crates/manager/tests/shell.rs`의 `every_error()`에도 더한다.
- 그리는 스레드에서 디스크나 네트워크를 기다리지 않는다. 늦게 온 답은 물은 것이 바뀌었으면 버린다.
- 로그에는 서버 id, 일의 종류, 오류의 종류만 적는다. 유저 이름, 계정 번호, IP, 바깥 주소, 도메인, 폴더 경로는 적지 않는다.
- 밖에 묻는 곳은 `https://api.minecraftservices.com`(추가할 이름만), `https://api.ipify.org`, `https://api.mcstatus.io`(주소와 포트만) 셋이다. 앱의 `Http`로 묻고, 서버 이름이나 유저 이름은 보내지 않는다(Mojang에 묻는 이름은 예외).
- 이름은 영문자, 숫자, `_`로 1~16자이고 그 앞에 `.` 하나를 받는다. 이유는 한 줄이고 200자까지다. IP는 `std::net::IpAddr`로 읽히는 것만 받는다. 줄바꿈과 제어 문자가 든 것은 어디서도 받지 않는다.
- 명단 파일에서 고치는 사람의 항목만 바뀐다. 다른 항목은 글자 하나까지 그대로다.
- 서버를 앱이 스스로 강제 종료하지 않고, 저절로 켜지 않는다.
- 테스트는 임시 폴더와 `127.0.0.1`(`wiremock`)만 쓴다. 진짜 서비스에 묻거나 진짜 서버를 켜는 테스트는 `#[ignore]`다. 시험용 진짜 서버의 EULA에는 사용자가 동의했다(2026-12-28).

## Review Focus

1. 정품 인증을 켰다 껐다 한 서버: `usercache.json`과 명단에 다른 방식의 번호가 남아 있음 → 지금 방식과 맞지 않는 번호로 OP를 주지 않는다. (Task 2)
2. 명단이 반만 있거나, 앱이 모르는 항목이나 중복이 있거나, 손으로 고쳐 들여쓰기가 다름 → 읽을 수 없으면 고치지 않고 알리고, 읽을 수 있으면 나머지는 그대로다. (Task 1)
3. OP 단계 2인 사람을 빼고 [되돌리기] → 단계 4가 아니라 2로 돌아온다. (Task 1)
4. 명령어를 보냈는데 플러그인이 막거나 서버가 멈춰 있음 → 5초 뒤 안 되었다고 하고, 화면은 파일에 있는 대로다. (Task 3)
5. 밖의 사이트가 답하지 않거나 이상한 답을 함 → "확인하지 못했습니다"이고, 접속되지 않는다고 하지 않는다. (Task 6)

## 파일 구조

```
crates/core/src/people.rs            Account, Person, People, 이름과 이유 확인
crates/core/src/people/lists.rs      명단 파일 넷과 화이트리스트 스위치 읽기, 고치기, 되돌리기
crates/core/src/people/who.rs        계정 번호 찾기, 접속한 적이 있는 사람
crates/core/src/people/live.rs       켜진 서버에 명령어를 보내고 파일로 확인하기
crates/core/src/reach.rs             연결의 저장, 화면이 볼 상태
crates/core/src/reach/{outside,ports,firewall}.rs
crates/manager/src/app/{people,reach}.rs      화면과 core 사이
crates/manager/src/pages/{people,connection}.rs 와 그 폴더
crates/core/tests/{people,people_live,reach}.rs, crates/manager/tests/{people,connection}.rs
```

`files::reach`라는 함수가 이미 있으므로 모듈 `reach`를 `use`로 끌어오지 않고 `crate::reach::`로 적는다.

| Task | 앞서 필요한 것 | 만드는 모델 | 검토 |
|---|---|---|---|
| 1 명단 파일 | 2.5단계 | Sonnet high | Sol high |
| 2 유저 찾기 | 1 | Sonnet high | Neon high |
| 3 켜진 서버 | 1 | Sonnet high | Sol high |
| 4 유저 화면 | 2, 3, 3단계의 화면 | Sonnet high | Neon high |
| 5 유저 창과 화이트리스트 스위치 | 4 | Sonnet high | Neon high |
| 6 밖에 묻기와 저장 | 2.5단계 | Sonnet high | Sol high |
| 7 열 포트 | 2.5단계 | Sonnet low | Neon high |
| 8 방화벽 | 7 | Opus medium | Astra high |
| 9 연결 화면 | 5, 6, 7, 8 | Sonnet high | Neon high |
| 10 켤 때 주소 확인 | 6, 9 | Sonnet high | Sol high |
| 11 진짜 서버로 확인, README | 모두 | Sonnet high | Opus medium |

1, 2, 3, 6, 7은 새 파일이라 3단계와 함께 만들 수 있다. 검토하는 모델은 한도에 따라 정책의 다음 것으로 바꾼다.

---

### Task 1: 명단 파일

**Files:**
- Create: `crates/core/src/people.rs`, `crates/core/src/people/lists.rs`
- Modify: `crates/core/src/lib.rs`(`pub mod people;`), `Cargo.toml`(`serde_json`의 `raw_value`), `crates/core/src/config/mod.rs`(`rewrite`, `read_own`을 `pub(crate)`로), `error.rs`, `messages.rs`, `tests/shell.rs`
- Test: `crates/core/tests/people.rs`, 작은 것은 `lists.rs` 안

**Interfaces:**
- Consumes: `config::rewrite`(읽은 뒤 바뀌면 다시 하고, 링크를 거절하고, `.bak`을 남긴다), `config::save_changes`, `Supervisor::change_files(id, seen, work)`
- Produces:

```rust
// people.rs
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Account { pub name: String, pub uuid: Uuid }
pub fn is_player_name(name: &str) -> bool;
pub fn reason_of(text: &str) -> Result<Option<String>>;     // 앞뒤 빈칸을 떼고, 비면 None. 200자를 넘거나 제어 문자가 있으면 BadValue

// people/lists.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum List { Ops, Whitelist, Banned, BannedIps }          // file(): "ops.json", "whitelist.json", "banned-players.json", "banned-ips.json"
pub struct Op { pub who: Account, pub level: u8 }
pub struct Ban { pub who: Account, pub reason: Option<String>, pub created: Option<String> }
pub struct IpBan { pub ip: String, pub reason: Option<String>, pub created: Option<String> }
pub struct Lists {
    pub ops: Vec<Op>, pub whitelist: Vec<Account>, pub banned: Vec<Ban>, pub banned_ips: Vec<IpBan>,
    pub whitelist_on: bool, pub online_mode: bool,
    pub unread: Vec<List>,                                    // 읽을 수 없는 것. 그 목록은 비어 있다
}
pub fn read(server_dir: &Path) -> Result<Lists>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    Op(Account), Deop(Account), Allow(Account), Disallow(Account), WhitelistOn(bool),
    Ban { who: Account, reason: Option<String> }, Pardon(Account),
    BanIp { ip: IpAddr, reason: Option<String> }, PardonIp(String),
}
pub struct Undo { /* 고친 파일, 있던 항목의 글자나 더한 항목 */ }
pub fn holds(server_dir: &Path, edit: &Edit) -> Result<bool>; // 파일이 이미 그런지. Task 3이 쓴다
pub fn edit(server_dir: &Path, edit: &Edit, now: SystemTime) -> Result<Option<Undo>>;   // 이미 그러면 None이고 쓰지 않는다
pub fn undo(server_dir: &Path, undo: &Undo) -> Result<()>;

// 꺼진 서버만. 켜져 있으면 Error::AlreadyRunning
impl Supervisor { pub fn edit_lists(&self, id: &str, edit: &Edit) -> Result<Option<Undo>>; pub fn undo_lists(&self, id: &str, undo: &Undo) -> Result<()>; }
```

**정한 것**
- **항목:** 파일은 `Vec<&RawValue>`로 읽어 각 항목의 자리를 안다. 빼기는 그 글자와 쉼표 하나만 자르고, 더하기는 닫는 괄호 앞에 넣는다. 들여쓰기와 줄 끝은 앞 항목을 따르고, 처음이면 Vanilla의 모양(두 칸, `\n`)이다. 다시 쓴 파일은 JSON으로 읽어 본 다음에만 놓는다.
- **같은 사람:** 번호가 같으면 같다. 항목에 번호가 없거나 읽을 수 없으면 이름으로(대소문자 무시) 본다. IP는 `IpAddr`로 읽어서 견주고, 읽히지 않으면 글자로 본다. 빼기는 같은 사람의 항목을 모두 뺀다.
- **더하는 항목:** `ops.json` `{uuid, name, level, bypassesPlayerLimit: false}`, `whitelist.json` `{uuid, name}`, 밴 `{uuid, name, created, source, expires, reason}`, IP 밴은 `ip`와 같은 네 값. `level`은 `op-permission-level`이 1~4로 읽히면 그 값, 아니면 4. `created`는 `yyyy-MM-dd HH:mm:ss +0000`(UTC), `source`는 `oli server manager`, `expires`는 `forever`, 이유가 없으면 `Banned by an operator.`
- **읽기:** 이유가 `Banned by an operator.`이면 `None`이다. 기간이 지난 밴도 파일에 있으면 있는 것이다.
- **읽을 수 없는 파일:** `read`는 `unread`에 적고 나머지를 준다. `edit`은 `Error::ListUnreadable { file }`이고 아무것도 쓰지 않는다. 없는 파일과 빈 파일은 빈 목록이다. 5MB를 넘으면 읽을 수 없는 것이다.
- **옛 명단:** `ops.json`은 없고 `ops.txt`가 있는 것처럼(`white-list.txt`, `banned-players.txt`, `banned-ips.txt`) 옛 파일만 있으면 `unread`에 넣고 고치지 않는다. 서버가 켜질 때 스스로 바꾼다.
- **되돌리기:** 뺀 것은 있던 글자 그대로 다시 넣고, 더한 것은 뺀다. 그 사이 같은 사람이 다시 들어 있으면 그대로 둔다. 스위치는 전 값으로 돌린다.
- `white-list`는 `save_changes`로 그 값만 바꾼다. 값은 대소문자 없이 `true`만 켜짐이다. `online-mode`는 `false`만 꺼짐이다.

- [ ] **Step 1: 실패하는 테스트를 쓴다** (`crates/core/tests/people.rs`)

```rust
fn the_lists_of_a_real_server_are_read()                       // 네 파일의 진짜 모양
fn an_entry_is_added_and_the_rest_stays_to_the_byte()          // 모르는 키, 탭 들여쓰기, CRLF, 한 줄로 쓴 배열, 중복된 다른 사람
fn taking_out_and_undoing_gives_the_same_bytes_for_the_entry() // level 2, bypassesPlayerLimit true가 그대로 돌아온다
fn a_person_is_taken_out_as_often_as_they_are_there()
fn a_list_that_cannot_be_read_is_told_and_not_written()        // 반만 있는 JSON, 배열이 아닌 것, 5MB 넘음: 바이트가 그대로
fn old_lists_are_left_to_the_server()
fn an_edit_that_holds_already_writes_nothing()                 // 고친 때도 그대로
fn a_list_changed_meanwhile_is_read_again()
fn a_list_behind_a_link_is_not_written()
fn the_level_of_a_new_op_is_that_of_the_settings()             // 2, 없음, "abc", 0
fn the_whitelist_is_switched_and_nothing_else_of_the_settings()
fn names_reasons_and_addresses_with_line_breaks_are_refused()  // "a\nop b", "\u{7}", 17자, "..a", "", "1.2.3.4\n"
fn a_running_server_is_not_edited_by_its_files()               // tests의 가짜 서버로
```

- [ ] **Step 2: 돌려서 실패를 본다** — `cargo test -p mcsm-core --test people`
- [ ] **Step 3: 만들고 통과시킨다**
- [ ] **Step 4: 전체 확인과 커밋** — fmt, clippy, `cargo test --workspace`; `feat(core): the lists of operators, the whitelist and bans`

### Task 2: 유저 찾기

**Files:**
- Create: `crates/core/src/people/who.rs`
- Modify: `crates/core/src/people.rs`
- Test: `crates/core/tests/people.rs`

**Interfaces:**
- Consumes: Task 1의 `Account`, `Lists`, `is_player_name`; `Http::small`; `config::read`(YAML), `config::world`
- Produces:

```rust
pub fn offline_uuid(name: &str) -> Uuid;                      // Java의 nameUUIDFromBytes("OfflinePlayer:" + name)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found { Account(Account), NoSuchPlayer, StartFirst }  // StartFirst: 서버를 켜고 다시
pub struct Names { /* http, base */ }
impl Names {
    pub fn new(http: Arc<Http>) -> Names;                      // https://api.minecraftservices.com
    pub fn with_base(self, base: String) -> Names;             // 테스트
    pub async fn find(&self, server_dir: &Path, name: &str) -> Result<Found>;
}

pub struct Person { pub name: String, pub uuid: Option<Uuid>, pub online: bool, pub last: Option<SystemTime>,
                    pub op: Option<u8>, pub allowed: bool, pub ban: Option<Ban> }
pub struct People { pub persons: Vec<Person>, pub banned_ips: Vec<IpBan>, pub whitelist_on: bool, pub online_mode: bool, pub unread: Vec<List> }
pub fn people(server_dir: &Path, online: &[String]) -> Result<People>;
```

**정한 것**
- **번호의 방식:** 정품 인증이 켜져 있으면 버전 4만, 꺼져 있고 프록시가 없으면 버전 3만 명단과 `usercache.json`에서 믿는다. `.`으로 시작하는 이름과 프록시 뒤의 서버는 어느 것이든 믿는다. 이름은 대소문자 없이 견주고, 적힌 대로의 이름을 준다. `usercache.json`에 같은 이름이 둘이면 `expiresOn`이 늦은 것이다.
- **순서:** `usercache.json` → 명단 → 정품 인증이면 Mojang, 아니고 프록시가 없으면 `offline_uuid`, 나머지는 `StartFirst`.
- **프록시:** `config/paper-global.yml`의 `proxies.velocity.enabled`, `paper.yml`의 `settings.velocity-support.enabled`, `spigot.yml`의 `settings.bungeecord` 중 하나가 `true`. 읽을 수 없는 파일이 있으면 프록시가 있는 것으로 본다.
- **Mojang:** `GET {base}/minecraft/profile/lookup/name/{name}`, 답은 4KB까지. 404는 `NoSuchPlayer`다. 연결되지 않음, 다른 오류 번호, 형식이 틀린 답(32자 번호가 아님, 이름이 물은 것과 다름)은 모두 `StartFirst`다.
- **접속한 때:** `<월드>/players/data/<번호>.dat`와 `<월드>/playerdata/<번호>.dat` 중 늦게 고친 것. 폴더를 한 번 훑는다. 이름을 모르는 파일은 넣지 않는다.
- **people:** 접속한 사람, `usercache.json`, 세 명단을 번호로(없으면 이름으로) 합친다. 접속 중이 먼저, 다음은 마지막 접속이 가까운 순, 접속한 적이 없으면 이름 순으로 맨 뒤. 명단에도 없고 접속 중도 아닌 사람은 최근 200명까지만 준다. `usercache.json`을 읽을 수 없으면 없는 것과 같다.

- [ ] **Step 1: 실패하는 테스트를 쓴다**

```rust
fn an_offline_number_is_what_the_server_makes()   // Notch: b50ad385-829d-3141-a216-7e7d7539ba7f
fn a_name_is_found_on_the_disk_first()            // wiremock은 0번 불린다
fn a_number_of_the_other_mode_is_not_taken()      // 정품인데 버전 3 → Mojang에 묻는다. 비정품인데 버전 4 → 셈으로
fn mojang_is_asked_for_nothing_but_the_name()     // 받은 요청의 주소, 본문 없음
fn a_name_nobody_has_is_told()                    // 404
fn without_an_answer_the_server_has_to_run()      // 500, 429, 연결 안 됨, 너무 긴 답, 다른 이름, 번호가 아닌 id
fn behind_a_proxy_only_the_disk_is_asked()        // 세 파일 각각, 그리고 깨진 yml
fn a_bedrock_name_is_only_found_on_the_disk()     // ".Steve"
fn a_bad_name_is_refused_before_any_question()
fn everyone_is_listed_once_in_order()             // 접속 중, 최근, 명단에만 있는 사람
fn the_last_time_is_that_of_the_newer_player_file() // 옛 자리와 26.1의 자리
fn those_on_a_list_are_never_cut_off()            // 250명 + 오래된 OP 하나
fn a_broken_cache_does_not_hide_the_lists()
```

- [ ] **Step 2: 돌려서 실패를 본다**
- [ ] **Step 3: 만들고 통과시킨다**
- [ ] **Step 4: 전체 확인과 커밋** — `feat(core): find players by name and who was there`

### Task 3: 켜진 서버

**Files:**
- Create: `crates/core/src/people/live.rs`
- Test: `crates/core/tests/people_live.rs`(가짜 서버)

**Interfaces:**
- Consumes: `lists::{Edit, Undo, holds, read}`, `Supervisor::{state, send_to, console, overview}`
- Produces:

```rust
pub enum Told { Done(Option<Undo>), NotTaken { said: Vec<String> } }  // said: 보낸 뒤 콘솔에 나온 줄, 다섯 줄까지
impl Supervisor {
    pub async fn tell_lists(self: &Arc<Self>, id: &str, edit: &Edit) -> Result<Told>;
    pub async fn kick(self: &Arc<Self>, id: &str, name: &str, reason: Option<&str>) -> Result<Told>;
    pub async fn ban_with_ip(self: &Arc<Self>, id: &str, who: &Account, reason: Option<&str>) -> Result<Told>;
}
pub(crate) fn command_of(kind: ServerKind, edit: &Edit) -> String;
```

**정한 것**
- `Online`일 때만 보낸다. 켜는 중이나 끄는 중은 `Error::NotRunning`으로 거절하고 화면이 이유를 적는다. 한 서버의 일은 차례로 한다. 물은 때의 실행에만 보낸다(`send_to`).
- Paper, Purpur, Spigot, Arclight는 `minecraft:`를 앞에 붙인다.
- 0.1초마다 `holds`를 보고 5초까지 기다린다. 이미 그러면 보내지 않고 `Done(None)`이다. 되돌리기는 반대 명령어이고, 뺀 OP의 단계가 4가 아니었거나 명령어로 되살릴 수 없으면 `Undo`에 그것이 남아 화면이 [되돌리기]를 보이지 않게 한다.
- `kick`은 `overview`의 접속자에서 사라진 것으로 안다. `ban_with_ip`은 `ban`과 `ban-ip <이름>`을 보내고, 사람과 새 IP 항목이 모두 생긴 것으로 안다. 하나만 되면 `NotTaken`이고 된 것은 그대로다.
- 기다리는 중에 서버가 꺼지면 파일을 한 번 더 보고 답한다.

- [ ] **Step 1: 실패하는 테스트를 쓴다** — 종류마다 보내는 글자(표로), 파일이 바뀌면 `Done`, 5초 동안 바뀌지 않으면 콘솔의 답과 함께 `NotTaken`(시간은 테스트가 줄인다), 이미 그런 것은 보내지 않음, 물은 뒤 다시 켜진 서버에는 보내지 않음, 줄바꿈이 든 이유는 보내기 전에 거절, 두 일이 섞이지 않음, 기다리는 중 꺼짐
- [ ] **Step 2: 실패를 보고 만들어 통과시킨다**
- [ ] **Step 3: 전체 확인과 커밋** — `feat(core): change the lists of a running server by its commands`

### Task 4: 유저 화면

**Files:** Create `crates/manager/src/{app/people.rs,pages/people.rs}`, `crates/manager/tests/people.rs`; Modify `backend.rs`, `shell.rs`(메뉴 "유저", 아이콘 `users`, 성능 아래), `demo.rs`, 현황의 접속자 줄

**Interfaces:** `Backend`에 `people(id)`, `edit_people(id, Edit)`, `undo_people(id, Undo)`, `kick(id, name, reason)`, `ban_with_ip(..)`, `find_player(id, name)`. `CoreBackend`는 켜져 있으면 Task 3, 꺼져 있으면 Task 1로 보낸다.

- 시안의 탭, 수, 줄, ⋯ 메뉴, 되돌리기 알림을 그대로 만든다. 현황의 접속자 줄도 같은 메뉴를 연다.
- 화면을 연 동안 5초마다, 그리고 접속자가 바뀔 때와 일을 마친 뒤에 다시 읽는다. 읽을 수 없는 명단은 그 탭에 "`ops.json`을 읽을 수 없습니다"를 적고 [추가]를 막는다.
- 켜는 중이나 끄는 중이면 버튼을 막고 이유를 툴팁에 적는다. 20명이 넘으면 찾기 칸이 나온다.
- [ ] 테스트(탭마다 나오는 사람, 메뉴가 하는 일과 되돌리기, `NotTaken`의 글자, 다른 서버로 옮긴 뒤 온 답은 버림, 막힌 버튼), 데모, 1100x720과 800x560의 그림, 커밋

### Task 5: 유저 창과 화이트리스트 스위치

**Files:** Create `crates/manager/src/pages/people/{add,ban}.rs`; Modify `pages/people.rs`; Test `crates/manager/tests/people.rs`

- 시안의 유저 추가, 밴, 밴 추가, OP 묻기. 이름이나 IP가 틀리면 칸 아래에 이유를 적고 [추가]를 막는다. "IP도 밴"은 접속 중일 때만 나온다.
- `NoSuchPlayer`는 "그런 이름의 계정이 없습니다", `StartFirst`는 "서버를 켜고 다시 하세요". 찾는 동안 창은 그대로이고 [취소]할 수 있다.
- 스위치를 켤 때 접속 중인 사람이 목록에 없으면 [함께 넣고 켜기], [그냥 켜기], [취소]. 함께 넣기는 모두 들어간 것을 본 다음에 켠다. 하나라도 안 되면 켜지 않고 이름을 알린다. 설정 화면이 열려 있으면 값이 함께 바뀐다.
- [ ] 테스트(위의 갈래마다 하나), 그림, 커밋

### Task 6: 밖에 묻기와 저장

**Files:** Create `crates/core/src/reach.rs`, `crates/core/src/reach/outside.rs`; Modify `lib.rs`(`CoreCtx`에 `reach`), 서버를 지우는 곳; Test `crates/core/tests/reach.rs`

**Interfaces — Produces:**

```rust
pub struct Outside { /* http, 두 base */ }
pub enum Answer { Open, Closed, Unknown }
pub struct Checked { pub at: SystemTime, pub java: Answer, pub bedrock: Option<Answer>, pub again_in: Option<Duration> }
impl Outside {
    pub async fn address(&self) -> Result<Ipv4Addr>;                                    // 공인 IPv4가 아니면 BadAnswer
    pub async fn check(&self, host: &str, port: u16, bedrock: Option<u16>) -> Checked;  // 실패는 Unknown
    pub async fn points_to(&self, domain: &str) -> Option<Vec<Ipv4Addr>>;
}
pub struct Kept { pub domain: Option<String>, pub extra: Vec<OwnPort>, pub closed: Vec<PortKey>, pub last: Option<Checked>,
                  pub outside: Option<Ipv4Addr>, pub inside: Option<Ipv4Addr>, pub fails: u8 }
pub struct Reach { /* state\connection\<id>.json */ }
impl Reach { pub fn get(&self, id: &str) -> Kept; pub fn change(&self, id: &str, f: impl FnOnce(&mut Kept)) -> Result<Kept>; pub fn forget(&self, id: &str) -> Result<()>; }
```

- 주소와 답의 처리는 설계의 "친구에게 줄 주소"와 "안전"을 그대로 한다. `retrieved_at`이 누른 때보다 앞이면 그 때를 `at`으로, 남은 시간을 `again_in`으로 준다. PC의 시계가 틀릴 수 있으므로 `X-Cache-Hit`도 본다.
- `online: false`만 `Closed`다. 5xx, 429, 끊김, 모르는 모양은 `Unknown`이다. 도메인은 글자, 숫자, `-`, `.`만 받고 253자까지, 포트를 붙여 적으면 나눈다.
- 읽을 수 없는 저장 파일은 옆으로 옮기고 새로 시작한다. 서버를 지우면 `forget`, 복사는 옮기지 않는다.
- [ ] 테스트(답의 갈래마다, 보낸 요청에 주소와 포트만 있음, 사설이나 IPv6이나 글자가 붙은 주소, 저장 파일의 고장, 지우기와 복사), 전체 확인, 커밋

### Task 7: 열 포트

**Files:** Create `crates/core/src/reach/ports.rs`; Test 그 파일 안과 `tests/reach.rs`

**Interfaces — Produces:**

```rust
pub enum Proto { Tcp, Udp }
pub enum What { Server, VoiceChat, PlasmoVoice, Geyser, BlueMap, Dynmap, Own }
pub struct Port { pub what: What, pub name: String, pub number: u16, pub proto: Proto, pub open: bool }
pub fn ports(server_dir: &Path, kept: &Kept) -> Vec<Port>;      // 서버 포트가 맨 앞
pub fn taken(port: &Port, others: &[(String, Vec<Port>)]) -> Option<String>;   // 켜져 있는 다른 서버의 이름
pub fn gateway() -> Option<Ipv4Addr>;                            // 지금 쓰는 연결의 기본 게이트웨이
```

- 자리와 기본값은 큰 설계의 "추가 포트" 표와 이 설계의 웹 지도 표다. 설정 파일이 없으면 그 줄이 없다. 읽을 수 없거나 1~65535가 아니면 기본값이다. Simple Voice Chat의 `-1`과 Plasmo Voice의 `0`은 서버 포트다. BlueMap의 `.conf`는 `port:` 줄 하나만 읽는다.
- 웹 지도는 처음에 `open: false`, 나머지는 `true`. `Kept`에 적힌 것이 이긴다.
- [ ] 테스트(파일마다 진짜 모양 하나, 위의 특별한 값, 같은 번호의 TCP와 UDP는 겹치지 않음), 전체 확인, 커밋

### Task 8: 방화벽

**Files:** Create `crates/core/src/reach/firewall.rs`; Modify `crates/manager/src/{main,command_line}.rs`; Test 그 파일 안, 진짜 규칙은 `#[ignore]`

**Interfaces — Produces:** `pub enum Wall { Open, Blocked { by_rule: bool }, Unknown }`, `pub fn look(java: &Path, ports: &[Port]) -> Wall`(관리자 권한 없이 읽기), `pub fn allow(java: &Path, ports: &[Port]) -> Result<()>`(Windows의 관리자 확인을 띄우고 끝날 때까지 기다림)

- `INetFwPolicy2`로 지금 켜진 네트워크 종류의 규칙을 읽는다. 들어오는 쪽을 막는 규칙이 허용보다 앞선다.
- 넣는 규칙은 프로그램이 이 서버의 `java.exe`이고 포트와 TCP/UDP가 맞는 것 하나씩이다. 이름은 `oli server manager: <TCP|UDP> <번호>`이고, 서버 이름은 쓰지 않는다. 같은 것이 있으면 더하지 않는다. 치우는 것은 바로 그 `java.exe`를 막는 규칙뿐이고, 화면이 먼저 묻는다.
- 관리자로 도는 것은 앱의 짧은 명령 하나다. 받는 것은 `java.exe`의 절대 경로와 `tcp:25565` 모양의 목록뿐이고, 하나라도 형식이 틀리면 아무것도 하지 않는다. 셸을 거치지 않는다. 앱의 창, 설정, 기록 파일을 열지 않는다. 사용자가 거절하면 `Error::Cancelled`다.
- [ ] 테스트(인자의 확인, 규칙 목록에서 `Wall`을 정하는 셈), 전체 확인, 커밋. 진짜 규칙을 넣는 시험은 사용자에게 먼저 묻는다.

### Task 9: 연결 화면

**Files:** Create `crates/manager/src/{app/reach.rs,pages/connection.rs,pages/connection/*.rs}`, `crates/manager/tests/connection.rs`; Modify `backend.rs`, `shell.rs`(메뉴 "연결", 아이콘 `globe`, 맨 아래), `address.rs`(위의 [주소 복사]), `demo.rs`

- 시안 `connection.html`과 설계의 "4-2"를 그대로 만든다: 처음 한 번 묻기, 결과 셋, 다시 묻기까지 남은 시간, 도메인, 누구나 접속할 수 있다는 줄, 안 될 때 셋, 포트 표와 추가, 여는 방법, 두 번 넘게 안 될 때의 안내.
- 확인이 끝나기 전에 서버를 끄거나 다른 서버로 옮기면 답을 버린다.
- [ ] 테스트(결과 셋의 글자, 처음 묻기에서 [취소]면 요청 없음, 꺼진 서버, 포트 추가와 빼기, 위의 [주소 복사]가 주는 것), 데모, 그림, 커밋

### Task 10: 켤 때 주소 확인

**Files:** Modify `crates/manager/src/{backend,notices}.rs`, 매니저 설정 화면, `app/reach.rs`; Test `crates/manager/tests/connection.rs`

- 설계의 "주소가 바뀌었을 때"를 그대로 한다. 서버가 켜진 뒤 따로 묻고 켜기는 기다리지 않는다. 예약으로 켜진 것도 같다. 여러 서버가 한꺼번에 켜지면 한 번만 묻는다. 답을 못 받으면 아무 말도 하지 않는다.
- [ ] 테스트(확인한 적이 없는 서버는 묻지 않음, 스위치를 끄면 묻지 않음, `mcstatus`는 부르지 않음, 바뀜, 도메인이 맞음과 틀림, 안쪽 주소가 바뀜), 커밋

### Task 11: 진짜 서버로 확인, README

- 설계의 "확인할 것"을 차례로 한다(EULA는 동의됨, `127.0.0.1`에서 한 번에 하나). 결과는 `docs/verification/stage-4.md`. 공유기와 진짜 방화벽 규칙, 실제 게임 접속은 사용자에게 먼저 묻는다.
- README의 기능과 "인터넷으로 묻는 것"에 세 곳을 더한다.
- [ ] `live` 테스트(`#[ignore]`), 기록, README, 커밋

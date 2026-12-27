# 1단계: 서버 구동기 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 9종 마인크래프트 서버를 받아 켜고, 콘솔과 성능을 보고, 모든 설정 파일을 고칠 수 있는 Windows용 대시보드 앱을 만든다.

**Architecture:** 화면을 모르는 `mcsm-core`(설치, Java, 실행, 설정 파일)가 tokio 런타임을 소유하고 채널로 상태를 내보낸다. `mcsm-ui`는 `DESIGN.md`를 옮긴 색, 글꼴, 부품이고, `mcsm-manager`는 둘을 이어 화면을 그린다. 서버 종류는 `Provider` 하나씩으로 나눠 서로 영향을 주지 않는다.

**Tech Stack:** Rust(edition 2024), `gpui-kit` 1.1.0, tokio, reqwest(rustls), serde, sysinfo, zip, toml_edit, YAML 파서(원문 위치를 주는 것), trash, tray-icon

**Spec:** `docs/superpowers/specs/2026-12-26-mc-server-manager-design.md` (1단계 상세), `DESIGN.md`, 시안 `docs/design/manager.html`

## Global Constraints

- Windows 10과 11, 64비트.
- UI 의존성은 `gpui-kit = "=1.1.0"` 하나. `gpui`나 `gpui-component`를 직접 적지 않는다.
- 크레이트 이름은 `mcsm-core`, `mcsm-ui`, `mcsm-manager`(폴더 `crates/core`, `crates/ui`, `crates/manager`). `core`라는 이름은 Rust 기본 크레이트와 겹쳐 쓰지 않는다.
- `mcsm-core`는 `gpui-kit`에 의존하지 않는다.
- 앱 이름은 `mcsm_core::APP_NAME = "oli server manager"`, 폴더 이름은 `mcsm_core::APP_ID = "mc-server-manager"` 한곳에만 둔다.
- 화면 코드에 색 값, 글자 크기, 모서리 값을 직접 쓰지 않는다. `mcsm-ui`의 이름만 쓴다.
- 테두리, 구분선, 그림자 없음. 예외는 키보드 초점 표시 하나다.
- 화면 문구는 한국어이고 `DESIGN.md`의 말투를 따른다. 오류에는 무슨 일이 생겼고 무엇을 하면 되는지 적는다.
- 외부 요청의 User-Agent는 `mc-server-manager/<버전>`만 쓴다. 사용자 이름, 이메일을 넣지 않는다.
- EULA는 사용자가 동의 창에서 [동의하고 만들기]를 직접 누른 경우에만 `eula=true`를 쓴다.
- 서버를 저절로 강제 종료하지 않는다.
- 다운로드 재시도는 세 번. 해시가 다르면 파일을 버리고 다시 시도하지 않는다.

## 계획을 쓰면서 정한 것

설계 문서가 열어둔 부분을 실제 자료로 확인하고 정했다.

- **Java는 Mojang에서 파일 하나씩 받는다.** Java 25 기준 411개, 106 MB다. 파일마다 SHA-1이 있다. Adoptium은 zip 하나이고 Java 16은 JRE가 없어 JDK를 받는다.
- **실행 전 설정 목록은 `--initSettings`로 만든다.** 실제 서버로 시험한 결과가 설계 문서에 있다. 서버가 못 만들면 같은 버전의 Vanilla 서버로, 그것도 안 되면 기본 항목으로 시작한다.
- **설치 명령은 실제로 돌려 확인했다.** Fabric, Quilt, Forge, NeoForge의 26.4.1용이 Task 4의 명령으로 설치된다.
- **서버 네트워크는 Java에 붙이는 작은 도구로 잰다.** 관리자 권한이 필요 없고 시험에서 오차가 없었다. 도구는 Java로 짜서 jar로 만들어 저장소에 넣으므로, 앱을 빌드할 때는 Java가 필요 없다.
- **제공처는 Mojang과 Adoptium 둘로 시작한다.** `JavaVendor`에 항목을 더하면 늘릴 수 있다.
- **Forge는 1.7.10부터** 보여준다. 그 전 버전은 서버 설치 방식이 달라 뺀다.
- **Forge와 NeoForge의 실행 방법**은 설치 후 생기는 `run.bat`의 `@libraries/.../win_args.txt`에서 읽는다. `run.bat`이 없으면 `forge-*.jar`를 찾는다.
- **메모리가 부족할 때만** "그래도 켜기"를 둔다. Windows가 알려주는 여유 메모리가 실제보다 적게 보일 때가 있기 때문이다.
- **곡선 색**: GPUI 그라데이션은 색을 두 개까지만 받는다. 그래서 색이 섞이는 구간만 잘게 나눠 칠한다.
- **옛 Vanilla 서버의 Log4j 취약점을 막는다.** 1.7~1.18 서버는 채팅 한 줄로 PC를 빼앗길 수 있는 문제가 있다. Mojang이 안내한 대로 1.7~1.11.2와 1.12~1.16.5는 Mojang의 설정 파일을, 1.17~1.18은 실행 옵션을 자동으로 붙인다. Paper, Forge 같은 다른 종류는 최신 빌드에서 고쳐져 있어 기본 빌드를 그대로 쓴다.
- **구동기는 하나만 켜진다.** 두 번 켜면 먼저 켠 창이 앞으로 나온다. 같은 서버를 둘이 관리하면 월드가 손상될 수 있다.

## Review Focus

1. 서버 이름이 `CON`, `우리 서버?`, `끝.`이거나 이미 있는 이름 → 설치가 실패하지 않고 안전한 폴더 이름으로 바뀐다. (Task 1, 7)
2. "서버도 함께 끄기"인데 서버가 60초 안에 안 꺼짐 → 창을 다시 보여주고 묻는다. 저절로 강제 종료하거나 조용히 멈춰 있지 않는다. (Task 16)
3. 채팅으로 `Done (1s)! For help`나 `홍길동 joined the game`을 치는 사람 → 상태나 접속자가 바뀌지 않는다. (Task 9)
4. 설정 화면을 연 채로 서버가 설정 파일을 다시 씀 → 사용자가 바꾼 항목만 합쳐지고 서버가 쓴 값은 남는다. 주석과 순서도 그대로다. (Task 11, 12)
5. 파일 화면에서 서버 폴더 밖을 가리키는 링크나 `..`이 든 경로를 지우거나 고침 → 밖의 파일은 절대 바뀌지 않는다. (Task 13)

## 파일 구조

```
Cargo.toml, rust-toolchain.toml, .gitignore, README.md
crates/core/src/
  lib.rs            APP_ID, APP_NAME, 모듈 공개
  error.rs          Error
  paths.rs          Paths, 폴더 이름 만들기
  model.rs          ServerKind, ServerConfig, LaunchSpec, JavaChoice
  store.rs          server.json, 서버 목록, 앱 설정
  http.rs           Fetch, Http(요청, 다운로드)
  catalog.rs        버전과 빌드 목록 미리 받기
  jobs.rs           받는 일 모음(다운로드 아이콘)
  provider/{mod,vanilla,paper,purpur,arclight,fabric,quilt,forge,neoforge,spigot}.rs
  java/{mod,mojang,adoptium}.rs
  install.rs        설치 순서, 취소, 정리
  import.rs         있는 서버 폴더 알아보기와 추가
  job.rs            설치용 자식 프로세스 묶음(Windows Job)
  run/{mod,args,log,preflight,process}.rs
  ping.rs           서버 상태 응답
  metrics.rs        CPU, 메모리, 폴더 크기, 한 시간 기록
  net_agent.rs      서버 네트워크 양 받기
  files.rs          서버 폴더 보기와 고치기
  config/{mod,properties,schema,yaml,toml,init}.rs   설정 파일 읽기와 쓰기, 실행 전 목록
crates/core/assets/   catalog.json(기본 목록), net-agent.jar
crates/core/agent/    net-agent.jar의 Java 소스와 만드는 스크립트
crates/core/examples/  fake_tool.rs, fake_server.rs (테스트에서 java.exe 자리에 넣는 가짜 프로그램), make_catalog.rs
crates/core/tests/     fixtures/, 기능별 테스트, live.rs(#[ignore])
crates/ui/src/
  lib.rs, tokens.rs, theme.rs, fonts.rs, icons.rs
  title_bar.rs, controls.rs, bar.rs, ring.rs, curve.rs(계산), usage_curve.rs(그리기)
crates/ui/assets/fonts/   Pretendard, D2Coding과 각 라이선스
crates/manager/src/
  main.rs, app.rs, shell.rs, tray.rs, single.rs, messages.rs, demo.rs
  downloads.rs
  pages/{overview,performance,files,settings,add_server,app_settings}.rs
```

## 순서와 담당

시작할 때 `feature/stage-1` 브랜치를 만들고 `DESIGN.md`, `docs/`를 먼저 커밋한다. `master`에는 직접 커밋하지 않는다.

| 묶음 | Task | 앞서 필요한 것 | 배정표 기준 모델 |
|---|---|---|---|
| 기초 | 1, 2 | 없음 | Sonnet high |
| 서버 종류와 Java | 3, 4, 5, 6 | 2 | Sonnet high |
| 설치와 실행 | 7, 8, 9, 10 | 3~6 | Opus medium |
| 설정과 파일 | 11, 12, 13 | 1, 7 | Sonnet high |
| 있는 폴더 추가 | 23 | 7, 8, 12 | Sonnet high |
| 화면 부품 | 14, 15 | 1 | Opus medium |
| 화면 | 16, 17, 18, 19, 20, 21 | 5~15 | Sonnet high |
| 실제 확인 | 22 | 전부 | Opus medium |

Task 8과 9는 `server.properties`를 읽으므로 Task 11 다음에 한다. Task 13은 Task 12의 `Format`과 `ParseError`를 쓰므로 12 다음에 한다. Task 11과 14~15는 2~7과 나란히 진행할 수 있다. Task 23은 나중에 더해서 번호가 끝이지만 Task 13 다음, 16 전에 한다.

---

### Task 1: 작업 공간, 저장 위치, 서버 정보

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `.gitignore`, `crates/core/Cargo.toml`, `crates/core/src/{lib,error,paths,model,store}.rs`

**Interfaces:**
- Produces:

```rust
pub enum ServerKind { Vanilla, Fabric, Forge, NeoForge, Quilt, Paper, Spigot, Purpur, Arclight } // serde: lowercase
pub enum ArclightLoader { Forge, NeoForge, Fabric }
pub enum JavaVendor { Mojang, Adoptium }                                     // default: Mojang
pub enum JavaChoice { Auto, Vendor(JavaVendor), Custom { path: PathBuf } }   // Auto: Adoptium for Java 8, otherwise AppSettings::java_vendor
pub enum LaunchSpec { Jar { file: String }, ArgFiles { files: Vec<String> } }   // paths relative to the server dir
pub struct ServerConfig { pub schema: u32, pub id: String, pub name: String, pub kind: ServerKind,
  pub loader: Option<ArclightLoader>, pub game: String, pub build: String, pub java: JavaChoice, pub java_major: u32,
  pub memory_mb: u32, pub jvm_args: String, pub launch: LaunchSpec, pub color: u8 }
pub struct Server { pub dir: PathBuf, pub config: ServerConfig }

impl Paths { pub fn detect() -> Result<Paths>; pub fn with_roots(home: &Path, local: &Path) -> Paths; }
// fields: servers, java, cache, tmp, logs, state (all PathBuf)
pub fn dir_name(display: &str, taken: &dyn Fn(&str) -> bool) -> String;

impl Store { pub fn open(paths: &Paths) -> Result<Store>;
  pub fn servers(&self) -> Vec<Listed>;                 // enum Listed { Ok(Server), Broken { dir: PathBuf, reason: String } }
  pub fn add(&self, dir: &Path, config: &ServerConfig) -> Result<()>;
  pub fn update(&self, config: &ServerConfig) -> Result<()>;
  pub fn forget(&self, id: &str) -> Result<()>;         // list only
  pub fn trash(&self, id: &str) -> Result<()>;          // list + recycle bin
  pub fn settings(&self) -> AppSettings; pub fn save_settings(&self, s: &AppSettings) -> Result<()>; }
pub enum CloseBehavior { Background, StopServers }                           // default: Background
pub struct AppSettings { pub servers_dir: PathBuf, pub java_vendor: JavaVendor, pub close: CloseBehavior, pub nav_folded: bool, pub tray_notice_shown: bool }
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()>;   // temp file in the same folder, then rename
```

- [ ] **Step 1: 개발 도구 설치 (사용자 승인 필요)**

관리자 확인 창이 뜨고 수 GB를 받는다. 먼저 사용자에게 알린다.

```powershell
winget install --id Rustlang.Rustup -e
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

Run: `cargo --version; rustc --print host-tuple`
Expected: 버전과 `x86_64-pc-windows-msvc`. 설치된 정확한 버전을 `rust-toolchain.toml`에 고정한다.

- [ ] **Step 2: 실패하는 테스트 작성** (`paths.rs`, `model.rs`, `store.rs` 안의 `mod tests`)

```rust
#[test] fn dir_name_is_safe_on_windows() {
    let free = |_: &str| false;
    assert_eq!(dir_name("참나무 마을", &free), "참나무 마을");
    assert_eq!(dir_name("우리 서버?", &free), "우리 서버_");
    assert_eq!(dir_name("a/b:c", &free), "a_b_c");
    assert_eq!(dir_name("CON", &free), "CON_");
    assert_eq!(dir_name("끝. ", &free), "끝");
    assert_eq!(dir_name("???", &free), "___");
    assert_eq!(dir_name("  ", &free), "server");
}
#[test] fn dir_name_avoids_taken_names_ignoring_case() {
    let taken = |n: &str| ["survival", "survival (2)"].contains(&n.to_lowercase().as_str());
    assert_eq!(dir_name("Survival", &taken), "Survival (3)");
}
#[test] fn default_paths() {
    let p = Paths::with_roots(Path::new("C:/Users/u"), Path::new("C:/Users/u/AppData/Local"));
    assert_eq!(p.servers, Path::new("C:/Users/u/MinecraftServers"));
    assert_eq!(p.java, Path::new("C:/Users/u/AppData/Local/mc-server-manager/java"));
}
#[test] fn config_round_trips() { /* serialize a NeoForge config with ArgFiles, parse back, assert_eq; assert json contains "\"kind\":\"neoforge\"" */ }
#[test] fn broken_server_json_is_listed_not_dropped() { /* write "{" to server.json, assert matches!(store.servers()[0], Listed::Broken { .. }) */ }
#[test] fn old_settings_file_gets_defaults() { /* settings.json containing only servers_dir -> java_vendor Mojang, close Background */ }
#[test] fn servers_may_live_in_different_folders() { /* add D1/a and D2/b, reopen the store, assert both are listed with their own dir */ }
#[test] fn forget_keeps_files() { /* add, forget, assert dir still exists and servers() is empty */ }
```

- [ ] **Step 3: 실패 확인** — Run: `cargo test -p mcsm-core` / Expected: 컴파일 오류(함수 없음)
- [ ] **Step 4: 구현**

`server.json`은 서버 폴더에, 서버 폴더 목록은 `<state>/servers.json`에 둔다. `trash`는 `trash` 크레이트를 쓴다. `Error`는 `thiserror`로 만들고 뜻이 다른 실패마다 항목을 나눈다. 문구는 넣지 않는다(문구는 Task 16의 `messages.rs`).

- [ ] **Step 5: 통과 확인** — Run: `cargo test -p mcsm-core` / Expected: PASS
- [ ] **Step 6: Commit** — `git commit -m "feat(core): workspace, paths and server store"`

---

### Task 2: 내려받기

**Files:**
- Create: `crates/core/src/http.rs`; Test: `crates/core/tests/http.rs` (로컬 `wiremock` 서버)

**Interfaces:**
- Consumes: `Paths`, `Error`
- Produces:

```rust
#[async_trait] pub trait Fetch: Send + Sync {
  async fn get(&self, url: &str) -> Result<Vec<u8>>;
  async fn post_json(&self, url: &str, body: &serde_json::Value) -> Result<Vec<u8>>; }
pub enum Hash { Md5(String), Sha1(String), Sha256(String) }
pub struct Artifact { pub url: String, pub file_name: String, pub hash: Option<Hash>, pub size: Option<u64> }
impl Http { pub fn new(paths: &Paths) -> Result<Http>;                     // implements Fetch
  pub async fn download(&self, a: &Artifact, dest: &Path, on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
                        cancel: &CancellationToken) -> Result<()>; }
// new Error variants: Offline, HttpStatus(u16), HashMismatch { file }, DiskFull { need: Option<u64> }, Cancelled
```

- [ ] **Step 1: 실패하는 테스트 작성**

테스트 이름과 확인할 내용:

- `offline_and_status_are_different_errors`: 연결할 수 없으면 `Offline`, 404면 `HttpStatus(404)`.
- `user_agent_has_no_personal_data`: 헤더가 정확히 `mc-server-manager/<버전>`.
- `download_retries_three_times`: 500을 두 번 주고 세 번째에 성공 → `Ok`, 요청 3번. 계속 500이면 `HttpStatus(500)`, 요청 4번(처음 1번 + 재시도 3번).
- `hash_mismatch_removes_file_and_does_not_retry`: `Err(HashMismatch)`, `dest`와 `.part` 없음, 요청 1번.
- `truncated_body_is_not_accepted`: `Content-Length`보다 짧은 본문, 해시 없음 → 오류이고 `dest` 없음.
- `cancel_removes_partial_file`: 느린 응답 중 취소 → `Cancelled`, `.part` 없음.
- `disk_full_is_reported`: `write_error_to_error(io::ErrorKind::StorageFull)` → `DiskFull`.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-core --test http` / Expected: FAIL
- [ ] **Step 3: 구현** — `<dest>.part`에 쓰면서 해시를 계산하고, 맞으면 이름을 바꾼다. 재시도 간격은 1, 2, 4초(테스트에서는 주입한 간격 0). 404 같은 4xx는 다시 시도하지 않는다.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: Commit** — `git commit -m "feat(core): verified downloads"`

---

### Task 3: 서버 종류 틀, Vanilla, Paper, Purpur, Arclight

받은 파일을 바로 실행하는 네 종류다.

**Files:**
- Create: `crates/core/src/provider/{mod,vanilla,paper,purpur,arclight}.rs`, `crates/core/tests/fixtures/*.json`, `crates/core/tests/providers.rs`

**Interfaces:**
- Consumes: `Fetch`, `Artifact`, `Hash`
- Produces:

```rust
pub struct GameVersion { pub id: String, pub stable: bool }
pub enum Channel { Stable, Test }                          // Test is shown as "시험판"
pub struct Build { pub id: String, pub channel: Channel, pub recommended: bool }
pub enum LaunchDetect { Jar(String), ForgeLike }
pub enum Method { RunJar, Installer { args: Vec<String>, launch: LaunchDetect }, BuildTools { rev: String, sha256: Option<String> } }
pub struct InstallPlan { pub java_major: u32, pub artifact: Artifact, pub method: Method }
#[async_trait] pub trait Provider: Send + Sync {
  async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>>;                 // newest first
  async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>>;             // newest first, never empty on Ok
  async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan>; }
pub fn provider(kind: ServerKind, loader: Option<ArclightLoader>) -> Box<dyn Provider>;
pub fn default_build(builds: &[Build]) -> &Build;          // recommended, else newest Stable, else newest
pub async fn mojang_java(f: &dyn Fetch, game: &str) -> Result<u32>;   // 8 when javaVersion is absent
```

- [ ] **Step 1: 실제 응답을 줄여 저장**

아래 주소의 응답에서 테스트에 필요한 항목만 남겨 `fixtures/`에 둔다. `FixtureFetch`(주소 → 파일)를 `tests/providers.rs`에 만든다.

| 종류 | 주소 |
|---|---|
| Vanilla | `https://piston-meta.mojang.com/mc/game/version_manifest_v2.json`, 버전별 `url` |
| Paper | `https://fill.papermc.io/v3/projects/paper`, `/versions/{v}`, `/versions/{v}/builds` |
| Purpur | `https://api.purpurmc.org/v2/purpur`, `/{v}`, `/{v}/{build}` |
| Arclight | `https://api.github.com/repos/IzzelAliz/Arclight/releases?per_page=100` |

- [ ] **Step 2: 실패하는 테스트 작성** — 2026-12-26 응답의 실제 값이다.

```rust
// vanilla
assert_eq!(p.java_major, 25);  // 26.4.1
assert_eq!(p.artifact.hash, Some(Hash::Sha1("20079a472e74225dc17f924ae69eb7710b372f58".into())));
assert_eq!(p.artifact.size, Some(64187408));
assert_eq!(mojang_java(&f, "1.12.2").await?, 8); assert_eq!(mojang_java(&f, "1.17.1").await?, 16);
assert!(!versions.iter().find(|v| v.id == "26.4.1-rc-4").unwrap().stable);
// paper: build 90 of 26.4.1 is BETA; java comes from java.version.minimum
assert_eq!((b.id.as_str(), b.channel), ("90", Channel::Test));
assert_eq!(p.artifact.file_name, "paper-26.4.1-90.jar");
assert_eq!(p.artifact.hash, Some(Hash::Sha256("4fe63c65668d856c61fb827bdeaaad4388b3ef42a5ee7be0b49bf7aebe0dc52d".into())));
// purpur: only successful builds
assert_eq!(p.artifact.url, "https://api.purpurmc.org/v2/purpur/26.4.1/2669/download");
assert_eq!(p.artifact.hash, Some(Hash::Md5("f2dff1e34763fa1170247b1c24629340".into())));
// arclight, loader = Forge
assert_eq!(versions[0].id, "26.1.2");
assert_eq!(builds("26.1.2")[0].id, "1.1.0-SNAPSHOT-9e3febe"); // Channel::Test because of SNAPSHOT
assert_eq!(builds("1.20.1")[0].id, "1.0.6");                   // Channel::Stable
```

추가 테스트: `paper_lists_versions_newest_first`(26.4.1이 26.3보다 앞, `-rc`와 `-pre`는 `stable == false`), `arclight_loader_without_that_version`(Fabric 로더에 `1.20.1`이 없음), `default_build_prefers_stable`.

- [ ] **Step 3: 실패 확인** — Run: `cargo test -p mcsm-core --test providers` / Expected: FAIL
- [ ] **Step 4: 구현** — Arclight 파일 이름은 `^arclight-(forge|neoforge|fabric)-([\d.]+)-(.+)\.jar$`로 읽고, 해시는 자산의 `digest`(`sha256:` 뒤)를 쓴다. Purpur와 Arclight의 Java는 `mojang_java`를 쓴다.
- [ ] **Step 5: 통과 확인** — Expected: PASS
- [ ] **Step 6: Commit** — `git commit -m "feat(core): vanilla, paper, purpur and arclight providers"`

---

### Task 4: Fabric, Quilt, Forge, NeoForge, Spigot

설치 프로그램이나 빌드를 거치는 다섯 종류다.

**Files:**
- Create: `crates/core/src/provider/{fabric,quilt,forge,neoforge,spigot}.rs`; Modify: `provider/mod.rs`, `tests/providers.rs`, `tests/fixtures/`

**Interfaces:**
- Consumes: Task 3의 모든 타입
- Produces: `provider()`가 9종 모두 지원, `pub fn neoforge_game(version: &str) -> Option<String>`

- [ ] **Step 1: 실제 응답 저장**

| 종류 | 게임 버전 | 빌드(로더) | 설치 파일과 해시 |
|---|---|---|---|
| Fabric | `meta.fabricmc.net/v2/versions/game` | `/v2/versions/loader` | `/v2/versions/installer`의 `url`, 해시는 `url` + `.sha256` |
| Quilt | `meta.quiltmc.org/v3/versions/game` | `/v3/versions/loader` | `/v3/versions/installer`의 `url`, `hashes.sha1` |
| Forge | `files.minecraftforge.net/net/minecraftforge/forge/maven-metadata.json`의 키 | 같은 파일의 값, 권장은 `promotions_slim.json` | `maven.minecraftforge.net/net/minecraftforge/forge/{v}/forge-{v}-installer.jar` + `.sha256` |
| NeoForge | 버전 문자열에서 계산 | `maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge` | `maven.neoforged.net/releases/net/neoforged/neoforge/{v}/neoforge-{v}-installer.jar` + `.sha256` |
| Spigot | `hub.spigotmc.org/versions/`의 `*.json` 중 게임 버전 이름 | 버전당 하나(`name`) | `hub.spigotmc.org/jenkins/job/BuildTools/lastSuccessfulBuild/artifact/target/BuildTools.jar` |

- [ ] **Step 2: 실패하는 테스트 작성**

```rust
#[test] fn neoforge_versions_map_to_game_versions() {
    for (v, g) in [("21.1.268","1.21.1"),("21.0.167","1.21"),("20.4.253","1.20.4"),("21.11.48","1.21.11"),
                   ("26.4.1.5-beta","26.4.1"),("26.2.0.95","26.2"),("26.4.0.34-beta","26.4")] {
        assert_eq!(neoforge_game(v).as_deref(), Some(g), "{v}");
    }
    assert_eq!(neoforge_game("0.25w14craftmine.5-beta"), None);
}
// fabric 26.4.1, loader 0.20.1, installer 2.0.1
assert_eq!(p.method, Method::Installer { launch: LaunchDetect::Jar("fabric-server-launch.jar".into()),
  args: ["server","-dir",".","-mcversion","26.4.1","-loader","0.20.1","-downloadMinecraft"].map(String::from).to_vec() });
// quilt
args == ["install","server","26.4.1","0.31.0","--install-dir=.","--download-server"], Jar("quilt-server-launch.jar")
// forge: "26.4.1-68.0.2" -> game "26.4.1", build "68.0.2"; 26.1.2 recommended is "64.1.8"
args == ["--installServer"], LaunchDetect::ForgeLike
// spigot: javaVersions are class file versions; take the lowest and subtract 44
assert_eq!(spigot("26.4.1").java_major, 25);   // [69, 71]
assert_eq!(spigot("1.12.2").java_major, 8);    // [52, 54]
assert_eq!(spigot("26.4.1").method, Method::BuildTools { rev: "26.4.1".into(),
  sha256: Some("31af910fd8e490ce3dc9f1d488708751cc9e2ba50f06b008fe171ffaba03d871".into()) });
```

추가 테스트: `quilt_beta_loader_is_test_channel`(`0.31.0-beta.9` → `Channel::Test`), `neoforge_beta_is_test_channel`, `forge_starts_at_1_7_10`(`1.7.2`는 없고 `1.7.10`은 있음, `1.7.10-10.13.4.1614-1.7.10`의 빌드는 `10.13.4.1614`이고 주소에는 원래 문자열을 씀), `spigot_ignores_build_number_files`(`4680.json`은 게임 버전이 아님).

- [ ] **Step 3: 실패 확인** — Run: `cargo test -p mcsm-core --test providers` / Expected: FAIL
- [ ] **Step 4: 구현** — Spigot을 뺀 네 종류의 Java는 `mojang_java`. NeoForge는 첫 숫자가 26 이상이면 앞 세 칸이 게임 버전이고 세 번째가 0이면 뺀다. 그보다 작으면 `1.` + 앞 두 칸이고 두 번째가 0이면 뺀다. `+`가 든 버전은 목록에서 뺀다.
- [ ] **Step 5: 통과 확인** — Expected: PASS
- [ ] **Step 6: Commit** — `git commit -m "feat(core): mod loader and spigot providers"`

---

### Task 5: 버전과 빌드 목록 미리 받기

**Files:** Create: `crates/core/src/catalog.rs`, `crates/core/examples/make_catalog.rs`, `crates/core/assets/catalog.json`; Modify: `provider/mod.rs`와 종류별 파일; Test: `crates/core/tests/catalog.rs`

**Interfaces:**
- Consumes: `Provider`, `Fetch`, `Paths`
- Produces:

```rust
// Provider gains: every build of every version in as few requests as possible. None = ask per version
async fn all_builds(&self, f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>>;
pub struct Cached<T> { pub items: Vec<T>, pub fetched_at: SystemTime }
impl Catalog { pub fn open(paths: &Paths, fetch: Arc<dyn Fetch>) -> Arc<Catalog>;      // disk copy, else the bundled one; no network
  pub fn versions(&self, kind: ServerKind, loader: Option<ArclightLoader>) -> Cached<GameVersion>;
  pub fn builds(&self, kind: ServerKind, loader: Option<ArclightLoader>, game: &str) -> Option<Cached<Build>>;  // None: never seen
  pub async fn refresh_builds(&self, kind: ServerKind, loader: Option<ArclightLoader>, game: &str) -> Result<()>;
  pub async fn refresh_all(&self);                 // one kind failing does not stop the others
  pub fn changed(&self) -> watch::Receiver<u64>; } // bumps after every update
```

- [ ] **Step 1: 실패하는 테스트 작성**

- `first_launch_offline_has_every_kind`: 빈 폴더와 항상 `Offline`인 `Fetch` → 9종 모두 버전이 있고, 각 종류의 최신 버전에 빌드가 있다.
- `reading_never_waits`: 응답이 끝나지 않는 `Fetch`로 `refresh_all`을 돌리는 중에도 `versions`와 `builds`가 바로 돌아온다.
- `refresh_updates_and_notifies`: 새 목록 → `items`가 바뀌고 `changed`가 늘며, 다시 열어도 새 목록이다.
- `one_failure_does_not_stop_others`: Purpur만 500 → 나머지는 새 목록, Purpur는 예전 목록과 예전 시각.
- `damaged_disk_copy_falls_back`: 저장 파일이 깨져 있으면 기본 목록을 쓴다.
- `paper_uses_one_request`: `all_builds`가 `https://fill.papermc.io/graphql`에 한 번만 요청하고 26.4.1의 90번을 `Channel::Test`로 읽는다.
- `purpur_is_limited`: 동시 요청이 4개를 넘지 않는다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-core --test catalog` / Expected: FAIL
- [ ] **Step 3: 구현**

Paper의 요청 본문은 `{project(key:"paper"){versions(last:100){nodes{key java{version{minimum}} builds(last:20){nodes{number channel}}}}}}`다(한 번에 약 42 KB, `last`는 100까지). Purpur만 버전마다 요청하고, 나머지는 Task 3~4에서 쓰는 목록 파일 하나로 모든 빌드를 만든다. 앱을 켤 때 한 번, 이후 1시간마다 `refresh_all`을 부른다. 종류마다 파일 하나로 `<cache>/catalog/`에 저장한다. `make_catalog`는 실제 주소에서 받아 `assets/catalog.json`을 만들고, 이 파일은 `include_bytes!`로 넣는다. 배포할 때마다 새로 만든다.

- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: Commit** — `git commit -m "feat(core): instant version and build lists"`

---

### Task 6: Java 준비

**Files:** Create: `crates/core/src/java/{mod,mojang,adoptium}.rs`; Test: `crates/core/tests/java.rs`

**Interfaces:**
- Consumes: `Http`, `Fetch`, `Paths`, `JavaVendor`
- Produces:

```rust
pub enum JavaNeed { Run, Build }                                   // Build requires a JDK: always Adoptium
pub struct JavaHome { pub exe: PathBuf, pub vendor: JavaVendor, pub major: u32 }
impl JavaStore { pub fn new(paths: &Paths) -> JavaStore;
  pub fn find(&self, vendor: JavaVendor, major: u32, need: JavaNeed) -> Option<JavaHome>;
  pub async fn ensure(&self, http: &Http, vendor: JavaVendor, major: u32, need: JavaNeed, on: &(dyn Fn(u64, Option<u64>) + Send + Sync),
                      cancel: &CancellationToken) -> Result<JavaHome>; }   // JavaHome.vendor differs when the chosen vendor has no such version
pub fn resolve(choice: &JavaChoice, default: JavaVendor, major: u32) -> Option<JavaVendor>;   // None for Custom; Auto + major 8 = Adoptium
pub async fn probe(java_exe: &Path) -> Result<u32>;                 // runs `-version`, for JavaChoice::Custom
pub fn parse_major(version_output: &str) -> Option<u32>;
pub fn mojang_component(all_json: &[u8], major: u32) -> Result<Option<String>>;
```

- [ ] **Step 1: 실제 응답 저장** — Mojang 목록 `https://piston-meta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json`의 `windows-x64`와 그 안의 `manifest.url` 하나(파일 3개만 남김), Adoptium `https://api.adoptium.net/v3/assets/latest/{major}/hotspot?os=windows&architecture=x64&image_type={jre|jdk}`의 25와 16.

- [ ] **Step 2: 실패하는 테스트 작성**

```rust
#[test] fn mojang_components_by_major() {
    // versions seen: 8u51-cacert462b08, 16.0.1.9.1, 17.0.21.1-1, 21.0.13.1-1, 25.0.5.1-1
    for (major, name) in [(8,"jre-legacy"),(16,"java-runtime-alpha"),(21,"java-runtime-delta"),(25,"java-runtime-epsilon")] {
        assert_eq!(mojang_component(ALL, major)?.as_deref(), Some(name));
    }
    assert!(mojang_component(ALL, 17)?.is_some());        // beta and gamma are the same build
    assert_eq!(mojang_component(ALL, 11)?, None);         // "minecraft-java-exe" is not a runtime
}
```

- `java_8_defaults_to_adoptium`: `resolve(Auto, Mojang, 8)`은 `Adoptium`, `resolve(Auto, Mojang, 16)`과 17, 21, 25는 `Mojang`, `resolve(Vendor(Mojang), Mojang, 8)`은 `Mojang`, `resolve(Auto, Adoptium, 25)`는 `Adoptium`.
- `mojang_files_are_verified`: 파일 하나의 SHA-1이 다르면 `HashMismatch`이고 Java 폴더가 남지 않는다.
- `mojang_paths_cannot_escape`: 목록에 `../evil.exe`가 있으면 오류이고 아무 파일도 쓰지 않는다.
- `mojang_progress_uses_total_bytes`: 첫 알림부터 전체 크기가 있고, 받은 양은 줄지 않는다.
- `missing_major_uses_other_vendor`: Mojang에 11이 없음 → Adoptium에서 받고 `vendor == Adoptium`.
- `build_need_is_always_adoptium_jdk`: `ensure(Mojang, 25, Build)` → Adoptium `jdk`.
- `adoptium_falls_back_to_jdk`: 16의 `jre` 응답이 빈 배열 → `jdk`를 받는다.
- `adoptium_asset_is_zip`: `.msi`가 아니라 zip과 그 `checksum`을 고른다.
- `jdk_satisfies_run`: Adoptium 21 JDK만 있으면 `find(Adoptium, 21, Run)`은 찾고, JRE만 있으면 `find(Adoptium, 21, Build)`는 `None`.
- `unzip_strips_top_folder_and_rejects_escape`: `jdk-25/bin/java.exe`는 `bin/java.exe`로 풀리고, `../evil.exe`가 든 zip은 오류다.
- `same_java_is_downloaded_once`: 같은 Java를 동시에 두 번 요청 → 내려받기 한 번.
- `parse_major`: `java version "1.8.0_513"` → 8, `openjdk version "25.0.5" 2026-10-20` → 25, `hello` → `None`.

- [ ] **Step 3: 실패 확인** — Run: `cargo test -p mcsm-core --test java` / Expected: FAIL
- [ ] **Step 4: 구현** — 폴더는 `<java>/<vendor>-<major>-<jre|jdk>`이고 `.tmp`에 다 만든 뒤 `java.exe`를 확인하고 이름을 바꾼다. Mojang 파일은 압축하지 않은 `raw`를 8개씩 동시에 받는다. PC의 `JAVA_HOME`과 `PATH`는 읽지도 바꾸지도 않는다.
- [ ] **Step 5: 통과 확인** — Expected: PASS
- [ ] **Step 6: Commit** — `git commit -m "feat(core): managed java from mojang and adoptium"`

---

### Task 7: 서버 설치

**Files:**
- Create: `crates/core/src/{install,job,jobs}.rs`, `crates/core/examples/fake_tool.rs`; Modify: `crates/core/src/lib.rs`; Test: `crates/core/tests/install.rs`

**Interfaces:**
- Consumes: Task 1~6
- Produces:

```rust
pub struct InstallRequest { pub name: String, pub kind: ServerKind, pub loader: Option<ArclightLoader>, pub game: String,
  pub build: Option<String>, pub memory_mb: u32, pub java: JavaChoice,
  pub parent_dir: Option<PathBuf>, pub eula_accepted: bool }       // parent_dir: None = AppSettings::servers_dir
pub enum Step { Java, Download, Setup, Settings, Finish }          // Settings is filled in by Task 12
pub enum Progress { Step(Step), Bytes { done: u64, total: Option<u64> }, Log(String), Warning(InstallWarning) }
pub enum InstallWarning { SpigotHashDiffers, JavaFromOtherVendor(JavaVendor) }
#[derive(Clone)] pub struct CoreCtx { pub paths: Paths, pub http: Arc<Http>, pub store: Arc<Store>, pub java: Arc<JavaStore>,
  pub catalog: Arc<Catalog>, pub jobs: Arc<Jobs> }  // lib.rs
pub async fn install(ctx: &CoreCtx, req: InstallRequest, tx: mpsc::UnboundedSender<Progress>, cancel: CancellationToken) -> Result<Server>;
pub async fn install_with(ctx: &CoreCtx, p: &dyn Provider, req: InstallRequest, tx: mpsc::UnboundedSender<Progress>, cancel: CancellationToken) -> Result<Server>;  // install() calls this
pub enum Log4jFix { ConfigFile { artifact: Artifact }, Flag }
pub fn log4j_fix(kind: ServerKind, game: &str) -> Option<Log4jFix>;
pub fn clean_leftovers(paths: &Paths);                              // called once at startup
pub fn detect_launch(dir: &Path, how: &LaunchDetect) -> Result<LaunchSpec>;
pub fn build_dir(local: &Path, program_data: &Path, rev: &str) -> PathBuf;
impl JobChild { pub fn spawn(cmd: Command) -> Result<JobChild>; }   // kills the whole process tree on drop
// jobs.rs: everything that downloads goes through here
pub enum JobState { Active, Done, Failed(Arc<Error>), Cancelled }
pub struct JobView { pub id: u64, pub title: String, pub step: Step, pub done: u64, pub total: Option<u64>, pub state: JobState, pub server_id: Option<String> }
impl Jobs { pub fn start_install(self: &Arc<Self>, ctx: CoreCtx, req: InstallRequest) -> u64;
  pub fn watch(&self) -> watch::Receiver<Vec<JobView>>; pub fn cancel(&self, id: u64); pub fn retry(&self, id: u64) -> Option<u64>;
  pub fn clear_finished(&self); pub fn active(&self) -> usize; }
pub enum Ring { Idle, Fraction(f32), Unknown }
pub fn overall(jobs: &[JobView]) -> Ring;
```

- [ ] **Step 1: 실패하는 테스트 작성**

테스트는 가짜 `Provider`와 로컬 서버를 쓰고, 빌드한 `fake_tool`을 `java/mojang-25-jre/bin/java.exe` 자리에 복사해 설치 프로그램 대신 돌린다. `fake_tool`은 받은 인자에 따라 파일을 만들거나, 기다리거나, 자식 프로세스를 띄우거나, 1로 끝난다.

```rust
#[test] fn log4j_fix_by_version() {
    // the object id in each URL is also the file's SHA-1
    let sha = |g| match log4j_fix(ServerKind::Vanilla, g) { Some(Log4jFix::ConfigFile { artifact }) => artifact.hash, _ => None };
    assert_eq!(sha("1.7.10"), Some(Hash::Sha1("4bb89a97a66f350bc9f73b3ca8509632682aea2e".into())));  // launcher.mojang.com/v1/objects/<sha1>/log4j2_17-111.xml
    assert_eq!(sha("1.12.2"), Some(Hash::Sha1("02937d122c86ce73319ef9975b58896fc1b491d1".into())));  // .../log4j2_112-116.xml
    assert!(matches!(log4j_fix(ServerKind::Vanilla, "1.17.1"), Some(Log4jFix::Flag)));
    assert!(matches!(log4j_fix(ServerKind::Vanilla, "1.18"), Some(Log4jFix::Flag)));
    for g in ["1.6.4", "1.18.1", "1.20.1", "26.4.1"] { assert!(log4j_fix(ServerKind::Vanilla, g).is_none(), "{g}"); }
    assert!(log4j_fix(ServerKind::Paper, "1.12.2").is_none());
}
#[test] fn forge_like_launch_reads_run_bat() {
    // real last command of NeoForge 26.4.1.5-beta's run.bat
    write("run.bat", "@echo off\r\njava @user_jvm_args.txt @libraries/net/neoforged/neoforge/26.4.1.5-beta/win_args.txt %*\r\npause\r\n");
    assert_eq!(detect_launch(dir, &LaunchDetect::ForgeLike)?, LaunchSpec::ArgFiles { files: vec![
        "user_jvm_args.txt".into(), "libraries/net/neoforged/neoforge/26.4.1.5-beta/win_args.txt".into()] });
}
#[test] fn old_forge_uses_its_jar() {
    // files: forge-1.12.2-14.23.5.2864-installer.jar, forge-1.12.2-14.23.5.2864.jar, minecraft_server.1.12.2.jar
    assert_eq!(launch, LaunchSpec::Jar { file: "forge-1.12.2-14.23.5.2864.jar".into() });
}
#[test] fn build_dir_avoids_non_ascii_and_spaces() {
    assert_eq!(build_dir(Path::new("C:/Users/u/AppData/Local"), pd, "26.4.1"), Path::new("C:/Users/u/AppData/Local/mc-server-manager/buildtools/26.4.1"));
    assert_eq!(build_dir(Path::new("C:/Users/홍길동/AppData/Local"), Path::new("C:/ProgramData"), "26.4.1"), Path::new("C:/ProgramData/mc-server-manager/buildtools/26.4.1"));
}
```

나머지는 이름과 확인할 내용:

- `eula_must_be_accepted`: `eula_accepted: false` → `Err(EulaNotAccepted)`, 요청 0번, 폴더 없음.
- `eula_file_written_when_accepted`: `eula.txt`에 `eula=true` 줄.
- `run_jar_server_is_complete`: 서버 폴더에 jar, `eula.txt`, `server.json`. `.installing`은 비어 있다.
- `cancel_leaves_nothing`: `Setup`에서 취소 → 서버 폴더와 `.installing/*` 없음, 가짜 도구가 띄운 손자 프로세스도 끝나 있다.
- `installer_failure_keeps_log`: 가짜 도구가 1로 끝남 → `Err(InstallerFailed { code: 1, tail })`, `tail`에 마지막 40줄.
- `disk_full_during_setup_cleans_up`: `DiskFull` 주입 → 남은 파일 없음.
- `same_name_twice`: 두 번째 폴더는 `이름 (2)`.
- `spigot_hash_difference_is_a_warning`: 설치는 성공하고 `Warning(SpigotHashDiffers)`가 온다.
- `leftovers_removed_on_start`: `.installing/old`가 `clean_leftovers` 뒤에 없다. 기본 위치가 아닌 폴더에 만들던 것도 지운다.
- `custom_parent_dir`: `parent_dir`를 주면 그 아래에 만들고 임시 폴더도 그 드라이브에 둔다. 쓸 수 없는 폴더면 `FolderNotWritable`.
- `two_installs_at_once`: 둘 다 끝나고 서로의 진행이 섞이지 않는다. 하나를 취소해도 다른 하나는 계속된다.
- `overall_ring`: 활성 작업이 50/100과 0/100이면 `Fraction(0.25)`. 전체 크기를 모르는 작업이 하나라도 있으면 `Unknown`. 활성 작업이 없으면 `Idle`.
- `job_progress_never_goes_back`: Java 다음에 서버 파일을 받아도 한 작업의 비율은 줄지 않는다.
- `retry_uses_the_same_request`: 실패한 작업을 다시 시도하면 같은 내용으로 새 작업이 생긴다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-core --test install` / Expected: FAIL
- [ ] **Step 3: 구현**

`<부모 폴더>/.installing/<uuid>`에 설치하고 `eula.txt`와 `server.json`까지 쓴 뒤 한 번에 이름을 바꾼다(같은 드라이브라 중간 상태가 없다). 임시 폴더를 만들기 전에 그 위치를 `<state>/installing.json`에 적어 `clean_leftovers`가 찾을 수 있게 한다. Java와 서버 파일의 크기를 먼저 알아내 합친 값을 `total`로 쓴다. `Setup`과 `Settings`에서는 `total`을 비운다. 설치 프로그램은 임시 폴더를 작업 폴더로 해서 `java -jar <installer> <args>`로 돌리고, 끝나면 설치 파일과 설치 기록을 지운다. `log4j_fix`가 `ConfigFile`이면 그 파일도 서버 폴더에 받는다. BuildTools는 `build_dir`에서 `java -jar BuildTools.jar --rev <rev> --output-dir <임시 폴더>`로 돌리고 결과 `spigot-<rev>.jar`를 쓴다. 자식 프로세스는 `CREATE_NO_WINDOW`로 띄우고 `JobChild`(닫히면 모두 종료하는 Windows Job)에 넣는다.

- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: Commit** — `git commit -m "feat(core): staged installs and download jobs"`

---

### Task 8: 켜기, 끄기, 비정상 종료

**Files:**
- Create: `crates/core/src/run/{mod,args,preflight,process}.rs`, `crates/core/examples/fake_server.rs`; Test: `crates/core/tests/run.rs`

**Interfaces:**
- Consumes: `Store`, `JavaStore`, `ServerConfig`
- Produces:

```rust
pub enum RunState { Stopped, Starting { since: SystemTime }, Running { since: SystemTime },
  Stopping { since: SystemTime, overdue: bool }, Crashed { code: Option<i32>, report: Option<PathBuf> } }
pub enum Problem { PortBusy { port: u16 }, PortUsedBy { port: u16, server: String }, LowMemory { need_mb: u32, free_mb: u32 },
  JavaMissing { path: PathBuf }, FilesMissing { file: String }, EulaNotAccepted }
pub struct ConsoleLine { pub seq: u64, pub time: SystemTime, pub level: Level, pub text: String }  // Level: Info, Warn, Error, Input
impl Supervisor { pub fn new(ctx: CoreCtx) -> Arc<Supervisor>;
  pub async fn start(&self, id: &str, ignore_low_memory: bool) -> Result<(), StartError>;   // StartError::{Problems(Vec<Problem>), Other(Error)}
  pub async fn stop(&self, id: &str) -> Result<()>;      // returns when the process has ended
  pub async fn restart(&self, id: &str) -> Result<(), StartError>;
  pub fn kill(&self, id: &str) -> Result<()>;
  pub fn send(&self, id: &str, command: &str) -> Result<()>;
  pub fn state(&self, id: &str) -> watch::Receiver<RunState>;
  pub fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>);
  pub fn running(&self) -> Vec<String>;
  pub async fn stop_all(&self);
  pub fn orphans(&self) -> Vec<Orphan>; pub fn kill_orphan(&self, o: &Orphan) -> Result<()>; }
pub struct Orphan { pub server_id: String, pub pid: u32, pub started: SystemTime }
pub fn command_line(cfg: &ServerConfig, agent: Option<&str>) -> Result<Vec<String>>;     // everything after java.exe; agent: a full -javaagent flag, used from Task 10 on
pub fn split_args(s: &str) -> Result<Vec<String>>;
```

- [ ] **Step 1: 가짜 서버 작성** — 빌드한 `fake_server`를 `java.exe` 자리에 넣고 동작은 `jvm_args`로 고른다. `fake_server.rs`는 표준 입력으로 명령을 읽고 실제와 같은 모양의 기록을 낸다. 인자: `--ready-after ms`, `--ignore-stop`, `--crash code`, `--exit-before-ready`, `--port n`. `stop`을 받으면 0으로 끝나고, `echo <글>`을 받으면 그대로 출력한다.

- [ ] **Step 2: 실패하는 테스트 작성**

```rust
#[test] fn command_line_for_jar_and_arg_files() {
    // memory 4096, jvm_args "-XX:+UseZGC", Jar "server.jar"
    assert_eq!(command_line(&jar, None)?, ["-Xms4096M","-Xmx4096M","-Dfile.encoding=UTF-8","-Dstdin.encoding=UTF-8","-Dstdout.encoding=UTF-8",
      "-Dstderr.encoding=UTF-8","-Dsun.stdout.encoding=UTF-8","-Dsun.stderr.encoding=UTF-8","-Dterminal.jline=false","-Dterminal.ansi=false",
      "-XX:+UseZGC","-jar","server.jar","nogui"]);
    // ArgFiles: ... "@user_jvm_args.txt", "@libraries/.../win_args.txt", "nogui"
    // Vanilla 1.12.2 adds "-Dlog4j.configurationFile=log4j2_112-116.xml", Vanilla 1.17.1 adds "-Dlog4j2.formatMsgNoLookups=true", both before jvm_args
}
#[test] fn split_args_keeps_windows_paths() {
    assert_eq!(split_args(r#"-Da=1  -Dp="C:\My Files\x" "#)?, ["-Da=1", r"-Dp=C:\My Files\x"]);
    assert!(split_args(r#"-Dp="open"#).is_err());
}
```

- `start_reaches_running`: 상태가 `Starting` → `Running`.
- `stop_is_graceful`: `stop`을 보내고 `Stopping` → `Stopped`, 코드 0.
- `stop_overdue_never_kills`: `--ignore-stop`, 기다림 한도 200ms 주입 → `Stopping { overdue: true }`이고 1초 뒤에도 프로세스가 살아 있다. `kill` 뒤에는 `Stopped`.
- `crash_is_reported`: 켜진 뒤 `--crash 1` → `Crashed { code: Some(1), .. }`, 새로 생긴 `crash-reports/*.txt`가 `report`에 들어 있다.
- `exit_before_ready_is_a_crash`: 코드 0이어도 `Starting`에서 끝나면 `Crashed`.
- `stop_typed_in_console_is_not_a_crash`: `send("stop")` → `Stopped`.
- `restart_waits_for_exit`: 두 번째 프로세스는 첫 번째가 끝난 뒤에 시작한다.
- `busy_port_blocks_start`: 테스트가 포트를 잡고 있음 → `Problems([PortBusy])`, 프로세스 없음. 우리 서버가 쓰면 `PortUsedBy`에 그 이름.
- `low_memory_can_be_overridden`: 여유 1000MB 주입 → `LowMemory`, `ignore_low_memory: true`면 켜진다.
- `double_start_is_rejected`: 같은 서버를 동시에 두 번 `start` → 프로세스 하나.
- `korean_round_trip`: `send("echo 안녕하세요")` → 콘솔에 `안녕하세요`.
- `console_keeps_5000_lines`: 6,000줄 출력 → 5,000줄, 첫 줄은 1,001번째.
- `orphan_is_found`: 실행 기록에 살아 있는 프로세스와 시작 시각 → 1개. PID는 같고 시작 시각이 다르면 0개.

- [ ] **Step 3: 실패 확인** — Run: `cargo test -p mcsm-core --test run` / Expected: FAIL
- [ ] **Step 4: 구현**

서버는 `CREATE_NO_WINDOW`로 직접 띄우고 Job에는 넣지 않는다(구동기가 죽어도 서버가 저장할 수 있게). 켤 때 `<state>/run.json`에 PID와 프로세스 시작 시각을 적고 끝나면 지운다. 포트는 `server.properties`의 `server-port`(없으면 25565)를 `0.0.0.0`에 잠깐 열어 확인한다. 끄기 한도는 60초, 지나면 `overdue`만 켠다. `java::resolve`로 고른 제공처의 Java가 없으면 `JavaStore::ensure`로 받고, 직접 고른 Java가 없을 때만 `JavaMissing`이다.

- [ ] **Step 5: 통과 확인** — Expected: PASS
- [ ] **Step 6: Commit** — `git commit -m "feat(core): run, stop and supervise servers"`

---

### Task 9: 기록 읽기, 접속자, 사용량

**Files:**
- Create: `crates/core/src/run/log.rs`, `crates/core/src/{ping,metrics}.rs`; Modify: `run/mod.rs`; Test: 각 파일의 `mod tests`

**Interfaces:**
- Consumes: Task 8의 콘솔 흐름
- Produces:

```rust
pub enum LogEvent { Ready, Joined(String), Left(String) }
pub fn decode_line(raw: &[u8]) -> String;            // UTF-8, else CP949; ANSI codes removed
pub fn level_of(line: &str) -> Level;
pub fn event_of(line: &str) -> Option<LogEvent>;
pub struct Players { pub online: u32, pub max: u32, pub names: Vec<String> }
pub async fn ping(port: u16) -> Result<Players>;     // Server List Ping, 1.7+
pub struct Net { pub up: u64, pub down: u64 }                // bytes/s, this server only
pub struct Usage { pub cpu: f32, pub memory_mb: u32, pub net: Option<Net> }   // cpu: 0..=100 of the whole PC
pub struct FolderSize { pub world: u64, pub server: u64, pub content: u64, pub logs: u64, pub other: u64 }
pub fn folder_size(dir: &Path, level_name: &str) -> FolderSize;
pub struct Space { pub folder: FolderSize, pub drive_free: u64, pub pc_memory_free_mb: u32 }
pub enum MarkKind { Joined(String), Crashed }
pub struct Mark { pub minutes_ago: u32, pub kind: MarkKind }
pub struct History { /* 60 minutes */ }
impl History { pub fn push(&mut self, at: Instant, u: Option<Usage>); pub fn minutes(&self, now: Instant) -> [Option<Usage>; 60];
  pub fn mark(&mut self, at: Instant, kind: MarkKind); pub fn marks(&self, now: Instant) -> Vec<Mark>; }
pub struct Overview { pub usage: Option<Usage>, pub space: Space, pub history: [Option<Usage>; 60], pub marks: Vec<Mark>, pub players: Players }
// Supervisor gains: pub fn overview(&self, id: &str) -> watch::Receiver<Overview>;
```

- [ ] **Step 1: 실패하는 테스트 작성**

```rust
#[test] fn events_from_real_lines() {
    assert_eq!(event_of(r#"[12:00:01] [Server thread/INFO]: Done (5.123s)! For help, type "help""#), Some(LogEvent::Ready));
    assert_eq!(event_of(r#"[12:00:01 INFO]: Done (12,345s)! For help, type "help""#), Some(LogEvent::Ready));
    assert_eq!(event_of("[12:00:01] [Server thread/INFO] [minecraft/MinecraftServer]: Mindeulle joined the game"), Some(LogEvent::Joined("Mindeulle".into())));
    assert_eq!(event_of("[12:00:01 INFO]: Mindeulle left the game"), Some(LogEvent::Left("Mindeulle".into())));
}
#[test] fn chat_cannot_fake_events() {
    assert_eq!(event_of("[12:00:01 INFO]: <a> b joined the game"), None);
    assert_eq!(event_of(r#"[12:00:01 INFO]: <a> Done (1s)! For help, type "help""#), None);
    assert_eq!(event_of("[12:00:01] [Server thread/INFO]: [Not Secure] <a> b left the game"), None);
}
#[test] fn decode_falls_back_to_cp949() {
    assert_eq!(decode_line("안녕".as_bytes()), "안녕");
    assert_eq!(decode_line(&[0xBE, 0xC8, 0xB3, 0xE7]), "안녕");
    assert_eq!(decode_line(b"\x1b[33mhi\x1b[m"), "hi");
}
```

- `minute_value_is_the_average`: 한 분 동안 10, 20, 30 → 20.
- `folder_size_by_kind`: `world`, `world_nether`, `world_the_end`는 월드, `mods`와 `plugins`는 내용물, `logs`와 `crash-reports`는 기록, `libraries`, `versions`, `*.jar`는 서버 파일, 나머지는 그 밖. `level-name`이 다르면 그 이름을 쓴다.
- `folder_size_does_not_follow_links`: 폴더 안의 링크가 가리키는 파일은 세지 않는다.
- `gap_from_sleep_is_empty`: 10분에 값, 25분에 다음 값 → 사이 14칸은 `None`이고 값은 원래 시각에 있다.
- `stopped_minutes_are_none`: `push(None)`만 있던 분은 `None`(0이 아님).
- `ping_reads_status`: 테스트용 TCP 서버가 `{"players":{"max":20,"online":4,"sample":[{"name":"a"}]}}`을 줌 → `online 4, max 20`.
- `players_merge`: 응답은 4명, 기록에 아는 이름은 3개 → `online 4`, `names` 3개. 응답이 없으면 기록의 이름 수를 쓴다. 서버가 끝나면 비운다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-core` / Expected: 새 테스트 FAIL
- [ ] **Step 3: 구현** — 기록 줄의 첫 `]: ` 뒤를 본문으로 보고, 본문 전체가 정해진 모양일 때만 사건으로 친다. 이름은 공백과 `<>[]`가 없는 1~32자다. CPU는 `sysinfo` 값을 논리 코어 수로 나눈다. 서버 폴더 크기는 5분마다, 그리고 설치와 파일 화면의 작업 뒤에 낮은 우선순위로 센다. `net`은 Task 10에서 채운다. 10초마다 재고 60초마다 한 칸으로 모은다. 준비 완료 문구를 못 찾아도 `ping`이 성공하면 `Running`으로 바꾼다.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: Commit** — `git commit -m "feat(core): players, usage and log events"`

---

### Task 10: 서버 네트워크 사용량

**Files:** Create: `crates/core/agent/src/NetAgent.java`, `crates/core/agent/src/Streaming.java`, `crates/core/agent/build.ps1`, `crates/core/assets/net-agent.jar`, `crates/core/src/net_agent.rs`; Modify: `run/args.rs`, `run/mod.rs`, `metrics.rs`; Test: `crates/core/tests/net_agent.rs`

**Interfaces:**
- Consumes: Task 8의 실행 과정, `Net`
- Produces:

```rust
pub enum NetState { Waiting, Measuring { rate: Net, total: Net }, Unsupported }   // total: since the server started
impl NetAgent { pub fn listen() -> Result<NetAgent>;                               // UDP on 127.0.0.1, random port, random 16-byte token
  pub fn jvm_arg(&self, paths: &Paths) -> Option<String>;                         // "-javaagent:<jar>=<port>,<token>"; None when the jar cannot be written
  pub fn state(&self) -> watch::Receiver<NetState>; }
pub fn parse_packet(token: &str, p: &[u8]) -> Option<AgentReport>;                 // "<token> <up> <down>" or "<token> unsupported"
// Overview gains: pub net: NetState
```

- [ ] **Step 1: 측정 도구 작성**

`NetAgent.premain`은 데몬 스레드 하나만 띄우고 바로 돌아온다. `jdk.SocketRead`의 `bytesRead`와 `jdk.SocketWrite`의 `bytesWritten`을 더해 2초마다 누적값을 UDP로 보낸다. 두 이벤트 모두 문턱값 0, 스택 기록 없음이다.

- Java 14 이상: `jdk.jfr.consumer.RecordingStream`. `throttle`은 `off`, `setReuse(true)`, `setOrdered(false)`, 보관 5초. 이 클래스(`Streaming`)만 Java 17용으로 컴파일하고 이름으로 불러온다.
- 그보다 낮고 JFR이 있음(8u262 이상): `Recording`을 2초마다 새것으로 바꾸고, 끝난 것을 임시 파일로 내보내 `RecordingFile`로 읽은 뒤 지운다. 새 기록을 먼저 켜고 이전 것을 끄므로 겹친 순간의 이벤트를 두 번 세지 않게 시작 시각으로 거른다.
- JFR이 없음: `unsupported`를 한 번 보낸다.
- 모든 예외는 도구 안에서 잡고 서버 콘솔에 아무것도 쓰지 않는다.

`build.ps1`은 JDK 25로 `-source 8 -target 8`(`Streaming`만 `--release 17`) 컴파일해 jar를 만든다. `Premain-Class: NetAgent`.

- [ ] **Step 2: 실패하는 테스트 작성**

```rust
#[test] fn packets_need_the_token() {
    assert_eq!(parse_packet("t0k", b"t0k 1500 320"), Some(AgentReport::Total(Net { up: 1500, down: 320 })));
    assert_eq!(parse_packet("t0k", b"other 1500 320"), None); assert_eq!(parse_packet("t0k", b"t0k -1 x"), None);
    assert_eq!(parse_packet("t0k", b"t0k unsupported"), Some(AgentReport::Unsupported));
}
```

- `rate_from_totals`: 10초 사이 6,400,000바이트 → 초당 640,000. 첫 보고에서는 `rate`가 0이고 누적값만 있다.
- `silence_is_not_zero`: 10초 동안 보고가 없으면 `Usage.net`은 `None`(곡선이 끊김).
- `agent_flag_comes_before_the_jar`: 명령줄에서 `-javaagent`가 `-jar`나 `@...`보다 앞이고 사용자의 JVM 옵션과 함께 있다. 경로에 한글과 띄어쓰기가 있어도 된다.
- `missing_jar_still_starts`: 도구 파일을 쓸 수 없으면 `-javaagent` 없이 켜지고 `Unsupported`.

실제 Java로 하는 테스트(`#[ignore]`, Task 6의 `JavaStore`로 받은 Java를 씀):

- `counts_exactly`: 작은 Java 서버가 50 MB를 받고 40 MB를 200바이트씩 보냄 → Java 25와 Adoptium 8에서 받기 50,000,000, 보내기 40,000,000과 1% 안에서 맞다. 파일 50 MB를 쓰고 읽어도 늘지 않는다.
- `mojang_8_is_unsupported`: `Unsupported`이고 서버는 정상으로 돈다.

- [ ] **Step 3: 실패 확인** — Run: `cargo test -p mcsm-core --test net_agent` / Expected: FAIL
- [ ] **Step 4: 구현** — jar는 `include_bytes!`로 넣고 `<local>/agent/net-agent-<sha256 앞 8자>.jar`에 없을 때만 쓴다. 서버를 켤 때마다 새 포트와 토큰을 쓴다. 설치 프로그램, BuildTools, `--initSettings` 실행에는 붙이지 않는다.
- [ ] **Step 5: 통과 확인** — Run: `cargo test -p mcsm-core --test net_agent -- --include-ignored` / Expected: PASS
- [ ] **Step 6: Commit** — `git commit -m "feat(core): per-server network usage without admin rights"`

---

### Task 11: 서버 설정 파일

**Files:** Create: `crates/core/src/config/{mod,properties,schema}.rs`; Test: 각 파일의 `mod tests`

**Interfaces:**
- Produces:

```rust
impl Properties { pub fn parse(bytes: &[u8]) -> Properties; pub fn get(&self, key: &str) -> Option<&str>;
  pub fn keys(&self) -> impl Iterator<Item = &str>; pub fn set(&mut self, key: &str, value: &str); pub fn to_bytes(&self) -> Vec<u8>; }
pub fn load(server_dir: &Path) -> Result<Properties>;                                        // defaults when the file is missing
pub fn save_changes(server_dir: &Path, changes: &BTreeMap<String, String>) -> Result<Properties>;
pub enum FieldKind { Bool, Int { min: i64, max: i64 }, Choice(&'static [(&'static str, &'static str)]), Text, Secret }
pub struct Field { pub key: &'static str, pub label: &'static str, pub help: &'static str, pub kind: FieldKind }
pub fn common_fields() -> &'static [Field];                                                  // shown first, in this order
pub fn field(key: &str) -> Option<&'static Field>;                                           // every known key, common or not
pub fn validate(kind: &FieldKind, value: &str) -> Result<(), Invalid>;                       // Invalid::{NotANumber, OutOfRange{min,max}}
pub fn choice_label(field: &Field, stored: &str) -> Option<&'static str>;
pub fn choice_to_stored(field: &Field, picked: &str, current: &str) -> String;
```

- [ ] **Step 1: 실패하는 테스트 작성**

```rust
#[test] fn untouched_file_is_byte_identical() {
    let src = b"#Minecraft server properties\r\n#Fri Dec 26 2026\r\nmotd=A\\u0020b\r\n  custom.key : x=y\r\n\r\nlast=1";
    assert_eq!(Properties::parse(src).to_bytes(), src);
}
#[test] fn korean_is_written_as_escapes_and_read_back() {
    let mut p = Properties::parse(b"motd=old\nx=1\n"); p.set("motd", "안녕 §a마을");
    assert_eq!(p.to_bytes(), b"motd=\\uC548\\uB155 \\u00A7a\\uB9C8\\uC744\nx=1\n");
    assert_eq!(Properties::parse(&p.to_bytes()).get("motd"), Some("안녕 §a마을"));
}
#[test] fn old_numeric_choices_stay_numeric() {
    let d = common_fields().iter().find(|f| f.key == "difficulty").unwrap();
    assert_eq!(choice_label(d, "1"), Some("쉬움")); assert_eq!(choice_label(d, "easy"), Some("쉬움"));
    assert_eq!(choice_to_stored(d, "hard", "1"), "3"); assert_eq!(choice_to_stored(d, "hard", "easy"), "hard");
}
#[test] fn ranges() {
    assert_eq!(validate(&FieldKind::Int { min: 1, max: 65535 }, "70000"), Err(Invalid::OutOfRange { min: 1, max: 65535 }));
    assert_eq!(validate(&FieldKind::Int { min: 1, max: 65535 }, "abc"), Err(Invalid::NotANumber));
}
```

- `save_merges_with_server_edits`: `load` 뒤에 파일의 `view-distance`를 밖에서 12로 바꾸고 `save_changes({motd})` → 둘 다 남는다.
- `save_keeps_one_backup`: `server.properties.bak`에 바로 전 내용.
- `every_key_of_26_4_1_has_a_label`: 설계 때 시험해 얻은 26.4.1의 73개 이름(`fixtures/server-properties-26.4.1.txt`) 모두에 `field()`가 있고 이름과 설명이 비어 있지 않다. 이름은 Vanilla 26.4.1을 `--initSettings`로 돌려 다시 만들 수 있다.
- `secrets_are_marked`: `rcon.password`, `management-server-secret`, `management-server-tls-keystore-password`는 `Secret`.
- `missing_file_gets_defaults`: `server-port=25565`, `motd=A Minecraft Server`, `max-players=20`, `difficulty=easy`, `gamemode=survival`, `view-distance=10`, `white-list=false`, `online-mode=true`만 있다.
- `reads_utf8_and_latin1`: UTF-8로 쓴 `motd=안녕`과 Latin-1로 쓴 `motd=§a`를 모두 읽는다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-core config` / Expected: FAIL
- [ ] **Step 3: 구현** — 줄 단위로 원문을 보관하고 바꾼 줄만 새로 쓴다. 역슬래시로 이어지는 줄은 한 항목으로 본다. 자주 쓰는 항목은 아래 표가 전부이고, 화면에는 파일에 있는 것만 나온다. 나머지 항목의 이름과 설명은 Minecraft Wiki의 server.properties 문서를 보고 같은 말투로 쓴다. 모르는 항목은 값의 모양(true/false, 정수, 그 밖)으로 칸을 고른다.

| 항목 | 이름 | 설명 | 값 |
|---|---|---|---|
| `motd` | 서버 소개 문구 | 서버 목록에서 이름 아래에 보입니다 | 글 |
| `difficulty` | 난이도 | | peaceful/0 평화로움, easy/1 쉬움, normal/2 보통, hard/3 어려움 |
| `gamemode` | 게임 방식 | 처음 들어온 사람에게 적용됩니다 | survival/0 서바이벌, creative/1 크리에이티브, adventure/2 모험, spectator/3 관전 |
| `max-players` | 최대 인원 | | 1~1000 |
| `view-distance` | 시야 거리 | 높일수록 CPU와 메모리를 더 씁니다 | 3~32 |
| `simulation-distance` | 동작 거리 | 이 거리 안에서만 몹과 작물이 움직입니다 | 3~32 |
| `white-list` | 허용한 사람만 접속 | 화이트리스트 | 켜고 끄기 |
| `online-mode` | 정품 계정만 접속 | 끄면 누구나 다른 사람 이름으로 들어올 수 있습니다 | 켜고 끄기 |
| `pvp` | 플레이어끼리 공격 | | 켜고 끄기 |
| `enable-command-block` | 명령 블록 사용 | | 켜고 끄기 |
| `server-port` | 포트 | 친구가 접속할 때 쓰는 번호입니다 | 1~65535 |

- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: Commit** — `git commit -m "feat(core): lossless server.properties editing"`

---

### Task 12: 모든 설정 파일과 실행 전 목록

**Files:** Create: `crates/core/src/config/{yaml,toml,init}.rs`; Modify: `config/mod.rs`, `install.rs`, `run/mod.rs`; Test: `crates/core/tests/config.rs`

**Interfaces:**
- Consumes: `Properties`, `JobChild`, `CoreCtx`, `Provider`(Vanilla)
- Produces:

```rust
pub enum Format { Properties, Yaml, Toml, Raw }
pub struct ConfigFile { pub path: String, pub label: String, pub format: Format }      // path relative to the server dir, with '/'
pub fn discover(server_dir: &Path, kind: ServerKind) -> Vec<ConfigFile>;               // existing files only, fixed order
pub enum Value { Bool(bool), Int(i64), Float(String), Text(String), List(Vec<String>), Complex }   // Float keeps its written form
pub struct Entry { pub path: Vec<String>, pub value: Value, pub help: Option<String> } // help: the comment above it
impl Document { pub fn parse(format: Format, text: &str) -> Result<Document, ParseError>;   // ParseError { line: usize, message: String }
  pub fn entries(&self) -> Vec<Entry>; pub fn set(&mut self, path: &[String], v: Value) -> Result<()>; pub fn text(&self) -> &str; }
pub type Change = (Vec<String>, Value);
pub fn read(server_dir: &Path, f: &ConfigFile) -> Result<Document>;
pub fn save(server_dir: &Path, f: &ConfigFile, changes: &[Change]) -> Result<Document>;     // re-reads the file, applies, keeps one .bak
pub fn save_raw(server_dir: &Path, f: &ConfigFile, original: &str, edited: &str) -> Result<Document>;  // Err(ChangedOnDisk) when the file no longer equals original
pub enum SettingsSource { Own, VanillaCopy, NotYet }
pub async fn init_settings(ctx: &CoreCtx, dir: &Path, config: &ServerConfig, java: &JavaHome, cancel: &CancellationToken) -> Result<SettingsSource>;
// ServerConfig gains: pub settings_ready: bool (serde default false)
```

- [ ] **Step 1: 실패하는 테스트 작성**

```rust
const PAPER: &str = "# Header\n\n_version: 32\n\nchunk-loading-basic:\n  # The maximum rate. Set to\n  # -1 to disable.\n  player-max-chunk-load-rate: 100.0\ncollisions:\n  enable-player-collisions: true  # keep\nlist:\n  - a\n  - 'b c'\n";
#[test] fn yaml_changes_only_the_value() {
    let mut d = Document::parse(Format::Yaml, PAPER)?;
    d.set(&p(["collisions","enable-player-collisions"]), Value::Bool(false))?;
    assert_eq!(d.text(), PAPER.replace("collisions: true  # keep", "collisions: false  # keep"));
}
#[test] fn yaml_help_comes_from_comments() {
    let e = find(&d, "player-max-chunk-load-rate");
    assert_eq!(e.help.as_deref(), Some("The maximum rate. Set to -1 to disable."));
    assert_eq!(e.value, Value::Float("100.0".into()));
}
#[test] fn yaml_text_is_quoted_when_needed() {   // each must read back as the same text
    for s in ["yes", "1", "a: b", "# no", "", "안녕", "it's", "null"] { set_text(s); assert_eq!(reparse(), Value::Text(s.into())); }
}
#[test] fn parse_error_has_a_line() { assert!(Document::parse(Format::Yaml, "a: 1\nb: [1\nc: 2\n").unwrap_err().line >= 2); }
```

- `toml_keeps_comments_and_order`: `fml.toml`의 `versionCheck`만 바꾸면 그 줄만 다르다.
- `list_can_be_edited`: `List(["a","b c","새 값"])`으로 바꾸면 들여쓰기가 그대로이고 다시 읽은 값이 같다.
- `complex_values_are_shown_not_edited`: 목록 안의 묶음은 `Complex`이고 `set`은 오류다.
- `crlf_and_bom_survive`: 줄 끝과 BOM이 그대로다.
- `save_merges_with_server_edits`: 읽은 뒤 서버가 다른 항목을 바꿨어도 둘 다 남는다.
- `raw_save_detects_changes`: 원문을 고치는 사이 파일이 바뀌면 `ChangedOnDisk`이고 덮어쓰지 않는다.
- `discover_by_kind`: 설계 문서의 표대로 종류마다 있는 파일만 나온다. `world`가 아닌 월드 이름은 `level-name`에서 읽는다.
- `init_uses_own_server`: 가짜 서버가 `--initSettings`에 73개를 만듦 → `Own`.
- `init_falls_back_to_vanilla`: 가짜 Forge는 파일을 만들지 않음 → 같은 버전의 Vanilla를 임시 폴더에서 돌려 `server.properties`만 옮기고 `VanillaCopy`.
- `init_gives_up_quietly`: 둘 다 빈 파일 → `NotYet`, 기본 항목 파일이 있고 설치는 성공, `settings_ready == false`.
- `init_never_touches_eula_or_world`: `eula=true`가 그대로이고 `world` 폴더가 없다.
- `init_times_out`: 60초(테스트는 주입)가 지나면 프로세스를 끝내고 `NotYet`.
- `ready_event_rescans`: 서버가 `Running`이 되면 `settings_ready == true`가 되고 새 파일이 `discover`에 나온다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-core --test config` / Expected: FAIL
- [ ] **Step 3: 구현**

YAML은 파서가 주는 위치로 값이 적힌 부분만 바꿔 쓴다. 전체를 다시 쓰는 방식은 주석을 잃으므로 쓰지 않는다. 바꾼 뒤 다시 읽어 그 값만 달라졌는지 확인하고, 다르면 저장하지 않는다. TOML은 `toml_edit`. `server.properties`의 `read`와 `save`는 Task 11의 함수를 그대로 부른다. `arclight.conf`는 `Raw`.
`init_settings`는 서버의 실행 방법에 `--initSettings nogui`를 붙여 `-Xmx1G`로 돌린다. 결과의 항목이 10개보다 적으면 못 만든 것으로 본다. 설치의 `Settings` 단계에서 부른다. Vanilla 파일은 Forge 계열의 `libraries/net/minecraft/server/` 안에 SHA-1이 같은 것이 있으면 다시 받지 않는다.

- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: Commit** — `git commit -m "feat(core): edit every config file and list settings before first run"`

---

### Task 13: 서버 폴더 다루기

**Files:** Create: `crates/core/src/files.rs`; Test: `crates/core/tests/files.rs`

**Interfaces:**
- Consumes: `ServerConfig`, `LaunchSpec`, `write_atomic`, `Format`
- Produces:

```rust
pub struct RelPath(/* private */);                                  // inside the server dir, '/' separated
impl RelPath { pub fn root() -> RelPath; pub fn parse(s: &str) -> Result<RelPath>; pub fn join(&self, name: &str) -> Result<RelPath>; pub fn parent(&self) -> Option<RelPath>; }
pub enum EntryKind { Dir, Text, Other, Link }
pub enum Guard { Free, Confirm, Locked(LockReason) }                // Confirm: world folder of a stopped server
pub enum LockReason { WorldInUse, NeededToStart, ManagerFile }
pub struct FileEntry { pub name: String, pub kind: EntryKind, pub size: Option<u64>, pub modified: SystemTime, pub guard: Guard }
impl ServerFiles { pub fn open(server: &Server, running: bool) -> ServerFiles;
  pub fn list(&self, dir: &RelPath) -> Result<Vec<FileEntry>>;      // folders first, then names ignoring case
  pub fn search(&self, query: &str, limit: usize) -> Vec<(RelPath, FileEntry)>;
  pub fn create_dir(&self, at: &RelPath) -> Result<()>; pub fn rename(&self, from: &RelPath, name: &str) -> Result<()>;
  pub fn trash(&self, paths: &[RelPath], confirmed: bool) -> Result<Undo>; pub fn undo(&self, u: Undo) -> Result<()>;
  pub fn import(&self, sources: &[PathBuf], into: &RelPath, on_conflict: OnConflict) -> Result<Imported>;   // OnConflict { Ask, Replace, KeepBoth }
  pub fn read_text(&self, p: &RelPath) -> Result<TextFile>;
  pub fn write_text(&self, p: &RelPath, original: &TextFile, text: &str) -> Result<TextFile>; }             // Err(ChangedOnDisk)
pub struct TextFile { pub text: String, pub encoding: TextEncoding, pub crlf: bool, pub digest: [u8; 32] }  // TextEncoding { Utf8, Utf8Bom, Cp949 }
pub const MAX_TEXT_BYTES: u64 = 5 * 1024 * 1024;
pub fn check_syntax(name: &str, text: &str) -> Option<ParseError>;  // yml, toml, json, properties
```

- [ ] **Step 1: 실패하는 테스트 작성**

```rust
#[test] fn paths_stay_inside() {
    for bad in ["..", "../x", "a/../../x", "/etc", "C:/x", "C:x", r"\\srv\share", "a\0b", "a/CON", "a:stream"] { assert!(RelPath::parse(bad).is_err(), "{bad}"); }
    assert_eq!(RelPath::parse("config/paper-global.yml")?.parent(), Some(RelPath::parse("config")?));
}
```

- `links_are_not_followed`: 서버 폴더 안의 정션이 밖의 폴더를 가리킴 → `list`로 들어갈 수 없고, `trash`는 링크만 지우며 밖의 파일이 그대로다. `write_text`와 `import`도 링크를 지나가지 않는다.
- `world_is_locked_while_running`: 켜져 있으면 `world`, `world_nether`와 그 안의 파일이 `Locked(WorldInUse)`이고 `trash`와 `rename`은 오류. 꺼져 있으면 `Confirm`이고 `confirmed: false`면 오류.
- `launch_files_are_locked`: `LaunchSpec`의 파일과 `libraries`는 켜져 있을 때 `NeededToStart`, `server.json`은 항상 `ManagerFile`.
- `trash_and_undo`: 지운 파일과 폴더가 휴지통에 있고, `undo`하면 같은 내용으로 돌아온다. 그 자리에 새 파일이 생겼으면 덮어쓰지 않고 오류.
- `no_recycle_bin`: 휴지통을 쓸 수 없으면 지우지 않고 `NoRecycleBin`을 돌려준다.
- `import_conflicts`: 같은 이름이 있으면 `Ask`는 아무것도 쓰지 않고 이름 목록을 돌려준다. `KeepBoth`는 `이름 (2).jar`.
- `import_into_itself`: 폴더를 자기 안에 넣으면 오류.
- `text_round_trip`: CP949, BOM 있는 UTF-8, CRLF 파일을 한 글자만 고치면 인코딩과 줄 끝이 그대로다. CP949로 쓸 수 없는 글자가 들어가면 UTF-8로 바꿀지 묻는 오류(`NeedsUtf8`).
- `binary_and_large_are_not_text`: `level.dat`와 5 MB가 넘는 기록은 `Other`.
- `changed_on_disk`: 읽은 뒤 밖에서 바뀌면 `ChangedOnDisk`이고 파일은 밖에서 바꾼 그대로다.
- `file_in_use`: 다른 프로그램이 연 파일이면 `InUse { name }`.
- `syntax_line`: `a: [1` → `Some`, `.txt`는 항상 `None`.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-core --test files` / Expected: FAIL
- [ ] **Step 3: 구현** — 모든 작업 직전에 경로의 각 단계가 링크인지 다시 확인한다. 휴지통은 `trash` 크레이트를 쓴다. `import`는 옮기지 않고 복사하며, 임시 이름으로 쓴 뒤 바꾼다.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: Commit** — `git commit -m "feat(core): browse and edit the server folder safely"`

---

### Task 23: 있는 서버 폴더 추가

**Files:** Create: `crates/core/src/import.rs`; Modify: `crates/core/src/{lib,error,store,jobs}.rs`, `crates/core/src/run/args.rs`; Test: `crates/core/tests/import.rs`

**Interfaces:**
- Consumes: `Store`, `Jobs`, `CoreCtx`, `detect_launch`, `log4j_fix`, `JavaStore`, Vanilla `Provider`
- Produces:

```rust
pub enum Folder { Saved(ServerConfig), Server(Found) }             // Saved: holds a readable server.json of ours
pub struct Found { pub kind: Option<ServerKind>, pub loader: Option<ArclightLoader>, pub game: Option<String>, pub build: Option<String>,
  pub java_major: Option<u32>, pub launch: Vec<LaunchSpec>, pub eula_accepted: bool }     // launch: most likely first
pub fn inspect(paths: &Paths, store: &Store, dir: &Path) -> Result<Folder>;                // reads only, runs nothing, writes nothing
pub struct ImportRequest { pub dir: PathBuf, pub name: String, pub kind: ServerKind, pub loader: Option<ArclightLoader>, pub game: String,
  pub build: Option<String>, pub memory_mb: u32, pub java: JavaChoice, pub launch: LaunchSpec, pub eula_accepted: bool }
pub async fn import(ctx: &CoreCtx, req: ImportRequest, tx: mpsc::UnboundedSender<Progress>, cancel: CancellationToken) -> Result<Server>;
impl Store { pub fn relist(&self, dir: &Path) -> Result<Server>; } // lists a folder that already has our server.json
impl Jobs { pub fn start_import(self: &Arc<Self>, ctx: CoreCtx, req: ImportRequest) -> u64; }
// new Error variants: NotAServer(PathBuf), UnsuitableFolder(PathBuf)
```

- [ ] **Step 1: 표지 확인** — 종류를 가려낼 표지(jar 안의 파일 이름, 폴더 구조)는 Task 3, 4의 제공처에서 실제 서버 파일을 받아 확인하고 고른다. 아무 서버도 켜지 않는다. 확인한 파일 이름과 표지를 보고서에 적고, 테스트에는 같은 이름만 든 작은 zip을 만들어 쓴다.

- [ ] **Step 2: 실패하는 테스트 작성**

- `forgotten_server_comes_back`: `forget` 뒤 `inspect`가 `Saved`이고 `relist`하면 이름, 메모리, Java, 색이 전과 같다. `server.json`은 한 바이트도 안 바뀐다.
- `copied_folder_gets_its_own_id`: 목록에 있는 서버 폴더를 복사해 `relist`하면 새 id로 들어가고 원래 서버는 그대로다.
- `broken_saved_config_is_not_trusted`: `server.json`이 깨졌으면 `Server(Found)`로 알아보고, 추가할 때 원래 파일을 `server.json.bak`으로 남긴다.
- `each_kind_is_recognised`: 9종의 표지마다 종류, 게임 버전, 실행 방법이 맞다. Forge와 NeoForge는 `LaunchSpec::ArgFiles`, 옛 Forge와 나머지는 `Jar`.
- `unknown_jar_is_offered_not_guessed`: 모르는 jar 두 개만 있으면 `kind: None`이고 `launch`에 둘 다 있다.
- `folder_without_a_server`: jar도 `server.properties`도 없으면 `NotAServer`.
- `unsuitable_folders_are_refused`: 드라이브 맨 위, 사용자 폴더, 바탕 화면, 문서, 다운로드, `servers_dir`, 구동기 상태 폴더 자체이거나 이를 품은 폴더면 `UnsuitableFolder`. 그 안의 하위 폴더는 된다. 이미 있는 서버의 안팎이면 `Nested`.
- `inspect_changes_nothing`: 앞뒤로 폴더의 파일 목록, 크기, 수정 시각이 같다.
- `import_keeps_every_file`: 추가 뒤 원래 파일이 모두 같은 내용이고 새 파일은 `server.json`(옛 Vanilla면 Log4j 설정 파일도)뿐이다.
- `failed_import_leaves_the_folder_alone`: Java 받기 실패와 취소에서 새로 쓴 파일이 없고 원래 파일은 그대로다. 폴더를 지우지 않는다.
- `eula_is_asked_only_when_missing`: `eula=true`가 이미 있으면 `eula_accepted: false`로도 되고 `eula.txt`는 그대로다. 없거나 `false`면 `Err(EulaNotAccepted)`이고 아무것도 쓰지 않는다.
- `java_comes_from_the_jar_or_the_version`: jar의 `version.json`에 Java 버전이 있으면 그 값, 없으면 같은 게임 버전의 Vanilla 정보, 그것도 없으면 8.
- `old_vanilla_gets_the_log4j_fix`: Vanilla 1.12.2를 추가하면 `log4j2_112-116.xml`이 생기고 켤 때 옵션이 붙는다.
- `manager_memory_wins`: `user_jvm_args.txt`에 `-Xmx10G`가 있어도 구동기에서 정한 메모리가 적용된다(`command_line`에서 나중에 온다).
- `links_are_not_followed_out`: 폴더 안의 링크가 밖을 가리켜도 `inspect`가 밖의 파일을 읽지 않는다.

- [ ] **Step 3: 실패 확인** — Run: `cargo test -p mcsm-core --test import` / Expected: FAIL
- [ ] **Step 4: 구현** — 폴더는 그 자리에서 쓴다. 순서는 확인(폴더, EULA) → Java 받기 → Log4j 파일 → `server.json`과 목록이고, 목록에 넣는 것이 마지막이다. 진행과 취소는 `Jobs`로 보여준다. `relist`와 `add`는 폴더 비교 코드를 함께 쓴다.
- [ ] **Step 5: 통과 확인** — Expected: PASS
- [ ] **Step 6: Commit** — `git commit -m "feat(core): add an existing server folder"`

---

### Task 14: 화면 부품

**Files:**
- Create: `crates/ui/Cargo.toml`, `crates/ui/src/{lib,tokens,theme,fonts,icons,title_bar,controls,bar,ring}.rs`, `crates/ui/assets/fonts/*`, `crates/ui/examples/gallery.rs`; Test: `crates/ui/tests/controls.rs`

**Interfaces:**
- Produces:

```rust
pub mod tokens;   // every value in DESIGN.md: color::{MAIN, NAV, CARD, RAIL, RAISED, OVER, TEXT, DIM, FAINT, ACCENT, ACCENT_HOVER, BAR, RUN, WAIT, FAIL, FAIL_BG, CLOSE}, SERVER_TILES: [Rgba; 5], radius, size, text styles
pub fn init(cx: &mut App);                     // gpui_kit::init + theme + fonts
pub fn assets() -> impl AssetSource;           // gpui-kit defaults + the icons below
pub fn title_bar(title: SharedString, controls: WindowButtons, window: &Window) -> impl IntoElement;  // WindowButtons::{All, NoMaximize}
pub fn button(id, label, style: BtnStyle) -> Btn;      // Primary, Secondary, Danger; .icon() .disabled() .on_click()
pub fn icon_button(id, icon, name: &str) -> IconBtn;   // name is the accessible name and tooltip
pub fn nav_item(id, icon, label, selected: bool, badge: Option<Badge>, folded: bool) -> NavItem;     // Badge::{New(u32), Count(u32)}
pub fn segmented(id, options: &[&str], selected: usize) -> Segmented;
pub fn status_dot(kind: Dot) -> impl IntoElement;      // Run, Wait, Fail, Off
pub fn card() -> Div;
pub fn progress_bar(fraction: f32, name: SharedString) -> impl IntoElement;
pub fn text_input / number_input / select / slider / switch   // gpui-kit controls with borders off and DESIGN.md colors; `on: Surface::{Card, Main}` picks the field color
pub fn progress_ring(ring: RingState, icon, name: SharedString) -> impl IntoElement;   // RingState { Idle, Fraction(f32), Unknown }; dot: Option<Dot>
pub fn tabs(id, items: &[TabItem], selected: usize) -> Tabs;           // TabItem { label, tooltip }; scrolls sideways when full
pub fn radio_rows(id, rows: &[(label, help)], selected: usize) -> RadioRows;
pub fn split_bar(parts: &[(u64, SharedString)]) -> impl IntoElement;   // DESIGN.md "나눔 막대"
pub fn breadcrumb(id, parts: &[SharedString]) -> Breadcrumb;           // .on_select(Fn(usize))
pub fn popover / dialog / toast                                        // toast: 6 s, optional action button
```

- [ ] **Step 1: 글꼴과 아이콘 준비** — Pretendard Regular, Medium, SemiBold, Bold와 D2Coding Regular를 각 공식 GitHub 릴리스에서 받아 라이선스 파일과 함께 넣는다. 아이콘은 `gpui_kit::assets::icon_assets!`로 `LayoutDashboard, Activity, Download, Check, SlidersHorizontal, Package, Archive, CalendarClock, Globe, Settings, Plus, PanelLeft, Copy, RotateCw, Power, ArrowUp, Folder, FolderOpen, FolderPlus, File, FileText, Upload, Pencil, ArrowLeft, Search, Trash`를 고른다. 창 버튼 네 개(최소화, 최대화, 복원, 닫기)는 시안의 10×10 SVG를 그대로 쓴다.

- [ ] **Step 2: 실패하는 테스트 작성** (`#[gpui_kit::test]`, `test-support` 기능)

- `tokens_match_design_md`: `DESIGN.md` 색 표를 읽어 이름과 값이 `tokens::color`와 모두 같다. 문서와 코드가 어긋나면 실패한다.
- `title_bar_height_and_buttons`: 높이 36, 버튼 폭 46. `NoMaximize`면 "최대화"가 없다. 최대화 상태에서는 이름이 "이전 크기로 복원"이다.
- `icon_buttons_have_names`: `find_by_label("메뉴 접기")`로 찾아 누를 수 있다.
- `folded_nav_keeps_accessible_label`: 접어도 `find_by_label("콘텐츠")`가 된다.
- `disabled_button_ignores_click`.
- `segmented_changes_with_arrow_keys`.
- `ring_reports_progress`: `Fraction(0.62)`이면 접근성 이름에 "62%"가 있다. `Unknown`이고 `cx.reduce_motion()`이면 프레임이 바뀌어도 모양이 같다.
- `tabs_and_radio_rows_work_with_arrow_keys`.
- `popover_closes_with_escape_and_returns_focus`.
- `folding_is_instant_with_reduced_motion`: `cx.reduce_motion()`이 참이면 메뉴 폭이 다음 프레임에 바로 64가 된다. 아니면 160ms에 걸쳐 바뀐다.

- [ ] **Step 3: 실패 확인** — Run: `cargo test -p mcsm-ui` / Expected: FAIL
- [ ] **Step 4: 구현**

`gpui-kit`의 `TitleBar`는 높이가 34로 정해져 있어 쓰지 않고, `window_control_area(Drag | Min | Max | Close)`로 직접 만든다. 이렇게 해야 Windows 11의 창 배치 메뉴도 나온다. 창은 `TitleBar::window_options()`를 바탕으로 연다. 입력 칸은 `.bordered(false).focus_bordered(false)`, 선택 칸은 `.appearance(false)`로 테두리를 없애고 바탕을 직접 칠한다.

- [ ] **Step 5: 통과 확인** — Expected: PASS
- [ ] **Step 6: 눈으로 확인** — 부품을 모두 모은 `gallery`를 찍어 시안과 비교한다.

```bash
mkdir -p target/shots && printf 'wait 500\nscreenshot target/shots/gallery.png\nquit\n' | GPUI_KIT_DRIVER=stdin GPUI_KIT_DRIVER_SIZE=1100x720 cargo run -p mcsm-ui --example gallery --features gpui-kit/driver
```

Expected: `{"ok":true,...}`, 테두리와 구분선이 없고 한글이 Pretendard로 보인다.

- [ ] **Step 7: Commit** — `git commit -m "feat(ui): design tokens, title bar and controls"`

---

### Task 15: 사용량 곡선

**Files:** Create: `crates/ui/src/{curve,usage_curve}.rs`; Modify: `crates/ui/examples/gallery.rs`; Test: `curve.rs`의 `mod tests`

**Interfaces:**
- Produces:

```rust
// curve.rs: pure math. x is in minutes, 0.0..=59.0
pub fn runs(v: &[Option<f32>]) -> Vec<Range<usize>>;              // continuous parts
pub fn tangents(v: &[f32]) -> Vec<f32>;                           // monotone cubic
pub fn value_at(v: &[f32], m: &[f32], x: f32) -> f32;
pub fn over(v: &[f32], m: &[f32], limit: f32) -> Vec<(f32, f32)>;
pub fn blend(x: f32, over: &[(f32, f32)], width: f32) -> f32;     // 0 = bar color, 1 = wait color
// usage_curve.rs
pub fn usage_curve(id, values: [Option<f32>; 60], limit: Option<f32>, marks: Vec<CurveMark>) -> UsageCurve;  // .on_hover(Fn(Option<usize>)); CurveMark { minute: usize, label: SharedString }
// UsageCurve: .second([Option<f32>; 60]) draws a line without fill; .scale(Scale) where Scale { Percent, Auto { min_top: f32 } }
pub fn auto_top(a: &[Option<f32>], b: &[Option<f32>], min_top: f32) -> f32;   // curve.rs
pub const WARN_AT: f32 = 75.0; pub const BLEND_MINUTES: f32 = 2.0;
```

- [ ] **Step 1: 실패하는 테스트 작성**

```rust
const SPIKE: [f32; 9] = [21.0, 23.0, 27.0, 58.0, 84.0, 92.0, 80.0, 46.0, 24.0];
#[test] fn curve_hits_every_value_and_never_overshoots() {
    let m = tangents(&SPIKE);
    for (i, v) in SPIKE.iter().enumerate() { assert!((value_at(&SPIKE, &m, i as f32) - v).abs() < 1e-3); }
    for k in 0..=800 { let y = value_at(&SPIKE, &m, k as f32 / 100.0); assert!((21.0 - 1e-3..=92.0 + 1e-3).contains(&y)); }
}
#[test] fn over_finds_where_the_curve_crosses() {
    let m = tangents(&SPIKE); let r = over(&SPIKE, &m, 75.0);
    assert_eq!(r.len(), 1); let (a, b) = r[0];
    assert!(a > 3.0 && a < 4.0 && b > 6.0 && b < 7.0);
    assert!((value_at(&SPIKE, &m, a) - 75.0).abs() < 0.05);
}
#[test] fn blend_is_full_inside_and_eases_outside() {
    let r = [(10.0, 12.0)];
    assert_eq!(blend(11.0, &r, 2.0), 1.0); assert_eq!(blend(8.0, &r, 2.0), 0.0); assert_eq!(blend(14.0, &r, 2.0), 0.0);
    assert!((blend(9.0, &r, 2.0) - 0.5).abs() < 1e-6);          // smoothstep midpoint
    assert_eq!(blend(12.5, &[(10.0, 12.0), (13.0, 14.0)], 2.0), blend(12.5, &[(13.0, 14.0)], 2.0)); // stronger one wins
}
#[test] fn gaps_split_the_curve() { assert_eq!(runs(&[Some(1.0), Some(2.0), None, Some(3.0)]), vec![0..2, 3..4]); }
```

추가 테스트: `auto_scale_has_a_floor`(최고 0.3이고 `min_top` 1.0이면 1.0, 최고 8.0이면 8.0), `flat_and_single_values_do_not_panic`(값 1개, 모두 같은 값, 빈 배열), `range_open_at_the_edges`(처음부터 끝까지 75 초과면 `(0, 끝)`).

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-ui curve` / Expected: FAIL
- [ ] **Step 3: 계산 구현** — 기울기는 양옆 변화의 부호가 다르면 0, 같으면 조화 평균 `2ab/(a+b)`. 교차점은 구간마다 이분법 30회. `blend`는 `q = clamp(1 - 거리/width, 0, 1)`, `q*q*(3-2q)`의 최댓값.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: 그리기 구현**

`canvas`에서 `PathBuilder::cubic_bezier_to`로 그린다. 높이 96, 세로 범위 0~100, 선 2. `blend`가 0이나 1로 일정한 구간은 경로 하나로 칠하고, 바뀌는 구간만 0.25분씩 나눠 `linear_gradient(90., 왼쪽 색, 오른쪽 색)`으로 칠한다. 조각 경계는 화면 픽셀에 맞춰 이음새가 보이지 않게 한다. 채움 농도는 18%에서 42%로 함께 바뀐다. 값이 하나뿐인 구간은 점으로 그린다. 표시 이름이 겹치면 최근 것만 적는다. 화면 낭독기용 이름은 "최근 1시간, 지금 23, 최고 92"처럼 현재 값과 최고 값을 넣는다.

- [ ] **Step 6: 눈으로 확인** — `gallery`에 시안의 값과 중간이 끊긴 값을 넣고 Task 14의 명령으로 찍는다. Expected: 시안과 같은 모양, 주황색 경계가 부드럽고 세로줄 이음새가 없다.
- [ ] **Step 7: Commit** — `git commit -m "feat(ui): usage curve with blended warning color"`

---

### Task 16: 앱 틀

**Files:**
- Create: `crates/manager/Cargo.toml`, `crates/manager/src/{main,app,shell,downloads,tray,single,messages,demo}.rs`; Test: `crates/manager/tests/shell.rs`

**Interfaces:**
- Consumes: `Supervisor`, `Store`, `mcsm_ui::*`
- Produces:

```rust
pub enum Page { Overview, Performance, Files, Settings, AddServer, AppSettings }
pub struct AppModel { /* selected server, page, servers, one ServerView per server */ }
pub struct ServerView { pub config: ServerConfig, pub state: RunState, pub overview: Overview, pub console: VecDeque<ConsoleLine> }
impl AppModel { pub fn select(&mut self, id: &str, cx); pub fn open(&mut self, page: Page, cx); pub fn current(&self) -> Option<&ServerView>; }
pub type Fut<T> = BoxFuture<'static, T>;          // already runs on tokio; safe to await from GPUI
pub trait Backend: 'static {                      // real: CoreBackend, tests and --demo: DemoBackend (records every call)
  fn servers(&self) -> Vec<Listed>; fn settings(&self) -> AppSettings; fn save_settings(&self, s: AppSettings) -> Result<()>;
  fn state(&self, id: &str) -> watch::Receiver<RunState>; fn overview(&self, id: &str) -> watch::Receiver<Overview>;
  fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>);
  fn start(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>>; fn restart(&self, id: &str) -> Fut<Result<(), StartError>>;
  fn stop(&self, id: &str) -> Fut<Result<()>>; fn kill(&self, id: &str) -> Result<()>; fn send(&self, id: &str, command: &str) -> Result<()>;
  fn versions(&self, kind: ServerKind, loader: Option<ArclightLoader>) -> Cached<GameVersion>;               // these two never wait
  fn builds(&self, kind: ServerKind, loader: Option<ArclightLoader>, game: &str) -> Option<Cached<Build>>;
  fn catalog_changed(&self) -> watch::Receiver<u64>; fn refresh_builds(&self, kind: ServerKind, loader: Option<ArclightLoader>, game: &str) -> Fut<Result<()>>;
  fn inspect_folder(&self, dir: PathBuf) -> Fut<Result<Folder>>; fn relist(&self, dir: PathBuf) -> Fut<Result<Server>>; fn import(&self, req: ImportRequest) -> u64;
  fn install(&self, req: InstallRequest) -> u64; fn jobs(&self) -> watch::Receiver<Vec<JobView>>;
  fn cancel_job(&self, id: u64); fn retry_job(&self, id: u64); fn clear_finished_jobs(&self);
  fn config_files(&self, id: &str) -> Vec<ConfigFile>; fn read_config(&self, id: &str, f: &ConfigFile) -> Fut<Result<Document>>;
  fn save_config(&self, id: &str, f: &ConfigFile, changes: Vec<Change>) -> Fut<Result<Document>>;
  fn save_config_raw(&self, id: &str, f: &ConfigFile, original: String, edited: String) -> Fut<Result<Document>>;
  fn files(&self, id: &str) -> Arc<dyn FilesApi>;                 // the ServerFiles methods, each returning Fut<Result<..>>
  fn update(&self, config: ServerConfig) -> Result<()>; fn forget(&self, id: &str) -> Result<()>; fn trash(&self, id: &str) -> Result<()>;
  fn probe_java(&self, exe: PathBuf) -> Fut<Result<u32>>; fn orphans(&self) -> Vec<Orphan>; fn kill_orphan(&self, o: &Orphan) -> Result<()>; }
pub struct Notice { pub what: String, pub fix: String }
pub fn explain(e: &Error) -> Notice; pub fn explain_problem(p: &Problem) -> Notice;
pub enum CloseAction { HideToTray { notify: bool }, StopThenQuit, AskCancelDownloads, Quit }
pub fn on_close(behavior: CloseBehavior, running: usize, active_jobs: usize, notice_shown: bool) -> CloseAction;
```

- [ ] **Step 1: 실패하는 테스트 작성**

```rust
#[test] fn closing_the_window() {
    use {CloseAction::*, CloseBehavior::*};
    assert_eq!(on_close(Background, 1, 0, false), HideToTray { notify: true });
    assert_eq!(on_close(Background, 2, 0, true), HideToTray { notify: false });
    assert_eq!(on_close(Background, 0, 1, true), HideToTray { notify: false });   // finish the download first
    assert_eq!(on_close(StopServers, 1, 0, false), StopThenQuit);
    assert_eq!(on_close(StopServers, 1, 1, false), AskCancelDownloads);
    assert_eq!(on_close(StopServers, 0, 1, false), AskCancelDownloads);
    for b in [Background, StopServers] { assert_eq!(on_close(b, 0, 0, false), Quit); }
}
#[test] fn port_message_matches_design() {
    let n = explain_problem(&Problem::PortBusy { port: 25565 });
    assert_eq!(n.what, "25565 포트를 다른 프로그램이 쓰고 있습니다.");
    assert_eq!(n.fix, "그 프로그램을 끄거나 설정에서 포트를 바꾸세요.");
}
```

- `every_error_has_what_and_fix`: 모든 `Error`와 `Problem` 항목에서 두 문장이 비어 있지 않다.
- `rail_shows_state_and_selection`: 서버 3개 → 이름과 상태가 든 접근성 이름("참나무 마을, 켜짐"), 누르면 메뉴의 서버 이름이 바뀐다.
- `nav_fold_is_remembered`: 접고 다시 열면 접혀 있다.
- `later_pages_are_hidden`: 콘텐츠, 백업, 예약, 연결 메뉴가 없다.
- `empty_state_offers_add`: 서버 0개 → "아직 서버가 없습니다"와 [서버 추가].
- `stop_button_states`: 켜짐이면 "끄기", 꺼짐이면 주 버튼 "켜기", 끄는 중이면 두 버튼 모두 누를 수 없다. `overdue`면 "계속 기다리기"와 "강제로 끄기" 대화 상자가 나오고 "월드가 손상될 수 있습니다"가 들어 있다.
- `low_memory_dialog_can_continue`: "그래도 켜기" → `ignore_low_memory: true`로 `start`.
- `stop_then_quit_shows_progress`: "서버도 함께 끄기"로 닫으면 창이 남아 "서버 2개를 저장하고 끄는 중"이 보이고, 모두 꺼진 뒤 끝난다. 60초를 넘긴 서버가 있으면 그 이름과 함께 "계속 기다리기"와 "강제로 끄기"를 묻고, 답하기 전에는 끝나지 않는다.
- `background_quits_after_last_download`: 서버 없이 받는 중에 닫으면 다 받은 뒤 구동기가 끝난다.
- `download_icon_reflects_jobs`: 받는 중이면 이름이 "다운로드, 받는 중 62%", 없으면 "다운로드". 실패가 있으면 `Fail` 점, 다 받았는데 아직 안 열어봤으면 `bar` 점.
- `download_list_actions`: 취소, 실패한 항목의 다시 시도, 이유가 보이고, 끝난 서버를 누르면 그 서버의 현황으로 간다.
- `app_settings_hides_nav`: 구동기 설정에서는 메뉴와 서버 줄의 흰 막대가 없고, 서버를 누르면 돌아온다.
- `quit_with_running_servers`: 알림 영역의 "완전히 끝내기" → 모두 `stop`한 뒤에만 앱이 끝난다. 앱 종료 중에 60초를 넘기면 묻는다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-manager` / Expected: FAIL
- [ ] **Step 3: 구현**

`Cargo.toml`에 `driver = ["gpui-kit/driver"]` 기능을 두고 기본으로는 끈다. `main`이 tokio 런타임을 만들어 `CoreBackend`에 넘긴다. 화면은 `watch`와 `broadcast` 수신만 하고 파일과 네트워크는 직접 다루지 않는다. 앱은 `QuitMode::Explicit`로 열고, 창을 닫으면 창만 없앤 뒤 알림 영역 아이콘에서 다시 연다. 창은 기본 1100×720, 최소 940×600이다. 알림 영역 메뉴는 "창 열기"와 "완전히 끝내기". 한 번만 켜지게 하는 것은 이름 붙인 Windows 뮤텍스와 이벤트로 하고, 두 번째 실행은 첫 창을 앞으로 부르고 끝난다. 시작할 때 `Catalog::refresh_all`을 뒤에서 돌리고 `clean_leftovers`와 `orphans`를 부르고, 남은 서버가 있으면 "그대로 두기"와 "강제로 끄기"를 묻는다. 앱 기록은 `tracing`으로 `<logs>/app.log`에 하루 단위로 남긴다.

- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: 눈으로 확인** — `--demo`는 시안과 같은 자료를 보여준다. 다운로드 목록을 연 모습도 찍는다.

```bash
mkdir -p target/shots && printf 'wait 500\nscreenshot target/shots/shell.png\nquit\n' | GPUI_KIT_DRIVER=stdin GPUI_KIT_DRIVER_SIZE=1100x720 cargo run -p mcsm-manager --features driver -- --demo
```

직접 확인: 끌어서 이동, 두 번 눌러 최대화, 최대화 버튼에 마우스를 올려 창 배치 메뉴, 닫은 뒤 알림 영역에서 열기, 두 번 실행.

- [ ] **Step 6: Commit** — `git commit -m "feat(manager): window shell, tray and close behavior"`

---

### Task 17: 현황 화면

**Files:** Create: `crates/manager/src/pages/overview.rs`; Modify: `shell.rs`, `demo.rs`; Test: `crates/manager/tests/overview.rs`

**Interfaces:**
- Consumes: `ServerView`, `usage_curve`, `progress_bar`, `Backend::{send, start, stop, restart}`
- Produces: `pub struct OverviewPage`, `pub fn lan_address(port: u16) -> Option<String>`

- [ ] **Step 1: 실패하는 테스트 작성**

- `hover_shows_past_value`: 40번째 분에 마우스 → "92%"와 "19분 전". 벗어나면 "23%"와 "최근 1시간".
- `memory_tab`: "메모리"를 누르면 "4.1 / 8 GB".
- `command_is_sent_and_kept_in_history`: `say 안녕` 입력 후 Enter → `send("say 안녕")`, 칸은 비고, 위 화살표로 다시 나온다.
- `command_input_disabled_when_stopped`: 꺼져 있으면 입력할 수 없고 "서버를 켜면 명령어를 보낼 수 있습니다"가 보인다.
- `scrolling_up_pauses_follow`: 위로 올린 뒤 새 줄이 와도 위치가 그대로이고, 맨 아래로 내리면 다시 따라간다.
- `players_without_names`: 4명 중 이름 3개 → 이름 3줄과 "그 밖에 1명".
- `crash_banner`: `Crashed` → "서버가 갑자기 꺼졌습니다"와 [기록 폴더 열기], 보고서가 있으면 [오류 보고서 열기].
- `copy_address`: 누르면 클립보드에 `192.168.0.12:25565` 모양이 들어가고 2초 동안 "복사했습니다".

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-manager --test overview` / Expected: FAIL
- [ ] **Step 3: 구현** — 콘솔은 보이는 줄만 그리는 목록을 쓴다. 서버가 바뀌면 그 서버의 최근 줄부터 다시 채운다. 콘솔 카드 오른쪽 위의 폴더 아이콘은 그 서버의 `logs` 폴더를 연다. `lan_address`는 기본 경로가 있는 IPv4 주소를 고르고, 포트가 25565여도 함께 적는다. 이름 앞의 얼굴 그림은 인터넷에서 받지 않고 이름 첫 글자 네모로 그린다.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: 눈으로 확인** — Task 16의 명령으로 찍어 `docs/design/manager.html`과 나란히 비교한다. 켜짐, 꺼짐, 비정상 종료 세 장을 남긴다.
- [ ] **Step 6: Commit** — `git commit -m "feat(manager): overview page"`

---

### Task 18: 성능 화면

**Files:** Create: `crates/manager/src/pages/performance.rs`; Test: `crates/manager/tests/performance.rs`

**Interfaces:**
- Consumes: `Overview`, `Usage`, `Space`, `usage_curve`
- Produces: `pub struct PerformancePage`, `pub fn rate(bytes_per_s: u64) -> String`, `pub fn size(bytes: u64) -> String`, `pub fn peak(v: &[Option<f32>; 60]) -> Option<(f32, u32)>`(값, 몇 분 전)

- [ ] **Step 1: 실패하는 테스트 작성**

```rust
#[test] fn units() {
    assert_eq!(rate(0), "0 KB/s"); assert_eq!(rate(640_000), "640 KB/s"); assert_eq!(rate(1_800_000), "1.8 MB/s");
    assert_eq!(size(2_400_000_000), "2.4 GB"); assert_eq!(size(212_000_000_000), "212 GB");
}
```

- `four_cards_at_once`: 최소 창 크기 940×600에서도 CPU, 메모리, 디스크, 네트워크 카드의 제목과 숫자가 모두 보인다.
- `cpu_peak_line`: 최고가 40번째 분의 92 → "가장 높았을 때 92%, 19분 전".
- `disk_shows_folder_parts`: 월드 1.9 GB, 서버 파일 310 MB, 플러그인 120 MB, 기록 85 MB → 큰 숫자 "2.4 GB"와 네 줄, "드라이브에 212 GB가 남아 있습니다". 모드 서버면 "플러그인" 대신 "모드". 0인 항목은 빠진다.
- `network_is_this_server`: 카드에 "이 서버", 보내기와 받기 속도, "켠 뒤로 보낸 양 1.8 GB, 받은 양 240 MB".
- `network_unsupported`: `Unsupported` → 숫자 대신 "이 Java로는 잴 수 없습니다. Adoptium으로 바꾸면 보입니다"와 [Java 바꾸기](설정의 "서버 실행" 탭). `Waiting`이면 "재는 중".
- `hover_moves_all_curves`: 한 곡선에 마우스를 올리면 CPU, 메모리, 네트워크가 모두 같은 시각의 값을 보여준다. 디스크는 그대로다.
- `stopped_server_keeps_history`: 꺼져 있으면 숫자 자리에 "꺼짐", 곡선은 남아 있고 끊겨 있다. 디스크 카드는 계속 보인다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-manager --test performance` / Expected: FAIL
- [ ] **Step 3: 구현** — 카드 네 장을 2×2로 둔다. CPU만 `limit: Some(WARN_AT)`, 네트워크는 `Scale::Auto { min_top: 1_000_000.0 }`에 `second`로 받기, 디스크는 `split_bar`.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: 눈으로 확인** — Task 16의 명령으로 찍어 시안의 성능 화면과 비교한다.
- [ ] **Step 6: Commit** — `git commit -m "feat(manager): performance page"`

---

### Task 19: 파일 화면

**Files:** Create: `crates/manager/src/pages/files.rs`; Test: `crates/manager/tests/files.rs`

**Interfaces:**
- Consumes: `Backend::files`, `FileEntry`, `Guard`, `TextFile`, `check_syntax`, `gpui-kit`의 `Editor`
- Produces: `pub struct FilesPage`

- [ ] **Step 1: 실패하는 테스트 작성**

- `open_folder_and_go_back`: `config`를 열면 위치가 "참나무 마을 / config". 앞의 이름이나 Backspace로 돌아온다.
- `text_opens_in_editor`: `server.properties`를 누르면 편집 칸. `.jar`는 Windows에서 정해진 프로그램으로 열지 묻고, 바로 실행하지 않는다.
- `save_and_restart_hint`: 켜진 서버에서 저장 → "저장했습니다. 다시 시작하면 적용됩니다". `Ctrl+S`도 된다.
- `leaving_editor_asks`: 저장하지 않고 나가면 [저장], [버리기], [계속 고치기].
- `bad_syntax_warns`: "3번째 줄의 형식이 맞지 않습니다. 그래도 저장할까요?"
- `changed_on_disk_offers_choice`: "다른 곳에서 이 파일이 바뀌었습니다"와 [새로 불러오기], [내 내용 복사]. 덮어쓰기 버튼은 없다.
- `delete_shows_undo`: 지우면 "휴지통으로 보냈습니다: whitelist.json"과 [되돌리기]. 누르면 돌아온다. Delete 키로도 된다.
- `locked_entries_explain`: 켜진 서버의 `world`는 이름 바꾸기와 지우기가 흐리고 "켜져 있을 때는 지울 수 없습니다"가 보인다. 서버를 끄면 바로 풀린다.
- `world_delete_needs_name`: 꺼진 서버의 월드를 지우려면 월드 이름이 든 확인 창에서 한 번 더 누른다.
- `drop_files`: 탐색기에서 끌어다 놓으면 지금 폴더에 들어간다. 같은 이름이 있으면 [바꾸기], [둘 다 두기], [취소].
- `select_many`: Ctrl과 Shift로 여러 개를 골라 한 번에 지운다. 잠긴 것이 섞이면 무엇이 빠졌는지 알린다.
- `list_follows_changes`: 서버가 새 파일을 만들면 목록에 나타나고 고른 항목과 스크롤 위치는 그대로다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-manager --test files` / Expected: FAIL
- [ ] **Step 3: 구현** — 보이는 줄만 그린다(`world/region`에는 파일이 수천 개일 수 있다). 목록은 열려 있는 동안 2초마다 다시 읽는다. 설정 화면과 같은 파일을 고쳐도 각자 `ChangedOnDisk`로 알게 된다.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: 눈으로 확인** — 목록, 편집, 지운 뒤, 잠긴 항목 네 장을 찍어 시안과 비교한다.
- [ ] **Step 6: Commit** — `git commit -m "feat(manager): files page"`

---

### Task 20: 서버 추가 화면

**Files:** Create: `crates/manager/src/pages/add_server.rs`; Test: `crates/manager/tests/add_server.rs`

**Interfaces:**
- Consumes: `Backend::{versions, builds, catalog_changed, refresh_builds, install, inspect_folder, relist, import, jobs}`, `default_build`
- Produces: `pub struct AddServerPage`, `pub fn suggested_memory(total_mb: u32, kind: ServerKind) -> u32`

- [ ] **Step 1: 실패하는 테스트 작성**

```rust
#[test] fn suggested_memory_leaves_room() {
    assert_eq!(suggested_memory(16384, ServerKind::Paper), 4096);
    assert_eq!(suggested_memory(16384, ServerKind::NeoForge), 6144);   // mod loaders and Arclight
    assert_eq!(suggested_memory(8192, ServerKind::NeoForge), 4096);    // never above half
}
```

- `nine_kinds_with_plain_descriptions`: 9종이 있고 각각 한 줄 설명이 있다(예: Paper "플러그인을 쓸 수 있고 가볍습니다").
- `arclight_asks_for_loader`: Arclight를 고를 때만 Forge, NeoForge, Fabric 선택이 나온다.
- `test_versions_hidden_until_enabled`: 처음에는 정식 버전만, "시험 버전도 보기"를 켜면 전부. 시험판 빌드에는 "시험판"이 붙는다.
- `lists_are_instant`: 응답하지 않는 네트워크에서도 종류를 고른 바로 다음 프레임에 버전과 빌드가 있다. "불러오는 중"은 처음 보는 버전의 빌드(`None`)에서만 나온다.
- `refresh_keeps_selection`: 고르는 중에 새 목록이 와도 고른 버전과 빌드, 스크롤 위치가 그대로다. 고른 빌드가 사라졌으면 최신으로 바꾸고 알린다.
- `old_list_shows_time`: 받은 지 하루가 넘었으면 "12월 26일 20:19에 받은 목록입니다".
- `folder_can_be_chosen`: "만들 폴더"의 기본은 구동기 설정이고, 바꾸면 이 서버에만 적용된다. 쓸 수 없는 폴더면 칸 아래에 알린다. OneDrive 안의 폴더면 "월드가 손상될 수 있어 다른 폴더를 권합니다"라고 알리되 막지는 않는다.
- `java_8_uses_adoptium`: 1.16.5를 고르면 Java 칸이 "자동 (Adoptium, Java 8)", 26.4.1이면 "자동 (Mojang, Java 25)". 1.16.5에서 Mojang을 직접 고르면 "Mojang의 Java 8은 2015년 버전이라 보안 수정이 없고 네트워크 사용량을 볼 수 없습니다"가 보인다.
- `eula_is_asked_when_making`: 화면에는 동의 칸이 없다. [서버 만들기]를 누르면 "Minecraft EULA에 동의하시겠어요?" 창이 뜨고, 링크는 `https://aka.ms/MinecraftEULA`다. [동의하고 만들기]를 눌러야 `eula_accepted: true`로 `install`을 부른다. [취소]나 Esc면 아무것도 부르지 않고 입력한 값이 그대로다. 다음 서버를 만들 때도 다시 묻는다. 창이 뜰 때 초점은 [취소]에 있어 Enter를 두 번 눌러도 동의가 되지 않는다.
- `spigot_warns_about_time`: Spigot → "이 PC에서 직접 만들기 때문에 처음에는 오래 걸립니다".
- `install_goes_to_downloads`: [서버 만들기]를 누르면 바로 다른 화면을 쓸 수 있고, 다운로드 아이콘에 진행이 보이며, 서버 줄에 `Wait` 점이 붙은 새 서버가 나온다. 그 서버를 누르면 단계와 진행, 취소가 보인다.
- `failure_keeps_the_form`: 실패한 작업에서 [고쳐서 다시 만들기]를 누르면 입력한 값이 그대로 있다.
- `existing_folder_mode`: 맨 위에서 "새로 만들기"와 "있는 폴더 추가"를 고른다. "있는 폴더 추가"에는 [폴더 고르기]와 "폴더를 옮기거나 복사하지 않고 그대로 씁니다"가 있다.
- `saved_folder_comes_back_in_one_step`: `Folder::Saved`면 서버 이름과 버전을 보여주고 [다시 추가]만 누르면 `relist`를 부른다.
- `found_values_are_filled_in`: `Folder::Server`면 알아낸 종류, 버전, 실행 파일이 채워져 있고 바꿀 수 있다. 이름의 기본값은 폴더 이름이다. 알아내지 못한 칸에는 "찾지 못했습니다. 직접 고르세요"가 보이고 고르기 전에는 [서버 추가]를 누를 수 없다.
- `eula_is_not_asked_when_already_accepted`: `eula_accepted`면 창 없이 추가하고, 아니면 [서버 추가]를 누를 때 새 서버와 같은 창이 뜬다. 버튼은 [동의하고 추가]다.
- `folder_errors_are_explained`: `NotAServer`는 "이 폴더에서 서버를 찾지 못했습니다. server.properties나 서버 jar가 있는 폴더를 고르세요", `UnsuitableFolder`는 "이 폴더는 서버로 추가할 수 없습니다. 서버 파일만 들어 있는 폴더를 고르세요".

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-manager --test add_server` / Expected: FAIL
- [ ] **Step 3: 구현** — 한 화면에 종류, 버전, 이름, 메모리를 차례로 두고, EULA는 만들 때 창으로 묻는다. 창의 모양은 `DESIGN.md`의 대화 상자를 따른다. 빌드는 "빌드 바꾸기"를 펼쳤을 때만 보인다. "만들 폴더"와 "Java"는 "더 보기"를 펼치면 나온다. 버전을 고르면 `refresh_builds`를 뒤에서 부른다.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: 눈으로 확인** — 종류 선택, EULA 창, 설치 중, 실패, 있는 폴더 추가 다섯 장을 찍는다.
- [ ] **Step 6: Commit** — `git commit -m "feat(manager): add server page"`

---

### Task 21: 설정 화면, 서버 삭제, 앱 설정

**Files:** Create: `crates/manager/src/pages/{settings,app_settings}.rs`; Test: `crates/manager/tests/settings.rs`

**Interfaces:**
- Consumes: `Backend::{config_files, read_config, save_config, save_config_raw, update, forget, trash, save_settings, probe_java}`, `schema::{field, common_fields}`

- [ ] **Step 1: 실패하는 테스트 작성**

- `one_tab_per_file`: Paper 26.4.1 자료 → "서버 실행", "게임", "Paper 전체", "Paper 월드", "명령어". 마우스를 올리면 파일 이름이 나온다. Vanilla면 "서버 실행"과 "게임"만.
- `tabs_appear_after_first_run`: `settings_ready`가 바뀌고 `bukkit.yml`이 생기면 탭이 더해지고, 보던 탭과 저장하지 않은 값은 그대로다.
- `basic_settings_before_first_run`: `settings_ready == false` → 기본 항목과 "서버를 처음 켜면 나머지 설정이 나옵니다".
- `paper_entries_use_file_comments`: 이름은 `enable-player-collisions`, 설명은 파일의 주석, 칸은 스위치.
- `raw_view`: "원문 보기"에서 고치고 저장하면 `save_config_raw`. 형식이 틀리면 "3번째 줄의 형식이 맞지 않습니다"이고 저장하지 않는다. `ChangedOnDisk`면 [새로 불러오기]를 권한다.
- `secret_is_hidden`: 비밀번호는 가려져 있고 눈 아이콘으로 본다.
- `only_existing_keys_are_shown`: 파일에 `pvp`가 없으면 "플레이어끼리 공격"이 없다.
- `change_count_and_undo`: 두 항목을 바꾸면 "바꾼 항목 2개, 저장한 뒤 다시 시작하면 적용됩니다". 되돌리면 "바꾼 항목이 없습니다". 원래 값으로 직접 돌려도 0개다.
- `save_while_running`: 저장 → `save_config`에 바꾼 항목만 가고 "저장했습니다. 다시 시작하면 적용됩니다".
- `invalid_value_blocks_save`: 포트 70000 → 칸 아래 "1부터 65535 사이로 적으세요", 저장을 누를 수 없다.
- `search_covers_every_file`: "설정 찾기"에 `spawn`을 적으면 모든 탭에서 이름, 원래 이름, 설명에 든 항목이 파일별로 묶여 나온다.
- `leaving_with_changes_asks`: 저장하지 않고 다른 메뉴 → "저장하지 않은 항목이 2개 있습니다"와 [저장], [버리기], [계속 고치기].
- `memory_and_jvm`: 메모리는 `server.json`에 저장된다. 잘못된 따옴표가 든 JVM 옵션은 저장할 수 없다.
- `custom_java_is_checked`: 고른 파일의 버전이 필요한 버전보다 낮으면 "이 서버에는 Java 25가 필요합니다. 고른 파일은 Java 8입니다".
- `delete_needs_stopped_server`: 켜져 있으면 삭제를 누를 수 없고 이유가 보인다.
- `delete_choices`: [목록에서 빼기]는 파일을 두고 "파일은 그대로 남습니다. 서버 추가에서 이 폴더를 고르면 다시 넣을 수 있습니다"라고 알린다. [휴지통으로 보내기]는 서버 이름과 폴더 위치가 든 확인 창 뒤에 `trash`를 부른다.
- `java_choice`: "자동"이면 "자동 (Mojang, Java 25)"처럼 실제 쓰는 것을 보여준다. 바꾸면 다음에 켤 때 받아서 쓴다.
- `app_settings_are_saved`: 창을 닫을 때의 동작, Java 제공처, 새 서버를 만들 폴더가 바로 저장되고 다시 열어도 그대로다.
- `servers_dir_change_affects_new_only`: 앱 설정에서 폴더를 바꿔도 이미 있는 서버는 그대로 보인다.

- [ ] **Step 2: 실패 확인** — Run: `cargo test -p mcsm-manager --test settings` / Expected: FAIL
- [ ] **Step 3: 구현** — 서버 이름, 메모리, Java, JVM 옵션, 서버 폴더, 삭제는 "서버 실행" 탭에 두고 `server.json`에 저장한다. 나머지 탭은 파일마다 하나다. "게임" 탭은 자주 쓰는 항목 다음에 모든 항목을 둔다. 항목이 수백 개인 파일이 있으므로 보이는 줄만 그린다. 서버 이름을 바꿔도 폴더 이름은 바꾸지 않는다. 구동기 설정에는 창을 닫을 때, Java, 새 서버를 만들 폴더, [기록 폴더 열기], 버전만 둔다.
- [ ] **Step 4: 통과 확인** — Expected: PASS
- [ ] **Step 5: 눈으로 확인** — 게임 탭, Paper 전체 탭, 원문 보기, 잘못된 값, 삭제 확인, 구동기 설정을 찍어 시안과 비교한다.
- [ ] **Step 6: Commit** — `git commit -m "feat(manager): settings, deletion and app settings"`

---

### Task 22: 실제 서버로 확인하고 마무리

**Files:** Create: `crates/core/tests/live.rs`, `README.md`, `docs/mojang-api-application.md`, `docs/verification/stage-1.md`

- [ ] **Step 1: 사용자 동의** — 실제 서버를 켜려면 Minecraft EULA 동의가 필요하고 수 GB를 받는다. 사용자에게 동의와 진행 여부를 묻는다. 답이 오기 전에는 다음 단계로 가지 않는다.

- [ ] **Step 2: 실제 테스트 작성** — `live.rs`의 모든 테스트는 `#[ignore]`이고 `MCSM_ACCEPT_EULA=yes`가 없으면 실패한다. 서버마다 다른 포트와 임시 폴더를 쓴다.

한 서버의 순서: 최신 지원 버전 설치 → `SettingsSource`와 항목 수 기록 → 켜기 → `Running` → `ping` 성공 → `say 안녕하세요`가 콘솔에 그대로 나옴 → `motd`를 "참나무 마을"로 저장 → 다시 시작 → `ping`의 소개 문구가 "참나무 마을" → 끄기 → 코드 0 → `server.properties`의 모르는 항목과 설명 줄이 그대로.

- `live_vanilla_1_12_2`(Java 8), `live_vanilla_1_20_1`(17), `live_vanilla_26_4_1`(25)
- `live_mojang_java`(8, 17, 21, 25), `live_adoptium_java`(8, 25)
- `live_paper`, `live_purpur`, `live_fabric`, `live_quilt`, `live_forge`, `live_neoforge`, `live_arclight`, `live_spigot`

- [ ] **Step 3: 실행**

Run: `MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --release --test live -- --ignored --test-threads=2`
Expected: 13개 PASS. 1.14 이상은 처음 켜기 전에 항목이 40개 이상이어야 한다. Spigot과 Arclight의 `SettingsSource`는 여기서 처음 확인하므로 결과를 설계 문서의 표에 더한다. 처음 켠 뒤 새로 생긴 설정 파일 이름도 적는다. Spigot 빌드는 따로 돌려도 된다. 실패한 종류는 이유를 적고 고친 뒤 그 종류만 다시 돌린다.

- [ ] **Step 4: 앱으로 직접 확인** — release로 만든 앱에서 Paper 서버를 추가하고 켠다. 설치 취소, 포트 겹침, 두 가지 창 닫기 동작, 인터넷을 끊고 처음 켜기, 다른 드라이브에 서버 만들기, 목록에서 뺀 서버를 다시 추가하기, 구동기 없이 만든 서버 폴더 추가하기, CPU와 메모리를 작업 관리자와 비교, 실제로 접속해 네트워크 값 확인, 파일을 지우고 되돌리기, 켜진 서버의 월드 지우기 시도, 작업 관리자에서 Java 강제 종료, 창 닫기와 다시 열기, 절전 후 곡선, 한글 입력기로 명령어 입력을 해본다. 결과와 스크린샷을 `docs/verification/stage-1.md`에 남기고, 확인하지 못한 항목은 그렇게 적는다.

- [ ] **Step 5: 문서** — `README.md`에 빌드 방법, 폴더 위치, 넣은 글꼴과 아이콘의 라이선스를 적는다. `docs/mojang-api-application.md`에는 5단계 런처의 로그인 승인 신청에 필요한 내용(앱 설명, 요청 권한, 신청 주소, Azure 앱 등록 순서)을 정리한다. 신청 자체는 사용자가 한다.

- [ ] **Step 6: 전체 확인** — Run: `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --release` / Expected: 모두 성공
- [ ] **Step 7: Commit** — `git commit -m "test: verify stage 1 against real servers"`

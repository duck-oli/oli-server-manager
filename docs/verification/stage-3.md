# 3단계 확인 기록

2026-12-29에 Windows 11 Pro, 메모리 16GB인 PC에서 실제 서버와 실제 Modrinth의 파일로 확인했습니다. 서버는 `127.0.0.1`에서 한 번에 하나씩, 메모리 1024~3072MB로 켰고 시험이 만든 임시 폴더를 썼습니다. PC는 다른 작업이 같이 돌고 있었으므로 시간은 대략의 값입니다.

```
MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --test live -- --ignored --test-threads=1 stage3::
MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --release --test live -- --ignored --exact stage3::a_hundred_and_fifty_mods
```

- 시험은 `crates/core/tests/live/stage3.rs`에 있고 이름을 정해 하나씩 돌릴 수 있습니다. 받은 파일은 시험끼리 쓰는 캐시 하나에 두고, `MCSM_LIVE_DIR`로 그 위치를 정합니다.
- 앱의 화면이 아니라 앱의 코어를 부릅니다. 서버를 켜는 순서는 앱과 같습니다(기다리던 것을 적용한 뒤 켜고, 켜지면 알려 줍니다).

## 고쳐야 할 것

**Modrinth에서 넣은 모드에는 “지형을 만드는 모드” 표시가 붙지 않습니다.** 그래서 그런 모드를 끄거나 지울 때 “월드가 이어지지 않을 수 있습니다.”를 묻지 않습니다.

| | |
|---|---|
| 한 일 | 월드가 있는 Fabric 26.4.1 서버에 Terralith 3.0.0(Modrinth 분류 `worldgen`)을 앱으로 넣고, Modrinth에 다시 확인 |
| 기대 | 목록의 Terralith가 지형을 만드는 모드로 표시됨 |
| 실제 | 표시 없음. 같은 파일을 앱의 기록을 지운 뒤(손으로 넣은 파일처럼) 다시 확인하면 표시가 붙음 |
| 원인 | 앱으로 넣으면 이름이 바로 적히는데(`content/change.rs`의 `Edit::Put`), 분류는 이름이 없는 파일에만 묻습니다(`content/list.rs`의 `ask_names`) |
| 로그 | `terralith … terrain false (Modrinth terralith …)`, 서버는 `- terralith 3.0.0+26.4`, `Found new data pack terralith, loading it automatically` |

데이터팩은 월드의 파일에서 지형을 읽으므로 맞게 표시됐습니다. 손으로 넣은 모드와 팩의 모드는 위의 길로 물으므로 해당하지 않는 것으로 보입니다(Terralith를 손으로 넣은 경우만 확인).

시험 `terrain_mod_on_a_made_world`는 이것 때문에 실패합니다.

## 작은 내용

모드와 플러그인은 “서버가 꺼진 채 넣기 → 켜기 → 켜진 채 업데이트(기다림) → 껐다 켜기 → 되돌리기 → 켜기”를 했습니다. 서버의 로그에 올라온 버전으로 확인했습니다.

| 서버 | 넣은 것 (같이 들어온 것) | 업데이트 | 결과 |
|---|---|---|---|
| Paper 26.4.1 | WildRTP GUI (WildRTP 4.2) | 1.8-beta.1 → 1.8 | 됨. 설정 폴더와 그 안의 파일은 그대로 |
| Fabric 26.4.1 | Lithostitched (Fabric API) | 2.0.8 → 2.0.9 | 됨 |
| NeoForge 26.4.1 | Double Doors (Collective) | 7.5 → 7.6 | 됨 |

셋 다 켜진 동안에는 폴더가 그대로이고 목록에 “기다림”이 보였으며, 되돌리면 업데이트 전의 파일이 됐습니다.

## 모드팩

낮은 버전으로 서버를 만들어 켜고 끈 뒤, 새 버전도 바꾸는 설정 파일 하나를 고치고 모드 하나를 더 넣고 업데이트했습니다. 켜 보고 되돌린 뒤 업데이트 전의 폴더와 파일 단위로 비교했습니다.

| 팩 | 버전 | 서버 | 업데이트 / 되돌리기 | 되돌린 직후 |
|---|---|---|---|---|
| Better than Wolves (Fabric, 모드 41) | 1.3.4 → 1.3.5 | 1.21.1, 로더 0.19.2 → 0.19.3 | 34초 / 16초 | 201개 파일, 다른 것 없음 |
| Optimized FPS (NeoForge, 모드 6) | 4.4.1 → 4.6.0 | 26.3 → 26.4.1 | 43초 / 18초 | 152개 파일, 다른 것 없음 |
| Zombie Invade 100 Days (파일에서 고른 서버팩 zip, Forge, 모드 80) | 2.0 → 2.1 | 1.20.1 | 59초 / 48초 | 2042개 파일, 다른 것 없음 |

- 비교에서 뺀 것: 되돌린 직후에는 `logs/`, `crash-reports/`, `debug/`와 월드의 `session.lock`. `server.json`은 키 순서를 무시하고 비교했습니다.
- 세 팩 모두: 고친 설정 파일은 새 팩의 것으로 바뀌고 이름이 알려졌으며, 고친 파일은 한 바이트도 다르지 않게 보관됐습니다. 더 넣은 모드는 그대로 남았습니다. 되돌리면 팩의 정보가 옛것이 되고 `.oli-contents.json`은 남지 않았습니다. 되돌린 뒤에도 켜졌습니다.
- 되돌린 뒤 켰다 끈 다음에는 `world/`, `.fabric/`, `usercache.json`, `usernamecache.json`, `server.properties`도 빼고 비교했습니다. 남은 차이는 서버가 스스로 만들거나 다시 쓴 설정입니다: Fabric은 `config/lithostitched.json`(새로), NeoForge는 `config/serilum/*.json`과 `data/serilum/cache/config/mod_toggles.json`(새로), Forge는 `config/chunky/config.json`과 총 설정의 백업(새로), `quark-common.toml`과 `sophisticatedcore-common.toml`(다시 씀).

### 팩에서 본 것

- **서버팩 zip은 고치지 않은 설정도 “고친 파일”로 알립니다.** 손으로 고친 것은 `sophisticatedcore-common.toml` 하나인데 `attributefix.json`, `quark-common.toml`까지 셋을 알리고 보관했습니다. 첫 켜기에서 Forge가 다시 쓴 것입니다. 잃는 것은 없습니다.
- **게임 버전이 바뀌는 업데이트에서 더 넣은 모드는 켜진 채 남습니다.** NeoForge 팩(26.3 → 26.4.1)에서 앱은 Double Doors와 Collective를 “26.3용”으로 표시했고, 그대로 켜면 `Mod collective requires minecraft 26.3`으로 켜지지 않았습니다. 둘 다 끄면 켜졌습니다(설계대로 알리기만 합니다).
- **팩이 가진 라이브러리가 낮으면 넣을 때 아무 말이 없습니다.** 서버팩(Collective 7.87)에 Double Doors 1.20.1-7.6(Collective 9.7 이상 필요)을 넣으면 필요한 것이 이미 있으므로 더 넣지도 알리지도 않고, 켜면 `Mod doubledoors requires collective 9.7 or above`로 멈춥니다. 앱은 그 바꾸기를 되돌리자고 했고 되돌리면 켜졌습니다.
- 되돌리면 그 업데이트가 보관한 파일의 목록은 비워집니다. 폴더가 업데이트 전과 같아지기 때문입니다.
- `just-optimized`는 만든 사람이 “클라이언트 전용”으로 표시한 팩이라 서버를 만들지 않았습니다.

## 업데이트 앞뒤의 백업

Better than Wolves 서버를 업데이트 전과 뒤에 통째로 백업하고, 차례로 되살렸습니다.

| 되살린 백업 | 앱이 말하는 팩 | 모드와 “팩의 것” | `.oli-contents.json` | 켜기 |
|---|---|---|---|---|
| 업데이트 전 | 1.3.4 | 그때와 같음 | 남지 않음 | 켜짐 |
| 업데이트 뒤 | 1.3.5 | 그때와 같음 | 남지 않음 | 켜짐 |

## 모드 150개

서버팩의 모드 80개와 다른 `.mrpack`의 모드 70개(합 240MB)를 한 서버의 `mods/`에 넣고 배포용(`--release`)으로 쟀습니다.

| 한 일 | 시간 | Modrinth에 보낸 요청 (한 요청에 적은 해시 수) |
|---|---|---|
| 묻기 전의 목록 (jar 150개를 읽음) | 1.5초 | 없음 |
| 처음 알아보기 | 1.7초 | 3 (`version_files` 150, `projects` 2번) |
| 처음 업데이트 찾기 | 0.8초 | 2 (`version_files/update` 127, 94) |
| 두 번째 알아보기, 업데이트 찾기 | 0.0초 | 없음 |
| 앱을 새로 연 뒤 알아보기 | 0.0초 | 없음 |

- 150개 모두 목록에 있었고, 143개를 Modrinth가 알았고, 50개에 새 버전이 있었습니다.
- 한 요청의 상한: 150개에 없는 해시 500개를 더해 650개를 앱의 클라이언트로 물었더니 알아보기와 업데이트 찾기 모두 500 + 150의 두 요청으로 나뉘었습니다. 500개를 넘는 요청은 없었습니다.

## 데이터팩과 지형

| 한 일 | 결과 |
|---|---|
| 월드를 만들기 전에 Continents를 넣고 켜기 | 새 월드의 `datapack list enabled`에 있음. 지형을 만든다고 표시 |
| 서버가 켜진 채 Players Drop Heads를 넣기 | 다음 켜기까지 기다림. 그동안 월드에 없음 |
| 다시 켜기 | 둘 다 켜져 있음 |
| 월드가 있는 서버에 Terralith(지형 모드)를 넣고 켜기 | 켜짐. 넣을 때의 경고는 없고(아래), 지형 표시는 위의 “고쳐야 할 것” |

**“기존 월드에 추가하기” 경고는 앱에 없습니다.** 설계에는 지형을 만드는 모드를 **끄거나 지울 때** 묻는다고만 되어 있고, 넣을 때의 경고는 설계와 화면 초안에도 없습니다. 이번에도 넣을 때 앱이 지형에 대해 알려 준 것은 없었습니다.

## 자동 시험이 맡는 것

도중에 강제로 끝난 때는 실제 서버 대신 자동 시험이 정해진 순간마다 끊어 확인합니다.

| 무엇 | 시험 |
|---|---|
| 내용 바꾸기 | `content_change.rs`의 `whenever_the_app_ends_all_is_changed_or_nothing` |
| 팩 업데이트와 되돌리기 | `packs.rs`의 `whenever_the_app_ends_the_server_has_the_old_pack_or_the_new_one` |
| 팩으로 서버 만들기(실패, 취소) | `packs.rs`의 `a_pack_that_fails_or_is_cancelled_leaves_nothing` |
| 코어 바꾸기 | `core_change.rs`의 `whenever_the_app_ends_the_folder_is_the_old_or_the_new_one`, `whenever_the_app_ends_the_notes_say_what_the_folder_holds` |
| 되살리기 | `restore_crash.rs`의 `whenever_it_ends_the_server_is_as_before_or_as_the_backup` |

해로운 팩:

| 무엇 | 시험 |
|---|---|
| 폴더 밖 경로, Windows 예약 이름, 겹치는 이름, 링크, 암호화, 크기와 개수의 상한, 틀린 목록 | `packs.rs`의 `harmful_packs_are_refused_whole` |
| 팩이 가져오면 안 되는 파일 | `packs.rs`의 `what_a_pack_may_not_bring_is_left_out`, `a_jar_in_the_folder_of_a_world_is_left` |
| 허용하지 않는 주소 | `packs.rs`의 `a_pack_from_an_address_that_is_not_allowed_is_refused` |
| 말한 길이와 다르게 풀리는 것, 읽은 뒤에 바뀐 팩, 폴더 밖을 가리키는 월드 이름 | `packs/read.rs`의 단위 시험 |

## 확인하지 못한 것

- 실제 게임으로 접속한 상태, 월드에서 지형이 실제로 어떻게 이어지는지
- 앱의 화면(팩과 내용의 화면은 화면 시험에만 있습니다)
- CurseForge의 파일과 팩
- 디스크가 가득 참, 파일을 다른 프로그램이 잡음, Windows 종료(자동 시험에만 있거나 없습니다)
- Quilt, Forge의 작은 모드, Purpur와 Spigot의 플러그인

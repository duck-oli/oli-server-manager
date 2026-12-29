# 설정 화면 정리 설계서

- 날짜: 2026-12-29
- 상태: 확정
- 시안: `docs/design/settings.html`. 2026-12-29에 사용자가 이대로 만들기로 했다.
- 들어가는 판: 1.0.0

## 왜

설정이 많아져 원하는 것을 찾기 어렵다. 게임 설정 85개가 자주 쓰는 11개 뒤에 이름 순서로만 늘어서 있고, 구동기 설정은 카드 아홉 장이 한 줄로 이어져 있다.

## 하지 않는 것

- 게임 규칙, 아무도 없으면 자동으로 끄기, 구동기를 켜면 이 서버도 켜기, 알림 고르기, 서버 아이콘 바꾸기, 디스코드 알림. 1.0.0 뒤에 하나씩 넣는다.
- 설정 파일을 읽고 쓰는 방식, 원문 보기, 저장 줄의 동작은 그대로다.
- 설명을 더 늘리지 않는다.

## 살펴본 방법

- **왼쪽 분류(고름):** 분류 이름이 늘 보이고, 분류가 늘어도 자리가 있다. 오른쪽 칸이 좁아져 글 칸은 이름 아래로 내린다.
- 지금 탭 안에 분류 제목만 더하기: 고칠 것이 적지만 여전히 길게 밀어야 한다.
- 분류를 탭으로 더하기: 파일 탭과 합치면 열두 개가 넘어 옆으로 넘친다.

## 서버 설정

- 위쪽 탭을 없애고 왼쪽에 목록(폭 168)을 둔다. 맨 위는 "설정 찾기", 그 아래로 **자주 쓰는 것, 서버 실행, 접속과 보안, 월드, 몹과 플레이, 성능, 고급**, 작은 제목 **서버 파일** 아래에 나머지 설정 파일(Paper 전체, Paper 월드, Bukkit …)이 지금 순서와 이름으로 나온다. 다른 설정 파일이 없으면 제목도 없다. `server.properties`에 보일 항목이 하나도 없으면(비었거나 읽을 수 없음) "게임"이 여기 나와, 까닭과 원문을 볼 수 있다.
- 처음 열면 "자주 쓰는 것"이다. `server.properties`를 읽을 수 없거나 링크로 연결되어 있으면 "서버 실행"이다. 코어나 Java를 고치러 온 때는 지금처럼 "서버 실행"이 열린다.
- "자주 쓰는 것"은 지금의 11개이고, 같은 항목이 제 분류에도 나온다. 값은 하나라 어느 쪽에서 고쳐도 같다.
- 파일에 없는 항목은 나오지 않는다. 보일 항목이 하나도 없는 분류는 목록에서 뺀다.
- 구동기가 모르는 항목은 "고급"의 맨 아래 "그 밖의 항목"에 나온다. 빠지는 항목은 없다.
- 파일에서 없어진 항목은 지금처럼 맨 위에 적고, 게임 설정의 어느 분류를 열어도 보인다.
- 찾기는 모든 설정을 한꺼번에 찾는다. 게임 설정은 분류 이름, 다른 파일은 파일 이름을 제목으로 묶고, 한 항목은 한 번만 나온다("자주 쓰는 것"으로는 묶지 않는다). 파일에 없는 "코어" 줄도 "서버 실행" 아래에서 "코어", "버전", "업데이트", 종류의 이름으로 찾는다(2026-12-30에 더함). 찾는 동안 고른 분류가 없고, 분류를 누르면 찾기를 끝낸다.
- [원문 보기]는 지금 자리에 있다. 게임 설정의 원문을 보는 동안에는 어느 분류를 눌러도 그 원문이다.
- 저장할 수 없는 값이 있는 분류에는 `fail` 점을 둔다. 다른 분류를 보고 있어도 어디를 고쳐야 하는지 알 수 있다.
- 스위치, 고르기, 숫자, 거리는 오른쪽 176에 두고, 글과 비밀번호와 목록은 이름 아래에 카드 폭으로 둔다. "서버 실행"의 입력도 같다.

### 분류

| 분류 | 작은 제목 | 항목 |
|---|---|---|
| 접속과 보안 | 접속 | server-port, max-players, motd, enable-status, hide-online-players, player-idle-timeout, accepts-transfers, server-ip |
| | 보안 | white-list, enforce-whitelist, online-mode, enforce-secure-profile, prevent-proxy-connections, log-ips, chat-spam-threshold-seconds, command-spam-threshold-seconds, rate-limit, enable-code-of-conduct |
| | 리소스 팩 | resource-pack, resource-pack-sha1, require-resource-pack, resource-pack-prompt, resource-pack-id, resource-pack-hash |
| 월드 | (없음) | level-name, allow-nether, spawn-protection, max-world-size, max-build-height |
| | 새 월드 | level-seed, level-type, generate-structures, hardcore, generator-settings, initial-enabled-packs, initial-disabled-packs |
| 몹과 플레이 | 플레이 | difficulty, gamemode, force-gamemode, pvp, allow-flight, announce-player-achievements, enable-command-block |
| | 몹 | spawn-monsters, spawn-animals, spawn-npcs |
| | 권한 | op-permission-level, function-permission-level |
| 성능 | (없음) | view-distance, simulation-distance, entity-broadcast-range-percentage, pause-when-empty-seconds, sync-chunk-writes, region-file-compression, network-compression-threshold, max-chained-neighbor-updates, max-tick-time, use-native-transport |
| 고급 | 원격 콘솔 | enable-rcon, rcon.port, rcon.password, broadcast-rcon-to-ops |
| | 관리 연결 | management-server-enabled, management-server-host, management-server-port, management-server-secret, management-server-tls-enabled, management-server-tls-keystore, management-server-tls-keystore-password, management-server-allowed-origins, status-heartbeat-interval |
| | 정보 조회 | enable-query, query.port |
| | 기타 | broadcast-console-to-ops, allowed-connection-ids, bug-report-link, status-contact-details, enable-legacy-status, key-rotation-period-seconds, previews-chat, text-filtering-config, text-filtering-version, snooper-enabled, debug, enable-jmx-monitoring |
| | 그 밖의 항목 | 위에 없는 모든 항목, 파일에 있는 순서로 |

## 구동기 설정

왼쪽 목록(폭 200)으로 나눈다. 찾기는 두지 않는다. 처음 열면 "일반"이다. 저장 버튼 없이 고르면 바로 적는 것은 그대로다.

| 분류 | 들어가는 것 |
|---|---|
| 일반 | 창을 닫을 때, Windows를 켤 때 구동기도 켜기, 성능 정보를 읽는 간격 |
| 서버 | **서버가 켜져 있으면 절전 막기**, 비정상 종료되면 다시 켜기, 켤 때 접속 주소 확인 |
| 백업 | 모든 서버의 백업 용량 제한 |
| Java와 폴더 | Java, 새 서버를 만들 폴더, Java 폴더, 캐시 폴더, 보관한 코어 |
| 정보 | 버전, 기록 폴더, 라이선스 |

새 버전이 있어 서버 줄의 구동기 설정 버튼에 파란 점이 있을 때는 "정보"에도 같은 점이 있다. 점이 있을 때 그 버튼으로 들어오면 "정보"가 열린다.

## 절전 막기

- 처음부터 켜져 있다. 전에 쓰던 설정 파일에 이 항목이 없어도 켜진 것으로 본다.
- 켜는 중, 켜짐, 끄는 중인 서버가 하나라도 있으면 Windows가 스스로 절전에 들어가지 않게 한다. 구동기 밖에서 켜져 있는 서버도 센다. 모두 꺼지거나 스위치를 끄면 바로 풀린다. 구동기가 끝나면 Windows가 푼다.
- 화면이 꺼지는 것은 막지 않는다. 사용자가 직접 절전을 누르거나 노트북을 덮는 것도 막지 않는다.
- Windows가 받아 주지 않으면 로그에만 적는다. 서버를 켜는 일은 막히지 않는다.

## 만드는 사람이 정할 것

왼쪽 목록 부품의 안쪽 구조, 시험을 나누는 방법.

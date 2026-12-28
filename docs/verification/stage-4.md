# 4단계 확인 기록

2026-12-29에 Windows 11 Pro, 메모리 16GB인 PC에서 실제 서버로 확인했습니다. 서버는 `127.0.0.1`에서 한 번에 하나씩 메모리 1024MB로 켰고, 시험이 만든 임시 폴더를 썼습니다. Geyser도 `127.0.0.1`에만 열었습니다. 접속한 사람은 없습니다. 이름은 실제 계정인 Notch, jeb_, Dinnerbone과 지어낸 이름을 썼습니다.

앱이 묻는 Mojang, ipify.org는 `127.0.0.1`의 대역이 답했고, mcstatus.io는 묻지 않았습니다. 서버와 플러그인은 스스로 바깥에 묻습니다(이름의 계정 번호, Floodgate의 이름 찾기, EssentialsX의 버전 확인 등). 플러그인은 만든 곳(Modrinth, GeyserMC)에서 받아 해시를 확인했습니다.

```
MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --test live -- --ignored --test-threads=1 stage4::
```

- `MCSM_LIVE_DIR`로 임시 폴더를 정합니다. 시험은 하나씩 따로 돌릴 수 있습니다.
- 버전: Vanilla 1.20.1, 26.3, 26.4.1, Paper 26.4.1 build 93(시험판), Fabric 26.4.1(로더 0.20.1), Arclight 26.1.2(Forge, 시험판)와 1.21.1(NeoForge), EssentialsX 2.22.1, Geyser 2.13.0 build 1358, Floodgate 2.2.5 build 143.

## 앱이 잘못하는 것

앱은 고치지 않았습니다.

### 1. Arclight 26.1.2: 켜진 서버에서 아무것도 바뀌지 않습니다

- **한 일:** 켠 서버에 OP, 화이트리스트(넣기, 켜기), 밴, IP 밴을 앱으로 넣었습니다. 앱은 Arclight에 `minecraft:`를 붙인 명령어를 보냅니다.
- **기대:** 명단 파일이 바뀝니다.
- **일어난 일:** 모두 `NotTaken`이었고 파일은 그대로였습니다. 서버는 아무 말도 하지 않습니다(`said: []`). `minecraft:`가 붙은 명령어를 모두 그냥 버립니다. 붙이지 않은 명령어는 됩니다.
- **기록:** 같은 서버에서 번갈아 쳤을 때

  ```
  minecraft:op Notch                     (아무 말 없음, ops.json 그대로)
  op jeb_
  [06:41:26 INFO]: Made jeb_ a server operator
  minecraft:list                         (아무 말 없음)
  list
  [06:41:42 INFO]: There are 0 of a max of 20 players online:
  ```

- **범위:** Arclight 1.21.1(NeoForge)은 두 형태가 모두 되고, 앱이 보내는 형태로 OP를 뺐습니다. 26.1.2는 Forge 로더만 봤습니다. 명단 파일을 고치는 꺼진 서버의 길은 26.1.2에서도 됐습니다. 내보내기(`minecraft:kick`)도 같은 형태라 같을 것으로 보이며 접속한 사람이 없어 확인하지 못했습니다.

### 2. 정품 인증을 끈 서버: 켜진 동안 처음 보는 이름에 권한을 줄 수 없습니다

- **한 일:** `online-mode=false`인 켠 서버에서 처음 보는 이름 `mcsm_Nobody_3`과 `Dinnerbone`에 앱으로 OP를 줬습니다. 앱은 서버가 쓸 번호를 `OfflinePlayer:<이름>`으로 셉니다.
- **기대:** OP가 됩니다.
- **일어난 일:** Vanilla 1.20.1, 26.4.1과 Fabric 26.4.1에서 `NotTaken`이었습니다. 잘못 들어간 항목은 앱이 도로 빼서 남지 않았습니다.
  - 대문자가 든 이름은 게임이 소문자로 바꿔 다른 번호를 줍니다.
  - Mojang에 있는 이름은 게임이 그 계정의 번호를 줍니다.
- **기록:** (26.4.1)

  ```
  op mcsm_Nobody_2
  [Server thread/WARN]: Couldn't find profile with name: mcsm_nobody_2
  [Server thread/INFO]: System chat: Made mcsm_nobody_2 a server operator
  op Dinnerbone
  [Server thread/INFO]: System chat: Made Dinnerbone a server operator
  deop Dinnerbone
  [Server thread/INFO]: System chat: Made Dinnerbone no longer a server operator
  ```

- **범위:** Paper 26.4.1은 적은 그대로의 이름과 앱이 센 번호를 써서 둘 다 됐습니다. Arclight 26.1.2도 게임은 소문자로 바꿉니다(`mcsm_nobody_2`). 그 서버에서 앱의 길은 1번 때문에 따로 보지 못했습니다. 접속한 적이 있는 사람은 서버가 아는 번호를 쓸 것으로 보이며 확인하지 못했습니다. 서버를 끄고 파일을 고치는 길은 됐습니다.
- 화면에는 "서버가 받아들이지 않았습니다"와 서버의 말이 나옵니다. 26.4.1과 Fabric에서 대문자가 든 이름이면 그 말이 Java의 오류 줄입니다.

## 명단: 켠 채, 끈 채, 다시 켜서

| 한 일 | Vanilla 1.20.1 | Vanilla 26.4.1 | Paper | Fabric | Arclight 26.1.2 |
|---|---|---|---|---|---|
| 켠 서버: OP, 화이트리스트, 밴, IP 밴을 넣고 빼고 [되돌리기], 스위치 | 됨 | 됨 | 됨 | 됨 | 위 1번 |
| 그 뒤 끄고 다시 켜서 | 그대로 | 그대로 | 그대로 | 그대로 | — |
| 꺼진 서버: 같은 일 | 됨 | 됨 | 됨 | 됨 | 됨 |
| 앱이 고친 파일로 켜고 다시 켜서 | 그대로 | 그대로 | 그대로 | 그대로 | 그대로 |
| OP 단계를 설정의 2로 | 됨 | 됨 | 됨 | 됨 | 앱이 적은 2를 게임이 지킴 |
| 지어낸 이름(정품 인증 켬) | 앱도 게임도 없다고 함 | 〃 | 〃 | 〃 | 앱은 없다고 함 |

- 명령어가 명단 파일에 나타나는 데 0.1~0.9초가 걸렸습니다.
- 켠 서버에 앱이 보내는 이유의 `@`는 `＠`로 들어갔고, 파일을 고칠 때는 적은 그대로였습니다.
- OP 단계 2인 사람을 뺀 것은 서버의 단계가 4이면 명령어로 되돌릴 수 없어 [되돌리기]가 없습니다(설계대로).

## 명단 파일의 모양

다섯 종류 모두 같습니다. 두 칸 들여쓰기의 배열이고 항목의 순서는 다음과 같습니다.

| 파일 | 항목 |
|---|---|
| `ops.json` | `uuid`, `name`, `level`, `bypassesPlayerLimit` |
| `whitelist.json` | `uuid`, `name` |
| `banned-players.json` | `uuid`, `name`, `created`, `source`, `expires`, `reason` |
| `banned-ips.json` | `ip`, `created`, `source`, `expires`, `reason` |

- 빈 파일에 앱이 적은 모양은 게임이 적는 모양과 같고, 게임이 목록을 다시 적어도 앱의 항목은 `created`를 빼고 한 글자도 바뀌지 않았습니다.
- `created`는 앱이 `+0000`으로 적고, 게임은 다시 적을 때 이 PC의 시간대(`+0900`)로 바꿉니다. 같은 때를 가리킵니다.
- `source`는 앱이 앱 이름, 콘솔의 명령어가 `Server`, EssentialsX의 `ban`이 `Console`로 적습니다.

## 화이트리스트의 기본값

26.3과 26.4.1 모두 새 서버가 `white-list=true`입니다(`enforce-whitelist=false`). 앱이 설치한 직후에도, 첫 켜기 뒤에도, 그 줄을 지우고 켜도, 설정이 거의 없이 켜도 게임이 `true`를 적었습니다. 1.20.1은 `false`입니다. 앱의 `whitelist_by_default`가 말하는 것과 같습니다.

## EssentialsX가 있는 Paper

- `minecraft:`를 붙인 `ban`, `pardon`, `op`, `deop`, `whitelist add|remove|on|off`, `ban-ip`, `pardon-ip`는 모두 바닐라의 명단을 고쳤고, 앱의 길(넣기, 빼기, 되돌리기, 스위치)도 됐습니다.
- 붙이지 않은 `ban`과 `pardon`은 EssentialsX의 것이 받습니다. `op`은 게임의 것입니다.

## IP 밴과 바로 적히는지

- `ban-ip`는 0.1초, `ban`, `whitelist add`, `op`은 1초 안에 파일에 있었습니다. 서버를 강제 종료해도 그대로였습니다.
- `ban-ip 2001:db8::1`(IPv6)은 게임이 읽지 못하고, 접속해 있지 않은 이름의 `ban-ip`는 "Invalid IP address or unknown player"입니다. 파일은 그대로입니다.

## Geyser와 Floodgate

설정은 처음부터 `127.0.0.1`로 적어 Geyser가 전부 다시 쓰게 했습니다.

| 설정 | 앱이 읽은 포트 | 실제로 연 것 | RakNet 핑(Bedrock 확인) |
|---|---|---|---|
| `nethernet`(기본) | TCP P, UDP P | TCP P. UDP P는 접속 전에는 열지 않음 | 답 없음 |
| `both`, `webrtc-port` Q | TCP P, UDP P, UDP Q | TCP P, UDP P(RakNet). UDP Q는 접속 전에는 열지 않음 | P에서 답함, Q는 답 없음 |

- 앱은 `nethernet`만일 때 Bedrock을 묻지 않고(`bedrock_ping` 없음) `both`일 때 P를 묻습니다. 실제와 같습니다. mcstatus.io에 묻지는 않았고 같은 핑을 이 PC에서 보냈습니다.
- 켜진 Geyser의 TCP 포트를 같은 설정의 다른 서버가 켜기 전에 알 수 있었습니다(Windows의 표에서 `java.exe`, 앱의 켜진 서버에서는 서버 이름으로 TCP와 UDP 모두).
- NetherNet의 UDP는 접속 전에는 열려 있지 않아, 앱 밖에서 켜 둔 Geyser와 겹치는 것은 TCP로만 알 수 있습니다.
- Geyser는 `address`가 `127.0.0.1`이면 NetherNet으로는 접속할 수 없다고 경고합니다(시험에서는 상관없습니다).
- **Floodgate의 `.` 이름은 접속 없이 생기지 않았습니다.** `fwhitelist add`는 지어낸 이름을 못 찾고, `minecraft:whitelist add .이름`은 "That player does not exist"입니다. 앱도 본 적 없는 `.` 이름은 번호를 알 수 없다고 답합니다(`StartFirst`). 접속한 뒤의 이름은 확인하지 못했습니다.

## 켤 때 주소 확인, 포트가 겹침

켠 Vanilla 26.4.1의 실제 프로세스에 대해 `Lookout`을 불렀습니다.

- 확인한 적이 없는 서버는 아무것도 묻지 않았습니다.
- 바깥 주소가 다르면 새 주소와 포트를 알리고 ipify의 대역에만 한 번 물었습니다. 같으면 알리지 않았습니다.
- 이 PC의 공유기 안 주소가 다르면 알렸고, 스위치가 꺼져 있으면 아무것도 묻지 않았습니다.
- Geyser의 포트를 시험 자신이 잡고 있으면 TCP와 UDP 모두 켜기 전에 알렸고, 게임 포트(TCP)는 거기 넣지 않았습니다.
- 앱 화면이 서버를 켠 뒤 `Lookout`을 부르는 길은 단위 시험에만 있습니다. 이 PC 안에서만 접속되는 `server-ip`의 서버는 앱이 보지 않아, 진짜 서버를 `127.0.0.1`로 켠 채로는 앱의 길을 볼 수 없습니다.

## 확인하지 못한 것

- Windows 방화벽의 진짜 규칙, 규칙을 끄기, Windows의 확인 창
- 공유기의 포트포워딩, 밖에서 접속
- ipify.org와 mcstatus.io에 진짜로 묻기
- 화면의 풍선 알림
- 게임으로 접속한 상태: 내보내기, "IP도 밴", 접속 중인 사람의 `ban-ip`, Bedrock 클라이언트, Floodgate의 이름
- Purpur, Spigot, Forge, NeoForge, Quilt의 명단
- Arclight 26.1.2의 NeoForge·Fabric 로더, 26.1 전 Arclight의 나머지 길
- 도메인을 적은 때

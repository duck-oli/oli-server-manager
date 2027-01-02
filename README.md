# oli server manager

친구들과 하는 마인크래프트 서버를 내 PC에서 쉽게 열고 관리하는 Windows 앱입니다. 서버 파일과 Java를 받아 주고, 켜고 끄고, 콘솔과 성능을 보고, 설정을 고칩니다.

화면과 이 글에서는 이 앱을 "구동기"라고도 부릅니다.

> **NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.**
>
> 공식 마인크래프트 제품이 아닙니다. Mojang이나 Microsoft의 승인을 받지 않았고 두 회사와 관련이 없습니다.

## 지금 되는 것

버전은 1.3.1입니다. 친구가 쓰는 런처는 버전과 릴리스가 따로이고, 코드는 이 저장소에 함께 있습니다.

| 단계 | 내용 | 상태 |
|---|---|---|
| 1 | 서버 설치, 실행, 콘솔, 성능, 파일, 설정 | 됨. 실제 서버로 확인함 |
| 2 | 백업과 예약 | 됨. 실제 서버로 확인함 |
| 3 | 모드, 플러그인, 데이터팩, 모드팩 | 됨. 실제 서버와 Modrinth로 확인함. CurseForge의 파일과 팩은 아직 확인하지 않음 |
| 4 | 유저(OP, 화이트리스트, 밴)와 집 밖에서 접속 | 됨. 실제 서버로 확인함. 공유기, 진짜 방화벽 규칙, 게임 접속은 아직 확인하지 않음 |
| 5 | 친구가 쓰는 런처(oli launcher) | 됨. 다른 인터넷에 있는 친구의 PC로는 아직 확인하지 않음 |

실제 서버로 확인한 결과와 확인하지 못한 것은 [docs/verification/stage-1.md](docs/verification/stage-1.md), [docs/verification/stage-2.md](docs/verification/stage-2.md), [docs/verification/stage-3.md](docs/verification/stage-3.md), [docs/verification/stage-4.md](docs/verification/stage-4.md)에 적습니다.

1단계에 들어 있는 것:

- **서버 만들기:** Vanilla, Paper, Purpur, Spigot, Fabric, Quilt, Forge, NeoForge, Arclight. 맞는 Java도 함께 받습니다. Spigot은 PC에서 직접 만들기 때문에 처음에는 오래 걸립니다.
- **서버 불러오기:** 쓰던 서버 폴더를 옮기지 않고 그 자리에서 씁니다.
- **현황:** 켜기, 끄기, 다시 시작, 콘솔과 명령어, 접속자, 같은 공유기 안에서 쓰는 접속 주소.
- **성능:** 서버가 쓰는 CPU, 메모리, 네트워크의 최근 기록과 서버 폴더 크기. 서버가 도는 동안의 값은 1분에 한 줄씩 서버 폴더의 `performance\날짜.csv`에 30일 동안 남아 Excel 등에서 볼 수 있습니다.
- **파일:** 서버 폴더를 보고 고칩니다. 지운 파일은 휴지통으로 가고, 휴지통을 쓸 수 없는 드라이브에서는 완전히 지울지 먼저 묻습니다.
- **설정:** `server.properties`와 서버 종류마다 있는 설정 파일. 모드와 플러그인이 만든 설정 파일은 파일 화면에서 엽니다.

- **업데이트:** 새 버전이 나오면 구동기 설정에 점이 생깁니다. [업데이트]를 누르면 받아서, 서버가 모두 꺼진 뒤에 바꾸고 다시 켭니다. 새 버전이 켜지지 않으면 쓰던 버전으로 돌아옵니다.

1단계 뒤에 더한 것:

- **백업:** 손으로 또는 정해 둔 간격으로 백업하고, 월드만이나 서버 전체를 되살립니다.
- **예약:** 정해 둔 때에 서버를 켜고, 끄고, 다시 시작하고, 백업하고, 명령어와 메시지를 보냅니다. 구동기가 켜져 있어야 합니다. 구동기 설정에서 켜면, 비정상 종료된 서버를 다시 켭니다.
- **코어 바꾸기:** 서버 메뉴의 [코어 바꾸기]나 서버의 설정에 있는 "코어" 줄에서 종류, 버전, 빌드를 바꿉니다. 먼저 서버 전체를 백업하고, 켜져 있으면 저장하고 끕니다. 마지막으로 바꾼 것은 "코어" 줄에서 되돌립니다. 되돌리면 그 뒤에 플레이한 내용은 사라집니다.
- **보관한 코어:** 받아 둔 서버 파일은 캐시 폴더에 두었다가 같은 것이 필요할 때 씁니다. 30일 동안 쓰지 않으면 지웁니다. 구동기 설정에서 개수와 크기를 보고 비웁니다.
- **서버 복사:** 서버의 설정이나 서버 메뉴에서, 월드, 콘텐츠, 서버 설정, OP와 화이트리스트처럼 고른 것만 담아 새 서버를 만듭니다. 원래 서버의 파일은 읽기만 합니다.

3단계에 들어 있는 것:

- **콘텐츠:** "콘텐츠" 화면에서 모드, 플러그인, 데이터팩을 Modrinth에서 찾아 넣고, 업데이트하고, 끄고, 지웁니다. 필요한 다른 모드도 함께 넣습니다. 서버가 켜져 있으면 다음에 켤 때 바뀝니다. 마지막으로 바꾼 것은 되돌립니다.
- **모드팩:** Modrinth의 팩이나 가지고 있는 팩 파일로 서버를 만들고, 새 버전으로 바꾸고, 바꾸기 전으로 되돌립니다. 직접 고친 설정 파일은 따로 보관합니다.
- **CurseForge:** [CurseForge 열기]로 웹 페이지에서 받은 파일을 앱이 알아보고 넣을지 묻습니다.
- **월드:** 서버에 있는 월드를 보고, 쓸 월드를 고르고, 지웁니다.

4단계에 들어 있는 것:

- **유저:** "유저" 화면에서 OP, 화이트리스트, 밴, IP 밴을 보고 고치고, 접속 중인 사람을 내보냅니다. 서버가 켜져 있으면 명령어를 보내고, 꺼져 있으면 서버의 명단 파일을 고칩니다. 파일에서는 고치는 사람의 항목만 바뀝니다. 정품 인증이 켜진 서버에 새 이름을 더할 때는 Mojang에서 계정 번호를 찾습니다.
- **연결:** "연결" 화면에서 친구에게 줄 주소를 알아내고, [확인]을 누르면 밖에서 접속되는지 묻습니다. 한 번 동의하면 켜져 있는 서버를 앱이 스스로도 확인합니다. 접속되지 않으면 서버 설정, Windows 방화벽, 공유기 순서로 볼 것을 보여줍니다. 방화벽은 [허용하기]를 누르면 Windows의 관리자 확인을 거쳐 이 서버의 Java와 포트를 여는 규칙을 넣습니다. 앱 자체는 관리자 권한으로 돌지 않습니다.
- **열 포트:** 서버 포트와 음성 채팅, Geyser, 웹 지도(설정 파일에서 읽음), 직접 더한 포트를 TCP/UDP까지 보여줍니다. 웹 지도는 따로 열겠다고 해야 목록에 듭니다. 친구에게 보이는 서버에는 런처를 쓰는 친구가 들어오는 UDP 포트("친구 연결")도 나오고, 이 포트는 열지 않아도 됩니다. 내 도메인이나 DDNS 주소를 적어 둘 수 있습니다.
- **켤 때:** [확인]으로 인터넷 주소를 알아낸 적이 있는 서버를 켜면 접속 주소가 바뀌었는지 보고 알립니다. 10분 안에 다시 켜면 조금 늦게 알릴 수 있습니다. 구동기 설정에서 끌 수 있습니다. 손으로 [켜기]를 누를 때 다른 서버나 프로그램이 서버의 다른 포트를 쓰고 있으면 먼저 묻습니다.

그 밖에:

- 접속자가 있으면 [끄기]와 [다시 시작]이 먼저 묻습니다.
- "서버가 켜져 있으면 절전 막기"를 구동기 설정에서 켜고 끕니다.
- 서버, Java, 캐시, 백업을 둘 새 폴더에 관리자 권한이 필요하면 Windows에 묻고, 고른 폴더에만 권한을 줍니다. 드라이브 바로 아래나 `Program Files` 안의, 없거나 비어 있는 폴더 하나에만 합니다.

아직 안 되는 것 중 미리 알아 둘 것:

- 공유기 포트를 자동으로 열어 주지 않습니다. "연결" 화면의 안내를 보고 직접 엽니다.
- 정품 인증을 끈 서버(Paper, Purpur는 빼고)는 켜져 있는 동안 처음 들어오는 이름에 OP, 화이트리스트, 밴을 주지 못할 때가 있습니다. 서버를 끄고 주면 됩니다.

## 필요한 것

- Windows 10이나 11, 64비트
- 인터넷: 서버와 Java를 받을 때
- 서버에 줄 메모리와 디스크 공간. 서버 종류와 모드에 따라 다릅니다.

Java는 따로 설치하지 않아도 됩니다. 앱이 받아서 따로 두고, PC에 설치된 Java는 바꾸지 않습니다.

## 설치하기

1. [릴리스](https://github.com/duck-oli/oli-server-manager/releases)에서 `oli-server-manager-setup.exe`를 받아 켭니다. 관리자 권한은 필요 없습니다.
2. 폴더 하나를 고릅니다. 기본은 `%USERPROFILE%\oli server manager`이고, 바꾸지 않아도 됩니다. 그 안에 구동기는 `app`, 새 서버는 `servers`, Java는 `java`, 캐시 파일은 `cache` 폴더에 둡니다. 폴더에 있던 다른 파일은 그대로입니다.

- 설치 파일에 인증서 서명이 없어 Windows가 막을 수 있습니다. 릴리스에 적힌 SHA-256과 같은지 보려면 PowerShell에서 `Get-FileHash oli-server-manager-setup.exe`를 입력합니다. 같으면 [추가 정보], [실행]을 누릅니다.
- Windows의 관리자 권한 창은 앱에서 그 권한이 필요한 버튼을 누른 바로 뒤에 나올 때만 [예]를 누르세요. 그 창에는 폴더 이름이 나오지 않습니다.
- 앱을 exFAT 드라이브에 설치하면 방화벽의 [허용하기]와 폴더 권한 주기를 쓸 수 없습니다.
- 여러 사람이 계정을 따로 쓰는 PC에서는 제안하는 폴더를 그대로 쓰세요. 다른 드라이브에 만들어 둔 폴더 안에 설치하면 다른 계정이 그 폴더를 바꿔치기할 수 있습니다.
- 이미 설치한 PC에 다시 설치하거나 새 버전을 설치하면 폴더를 묻지 않고, 모두 있던 자리에 그대로 둡니다. 구동기가 켜져 있으면 먼저 끝내야 합니다.
- 고른 폴더에 `java`나 `cache` 폴더가 이미 있고 비어 있지 않으면 쓰지 않고 알려 줍니다.
- Java와 캐시 폴더는 나중에 구동기 설정에서 따로 바꿉니다. 고른 곳 안의 `java`, `cache` 폴더를 씁니다. 서버를 모두 끄고 바꾸면 받아 둔 것을 옮기고 구동기가 다시 켜집니다.
- 고른 폴더가 있는 드라이브가 없으면 서버를 켜거나 만들 수 없습니다. 다른 곳에 새로 받지 않습니다.

## 직접 빌드하기

두 가지가 필요합니다.

- [Rust](https://rustup.rs): `rustup`으로 설치합니다. 맞는 버전은 `rust-toolchain.toml`에 적혀 있어 저절로 받습니다.
- [Visual Studio Build Tools](https://visualstudio.microsoft.com/ko/downloads/): 설치할 때 "C++를 사용한 데스크톱 개발"을 고릅니다. Windows SDK가 함께 들어갑니다.

저장소 폴더에서 터미널을 열고 입력합니다. 처음에는 오래 걸립니다.

```
cargo build --release
```

다 되면 이 파일을 켭니다.

```
target\release\mcsm-manager.exe
```

이 파일 하나에 글꼴과 아이콘이 모두 들어 있어 다른 폴더로 옮겨도 됩니다. 다른 PC에서 `VCRUNTIME140.dll`이 없다고 나오면 그 PC에 [Visual C++ 재배포 가능 패키지(x64)](https://learn.microsoft.com/ko-kr/cpp/windows/latest-supported-vc-redist)를 설치하세요.

구동기는 하나만 켜집니다. 켜져 있을 때 다시 켜면 먼저 켠 창이 앞으로 나옵니다.

### 구경만 하기

```
target\release\mcsm-manager.exe --demo
```

꾸며 낸 서버로 화면만 보여줍니다. 디스크와 인터넷을 쓰지 않고 진짜 서버도 켜지 않습니다. `--demo empty`는 서버가 없는 처음 화면, `--demo add`는 서버 추가 화면입니다.

## Minecraft EULA

서버를 켜려면 [Minecraft EULA](https://aka.ms/MinecraftEULA)에 동의해야 합니다. 동의는 서버를 여는 사람이 직접 합니다. 앱은 서버를 만들거나 복사할 때마다 묻고, 동의 버튼을 직접 눌렀을 때만 그 서버의 `eula.txt`에 `eula=true`를 적습니다. 추가한 폴더에 이미 동의가 적혀 있으면 다시 묻지 않습니다.

## 저장하는 곳

| 무엇 | 어디 |
|---|---|
| 구동기 | 설치할 때 고른 폴더의 `app` |
| 서버 | 고른 폴더의 `servers\<서버 이름>`. 구동기 설정에서 바꿀 수 있고, 서버마다 다른 폴더를 고를 수도 있습니다 |
| 서버의 이름, 메모리, Java 선택 | 서버 폴더의 `server.json` |
| 서버의 기록 | 서버 폴더의 `logs` |
| 앱 설정과 서버 목록 | `%LOCALAPPDATA%\mc-server-manager\state` |
| "연결"의 확인 결과, 바깥 주소, 도메인 | `%LOCALAPPDATA%\mc-server-manager\state`의 `connection` 폴더와 `connection-told.json`. 서버 폴더에는 두지 않고, 서버를 지우면 함께 지웁니다 |
| 앱의 기록 | `%LOCALAPPDATA%\mc-server-manager\logs`. 오늘 것은 `app.log`이고 지난 기록은 14개까지 남깁니다 |
| 받은 Java | 고른 폴더의 `java` |
| [라이선스 보기]로 연 글 | `%LOCALAPPDATA%\mc-server-manager\THIRD-PARTY-NOTICES.txt` |
| 버전 목록과 임시 파일 | 고른 폴더의 `cache` 안의 `cache`, `tmp`, `buildtools` |
| 네트워크를 재는 도구 | `%LOCALAPPDATA%\mc-server-manager\agent` |

직접 빌드한 파일은 서버를 `%USERPROFILE%\MinecraftServers`에, Java와 캐시 파일을 `%LOCALAPPDATA%\mc-server-manager`에 둡니다. 0.1.0을 설치했던 PC는 그때의 자리를 그대로 씁니다. Java와 캐시 폴더의 이름도 `oli-server-manager-java`, `oli-server-manager-cache` 그대로입니다.

`%USERPROFILE%`과 `%LOCALAPPDATA%`는 탐색기 주소 칸에 그대로 넣으면 열립니다. Windows 사용자 이름에 한글이나 띄어쓰기가 있으면 Spigot을 만들거나 네트워크를 잴 때 `%ProgramData%\mc-server-manager`도 쓸 수 있습니다.

다른 PC에서 쓰던 디스크나 Windows를 새로 설치하기 전의 폴더에 쓸 수 없으면, 먼저 명령 프롬프트를 그냥 열고 `whoami`를 입력해 내 계정 이름을 봅니다. 그다음 명령 프롬프트를 관리자 권한으로 열고, 폴더 경로와 `PC이름\내계정`을 바꿔 두 줄을 입력합니다.

```
icacls "D:\내 서버" /setowner "PC이름\내계정" /L
icacls "D:\내 서버" /grant "PC이름\내계정:(OI)(CI)F" /L
```

대부분 다시 쓸 수 있게 됩니다. 서버 폴더와 백업 폴더마다 따로 하고, 내가 만든 폴더에만 쓰세요.

### 제거하기

Windows 설정의 "설치된 앱"에서 "oli server manager"를 제거합니다. 서버와 구동기를 먼저 끕니다. 함께 지울 것을 고를 수 있습니다.

- **Java와 캐시 파일:** 처음에 골라져 있습니다.
- **설정, 서버 목록, 기록:** 처음에는 골라져 있지 않습니다. 남겨 두면 다시 설치했을 때 이어서 씁니다.

서버와 월드는 지우지 않습니다. 고른 폴더에 있던 다른 파일도 그대로 둡니다. 설치할 때 고른 폴더는 비어 있을 때만 함께 없어집니다. `/VERYSILENT`로 묻지 않고 제거하면 구동기만 지웁니다.

직접 빌드한 파일은 그 파일만 지우면 됩니다. 위 폴더는 남습니다.

### 서버를 지우면 남는 것

- **"목록에서 빼기":** 폴더는 그대로 남습니다. "서버 불러오기"로 다시 넣을 수 있습니다.
- **"휴지통으로 보내기":** 월드까지 폴더가 통째로 휴지통에 갑니다.

## 인터넷으로 묻는 것

앱을 켤 때와 켜 있는 동안 1시간마다 아홉 종류의 버전 목록을 새로 받습니다. 이 앱의 새 버전은 켤 때와 하루에 한 번 확인하고, [업데이트]를 눌러야 받습니다. 받은 버전은 만든 사람의 서명이 맞을 때만 씁니다. 서버 파일과 Java는 서버를 만들거나 켤 때 필요하면 받습니다.

| 누구에게 | 무엇을 |
|---|---|
| Mojang (`piston-meta.mojang.com`, `piston-data.mojang.com`, `launcher.mojang.com`) | 버전 목록, Vanilla 서버, Java |
| Adoptium (`api.adoptium.net`, `github.com`) | Java |
| PaperMC (`fill.papermc.io`, `fill-data.papermc.io`) | Paper |
| Purpur (`api.purpurmc.org`) | Purpur |
| SpigotMC (`hub.spigotmc.org`) | Spigot을 만드는 BuildTools |
| Fabric (`meta.fabricmc.net`, `maven.fabricmc.net`) | Fabric |
| Quilt (`meta.quiltmc.org`, `maven.quiltmc.org`) | Quilt |
| Forge (`files.minecraftforge.net`, `maven.minecraftforge.net`) | Forge |
| NeoForge (`maven.neoforged.net`) | NeoForge |
| GitHub (`api.github.com`, `github.com`) | Arclight, 이 앱의 새 버전, 모드팩이 이곳에 있다고 적은 파일 |
| Modrinth (`api.modrinth.com`, `cdn.modrinth.com`) | 모드, 플러그인, 데이터팩, 모드팩. 찾는 말과 고른 분류, 서버의 종류와 버전, 프로젝트와 버전의 번호, 파일의 해시, 받을 파일과 그림의 주소를 보내고 파일은 보내지 않습니다 |
| GitHub (`raw.githubusercontent.com`) | 모드팩이 이곳에 있다고 적은 파일. 그 파일의 주소를 보냅니다 |
| GitLab (`gitlab.com`) | 모드팩이 이곳에 있다고 적은 파일. 그 파일의 주소를 보냅니다 |
| Mojang (`api.minecraftservices.com`) | 유저의 계정 번호. 정품 인증이 켜진 서버에서, 서버의 파일로 번호를 알 수 없는 사람에게 OP, 화이트리스트, 밴을 줄 때 그 마인크래프트 이름만 보냅니다 |
| ipify (`api.ipify.org`) | 이 PC의 인터넷 주소. "연결"에서 [확인]을 누를 때 묻습니다. [확인]으로 이 주소를 알아낸 적이 있는 서버를 켤 때와, 스스로 확인하는 데 동의한 뒤 켜져 있는 서버를 확인할 때도 물을 수 있습니다. 1분 안에 받은 답이 있으면 그것을 쓰고, 스스로는 같은 서버 때문에 10분 안에 다시 묻지 않습니다. 따로 보내는 값은 없습니다. [확인]을 누르지 않고 묻는 것은 구동기 설정의 "켤 때 접속 주소 확인"을 끄면 하지 않습니다 |
| mcstatus.io (`api.mcstatus.io`) | 밖에서 접속되는지. [확인]을 누를 때 묻습니다. 스스로 확인하는 데 동의하면 켜져 있는 서버를 켠 뒤, 포트나 주소가 바뀐 뒤, 계속 켜져 있으면 하루에 한 번 물을 수 있습니다. 12시간 안에 접속되는 것을 확인했으면 켠 뒤에 묻지 않고, 스스로는 같은 서버를 10분 안에 다시 묻지 않습니다. 바깥 주소(도메인을 적었으면 도메인)와 포트를 보냅니다. 저장된 답이 오면 시간이 지난 뒤 한 번 더 묻습니다. 스스로 묻는 것은 "켤 때 접속 주소 확인"을 끄면 하지 않습니다 |
| iroh의 찾기 서비스와 중계 (`dns.iroh.link`, `*.relay.n0.iroh.link`) | 초대 링크를 만든 뒤부터. 친구의 런처가 이 PC를 찾고, 바로 이어지지 않으면 암호화된 내용을 중계합니다. 중계와 찾기 서비스는 이 PC의 IP 주소를 볼 수 있습니다 |

- 처음 [확인]을 누르면 ipify.org와 mcstatus.io에 무엇을 보내는지, 그 뒤로는 스스로도 확인한다는 것을 알리고 묻습니다. 1.3.0까지 동의한 것은 스스로 확인하는 데는 쓰지 않고, 다음에 [확인]을 누를 때 다시 묻습니다. 서버 이름과 유저 이름은 이 둘에 보내지 않습니다. 도메인을 적었으면 그 도메인이 가리키는 주소를 이 PC의 DNS로 찾습니다.
- 요청에는 앱 이름과 버전(`mc-server-manager/1.3.1`)만 적습니다. 다른 인터넷 요청처럼 받는 쪽은 내 IP 주소를 볼 수 있습니다.
- CurseForge에는 앱이 아무것도 묻지 않습니다. [CurseForge 열기]를 누르면 기본 브라우저로 그 페이지를 열고, 그 화면에 있는 30분 동안 다운로드 폴더에 새로 생기는 `.jar`, `.zip`, `.mrpack`의 이름, 크기, Windows가 파일 옆에 적어 둔 받은 주소를 봅니다. 눌러서 넣은 파일은 위의 Modrinth처럼 해시로 알아봅니다. 모드, 플러그인, 데이터팩 파일을 넣을 때(직접 고르거나 끌어다 놓은 것도) 그 주소로 CurseForge에서 받은 것을 알면 그 사실을, 파일의 페이지까지 적혀 있으면 그 주소도 서버의 기록에 남깁니다. 페이지를 모르면 [CurseForge에서 보기]는 목록의 이름을 CurseForge의 찾기에 넣어 엽니다.
- 사용 기록을 모아 보내는 기능은 없습니다.
- Fabric, Quilt, Forge, NeoForge의 설치 프로그램과 BuildTools, 그리고 켜진 서버는 각자 만든 곳의 프로그램입니다. 필요한 파일을 스스로 더 받거나 다른 곳에 연결할 수 있습니다.
- Spigot을 만들 때 BuildTools는 `%USERPROFILE%\.m2`에 라이브러리를 약 170MB 받아 두고, `%USERPROFILE%\.config\jgit\config`에 설정 몇 줄을 적습니다. 앱은 이 둘을 지우지 않습니다. Maven이나 JGit을 쓰는 다른 프로그램이 없으면 지워도 됩니다. Spigot을 다시 만들면 또 생깁니다.
- 받은 파일은 제공하는 곳이 알려준 해시와 비교하고, 다르면 버립니다. BuildTools는 해시가 공개되지 않아 비교하지 못합니다. 만들어진 Spigot의 해시가 다르거나 비교할 값이 없으면 알려줍니다.

### 친구가 쓰는 런처

런처(oli launcher)의 설치 파일과 새 버전은 [duck-oli/oli-launcher의 릴리스](https://github.com/duck-oli/oli-launcher/releases)에 올립니다. 런처의 버전은 1.1.1이고 구동기의 버전과 상관없습니다. 설치할 때 폴더 하나를 고르며(기본은 `%LOCALAPPDATA%\oli-launcher`), 런처와 게임 파일, Java, 게임 폴더가 그 폴더에 들어갑니다. 로그인과 서버 목록은 언제나 `%LOCALAPPDATA%\oli-launcher`에 둡니다.

런처는 다음에 연결합니다.

| 누구에게 | 무엇을 |
|---|---|
| 서버 주인의 PC | 서버 목록, 콘텐츠 목록과 파일, 게임과 음성 접속. 마인크래프트 닉네임과 UUID를 보냅니다. [추가]를 눌러 링크를 넣은 서버 주인에게만 연결합니다 |
| iroh의 찾기 서비스와 중계 (`dns.iroh.link`, `*.relay.n0.iroh.link`) | 서버 주인의 PC를 찾고, 바로 이어지지 않으면 암호화된 내용을 중계합니다. 중계와 찾기 서비스는 내 IP 주소를 볼 수 있습니다 |
| Microsoft, Xbox, Minecraft (`login.microsoftonline.com`, `user.auth.xboxlive.com`, `xsts.auth.xboxlive.com`, `api.minecraftservices.com`) | 로그인. 비밀번호는 브라우저의 Microsoft 화면에만 넣습니다 |
| Mojang (`piston-meta.mojang.com`, `piston-data.mojang.com`, `launcher.mojang.com`, `libraries.minecraft.net`, `resources.download.minecraft.net`) | 버전 목록, 게임 파일, Java |
| Adoptium (`api.adoptium.net`, `github.com`) | Mojang에 맞는 Java가 없을 때 그 Java |
| Fabric (`meta.fabricmc.net`, `maven.fabricmc.net`), Quilt (`meta.quiltmc.org`, `maven.quiltmc.org`) | 모드 로더 |
| Forge (`files.minecraftforge.net`, `maven.minecraftforge.net`), NeoForge (`maven.neoforged.net`) | 모드 로더 |
| Modrinth (`api.modrinth.com`, `cdn.modrinth.com`) | 모드, 리소스팩, 셰이더. 찾는 말과 고른 분류, 서버의 버전과 로더, 프로젝트와 버전의 번호, 파일의 해시, 받을 파일과 그림의 주소를 보내고 파일은 보내지 않습니다 |
| GitHub (`github.com`) | 런처의 새 버전 |

- 설치 파일로 설치한 런처는 켤 때와 하루에 한 번 새 버전을 확인하고, [업데이트]를 눌러야 받습니다. 이 요청에는 앱 이름과 버전(`oli-launcher/1.1.1`)만 적습니다. 받은 버전은 만든 사람의 서명이 맞을 때만 씁니다. 런처가 켠 게임, 파일 맞추기, 로그인이 끝난 뒤에 바꾸고 다시 켜며, 새 버전이 켜지지 않으면 쓰던 버전으로 돌아옵니다.
- CurseForge에는 런처도 아무것도 묻지 않습니다. [CurseForge 열기]를 누르면 기본 브라우저로 그 페이지를 열고, 30분 동안 다운로드 폴더에 그 파일이 생기는지 봅니다. 찾기에서 열면 그 화면에 있는 30분 동안 새로 생기는 `.jar`, `.zip`, `.mrpack` 파일을 봅니다.
- 로그인은 이 PC에 남습니다. 다른 사람의 PC에서는 다 쓴 뒤 런처 설정에서 [로그아웃]을 누르세요.
- Forge와 NeoForge의 설치 프로그램과 게임은 각자 만든 곳의 프로그램이라, 다른 곳에 연결할 수 있습니다.
- 직접 연결하면 서버 주인과 친구는 서로의 인터넷 주소를 알게 됩니다.
- 초대 링크의 웹 페이지(`docs/pages/join`)는 스스로 아무것도 요청하거나 저장하지 않습니다. 링크의 `#` 뒤는 웹 서버로 가지 않습니다. [받기]를 누르면 GitHub의 `duck-oli/oli-launcher`에서 설치 파일을 받습니다.

## 앱에 넣은 것과 라이선스

| 넣은 것 | 라이선스 | 라이선스 파일 |
|---|---|---|
| Pretendard 글꼴 | SIL Open Font License 1.1 | [Pretendard-LICENSE.txt](crates/ui/assets/fonts/Pretendard-LICENSE.txt) |
| D2Coding 글꼴 | SIL Open Font License 1.1 | [D2Coding-LICENSE.txt](crates/ui/assets/fonts/D2Coding-LICENSE.txt) |
| Lucide 아이콘. `gpui-kit-assets` 1.1.0에 든 것 | ISC, 일부는 MIT(Feather에서 온 아이콘) | [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) |
| 창 버튼 아이콘 4개 (`crates/ui/assets/icons`) | 이 앱의 것 | |
| 네트워크를 재는 Java 도구 `net-agent.jar` | 이 앱의 것. 소스는 [crates/core/agent](crates/core/agent). 다른 라이브러리는 들어 있지 않습니다 | |
| 화면을 그리는 `gpui-kit` 1.1.0 | Apache License 2.0 | [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) |
| 그 밖의 Rust 라이브러리와 Rust 표준 라이브러리 | 저마다 다름 | [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) |
| 구동기와 런처를 잇는 `iroh` 1.7.0 | MIT 또는 Apache License 2.0 | [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) |

`THIRD-PARTY-NOTICES.txt`에는 구동기와 런처에 들어간 글꼴, 아이콘, 라이브러리의 이름과 라이선스 글이 모두 있습니다. 두 앱 파일 안에도 들어 있어 앱 파일만 옮겨도 함께 갑니다. 구동기에서는 구동기 설정의 [라이선스 보기]를 누르면 열리고, 런처는 설치한 폴더에 같은 파일을 둡니다.

라이브러리, 글꼴, 아이콘, Rust 버전을 바꾸면 Python 3으로 `python tools/third_party_notices.py`를 실행해 다시 만듭니다. 인터넷은 쓰지 않습니다. 라이브러리가 바뀌었는데 다시 만들지 않으면 테스트가 실패합니다. 라이선스 파일이 들어 있지 않은 라이브러리에는 그 라이브러리가 적어 둔 라이선스의 표준 글을 넣었습니다.

라이선스: [GPL 3.0](LICENSE)

마인크래프트 서버와 Java, 위의 서버 프로그램은 앱에 들어 있지 않습니다. 각 제공처에서 받고, 각자의 조건을 따릅니다.

## 더 읽을 것

- [설계](docs/superpowers/specs/2026-12-26-mc-server-manager-design.md): 전체 계획과 1단계의 자세한 내용
- [자동 업데이트 설계](docs/superpowers/specs/2026-12-27-auto-update-design.md)
- [설치 파일 설계](docs/superpowers/specs/2026-12-27-installer-design.md)
- [디자인 기준](DESIGN.md)
- [런처 로그인 승인 신청 기록](docs/mojang-api-application.md)

# oli launcher

친구가 준 초대 링크 하나로 그 친구의 마인크래프트 서버에 들어가는 Windows 런처입니다. 서버에 맞는 버전, 모드 로더, 모드를 받아 두고, [플레이]를 누르면 게임이 켜져 서버로 바로 들어갑니다.

> **NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.**
>
> 공식 마인크래프트 제품이 아닙니다. Mojang이나 Microsoft의 승인을 받지 않았고 두 회사와 관련이 없습니다.

서버를 여는 사람은 [oli server manager](https://github.com/duck-oli/oli-server-manager)를 씁니다. 아래에서 "서버 주인의 PC"는 그 앱이 켜져 있는 PC입니다.

## 처음이라면

1. **[oli-launcher-setup.exe 받기](https://github.com/duck-oli/oli-launcher/releases/latest/download/oli-launcher-setup.exe)**
2. 받은 파일을 켜고 [설치]를 누릅니다. "Windows의 PC 보호"가 나오면 [추가 정보], [실행]을 누릅니다.
3. 친구가 보낸 초대 링크를 누릅니다. 브라우저가 물으면 열기를 허용합니다. 런처가 열리지 않으면 링크를 복사해 런처의 [링크로 추가]에 붙여 넣습니다.
4. [로그인]을 누르고 마인크래프트를 산 계정으로 로그인합니다.
5. [받고 플레이]를 누릅니다. 처음에는 게임을 받느라 몇 분 걸립니다.

## 필요한 것

- Windows 10이나 11, 64비트
- 마인크래프트 Java Edition을 산 Microsoft 계정
- 서버 주인에게 받은 초대 링크
- 인터넷

## 설치하기

[릴리스](https://github.com/duck-oli/oli-launcher/releases)에서 `oli-launcher-setup.exe`를 받아 켭니다. 관리자 권한은 필요 없습니다.

- 설치 파일에 인증서 서명이 없어 Windows가 막을 수 있습니다. 릴리스에 적힌 SHA-256과 같은지 보려면 PowerShell에서 `Get-FileHash oli-launcher-setup.exe`를 입력합니다. 같으면 [추가 정보], [실행]을 누릅니다.
- 설치할 폴더를 고르는 화면이 하나 나옵니다. 그대로 [설치]를 눌러도 됩니다. 기본 폴더는 `%LOCALAPPDATA%\oli-launcher`입니다.
- 런처, 게임 파일, Java, 게임 폴더가 모두 고른 폴더에 들어갑니다. 쓸 수 없는 폴더(네트워크 드라이브, USB 드라이브, OneDrive 폴더, Windows 폴더 등)를 고르면 까닭을 알려 줍니다. `Program Files`처럼 권한이 필요한 폴더는 Windows가 한 번 묻습니다.
- 바탕 화면 바로가기는 처음에 골라져 있습니다. 시작 메뉴에는 항상 만듭니다.
- `oli-launcher:` 주소를 이 Windows 사용자에게 등록합니다. 초대 링크를 누르면 웹 페이지가 이 주소로 런처를 켭니다(Firefox에서는 [열기]를 한 번 누릅니다).

## 쓰기

1. 초대 링크를 누르거나, 복사해 런처의 [+]에 붙여 넣고 [추가]를 누릅니다.
2. [로그인]을 누르면 브라우저에서 Microsoft 계정으로 로그인합니다. 비밀번호는 런처를 거치지 않습니다.
3. [받고 플레이]를 누릅니다.

- 서버 주인이 보낸 모드는 내 PC에서 실행되는 프로그램입니다. 믿는 사람의 링크만 넣으세요.
- 서버를 끌어서 순서를 바꾸고, 다른 서버 위에 놓아 폴더로 묶습니다.
- 서버를 오른쪽 클릭하면 설정, 게임 폴더, 삭제가 있습니다. 삭제한 서버는 같은 초대 링크로 돌아옵니다.
- 게임하는 동안에는 창을 닫아도 런처가 알림 영역에 남습니다.

## 안 될 때

| 화면에 나온 말 | 할 일 |
|---|---|
| 서버 주인의 PC에 연결할 수 없습니다 | 서버 주인이 oli server manager를 켜 두었는지 물어보세요 |
| 서버 주인이 아직 들여보내지 않았습니다 | 마인크래프트 닉네임을 서버 주인에게 알려 주세요. 넣어 주면 저절로 바뀝니다 |
| 이 계정에는 자바 에디션이 없습니다 | 게임을 산 계정으로 다시 로그인하세요 |
| 게임이 오류로 끝났습니다 | [기록 복사]를 눌러 서버 주인에게 보내세요 |

## 저장하는 곳

| 무엇 | 어디 |
|---|---|
| 런처 | `<설치한 폴더>\app` |
| 로그인 | `%LOCALAPPDATA%\oli-launcher\state\account`. 다시 로그인할 때 쓰는 값, 닉네임, UUID를 이 Windows 사용자만 풀 수 있게 암호화해 둡니다. [로그아웃]을 누르면 지웁니다 |
| 서버 목록과 초대 링크, 고른 설정 | `%LOCALAPPDATA%\oli-launcher\state` |
| 게임 폴더(월드, 설정, 내 모드) | `<설치한 폴더>\games`에 서버마다 하나. 서버의 설정 탭에서 바꿀 수 있습니다 |
| 게임 파일 | `<설치한 폴더>\minecraft` |
| Java | `<설치한 폴더>\java` |
| 받은 파일과 임시 파일 | `<설치한 폴더>\cache`, `tmp` |
| 런처의 기록 | `%LOCALAPPDATA%\oli-launcher\log` |

- 설치한 폴더는 런처 설정의 "설치 위치"에서 [열기]로 엽니다. 기본 폴더로 설치하면 위의 것이 모두 `%LOCALAPPDATA%\oli-launcher`에 있습니다.
- Windows 사용자 이름에 이 PC가 다루지 못하는 글자가 있으면 Java가 그 아래의 파일을 읽지 못하므로, 기본 폴더가 `C:\ProgramData\oli-launcher-<사용자마다 다른 이름>`이 됩니다.
- `%LOCALAPPDATA%\oli-launcher` 폴더는 관리자가 아닌 다른 Windows 계정이 들어오지 못하게 만듭니다. 다른 곳에 설치하면 고른 폴더 자체만 다른 계정이 바꾸지 못하게 만듭니다. 그 위 폴더는 그대로라서, 다른 계정이 위 폴더의 이름을 바꿀 수 있는 곳이면 막지 못합니다.
- 원래 쓰던 `.minecraft`는 읽기만 합니다. 이미 있는 게임 파일은 베껴 오고, 새 게임 폴더에는 `options.txt`의 조작키, 언어, 소리, 화면 설정을 가져옵니다(모드팩이 설정을 담아 온 서버에는 언어와 소리만).

## 제거하기

런처를 끝내고 Windows 설정의 "설치된 앱"에서 "oli launcher"를 제거합니다. 함께 지울 것을 고를 수 있습니다.

- **받은 게임 파일:** 게임 파일과 Java입니다. 처음에 골라져 있습니다.
- **설정, 서버 목록, 로그인:** 처음에는 골라져 있지 않습니다.
- **게임 폴더(월드, 설정, 내 모드):** 처음에는 골라져 있지 않습니다. 다른 곳으로 바꾼 게임 폴더는 지우지 않습니다.

설치한 폴더에 있던 다른 파일은 지우지 않습니다.

## 인터넷으로 묻는 것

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

- 설치 파일로 설치한 런처는 켤 때와 하루에 한 번 새 버전을 확인하고, [업데이트]를 눌러야 받습니다. 이 요청에는 앱 이름과 버전(`oli-launcher/1.0.1`)만 적습니다. 받은 버전은 만든 사람의 서명이 맞을 때만 씁니다.
- CurseForge에는 아무것도 묻지 않습니다. [CurseForge 열기]를 누르면 기본 브라우저로 그 페이지를 열고, 30분 동안 다운로드 폴더에 그 파일이 생기는지 봅니다. 찾기에서 열면 그 화면에 있는 30분 동안 새로 생기는 `.jar`, `.zip`, `.mrpack` 파일을 봅니다.
- Forge와 NeoForge의 설치 프로그램과 게임은 각자 만든 곳의 프로그램이라, 다른 곳에 연결할 수 있습니다.
- 직접 연결하면 서버 주인과 친구는 서로의 인터넷 주소를 알게 됩니다.
- 사용 기록을 모아 보내는 기능은 없습니다.

## 소스와 라이선스

이 저장소에는 설치 파일과 새 버전(릴리스)을 둡니다. 소스 코드는 [duck-oli/oli-server-manager](https://github.com/duck-oli/oli-server-manager)에 있고, 릴리스마다 어느 커밋에서 빌드했는지 적습니다.

런처 자체의 라이선스는 아직 정하지 않았습니다. 런처에 넣은 글꼴, 아이콘, 라이브러리의 라이선스는 [THIRD-PARTY-NOTICES.txt](https://github.com/duck-oli/oli-server-manager/blob/master/THIRD-PARTY-NOTICES.txt)에 있고, 설치한 폴더에도 같은 파일이 있습니다.

마인크래프트와 Java는 런처에 들어 있지 않습니다. 각 제공처에서 받고, 각자의 조건을 따릅니다.

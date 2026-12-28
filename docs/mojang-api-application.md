# 런처 로그인 승인 신청 기록

5단계에서 만들 런처(oli launcher)가 Microsoft 계정으로 로그인하려면 앱을 등록하고 Mojang의 승인을 받아야 합니다. 이 문서는 신청한 내용을 맞춰 보기 위한 기록입니다. 신청은 사용자가 직접 합니다.

2026-12-27에 공개된 페이지에서 확인했습니다. 출처는 맨 아래에 있습니다. 신청서와 Minecraft 도움말은 열어 보지 못했으므로, 이 문서와 다르면 그 페이지의 말이 맞습니다.

## 한눈에

| 항목 | 값 |
|---|---|
| 앱 이름 | oli launcher |
| 소개 페이지 | https://github.com/duck-oli/oli-launcher |
| 신청서 | https://aka.ms/mce-reviewappid |
| 로그인할 계정 | 개인 Microsoft 계정만 |
| 앱 종류 | 공개 클라이언트(PC에 설치하는 앱) |
| 요청하는 권한 | `XboxLive.signin`, `offline_access` |
| 클라이언트 ID | `4c5e4a11-4fa6-430d-b3f2-0bc4661ca045` |
| 클라이언트 비밀 | 필요 없음. 만들지 않고 어디에도 적지 않음 |

클라이언트 ID는 앱을 구별하는 번호이고 비밀번호가 아닙니다. 이름, 이메일, Azure 디렉터리 정보는 이 문서에 적지 않습니다.

## 1. Azure에 앱 등록하기

먼저 Azure에 "디렉터리"가 있어야 합니다. 개인 계정만으로는 앱을 등록할 수 없다는 보고가 여럿 있습니다 [8][9]. Azure에 가입하면 디렉터리가 생기지만 카드 확인을 요구할 수 있습니다. 무료로 되는지는 공식 문서에서 확인하지 못했습니다.

화면 언어와 시기에 따라 이름이 조금 다를 수 있습니다.

1. [Microsoft Entra 관리 센터](https://entra.microsoft.com)에 로그인합니다.
2. **Entra ID → App registrations(앱 등록) → New registration(새 등록)** 을 누릅니다 [1].
3. 이름에 `oli launcher`를 적습니다. 로그인할 때 친구에게 보이는 이름입니다.
4. **Supported account types(지원되는 계정 유형)** 에서 **Personal accounts only(개인 계정만)** 를 고릅니다 [1].
5. Redirect URI(리디렉션 URI)는 비워 두고 **Register(등록)** 를 누릅니다. 아래 "로그인 방식"에서 정한 뒤 더할 수 있습니다.
6. **Authentication(인증) → Advanced settings(고급 설정)** 에서 **Allow public client flows(공용 클라이언트 흐름 허용)** 를 **Yes(예)** 로 바꾸고 저장합니다 [2]. 기기 코드 방식에 필요합니다.
7. **Overview(개요)** 에서 **Application (client) ID(애플리케이션 ID)** 를 복사해 둡니다 [1].

**Certificates & secrets(인증서 및 암호)** 에서는 아무것도 만들지 않습니다. PC에 설치하는 앱은 비밀을 안전하게 숨길 수 없어서, Microsoft도 이런 앱에는 쓰지 말라고 합니다 [3][4].

### 로그인 방식

어느 쪽을 쓸지는 5단계에서 정합니다. 둘 다 비밀번호는 Microsoft 페이지에만 넣고, 비밀은 필요 없습니다. 로그인 주소에는 `consumers`를 씁니다 [7].

| 방식 | 친구가 하는 일 | 등록할 것 |
|---|---|---|
| 기기 코드 | 런처가 보여주는 코드를 브라우저에 입력. 15분 안에 해야 함 [5] | 6번 설정. 리디렉션 URI는 필요 없음 [2] |
| 브라우저 | 열린 브라우저에서 로그인하면 런처로 돌아옴 | **Mobile and desktop applications(모바일 및 데스크톱 애플리케이션)** 에 `http://localhost` 추가 |

- 브라우저 방식은 PKCE를 함께 씁니다 [4].
- `localhost`는 포트 번호를 따지지 않으므로 번호마다 등록하지 않습니다. Microsoft는 `127.0.0.1`을 더 권하지만, 이 주소는 화면의 입력 칸이 아니라 매니페스트에서 넣어야 합니다 [6].

## 2. 요청하는 권한

| 권한 | 이유 |
|---|---|
| `XboxLive.signin` | Xbox Live 로그인에 씁니다. 이것을 거쳐야 마인크래프트 계정과 게임을 가졌는지 확인할 수 있습니다 [7] |
| `offline_access` | 켤 때마다 다시 로그인하지 않게 합니다. 이 권한이 있어야 로그인을 이어 가는 토큰을 받습니다 [10] |

둘 다 런처가 로그인할 때 요청합니다. 이메일, 연락처, 파일 권한은 요청하지 않습니다.

## 3. 신청서에 넣을 글

신청서: https://aka.ms/mce-reviewappid

신청서는 브라우저로 열어야 내용이 나와서 정확한 질문은 확인하지 못했습니다. 같은 신청을 한 다른 프로젝트는 클라이언트 ID, 앱 이름, 소개 페이지, 짧은 설명을 적었다고 합니다 [11]. 신청서에는 클라이언트 ID가 필요하므로 앱 등록을 먼저 합니다.

아래 글은 만들 계획을 적은 것입니다. 런처는 아직 개발 전이고 내려받을 수 없습니다. 이미 완성된 것처럼 적지 마세요.

### 영어

```text
oli launcher is a small, free, non-commercial desktop launcher for Minecraft: Java Edition on Windows. It is made for a group of friends who play together on a private server.

It is in development and there is no public download yet. The project page is https://github.com/duck-oli/oli-launcher

What it will do:
1. The player signs in with their own Microsoft account on Microsoft's sign-in page.
2. The launcher checks that the account owns Minecraft: Java Edition.
3. It installs the mods, resource packs and shaders the server uses, after showing the list and asking the player.
4. It starts the game and connects to the server.

Permissions: XboxLive.signin, to sign in to Xbox Live and then to Minecraft services, and offline_access, so that the player does not have to sign in every time. We use the Minecraft Services API only to sign in, to check that the account owns the game, and to read the player's name, UUID and skin.

Accounts and privacy: The launcher never sees the player's password. Sign-in tokens are kept only on the player's PC, in Windows Credential Manager. They are not sent to the developer or to the owner of a game server. It is a public client and uses no client secret. There is no offline or "cracked" mode.

Game files are downloaded from Mojang's official servers and are not redistributed.

oli launcher is not an official Minecraft product. It is not approved by or associated with Mojang or Microsoft.
```

### 한국어

```text
oli launcher는 Windows에서 마인크래프트 자바 에디션을 켜는 작은 무료 비상업용 런처입니다. 비공개 서버에서 함께 노는 친구들을 위해 만듭니다.

지금은 개발 중이며 아직 공개된 다운로드가 없습니다. 소개 페이지는 https://github.com/duck-oli/oli-launcher 입니다.

만들 기능:
1. 플레이어가 Microsoft 로그인 페이지에서 자기 Microsoft 계정으로 로그인합니다.
2. 그 계정이 마인크래프트 자바 에디션을 가졌는지 확인합니다.
3. 서버가 쓰는 모드, 리소스팩, 셰이더의 목록을 보여주고 동의를 받은 뒤 설치합니다.
4. 게임을 켜고 서버에 접속합니다.

권한: XboxLive.signin은 Xbox Live를 거쳐 마인크래프트 서비스에 로그인하는 데 쓰고, offline_access는 매번 다시 로그인하지 않게 하는 데 씁니다. Minecraft Services API는 로그인, 게임을 가졌는지 확인, 플레이어의 이름과 UUID와 스킨 읽기에만 씁니다.

계정과 개인정보: 런처는 비밀번호를 볼 수 없습니다. 로그인 토큰은 플레이어 PC의 Windows 자격 증명 관리자에만 두고, 개발자나 게임 서버 주인에게 보내지 않습니다. 공개 클라이언트이며 클라이언트 비밀을 쓰지 않습니다. 정품 확인 없이 쓰는 방법은 없습니다.

게임 파일은 Mojang의 공식 서버에서 받고 다시 배포하지 않습니다.

oli launcher는 공식 마인크래프트 제품이 아닙니다. Mojang이나 Microsoft의 승인을 받지 않았고 두 회사와 관련이 없습니다.
```

## 4. 보낸 뒤에 할 일

**기다리는 동안:** 승인 전에는 Microsoft 로그인이 되어도 마인크래프트 로그인에서 403 "Invalid app registration" 오류가 납니다 [12]. 앱을 다시 등록해도 풀리지 않습니다. 걸리는 시간은 공식 안내를 찾지 못했습니다. 며칠에서 몇 주라는 글도 있고 [11], 답을 기다리는 중이라는 글도 있습니다 [12].

**승인되면:** 사용자가 클라이언트 ID를 알려주고, 아래 기록에 날짜와 함께 적습니다. 로그인이 실제로 되는지는 런처를 만들 때 확인합니다. 앱 등록을 지우거나 새로 만들지 마세요. 승인은 신청한 클라이언트 ID에 대한 것입니다.

**거절되면:** 답장에 적힌 이유를 먼저 고칩니다. 세 번 거절된 뒤 막혔다는 글이 있으므로 [13] 같은 내용을 되풀이해 보내지 않습니다. 공개된 이의 신청 절차는 찾지 못했습니다. 승인을 피해 가는 방법이나 다른 앱의 클라이언트 ID는 쓰지 않습니다. 승인이 없으면 5단계 런처의 로그인은 쓸 수 없으므로 계획을 다시 정합니다.

**ID@Xbox에는 신청하지 않습니다.** Microsoft 질문 게시판에 그렇게 하라는 답이 있지만, 그대로 해 본 사람은 마인크래프트를 맡지 않는다는 답을 받았다고 합니다 [14].

## 5. 확인 기록

사용자가 채웁니다.

- [ ] 디렉터리가 있고 앱을 등록했다
- [ ] 계정 유형이 "개인 계정만"이다
- [ ] "공용 클라이언트 흐름 허용"이 "예"다
- [ ] 클라이언트 비밀을 만들지 않았다
- [ ] 신청서에 적은 클라이언트 ID가 Overview의 것과 같다

| 일 | 날짜 | 메모 |
|---|---|---|
| 앱 등록 | | |
| 신청서 보냄 | 2026-12-28 이전 | 보낸 날은 적어 두지 않음. 답을 기다리는 중 |
| 답을 받음 | | |
| 로그인 시험 | 2026-12-28 | Microsoft와 Xbox 로그인은 됨. 마인크래프트에서 "Invalid app registration"으로 막힘. 아직 승인 전 |
| 클라이언트 ID | 2026-12-28 | 사용자가 알려줌. Microsoft에 등록되어 있고, 개인 계정과 공용 클라이언트 흐름이 켜져 있음을 확인함 |

## 확인하지 못한 것

- 신청서의 질문과 안내 글: 자동으로 읽을 수 없었습니다.
- [Minecraft 도움말의 심사 안내](https://help.minecraft.net/hc/en-us/articles/16254801392141): 응답이 없었습니다. 심사 기준과 기간은 여기서 직접 확인하세요.
- [Minecraft 사용 지침](https://www.minecraft.net/en-us/usage-guidelines) 원문: 응답이 없었습니다. "공식 제품이 아니다"라는 문구는 원문을 옮긴 두 곳에서 같은 것을 확인했습니다 [15][16]. 지침은 앱 이름에서 Minecraft를 앞세우지 말라고 합니다 [15]. `oli launcher`에는 그 말이 없습니다.
- 개인 계정으로 디렉터리를 무료로 만드는 방법.

## 출처

모두 2026-12-27에 읽었습니다. 괄호는 그 페이지에 적힌 날짜입니다. [7]부터 [9]까지와 [11]부터 [16]까지는 공식 문서가 아니라 이용자가 쓴 글이거나 다른 사이트가 옮긴 글입니다.

1. Microsoft, 앱 등록: https://learn.microsoft.com/en-us/entra/identity-platform/quickstart-register-app (2026-12-05)
2. Microsoft, 데스크톱 앱 설정: https://learn.microsoft.com/en-us/entra/identity-platform/scenario-desktop-app-registration (2026-12-05)
3. Microsoft, 공개 클라이언트와 비밀: https://learn.microsoft.com/en-us/entra/identity-platform/msal-client-applications (2026-12-05)
4. Microsoft, 브라우저 로그인과 PKCE: https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-auth-code-flow (2026-12-05)
5. Microsoft, 기기 코드 로그인: https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-device-code (2026-12-05)
6. Microsoft, 리디렉션 URI: https://learn.microsoft.com/en-us/entra/identity-platform/reply-url (2026-12-18). 더하는 순서: https://learn.microsoft.com/en-us/entra/identity-platform/how-to-add-redirect-uri (2026-12-05)
7. Minecraft Wiki, Microsoft 로그인: https://minecraft.wiki/w/Microsoft_authentication (2026-12-15로 보임)
8. Microsoft Q&A, 디렉터리 없이 앱을 만들 수 없다는 오류. 검색 결과로만 확인: https://learn.microsoft.com/en-us/answers/questions/5360121/cannot-access-my-files-using-rclone-anymore-the-ab
9. Microsoft Q&A, 혼자 만드는 개발자의 앱 등록: https://learn.microsoft.com/en-us/answers/questions/6042112/no-path-for-a-solo-developer-to-get-an-entra-clien (2026-10-19)
10. Microsoft, `offline_access`: https://learn.microsoft.com/en-us/entra/identity-platform/scopes-oidc (2026-12-05)
11. 다른 런처의 등록 기록: https://github.com/horizon-rust/horizon/blob/main/docs/microsoft-account.md (날짜 없음)
12. Microsoft Q&A, 11월 19일에 신청하고 답을 기다리는 런처: https://learn.microsoft.com/en-us/answers/questions/6078582/minecraft-api-access-review-no-answer-yet-for-our (2026-11-21)
13. Microsoft Q&A, 세 번 거절된 런처: https://learn.microsoft.com/en-us/answers/questions/6056639/minecraft-services-appid-confirmed-blocked-is-ther (2026-10-31)
14. Microsoft Q&A, 403 오류와 ID@Xbox의 답: https://learn.microsoft.com/en-us/answers/questions/5984225/minecraft-services-http-403-invalid-app-registrati (2026-08-24부터 2026-09-06)
15. ConductAtlas, Minecraft 사용 지침을 옮긴 글: https://conductatlas.com/platform/minecraft/minecraft-usage-guidelines/ (2026-09-11 판)
16. ServerList, 사용 지침 설명: https://serverlist.net/blog/minecraft-server-monetization (2026-10-19)

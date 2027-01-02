# CurseForge API 키 신청

앱 안에서 CurseForge의 모드와 모드팩을 찾으려면 CurseForge의 API 키가 필요합니다. 이 문서는 신청서에 적을 내용입니다. 신청은 나중에 필요해지면 사용자가 직접 합니다(2026-12-28 결정). 그때까지는 웹 페이지에서 받은 파일을 앱이 알아보는 방식으로 씁니다.

2026-12-28에 신청서와 약관을 읽고 적었습니다. 그 뒤에 바뀌었으면 그 페이지의 말이 맞습니다.

- 신청서: https://forms.monday.com/forms/dce5ccb7afda9a1c21dab1a1aa1d84eb?r=use1
- 안내: https://support.curseforge.com/en/support/solutions/articles/9000208346-about-the-curseforge-api-and-how-to-apply-for-a-key
- 약관: https://support.curseforge.com/en/support/solutions/articles/9000207405-curse-forge-3rd-party-api-terms-and-conditions

## 차례

1. 약관을 읽습니다.
2. 신청서를 열고 아래 표대로 적습니다. 이름, 이메일, 디스코드 이름은 본인 것을 적습니다. 이 문서에는 적지 않습니다.
3. [제출]을 누릅니다. 결과는 이메일로 옵니다. 얼마나 걸리는지는 안내에 없습니다.
4. 승인되면 키를 만들 수 있습니다. **키는 채팅, 이 저장소, 이슈에 붙여 넣지 않습니다.**

## 신청서에 적을 답

| 질문 | 답 |
|---|---|
| Project name | `oli server manager` |
| Your nickname | 본인 것 (GitHub 이름이면 알아보기 쉽습니다) |
| Your real name, Email, Your full Discord username | 본인 것 |
| Describe the project goal and scope | 아래 1 |
| Why are you building this project? | 아래 2 |
| Supported games | Minecraft |
| Website URL | `https://github.com/duck-oli/oli-server-manager` |
| Git URL | `https://github.com/duck-oli/oli-server-manager` |
| I understand that file distribution through the API is subjected to the mod author's approval | 체크 |
| Are you looking to monetize the project? | 돈을 받을 계획이 없으면 No |
| If you have a business model please describe it | 아래 3 |
| If you're planning to distribute mods, how would you contribute to the mod authors? | 아래 4 |
| I understand that above certain volumes I might be required to reduce API calls... | 읽고 체크. 많이 쓰면 줄이거나 비용을 내라고 할 수 있다는 뜻입니다 |
| I have read and agree to the API's TOS | 약관을 읽고 체크 |
| Additional notes | 아래 5 |

### 1. Describe the project goal and scope

```text
A free Windows desktop app that helps people run a Minecraft: Java Edition server on their own PC for friends. It installs the server and Java, starts and stops it, makes backups, and manages settings. We want users to find and install server mods, plugins and modpacks from CurseForge inside the app, and to see when an update is available.
```

### 2. Why are you building this project?

```text
Running a small Minecraft server for friends still means downloading files by hand, matching versions and loaders, and editing config files. This app does that work for people who are not technical.

The app is in early development. Installing and running servers works today (pre-release 0.1.0). Installing mods and modpacks is the part we are designing now, and this is what we need the API for:
- search and filter by game version and mod loader
- show the name, author, description and a link to the CurseForge page
- download the file the user picked, with its required dependencies, using the download URL returned by the API
- use the server pack of a modpack when the author provides one
- check whether an installed file has a newer version

Requests are made only when a user searches, installs or checks for updates.
```

### 3. If you have a business model please describe it

```text
None. The app is free. It has no ads, subscriptions, donations or paid features.
```

### 4. If you're planning to distribute mods, how would you contribute to the mod authors?

```text
We do not host or mirror any files. Every file is downloaded by the user's PC directly from CurseForge, using the URL returned by the API, so downloads count for the author. The app shows the author's name and links to the CurseForge project page. If an author does not allow third-party distribution, the app does not download the file. It opens the CurseForge page in the browser so the user can download it there.
```

### 5. Additional notes

```text
The app runs only on users' PCs and has no server of ours. Its source code is public. The key would not be in the public repository, but it would be part of the released program, and we know that a key inside a desktop program can be extracted. Please tell us whether this is acceptable, or how you would like a desktop app to use the key.

We would keep only the project and file IDs of installed files on the user's PC, so that updates can be checked. Please tell us if this conflicts with the caching rule in the terms (3.1 e).
```

## 신청하면 지켜야 하는 것

- **제작자가 막은 파일은 앱이 받지도, 친구에게 보내지도 않습니다.** 처음 설계(5단계)에는 막힌 파일을 매니저가 친구의 런처로 직접 보낸다고 되어 있습니다. 위의 답과 맞지 않으므로 CurseForge의 막힌 파일은 친구도 웹 페이지에서 받게 바꿉니다.
- 받은 정보는 저장하지 않습니다. 설치한 파일의 번호를 저장해도 되는지는 신청서에서 묻습니다.
- 키는 저장소에 넣지 않고 앱을 만들 때만 넣습니다. 새어 나가면 새로 받습니다.
- 돈을 받는 기능을 넣게 되면 먼저 CurseForge에 알립니다.

; Makes the installer of the launcher. `tools/release.py --launcher` calls it:
;
;     ISCC /DVersion=0.3.0 /DExe=<the exe> /O<folder> tools\launcher.iss
;
; Setup is for the user alone and never asks for an administrator. There is no folder
; to choose: the program goes to `%LOCALAPPDATA%\Programs\oli launcher`, and what the
; launcher keeps is always in `%LOCALAPPDATA%\oli-launcher`, see `paths.rs` of the
; launcher. `oli-launcher:` is registered for this user, by which the page of a link
; opens the launcher, and goes with it.
;
; The removal asks what goes with the launcher. Without windows all of it stays.
;
; To try it out beside the real one, give another /DAppId. Such a trial setup has a
; name and a program folder of its own, leaves `oli-launcher:` alone, starts nothing
; at its end, and its removal takes the program only: the launcher's folder is the real
; one's, which it never touches.

#ifndef Version
  #error Give the version: /DVersion=0.1.0
#endif
#ifndef Exe
  #error Give the exe: /DExe=C:\...\oli-launcher.exe
#endif
#define ExeName "oli-launcher.exe"
#ifdef AppId
  ; Another app beside the real one.
  #define TryOut
#endif
#ifndef AppId
  ; Never another one: Windows would take the next version for another app.
  #define AppId "57453D5D-B9FE-49F1-B4D2-BA3264D6F32C"
#endif
#ifndef AppName
  #define AppName "oli launcher"
#endif
#ifdef TryOut
  ; Whatever was given: the program folder and the shortcuts go by this name.
  #define AppName AppName + " trial"
#endif
#ifndef SetupName
  #define SetupName "oli-launcher-setup"
#endif

[Setup]
AppId={{{#AppId}}
AppName={#AppName}
AppVersion={#Version}
AppVerName={#AppName}
AppPublisher=duck-oli
AppPublisherURL=https://github.com/duck-oli/oli-server-manager
VersionInfoVersion={#Version}
OutputBaseFilename={#SetupName}
; The manager's icon for now, as the launcher's exe has it.
SetupIconFile=..\crates\manager\assets\app.ico
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DefaultDirName={autopf}\{#AppName}
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#ExeName}
; As `plain_name` in `single.rs`. The user ends the launcher, setup never does.
AppMutex=oli-launcher-running
SetupMutex={#SetupName}
CloseApplications=no
RestartApplications=no
WizardStyle=modern
Compression=lzma2/max

[Languages]
Name: "korean"; MessagesFile: "compiler:Languages\Korean.isl"

[Messages]
SetupAppRunningError=%1이(가) 켜져 있습니다.%n%n런처를 끝낸 뒤 확인을 누르세요.
UninstallAppRunningError=%1이(가) 켜져 있습니다.%n%n런처를 끝낸 뒤 확인을 누르세요.
WizardSelectTasks=바로가기
SelectTasksDesc=시작 메뉴에는 항상 만듭니다.
SelectTasksLabel2=
FinishedHeadingLabel=설치했습니다
FinishedLabelNoIcons=
FinishedLabel=
ClickFinish=

[Tasks]
Name: "desktop"; Description: "바탕 화면에 바로가기 만들기"; Flags: unchecked

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "{#ExeName}"; Flags: ignoreversion
; The licenses of what is in the exe. The launcher writes its own there again, as an
; update replaces the exe alone.
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#ExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#ExeName}"; Tasks: desktop

[Registry]
; What the page of a link opens. The launcher takes one argument, so the address is in
; quotes of its own.
#ifndef TryOut
Root: HKCU; Subkey: "Software\Classes\oli-launcher"; ValueType: string; ValueData: "URL:{#AppName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\oli-launcher"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\oli-launcher\DefaultIcon"; ValueType: string; ValueData: """{app}\{#ExeName}"",0"
Root: HKCU; Subkey: "Software\Classes\oli-launcher\shell\open\command"; ValueType: string; ValueData: """{app}\{#ExeName}"" ""%1"""
#endif

[UninstallDelete]
; What an update of the launcher can leave beside the exe, see `update.rs` of the core.
Type: files; Name: "{app}\{#ExeName}.update-new"
Type: files; Name: "{app}\{#ExeName}.update-new.part"
Type: files; Name: "{app}\{#ExeName}.update-old"
Type: files; Name: "{app}\{#ExeName}.update-undo"

[Run]
#ifndef TryOut
Filename: "{app}\{#ExeName}"; Description: "런처 켜기"; Flags: nowait postinstall skipifsilent
#endif

; All of it is the removal's questions about the launcher's folder.
#ifndef TryOut
[Code]
var
  RemoveDownloads, RemoveRecords, RemoveGames: Boolean;
  { Something that was chosen is still there. }
  Left: Boolean;
  { The folders the friend set for games, but those under `games`, which go by their
    own question. }
  Saved: TArrayOfString;

{ Removing }

function Choice(Form: TSetupForm; Top: Integer; Caption: String; Checked: Boolean): TNewCheckBox;
begin
  Result := TNewCheckBox.Create(Form);
  Result.Parent := Form;
  Result.SetBounds(ScaleX(20), ScaleY(Top), ScaleX(380), ScaleY(20));
  Result.Caption := Caption;
  Result.Checked := Checked;
end;

{ The one question. False if the user wants the launcher to stay. }
function AskWhatGoes(): Boolean;
var
  Form: TSetupForm;
  Title, Path: TNewStaticText;
  Downloads, Records, Games: TNewCheckBox;
  Go, Stay: TNewButton;
begin
  Form := CreateCustomForm(ScaleX(420), ScaleY(196), False, True);
  try
    Form.Caption := '{#AppName} 제거';
    Title := TNewStaticText.Create(Form);
    Title.Parent := Form;
    Title.SetBounds(ScaleX(20), ScaleY(18), ScaleX(380), ScaleY(18));
    Title.Caption := '함께 지울 것을 고르세요.';

    Downloads := Choice(Form, 46, '게임 파일과 Java', RemoveDownloads);
    Records := Choice(Form, 72, '설정, 서버 목록, 로그인', RemoveRecords);
    Games := Choice(Form, 98, '게임 폴더 (월드, 설정, 내 모드)', RemoveGames);

    Path := TNewStaticText.Create(Form);
    Path.Parent := Form;
    Path.SetBounds(ScaleX(20), ScaleY(124), ScaleX(380), ScaleY(18));
    Path.Caption := '%LOCALAPPDATA%\oli-launcher';
    Path.Enabled := False;

    Go := TNewButton.Create(Form);
    Go.Parent := Form;
    Go.SetBounds(ScaleX(224), ScaleY(154), ScaleX(84), ScaleY(26));
    Go.Caption := '제거';
    Go.ModalResult := mrOk;

    Stay := TNewButton.Create(Form);
    Stay.Parent := Form;
    Stay.SetBounds(ScaleX(316), ScaleY(154), ScaleX(84), ScaleY(26));
    Stay.Caption := '취소';
    Stay.ModalResult := mrCancel;
    Stay.Cancel := True;

    Form.ActiveControl := Stay;
    Result := Form.ShowModal() = mrOk;
    RemoveDownloads := Downloads.Checked;
    RemoveRecords := Records.Checked;
    RemoveGames := Games.Checked;
  finally
    Form.Free();
  end;
end;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  RemoveDownloads := False;
  RemoveRecords := False;
  RemoveGames := False;
  { Without anyone to ask, all of the launcher's folder stays. }
  if UninstallSilent() then
    exit;
  { What can be fetched again. What the friend made goes only if chosen. }
  RemoveDownloads := True;
  Result := AskWhatGoes();
end;

{ Whether `Path` is a link to another place, such as a junction the friend made. }
function IsLink(Path: String): Boolean;
var
  Found: TFindRec;
begin
  Result := False;
  if FindFirst(Path, Found) then
  try
    { FILE_ATTRIBUTE_REPARSE_POINT }
    Result := (Found.Attributes and $400) <> 0;
  finally
    FindClose(Found);
  end;
end;

function Data(): String;
begin
  Result := ExpandConstant('{localappdata}\oli-launcher');
end;

{ Whether `Path` is `Folder` or in it, however the letters are written. }
function IsIn(Path, Folder: String): Boolean;
begin
  Result := Pos(AnsiLowercase(Folder) + '\', AnsiLowercase(Path) + '\') = 1;
end;

{ Reads what the launcher lists, see `choices.rs`. False where folders may be set that
  cannot be told: there are choices, and no list that can be read. }
function ReadSaved(): Boolean;
var
  Lines: TArrayOfString;
  I, Count: Integer;
begin
  SetArrayLength(Saved, 0);
  Result := LoadStringsFromFile(Data() + '\state\game-folders.txt', Lines);
  if not Result then
  begin
    Result := not FileExists(Data() + '\state\choices.json');
    exit;
  end;
  Count := 0;
  for I := 0 to GetArrayLength(Lines) - 1 do
    if (Lines[I] <> '') and not IsIn(Lines[I], Data() + '\games') then
    begin
      SetArrayLength(Saved, Count + 1);
      Saved[Count] := Lines[I];
      Count := Count + 1;
    end;
end;

{ Whether `Path` is a saved game folder or in one. }
function IsSaved(Path: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 0 to GetArrayLength(Saved) - 1 do
    if IsIn(Path, Saved[I]) then
      Result := True;
end;

{ Whether `Path` is kept for a saved game folder that it is or has in it. }
function HoldsSaved(Path: String): Boolean;
var
  I: Integer;
begin
  Result := IsSaved(Path);
  for I := 0 to GetArrayLength(Saved) - 1 do
    if IsIn(Saved[I], Path) then
      Result := True;
end;

{ Removes a folder with all in it, but no saved game folder, and nothing that a link
  leads to: the link stays, and so do the folders around it. `saves` in a game folder
  can be a link to the worlds of the friend's own Minecraft. }
procedure Clear(Path: String);
var
  Found: TFindRec;
  Below: String;
begin
  if IsLink(Path) or IsSaved(Path) then
    exit;
  if FindFirst(Path + '\*', Found) then
  try
    repeat
      if (Found.Name <> '.') and (Found.Name <> '..') then
      begin
        Below := Path + '\' + Found.Name;
        { FILE_ATTRIBUTE_DIRECTORY. Of a link to a file, only the link goes. }
        if (Found.Attributes and $10) <> 0 then
          Clear(Below)
        else
          DeleteFile(Below);
      end;
    until not FindNext(Found);
  finally
    FindClose(Found);
  end;
  RemoveDir(Path);
end;

{ Removes one folder of the launcher's. What is held, linked or saved stays. }
procedure Gone(Name: String);
var
  Path: String;
begin
  Path := Data() + '\' + Name;
  if not IsLink(Data()) then
    Clear(Path);
  if (FileExists(Path) or DirExists(Path)) and not HoldsSaved(Path) then
    Left := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep <> usPostUninstall then
    exit;
  { Nothing chosen, as in a silent removal: the folder stays as it is, also an empty one. }
  if not (RemoveDownloads or RemoveRecords or RemoveGames) then
    exit;
  Left := False;
  { Before the records go, among which the list is. Where it cannot be read, a game
    folder could be in any of the downloads. }
  if not ReadSaved() and RemoveDownloads then
  begin
    RemoveDownloads := False;
    Left := True;
  end;
  if RemoveDownloads then Gone('minecraft');
  if RemoveDownloads then Gone('java');
  if RemoveDownloads then Gone('cache');
  if RemoveDownloads then Gone('tmp');
  if RemoveRecords then Gone('state');
  if RemoveRecords then Gone('log');
  if RemoveGames then Gone('games');
  { Only if nothing is left in it. }
  if not IsLink(Data()) then
    RemoveDir(Data());
  if Left then
    SuppressibleMsgBox('일부를 지우지 못했습니다.' + #13#10 + '%LOCALAPPDATA%\oli-launcher', mbInformation, MB_OK, IDOK);
end;
#endif

; Makes the installer of the launcher. `tools/release.py --launcher` calls it:
;
;     ISCC /DVersion=1.0.0 /DExe=<the exe> /O<folder> tools\launcher.iss
;
; There is one page: the folder, the box for the shortcut on the desktop, and [설치].
; The friend names one folder, and the program goes to `app` in it, with the game
; files, Java, the games and the cache beside it. What the launcher knows of the friend
; is always in `%LOCALAPPDATA%\oli-launcher`, see `paths.rs` of the launcher. Over an
; installation that is there the folder stays, and all in it. For setup without
; windows, /DIR names the folder.
;
; Which folder is offered, which ones do and why one does not is asked of the exe, see
; `crates/launcher/src/setup.rs`. Setup runs without an administrator. Where the folder
; takes one, the exe has Windows ask and gives the user that folder alone. Without
; windows nothing is asked, and setup fails.
;
; `oli-launcher:` is registered for this user, by which the page of a link opens the
; launcher, and goes with it.
;
; The removal asks what goes with the launcher. Without windows all of it stays.
;
; To try it out beside the real one, give another /DAppId. Such a trial setup has a
; name of its own, leaves `oli-launcher:` alone, starts nothing at its end, and its
; removal takes the program only. It does not tell the launcher its folder either, so
; that one goes on as a build does: all it keeps is the real one's, and it never
; updates itself.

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
AppPublisherURL=https://github.com/duck-oli/oli-launcher
VersionInfoVersion={#Version}
OutputBaseFilename={#SetupName}
; As the launcher's exe has it.
SetupIconFile=..\crates\launcher\assets\app.ico
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; The one folder. The program goes to `app` in it, which the code below sets, as it
; sets the folder that is offered.
DefaultDirName={localappdata}\oli-launcher
UsePreviousAppDir=no
DisableWelcomePage=yes
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
UninstallDisplayName={#AppName}
; `installed.rs` of the core knows the entry of the launcher by this.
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
; Without a window the launcher is there only while a game runs or files are fetched.
SetupAppRunningError=%1이(가) 켜져 있습니다.%n%n게임과 런처를 끄고 확인을 누르세요.
UninstallAppRunningError=%1이(가) 켜져 있습니다.%n%n게임과 런처를 끄고 확인을 누르세요.
FinishedHeadingLabel=설치했습니다
FinishedLabelNoIcons=
FinishedLabel=
ClickFinish=

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "{#ExeName}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
; The licenses of what is in the exe. The launcher writes its own there again, as an
; update replaces the exe alone.
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#ExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#ExeName}"; Check: WantsDesktop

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

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{{#AppId}}_is1';
  ProgramIdValue = 'ProgramDirectoryId';
  { The one folder that was named: `ONE_FOLDER` in `installed.rs` of the core, by which
    the launcher knows where it is. }
  OneFolderValue = 'OneFolder';
  { `NEEDS` in `setup.rs`: an administrator has to give the one folder. }
  NeedsRights = 3;

var
  Folder: TInputDirWizardPage;
  Desktop: TNewCheckBox;
  InnoBrowse: TNotifyEvent;
  ProgramBefore, ProgramBeforeId, OneFolder: String;
  AnswerNumber: Integer;
  RemoveDownloads, RemoveRecords, RemoveGames: Boolean;
  { Something that was chosen is still there, and the folder it is in. }
  Left: Boolean;
  LeftIn: String;
  { The folders the friend set for games, but those under `games`, which go by their
    own question. }
  Saved: TArrayOfString;

{ An argument in quotes. A backslash before the closing one would take it away. }
function Quoted(Text: String): String;
begin
  if (Text <> '') and (Text[Length(Text)] = '\') then
    Text := Text + '\';
  Result := ' "' + Text + '"';
end;

{ Asks the exe that is to be installed, and gives its exit code, and what it says as a
  list of lines. }
function AskSetup(What, Args: String; var Said: TArrayOfString): Integer;
var
  Exe, Answer: String;
begin
  Exe := ExpandConstant('{tmp}\{#ExeName}');
  if not FileExists(Exe) then
    ExtractTemporaryFile('{#ExeName}');
  AnswerNumber := AnswerNumber + 1;
  Answer := ExpandConstant('{tmp}\answer-') + IntToStr(AnswerNumber) + '.txt';
  SetArrayLength(Said, 0);
  if not Exec(Exe, '--setup ' + What + Quoted(Answer) + Args, '', SW_HIDE, ewWaitUntilTerminated, Result) then
    Result := -1;
  LoadStringsFromFile(Answer, Said);
end;

function Joined(Said: TArrayOfString): String;
var
  I: Integer;
begin
  Result := '';
  for I := 0 to GetArrayLength(Said) - 1 do
    Result := Result + Said[I];
  if Result = '' then
    Result := '런처 파일을 실행하지 못했습니다. 백신이 막고 있으면 허용한 뒤 다시 하세요.';
end;

function ProgramId(Dir: String): String;
var
  Said: TArrayOfString;
begin
  Result := '';
  if (Dir <> '') and (AskSetup('program-id', Quoted(Dir), Said) = 0)
    and (GetArrayLength(Said) = 1)
  then
    Result := Said[0];
end;

procedure ReadRegistration();
var
  Before, BeforeId, RecordedId, Uninstaller: String;
begin
  ProgramBefore := '';
  ProgramBeforeId := '';
  { What is read counts only once all of it was found good: a folder that only stands
    there would pass for one that is installed, and not be checked. }
  if not RegQueryStringValue(HKCU, UninstallKey, 'InstallLocation', Before)
    or not RegQueryStringValue(HKCU, UninstallKey, 'UninstallString', Uninstaller)
    or not RegQueryStringValue(HKCU, UninstallKey, ProgramIdValue, RecordedId)
  then
    exit;
  Before := RemoveBackslashUnlessRoot(Before);
  { One from before there was a folder to choose: the folder above its program is no
    folder of the launcher's, and is not taken for one. }
  if CompareText(ExtractFileName(Before), 'app') <> 0 then
    exit;
  Uninstaller := RemoveQuotes(Uninstaller);
  { The exe can be gone, such as taken by a virus scanner: the installation is still
    there, and this puts it back. }
  if not FileExists(Uninstaller) or not FileExists(ChangeFileExt(Uninstaller, '.dat')) then
    exit;
  BeforeId := ProgramId(Before);
  if (BeforeId = '') or (BeforeId <> RecordedId)
    or (BeforeId <> ProgramId(ExtractFileDir(Uninstaller)))
  then
    exit;
  ProgramBefore := Before;
  ProgramBeforeId := BeforeId;
end;

{ Has the exe look at the folder, `check`, or take it, `write`, and gives why it did
  not, or nothing. Over an installation the folder of before stays, whatever is named.
  Where the folder takes an administrator, the exe has Windows ask for one: so that is
  only for right after [설치] was pressed, and without windows nothing is asked. }
function SetPlace(How: String): String;
var
  Said: TArrayOfString;
  Args: String;
  Code: Integer;
begin
  Args := Quoted(ProgramBefore) + Quoted(Trim(Folder.Values[0]));
  Code := AskSetup(How, Args, Said);
  if (Code = NeedsRights) and (How = 'check') and not WizardSilent() then
    Code := AskSetup('allow', Args, Said);
  if (Code = 0) and (GetArrayLength(Said) = 1) then
  begin
    { As it was understood, such as with a folder that has other things in it. }
    OneFolder := Said[0];
#ifdef TryOut
    { The program of another setup, such as the real one, is never written over, and
      would go with the removal of this one. }
    if (ProgramBeforeId = '') and FileExists(AddBackslash(OneFolder) + 'app\{#ExeName}') then
    begin
      Result := '다른 파일이 들어 있는 폴더입니다. 빈 폴더를 고르세요.';
      exit;
    end;
#endif
    Folder.Values[0] := OneFolder;
    WizardForm.DirEdit.Text := AddBackslash(OneFolder) + 'app';
    Result := '';
  end
  else
    Result := Joined(Said);
end;

{ The page counts as done only if the exe takes the folder. }
function CheckFolder(Sender: TWizardPage): Boolean;
var
  Problem: String;
begin
  Problem := SetPlace('check');
  Result := Problem = '';
  if not Result then
    SuppressibleMsgBox(Problem, mbError, MB_OK, IDOK);
end;

{ Inno's dialog has its button for a new folder only if it adds no name itself, so the
  name is added here to what is picked: D:\ becomes D:\ and the launcher's name. }
procedure Browse(Sender: TObject);
var
  Before, Picked: String;
begin
  Before := Folder.Values[0];
  InnoBrowse(Sender);
  Picked := Folder.Values[0];
  if (Picked <> Before) and (Picked <> '')
    and (CompareText(ExtractFileName(RemoveBackslashUnlessRoot(Picked)), '{#AppName}') <> 0)
  then
    Folder.Values[0] := AddBackslash(Picked) + '{#AppName}';
end;

{ What /DIR names: the last one, which is the one Inno takes. Nothing if there is none. }
function DirGiven(): String;
var
  I: Integer;
begin
  Result := '';
  for I := 1 to ParamCount do
    if CompareText(Copy(ParamStr(I), 1, 5), '/DIR=') = 0 then
      Result := Copy(ParamStr(I), 6, Length(ParamStr(I)));
  if CompareText(Copy(Result, 1, 7), 'expand:') = 0 then
    Result := ExpandConstant(Copy(Result, 8, Length(Result)));
end;

{ Whether /DIR says from the drive or the server on where it is. What was typed is
  looked at: Inno has made it a full path below the working folder by now. }
function DirIsFull(): Boolean;
var
  Dir, Start: String;
begin
  Dir := DirGiven();
  Start := Copy(Dir, 2, 2);
  Result := (Dir = '') or (Start = ':\') or (Start = ':/')
    or (Copy(Dir, 1, 2) = '\\') or (Copy(Dir, 1, 2) = '//');
end;

{ Before anything is shown or written. }
function InitializeSetup(): Boolean;
begin
  ReadRegistration();
  { Over an installation /DIR is not looked at. }
  Result := (ProgramBeforeId <> '') or DirIsFull();
  if not Result then
    SuppressibleMsgBox('/DIR에는 드라이브부터 시작하는 전체 경로를 적으세요.', mbError, MB_OK, IDOK);
end;

#ifndef TryOut
{ The folder a removal left games or downloads in, while it still bears the mark of
  the setup: anybody can write the value, so it is checked as any other folder. }
function Kept(): String;
begin
  if not RegQueryStringValue(HKCU, 'Software\{#AppName}', 'Kept', Result)
    or not FileExists(Result + '\.oli-launcher')
  then
    Result := '';
end;
#endif

{ The folder that is offered: the one of before, what /DIR names, the one
  a removal left something in, or what the exe says
  is good on this PC. }
function Offered(): String;
var
  Said: TArrayOfString;
begin
  if ProgramBeforeId <> '' then
    Result := ExtractFileDir(ProgramBefore)
  else if DirGiven() <> '' then
    Result := WizardForm.DirEdit.Text
#ifdef TryOut
  { One of its own: the usual one is the real launcher's. }
  else if True then
    Result := ExpandConstant('{localappdata}\{#AppName}')
#endif
#ifndef TryOut
  else if Kept() <> '' then
    Result := Kept()
  else if (AskSetup('default', '', Said) = 0) and (GetArrayLength(Said) = 1) then
    Result := Said[0]
#endif
  else
    Result := WizardForm.DirEdit.Text;
end;

{ The one page: the folder, below it the box for the desktop, and [설치]. }
procedure InitializeWizard();
begin
  Folder := CreateInputDirPage(wpWelcome, '설치 위치', '', '', False, '{#AppName}');
  Folder.Add('');
  InnoBrowse := Folder.Buttons[0].OnClick;
  Folder.Buttons[0].OnClick := @Browse;
  Folder.OnNextButtonClick := @CheckFolder;
  Folder.Values[0] := Offered();
  { Over an installation nothing moves: the folder is shown, and cannot be changed. }
  Folder.Edits[0].Enabled := ProgramBeforeId = '';
  Folder.Buttons[0].Enabled := ProgramBeforeId = '';

  Desktop := TNewCheckBox.Create(Folder);
  Desktop.Parent := Folder.Surface;
  Desktop.Left := Folder.Edits[0].Left;
  Desktop.Top := Folder.Edits[0].Top + Folder.Edits[0].Height + ScaleY(16);
  Desktop.Width := Folder.SurfaceWidth;
  Desktop.Height := ScaleY(20);
  Desktop.Caption := '바탕 화면에 바로가기 만들기';
  { Ticked from the start: the desktop is where the launcher is looked for the next
    day. Afterwards as it was chosen the last time. }
  Desktop.Checked := GetPreviousData('Desktop', '1') = '1';
end;

function WantsDesktop(): Boolean;
begin
  Result := Desktop.Checked;
end;

procedure RegisterPreviousData(PreviousDataKey: Integer);
begin
  if Desktop.Checked then
    SetPreviousData(PreviousDataKey, 'Desktop', '1')
  else
    SetPreviousData(PreviousDataKey, 'Desktop', '0');
end;

{ No page follows but the end, so the button says what it does. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = Folder.ID then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

{ Before anything is installed: if the folder cannot be taken, nothing is. Setup without
  windows has shown no page by now, so `write` checks all that `check` does. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := SetPlace('write');
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  InstalledId: String;
begin
  if CurStep <> ssPostInstall then
    exit;
  InstalledId := ProgramId(ExpandConstant('{app}'));
  if InstalledId = '' then
    Log('Could not identify the installed program directory.')
  else if not RegWriteStringValue(HKCU, UninstallKey, ProgramIdValue, InstalledId) then
    Log('Could not record the installed program directory identity.');
#ifndef TryOut
  { Inno writes its entry anew each time. }
  if not RegWriteStringValue(HKCU, UninstallKey, OneFolderValue, OneFolder) then
    Log('Could not record the folder that was named.');
#endif
end;

{ Removing }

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

{ Removes the folder if nothing is in it. A link is the friend's and stays: RemoveDir
  would take it also where what it leads to is full. }
procedure RemoveEmpty(Path: String);
begin
  if not IsLink(Path) then
    RemoveDir(Path);
end;

{ Where the launcher keeps what it knows of the friend. }
function Data(): String;
begin
  Result := ExpandConstant('{localappdata}\oli-launcher');
end;

{ The one folder, where all that is large is: the one the program's folder is in. }
function Place(): String;
begin
  Result := ExtractFileDir(ExpandConstant('{app}'));
end;

{ Whether the setup took the one folder: its mark is there, `MARK` in `place.rs`. What
  is beside it the launcher made. }
function Made(): Boolean;
begin
  Result := FileExists(Place() + '\.oli-launcher');
end;

{ The mark goes once nothing the launcher made is beside it. While something is, the
  folder is known as the launcher's when it is installed there again. }
procedure DropMark();
var
  P: String;
begin
  P := Place() + '\';
  if not (DirExists(P + 'minecraft') or DirExists(P + 'java') or DirExists(P + 'games')
    or DirExists(P + 'cache') or DirExists(P + 'tmp'))
  then
    DeleteFile(Place() + '\.oli-launcher');
end;

#ifndef TryOut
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
  Title: TNewStaticText;
  Downloads, Records, Games: TNewCheckBox;
  Go, Stay: TNewButton;
begin
  Form := CreateCustomForm(ScaleX(420), ScaleY(176), False, True);
  try
    Form.Caption := '{#AppName} 제거';
    Title := TNewStaticText.Create(Form);
    Title.Parent := Form;
    Title.SetBounds(ScaleX(20), ScaleY(18), ScaleX(380), ScaleY(18));
    Title.Caption := '함께 지울 것을 고르세요.';

    Downloads := Choice(Form, 46, '받은 게임 파일', RemoveDownloads);
    Records := Choice(Form, 72, '설정, 서버 목록, 로그인', RemoveRecords);
    Games := Choice(Form, 98, '게임 폴더 (월드, 설정, 내 모드)', RemoveGames);

    Go := TNewButton.Create(Form);
    Go.Parent := Form;
    Go.SetBounds(ScaleX(224), ScaleY(134), ScaleX(84), ScaleY(26));
    Go.Caption := '제거';
    Go.ModalResult := mrOk;

    Stay := TNewButton.Create(Form);
    Stay.Parent := Form;
    Stay.SetBounds(ScaleX(316), ScaleY(134), ScaleX(84), ScaleY(26));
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
  { Without anyone to ask, all of the launcher's folders stays. }
  if UninstallSilent() then
    exit;
  { What can be fetched again. What the friend made goes only if chosen. }
  RemoveDownloads := True;
  Result := AskWhatGoes();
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
    if (Lines[I] <> '') and not IsIn(Lines[I], Place() + '\games') then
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

{ Where a folder of the launcher's is: what it knows of the friend with the rest of
  that, and all else in the one folder. }
function Above(Name: String): String;
begin
  if (Name = 'state') or (Name = 'log') then
    Result := Data()
  else
    Result := Place();
end;

{ Removes one folder of the launcher's, by its name alone: nothing else that lies in
  the one folder goes. What is held, linked or saved stays. In a folder the setup did
  not take nothing goes at all: what is called so there is not the launcher's. }
procedure Gone(Name: String);
var
  Path: String;
begin
  if (CompareText(Above(Name), Place()) = 0) and not Made() then
    exit;
  Path := Above(Name) + '\' + Name;
  if not IsLink(Above(Name)) then
    Clear(Path);
  if (FileExists(Path) or DirExists(Path)) and not HoldsSaved(Path) then
  begin
    Left := True;
    if LeftIn = '' then
      LeftIn := Above(Name);
  end;
end;

{ What was ticked, and nothing else. }
procedure RemoveChosen();
begin
  { Nothing chosen, as in a silent removal: the folders stay as they are. }
  if not (RemoveDownloads or RemoveRecords or RemoveGames) then
    exit;
  Left := False;
  LeftIn := '';
  { Before the records go, among which the list is. Where it cannot be read, a game
    folder could be in any of the downloads. }
  if not ReadSaved() and RemoveDownloads then
  begin
    RemoveDownloads := False;
    Left := True;
    LeftIn := Place();
  end;
  if RemoveDownloads then Gone('minecraft');
  if RemoveDownloads then Gone('java');
  if RemoveDownloads then Gone('cache');
  if RemoveDownloads then Gone('tmp');
  if RemoveRecords then Gone('state');
  if RemoveRecords then Gone('log');
  if RemoveGames then Gone('games');
  { Only if nothing is left in it. }
  RemoveEmpty(Data());
  if Left then
    SuppressibleMsgBox('일부를 지우지 못했습니다.' + #13#10 + 'PC를 다시 시작한 뒤 이 폴더를 지우세요.' + #13#10 + LeftIn, mbInformation, MB_OK, IDOK);
end;
#endif

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep <> usPostUninstall then
    exit;
#ifndef TryOut
  RemoveChosen();
#endif
  DropMark();
#ifndef TryOut
  { What stayed is offered by the next setup. }
  if Made() then
    RegWriteStringValue(HKCU, 'Software\{#AppName}', 'Kept', Place())
  else
    RegDeleteValue(HKCU, 'Software\{#AppName}', 'Kept');
#endif
  { The one folder goes if nothing is left in it: the friend's own files stay, and so
    does a folder that holds them. Where it is the one of what the launcher keeps, it
    stays as that one does. }
  if CompareText(Place(), Data()) <> 0 then
    RemoveEmpty(Place());
end;

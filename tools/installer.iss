; Makes the installer. `tools/release.py` calls it, after the exe is checked and signed:
;
;     ISCC /DVersion=0.1.1 /DExe=<the exe> /O<folder> tools\installer.iss
;
; The user names one folder, and the program, the servers, Java and the cache each get a
; folder in it. Over an installation that is there, all stays where it is. For setup
; without windows, /DIR names that folder, and /SERVERS, /JAVA and /CACHE count before
; what comes of it.
;
; Setup runs without an administrator. Where the one folder takes one, the exe has
; Windows ask and gives the user that folder, and all goes on as before. Without
; windows nothing is asked, and setup fails. Started as an administrator, a new
; folder among the programs is given to the user the same way, with no question to
; show: the app as it is started later could not write there otherwise.
;
; What is asked of the exe here (which places are in use, which will do, what may be
; removed) is in `crates/manager/src/installer.rs`. To try it out beside the real one,
; give another /DAppId, /DAppName and /DSetupName. Such a one leaves what starts the
; app with Windows alone.

#ifndef Version
  #error Give the version: /DVersion=0.1.0
#endif
#ifndef Exe
  #error Give the exe: /DExe=C:\...\oli-server-manager.exe
#endif
#define ExeName "oli-server-manager.exe"
#ifdef AppId
  ; Another app beside the real one.
  #define TryOut
#endif
#ifndef AppId
  ; Never another one: Windows would take the next version for another app.
  #define AppId "F08CF4CF-7E6E-41F4-9E2C-9CD939240867"
#endif
#ifndef AppName
  #define AppName "oli server manager"
#endif
#ifndef SetupName
  #define SetupName "oli-server-manager-setup"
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
SetupIconFile=..\crates\manager\assets\app.ico
; For the user alone, without an administrator.
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; The one folder. The program goes to `app` in it, which the code below sets.
DefaultDirName={%USERPROFILE}\{#AppName}
UsePreviousAppDir=no
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
UninstallDisplayName={#AppName}
; `installed.rs` knows the entry of the app by this.
UninstallDisplayIcon={app}\{#ExeName}
; As `plain_name` in `single.rs`. The user ends the app, setup never does.
AppMutex=mc-server-manager-running
SetupMutex={#SetupName}
CloseApplications=no
RestartApplications=no
WizardStyle=modern
Compression=lzma2/max

[Languages]
Name: "korean"; MessagesFile: "compiler:Languages\Korean.isl"

[Messages]
SetupAppRunningError=%1이(가) 켜져 있습니다.%n%n서버를 끄고 구동기를 끝낸 뒤 확인을 누르세요.
UninstallAppRunningError=%1이(가) 켜져 있습니다.%n%n서버를 끄고 구동기를 끝낸 뒤 확인을 누르세요.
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
; The app shows it too, see `notices.rs`: an update replaces the exe alone.
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#ExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#ExeName}"; Tasks: desktop

[Registry]
; `VALUE` in `autostart.rs`: starting with Windows, which the app switches on and off.
; Setup leaves it as it is, and it goes with the app.
#ifndef TryOut
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "mc-server-manager"; Flags: uninsdeletevalue dontcreatekey
#endif

[UninstallDelete]
; What an update of the app can leave beside the exe, see `update.rs` of the core.
Type: files; Name: "{app}\{#ExeName}.update-new"
Type: files; Name: "{app}\{#ExeName}.update-new.part"
Type: files; Name: "{app}\{#ExeName}.update-old"
Type: files; Name: "{app}\{#ExeName}.update-undo"

[Run]
Filename: "{app}\{#ExeName}"; Description: "구동기 켜기"; Flags: nowait postinstall skipifsilent

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{{#AppId}}_is1';
  ProgramIdValue = 'ProgramDirectoryId';
  { The one folder that was named, where the removal takes it too if it is empty. }
  OneFolderValue = 'OneFolder';
  { `NEEDS` in `installer.rs`: an administrator has to give the one folder. }
  NeedsRights = 3;

var
  Folder: TInputDirWizardPage;
  InnoBrowse: TNotifyEvent;
  ProgramBefore, ProgramBeforeId, OneFolder: String;
  ProgramDir, ServersDir, JavaDir, CacheDir: String;
  AnswerNumber: Integer;
  RemoveDownloads, RemoveRecords: Boolean;

{ An argument in quotes. A backslash before the closing one would take it away. }
function Quoted(Text: String): String;
begin
  if (Text <> '') and (Text[Length(Text)] = '\') then
    Text := Text + '\';
  Result := ' "' + Text + '"';
end;

{ Runs the exe and gives its exit code, and what it says as a list of lines. }
function Ask(Exe, What, Args: String; var Said: TArrayOfString): Integer;
var
  Answer: String;
begin
  AnswerNumber := AnswerNumber + 1;
  Answer := ExpandConstant('{tmp}\answer-') + IntToStr(AnswerNumber) + '.txt';
  SetArrayLength(Said, 0);
  if not Exec(Exe, What + Quoted(Answer) + Args, '', SW_HIDE, ewWaitUntilTerminated, Result) then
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
    Result := '구동기 파일을 실행하지 못했습니다. 백신이 막고 있으면 허용한 뒤 다시 하세요.';
end;

{ The exit code of the exe asked about setup. }
function AskSetup(What, Args: String; var Said: TArrayOfString): Integer;
begin
  if not FileExists(ExpandConstant('{tmp}\{#ExeName}')) then
    ExtractTemporaryFile('{#ExeName}');
  Result := Ask(ExpandConstant('{tmp}\{#ExeName}'), '--setup ' + What, Args, Said);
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
  OneFolder := '';
  { What is read counts only once all of it was found good: a folder that only stands
    there would pass for one that is installed, and not be checked. }
  if not RegQueryStringValue(HKCU, UninstallKey, 'InstallLocation', Before)
    or not RegQueryStringValue(HKCU, UninstallKey, 'UninstallString', Uninstaller)
    or not RegQueryStringValue(HKCU, UninstallKey, ProgramIdValue, RecordedId)
  then
    exit;
  Before := RemoveBackslashUnlessRoot(Before);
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
  if not RegQueryStringValue(HKCU, UninstallKey, OneFolderValue, OneFolder) then
    OneFolder := '';
end;

function Occupied(Path: String): Boolean;
begin
  Result := FileExists(Path) or DirExists(Path);
end;

function CheckProgram(Dir: String): String;
var
  Exe: String;
begin
  Result := '';
  if (ProgramBeforeId <> '') and (ProgramId(Dir) = ProgramBeforeId) then
    exit;
  Exe := AddBackslash(Dir) + '{#ExeName}';
  if Occupied(Exe) or Occupied(Exe + '.update-new')
    or Occupied(Exe + '.update-new.part') or Occupied(Exe + '.update-old')
  then
    Result := '이 폴더에 구동기 또는 업데이트 파일과 이름이 같은 파일이 있습니다. 다른 위치를 고르세요.';
end;

function ParamOrStored(Name, Stored: String): String;
var
  I: Integer;
  Arg, Prefix: String;
begin
  Result := Stored;
  Prefix := '/' + Name + '=';
  for I := 1 to ParamCount do
  begin
    Arg := ParamStr(I);
    if CompareText(Copy(Arg, 1, Length(Prefix)), Prefix) = 0 then
    begin
      Result := Copy(Arg, Length(Prefix) + 1, Length(Arg));
      exit;
    end;
  end;
end;

function Given(Name, Stored: String): String;
begin
  Result := RemoveBackslashUnlessRoot(Trim(ParamOrStored(Name, Stored)));
end;

{ Where all is to go: what comes of the one folder, or, over an installation that is
  there, nothing: an empty place stays as it is when the exe writes. What is given by
  name counts before either. }
function SetPlaces(): String;
var
  Said: TArrayOfString;
begin
  Result := '';
  if ProgramBeforeId = '' then
  begin
    if (AskSetup('folder', Quoted(Trim(Folder.Values[0])) + Quoted('{#AppName}'), Said) <> 0)
      or (GetArrayLength(Said) <> 4)
    then
    begin
      Result := Joined(Said);
      exit;
    end;
    ProgramDir := Said[0];
    ServersDir := Said[1];
    JavaDir := Said[2];
    CacheDir := Said[3];
    { As it was understood, such as with a folder below a drive. }
    OneFolder := ExtractFileDir(ProgramDir);
    Folder.Values[0] := OneFolder;
  end
  else
  begin
    ProgramDir := ProgramBefore;
    ServersDir := '';
    JavaDir := '';
    CacheDir := '';
  end;
  ServersDir := Given('SERVERS', ServersDir);
  JavaDir := Given('JAVA', JavaDir);
  CacheDir := Given('CACHE', CacheDir);
  WizardForm.DirEdit.Text := ProgramDir;
end;

function Chosen(): String;
begin
  Result := Quoted(ProgramDir) + Quoted(ServersDir) + Quoted(JavaDir) + Quoted(CacheDir);
end;

{ Has the exe do `What`, `check` or `write`, with `Args`, and gives why it did not, or
  nothing. Where it takes an administrator for the one folder, the exe has Windows ask
  for one and it is done again: so this is only for right after [다음] or [설치] was
  pressed, and without windows nothing is asked. }
function AskPlaces(What, Args: String): String;
var
  Said: TArrayOfString;
  Code: Integer;
begin
  Code := AskSetup(What, Args, Said);
  if (Code = NeedsRights) and not WizardSilent() then
  begin
    Code := AskSetup('allow', Quoted(ProgramBefore) + Chosen(), Said);
    if Code = 0 then
    begin
      Code := AskSetup(What, Args, Said);
      { Allowed, and still not to be written to: the words of the exe would be of a no.
        These are the ones `messages.rs` has for it. }
      if Code = NeedsRights then
      begin
        Result := '이 폴더의 권한을 바꾸지 못했습니다. 다른 폴더를 고르세요.';
        exit;
      end;
    end;
  end;
  if Code = 0 then
    Result := ''
  else
    Result := Joined(Said);
end;

{ The page counts as done only if the exe takes the places. }
function CheckFolder(Sender: TWizardPage): Boolean;
var
  Problem: String;
begin
  Problem := SetPlaces();
  if Problem = '' then
    Problem := CheckProgram(ProgramDir);
  if Problem = '' then
    Problem := AskPlaces('check', Quoted(ProgramBefore) + Chosen());
  Result := Problem = '';
  if not Result then
    SuppressibleMsgBox(Problem, mbError, MB_OK, IDOK);
end;

{ Inno's dialog has its button for a new folder only if it adds no name itself, so the
  name is added here to what is picked: D:\ becomes D:\ and the app's name. }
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

{ Whether /DIR says from the drive or the server on where it is: the last one, which is
  the one Inno takes. What was typed is looked at: Inno has made it a full path below the
  working folder by now. }
function DirIsFull(): Boolean;
var
  I: Integer;
  Named: Boolean;
  Dir, Start: String;
begin
  Named := False;
  for I := 1 to ParamCount do
    if CompareText(Copy(ParamStr(I), 1, 5), '/DIR=') = 0 then
    begin
      Named := True;
      Dir := Copy(ParamStr(I), 6, Length(ParamStr(I)));
    end;
  if Named and (CompareText(Copy(Dir, 1, 7), 'expand:') = 0) then
    Dir := ExpandConstant(Copy(Dir, 8, Length(Dir)));
  Start := Copy(Dir, 2, 2);
  Result := not Named or (Start = ':\') or (Start = ':/')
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

procedure InitializeWizard();
begin
  Folder := CreateInputDirPage(wpWelcome, '설치 위치', '서버, Java, 캐시 파일도 여기에 둡니다.',
    '', False, '{#AppName}');
  Folder.Add('');
  InnoBrowse := Folder.Buttons[0].OnClick;
  Folder.Buttons[0].OnClick := @Browse;
  Folder.OnNextButtonClick := @CheckFolder;
  { The usual one, or what /DIR names. }
  Folder.Values[0] := WizardForm.DirEdit.Text;
  if ProgramBeforeId <> '' then
    WizardForm.DirEdit.Text := ProgramBefore;
end;

{ Over an installation nothing is asked, and nothing moves. }
function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := (PageID = Folder.ID) and (ProgramBeforeId <> '');
end;

{ Before anything is installed: if the places cannot be taken, nothing is. Setup without
  windows has shown no page by now, so `write` checks all that `check` does. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := SetPlaces();
  if Result = '' then
    Result := CheckProgram(ProgramDir);
  if Result = '' then
    Result := AskPlaces('write', Quoted(ProgramBefore) + Chosen());
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  InstalledId, Problem: String;
begin
  if CurStep = ssInstall then
  begin
    Problem := CheckProgram(ExpandConstant('{app}'));
    if Problem <> '' then
      RaiseException(Problem);
  end;
  if CurStep = ssPostInstall then
  begin
    InstalledId := ProgramId(ExpandConstant('{app}'));
    if InstalledId = '' then
      Log('Could not identify the installed program directory.')
    else if not RegWriteStringValue(HKCU, UninstallKey, ProgramIdValue, InstalledId) then
      Log('Could not record the installed program directory identity.');
    { Inno writes its entry anew each time. }
    if (OneFolder <> '')
      and not RegWriteStringValue(HKCU, UninstallKey, OneFolderValue, OneFolder)
    then
      Log('Could not record the folder that was named.');
  end;
end;

{ Removing }

function AskRemoval(How: String; var Said: TArrayOfString): Integer;
var
  Args: String;
begin
  Args := '';
  if RemoveDownloads then
    Args := Args + ' downloads';
  if RemoveRecords then
    Args := Args + ' records';
  Result := Ask(ExpandConstant('{app}\{#ExeName}'), '--remove-data ' + How, Args, Said);
end;

{ The one question. False if the user wants the app to stay. }
function AskWhatGoes(): Boolean;
var
  Form: TSetupForm;
  Title, Kept, Path: TNewStaticText;
  Downloads, Records: TNewCheckBox;
  Go, Stay: TNewButton;
begin
  Form := CreateCustomForm(ScaleX(420), ScaleY(196), False, True);
  try
    Form.Caption := '{#AppName} 제거';
    Title := TNewStaticText.Create(Form);
    Title.Parent := Form;
    Title.SetBounds(ScaleX(20), ScaleY(18), ScaleX(380), ScaleY(18));
    Title.Caption := '함께 지울 것을 고르세요.';

    Downloads := TNewCheckBox.Create(Form);
    Downloads.Parent := Form;
    Downloads.SetBounds(ScaleX(20), ScaleY(46), ScaleX(380), ScaleY(20));
    Downloads.Caption := 'Java와 캐시 파일';
    Downloads.Checked := RemoveDownloads;

    Records := TNewCheckBox.Create(Form);
    Records.Parent := Form;
    Records.SetBounds(ScaleX(20), ScaleY(72), ScaleX(380), ScaleY(20));
    Records.Caption := '설정, 서버 목록, 기록';
    Records.Checked := RemoveRecords;

    Path := TNewStaticText.Create(Form);
    Path.Parent := Form;
    Path.SetBounds(ScaleX(38), ScaleY(94), ScaleX(362), ScaleY(18));
    Path.Caption := '%LOCALAPPDATA%\mc-server-manager';
    Path.Enabled := False;

    Kept := TNewStaticText.Create(Form);
    Kept.Parent := Form;
    Kept.SetBounds(ScaleX(20), ScaleY(122), ScaleX(380), ScaleY(18));
    Kept.Caption := '서버와 월드는 지우지 않습니다.';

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
  finally
    Form.Free();
  end;
end;

{ All that can be in the way is found out here, while everything is still there. }
function InitializeUninstall(): Boolean;
var
  Said: TArrayOfString;
begin
  Result := True;
  RemoveDownloads := False;
  RemoveRecords := False;
  { The entry is gone by the time this is needed. }
  if not RegQueryStringValue(HKCU, UninstallKey, OneFolderValue, OneFolder) then
    OneFolder := '';
  { Without anyone to ask, all that the user made stays. }
  if UninstallSilent() or not FileExists(ExpandConstant('{app}\{#ExeName}')) then
    exit;
  RemoveDownloads := True;
  repeat
    Result := AskWhatGoes();
    if not Result or (AskRemoval('check', Said) = 0) then
      exit;
    MsgBox(Joined(Said), mbError, MB_OK);
  until False;
end;

{ Whether a link to another folder is at `Path`, such as a junction the user made. }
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

{ Removes the folder if nothing is in it. A link is the user's and stays: RemoveDir
  would take it also where what it leads to is full. }
procedure RemoveEmpty(Path: String);
begin
  if not IsLink(Path) then
    RemoveDir(Path);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Said: TArrayOfString;
begin
  { Before the exe goes. }
  if (CurUninstallStep = usUninstall) and (RemoveDownloads or RemoveRecords) then
    if AskRemoval('now', Said) <> 0 then
      MsgBox(Joined(Said), mbInformation, MB_OK);
  { The one folder goes if nothing is left in it, and before that the folders the app
    made there. Only an empty folder is removed so, and servers, worlds, links and the
    files of others stay; nothing is removed behind a link named `servers`. Among the
    programs the folder above lets nothing be removed: what the user was given of the
    one folder is enough for itself. }
  if (CurUninstallStep = usPostUninstall) and (OneFolder <> '')
    and (CompareText(ExtractFileDir(ExpandConstant('{app}')), OneFolder) = 0)
  then
  begin
    RemoveEmpty(ExpandConstant('{app}'));
    if not IsLink(AddBackslash(OneFolder) + 'servers') then
      RemoveEmpty(AddBackslash(OneFolder) + 'servers\_backups');
    RemoveEmpty(AddBackslash(OneFolder) + 'servers');
    RemoveEmpty(AddBackslash(OneFolder) + 'java');
    RemoveEmpty(AddBackslash(OneFolder) + 'cache');
    RemoveEmpty(OneFolder);
  end;
end;

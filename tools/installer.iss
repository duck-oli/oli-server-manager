; Makes the installer. `tools/release.py` calls it, after the exe is checked and signed:
;
;     ISCC /DVersion=0.1.0 /DExe=<the exe> /O<folder> tools\installer.iss
;
; What is asked of the exe here (which places are in use, which will do, what may be
; removed) is in `crates/manager/src/installer.rs`. To try it out beside the real one,
; give another /DAppId, /DAppName and /DSetupName.

#ifndef Version
  #error Give the version: /DVersion=0.1.0
#endif
#ifndef Exe
  #error Give the exe: /DExe=C:\...\oli-server-manager.exe
#endif
#define ExeName "oli-server-manager.exe"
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
DefaultDirName={autopf}\{#AppName}
; The places are asked for on a page of their own.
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

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#ExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#ExeName}"; Tasks: desktop

[Run]
Filename: "{app}\{#ExeName}"; Description: "구동기 켜기"; Flags: nowait postinstall skipifsilent

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{{#AppId}}_is1';
  ProgramIdValue = 'ProgramDirectoryId';
  InProgram = 0;
  InServers = 1;
  InJava = 2;
  InCache = 3;

var
  Places: TInputDirWizardPage;
  ProgramBefore, UninstallerBefore, ProgramBeforeId: String;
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

function AskSetup(What, Args: String; var Said: TArrayOfString): Boolean;
begin
  if not FileExists(ExpandConstant('{tmp}\{#ExeName}')) then
    ExtractTemporaryFile('{#ExeName}');
  Result := Ask(ExpandConstant('{tmp}\{#ExeName}'), '--setup ' + What, Args, Said) = 0;
end;

function ProgramId(Dir: String): String;
var
  Said: TArrayOfString;
begin
  Result := '';
  if (Dir <> '') and AskSetup('program-id', Quoted(Dir), Said)
    and (GetArrayLength(Said) = 1)
  then
    Result := Said[0];
end;

procedure ReadRegistration();
var
  RecordedId: String;
begin
  ProgramBefore := '';
  UninstallerBefore := '';
  ProgramBeforeId := '';
  if not RegQueryStringValue(HKCU, UninstallKey, 'InstallLocation', ProgramBefore)
    or not RegQueryStringValue(HKCU, UninstallKey, 'UninstallString', UninstallerBefore)
    or not RegQueryStringValue(HKCU, UninstallKey, ProgramIdValue, RecordedId)
  then
    exit;
  ProgramBefore := RemoveBackslashUnlessRoot(ProgramBefore);
  UninstallerBefore := RemoveQuotes(UninstallerBefore);
  if FileExists(AddBackslash(ProgramBefore) + '{#ExeName}')
    and FileExists(UninstallerBefore)
    and FileExists(ChangeFileExt(UninstallerBefore, '.dat'))
  then
  begin
    ProgramBeforeId := ProgramId(ProgramBefore);
    if (ProgramBeforeId <> RecordedId)
      or (ProgramBeforeId <> ProgramId(ExtractFileDir(UninstallerBefore)))
    then
      ProgramBeforeId := '';
  end;
  if ProgramBeforeId = '' then
    ProgramBefore := '';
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

procedure UseRegisteredProgramDir();
begin
  { Keep the registered path when the selected path is an alias of that directory.
    Inno can then also reopen the same uninstall log with RedirectionGuard on. }
  if (ProgramBeforeId <> '') and (ProgramId(Places.Values[InProgram]) = ProgramBeforeId)
    and (ProgramId(ProgramBefore) = ProgramBeforeId)
  then
  begin
    if CompareText(Places.Values[InProgram], ProgramBefore) <> 0 then
      Log('The selected program path aliases the registered directory.');
    Places.Values[InProgram] := ProgramBefore;
    WizardForm.DirEdit.Text := ProgramBefore;
  end;
end;

function Chosen(): String;
begin
  Result := Quoted(Places.Values[InProgram]) + Quoted(Places.Values[InServers])
    + Quoted(Places.Values[InJava]) + Quoted(Places.Values[InCache]);
end;

{ The page counts as done only if the exe takes the places. }
function CheckPlaces(Sender: TWizardPage): Boolean;
var
  Said: TArrayOfString;
  Problem: String;
  I: Integer;
begin
  for I := InProgram to InCache do
    Places.Values[I] := RemoveBackslashUnlessRoot(Trim(Places.Values[I]));
  UseRegisteredProgramDir();
  Problem := CheckProgram(Places.Values[InProgram]);
  if Problem = '' then
    if not AskSetup('check', Quoted(ProgramBefore) + Chosen(), Said) then
      Problem := Joined(Said);
  Result := Problem = '';
  if Result then
    WizardForm.DirEdit.Text := Places.Values[InProgram]
  else
    SuppressibleMsgBox(Problem, mbError, MB_OK, IDOK);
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

procedure InitializeWizard();
var
  Said: TArrayOfString;
begin
  Places := CreateInputDirPage(wpWelcome, '설치 위치', '바꾸지 않아도 됩니다.', '', False, '');
  Places.Add('구동기');
  Places.Add('서버');
  Places.Add('Java');
  Places.Add('캐시 파일');
  Places.OnNextButtonClick := @CheckPlaces;

  Places.Values[InProgram] := WizardForm.DirEdit.Text;
  ReadRegistration();
  if AskSetup('read', '', Said) and (GetArrayLength(Said) = 3) then
  begin
    Places.Values[InServers] := Said[0];
    Places.Values[InJava] := Said[1];
    Places.Values[InCache] := Said[2];
  end;
  { For an installation without questions. }
  Places.Values[InServers] := ParamOrStored('SERVERS', Places.Values[InServers]);
  Places.Values[InJava] := ParamOrStored('JAVA', Places.Values[InJava]);
  Places.Values[InCache] := ParamOrStored('CACHE', Places.Values[InCache]);
end;

{ Before anything is installed: if the places cannot be taken, nothing is. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Said: TArrayOfString;
begin
  UseRegisteredProgramDir();
  Result := CheckProgram(Places.Values[InProgram]);
  if Result = '' then
    if not AskSetup('write', Chosen(), Said) then
      Result := Joined(Said);
end;

{ The app was somewhere else: its files there go, and nothing beside them. }
procedure RemoveBefore(Dir, Uninstaller: String);
begin
  DeleteFile(AddBackslash(Dir) + '{#ExeName}');
  if ProgramId(ExtractFileDir(Uninstaller)) = ProgramBeforeId then
  begin
    DeleteFile(Uninstaller);
    DeleteFile(ChangeFileExt(Uninstaller, '.dat'));
    DeleteFile(ChangeFileExt(Uninstaller, '.msg'));
  end;
  { Only an empty one. }
  RemoveDir(Dir);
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
      Log('Could not record the installed program directory identity.')
    else if (ProgramBeforeId <> '') and (InstalledId <> ProgramBeforeId)
      and (ProgramId(ProgramBefore) = ProgramBeforeId)
    then
      RemoveBefore(ProgramBefore, UninstallerBefore);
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

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Said: TArrayOfString;
begin
  { Before the exe goes. }
  if (CurUninstallStep = usUninstall) and (RemoveDownloads or RemoveRecords) then
    if AskRemoval('now', Said) <> 0 then
      MsgBox(Joined(Said), mbInformation, MB_OK);
end;

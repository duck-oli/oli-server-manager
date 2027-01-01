//! `tools/launcher.iss` names by hand what the launcher goes by: its mutex, the
//! address it is opened by, and its folders. Setup itself is tried by hand.

use std::{collections::BTreeSet, fs, path::Path};

use mcsm_core::update::Places;
use mcsm_launcher::{
    choices::{Choices, FOLDERS},
    paths::{APP_ID, Paths},
    shown::{Id, Own},
};

fn id(server: &str) -> Id {
    Id {
        host: [1; 32],
        server: server.into(),
    }
}

fn script() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/launcher.iss");
    fs::read_to_string(path).unwrap()
}

/// The lines of a section that say something: no comments, and nothing for the preprocessor.
fn section<'a>(script: &'a str, name: &str) -> Vec<&'a str> {
    let head = format!("[{name}]");
    let lines = script.lines().skip_while(|line| *line != head).skip(1);
    lines
        .take_while(|line| !line.starts_with('['))
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with([';', '#']))
        .collect()
}

/// What the preprocessor leaves of the script for the real setup, or for a trial
/// one. Only `TryOut` tells the two apart; the other blocks are taken as they stand.
fn seen(script: &str, trial: bool) -> String {
    let mut open = Vec::new();
    let mut left = String::new();
    for line in script.lines() {
        let word = line.trim_start();
        if let Some(name) = word.strip_prefix("#ifdef ") {
            open.push(name != "TryOut" || trial);
        } else if let Some(name) = word.strip_prefix("#ifndef ") {
            open.push(name != "TryOut" || !trial);
        } else if word.starts_with("#endif") {
            open.pop();
        } else if open.iter().all(|&kept| kept) {
            left.push_str(line);
            left.push('\n');
        }
    }
    left
}

#[test]
fn a_trial_setup_stands_beside_the_real_one_and_leaves_its_data_alone() {
    let script = script();
    let (real, trial) = (seen(&script, false), seen(&script, true));
    // A name of its own, whatever was given: its program folder and shortcuts go by it.
    let own = r#"#define AppName AppName + " trial""#;
    let named = |script: &str| script.lines().any(|line| line.trim() == own);
    assert!(named(&trial) && !named(&real));
    // It takes no links and starts nothing.
    for name in ["Registry", "Run"] {
        assert!(!section(&real, name).is_empty(), "{name}");
        let left = section(&trial, name);
        assert!(left.is_empty(), "{name}: {left:#?}");
    }
    // Its removal asks nothing and takes no folder of the launcher's, and the launcher
    // is not told its folder: it goes on as a build does, with what the real one keeps.
    let (real, trial) = (section(&real, "Code"), section(&trial, "Code"));
    for only_real in [
        "RemoveChosen();",
        "function InitializeUninstall(): Boolean;",
        "procedure Gone(Name: String);",
        "if not RegWriteStringValue(HKCU, UninstallKey, OneFolderValue, OneFolder) then",
    ] {
        assert!(real.contains(&only_real), "{only_real}");
        assert!(!trial.contains(&only_real), "{only_real}");
    }
}

/// The friend presses on, and that is enough: nothing before the page but the folder
/// that is good on this PC, and nothing after it but the end.
#[test]
fn there_is_one_page_with_the_folder_the_box_and_the_button_that_installs() {
    let script = script();
    let setup = section(&script, "Setup");
    for off in [
        "DisableWelcomePage=yes",
        "DisableDirPage=yes",
        "DisableProgramGroupPage=yes",
        "DisableReadyPage=yes",
    ] {
        assert!(setup.contains(&off), "{off}");
    }
    // A task would be a page of its own.
    assert!(!script.contains("[Tasks]") && !script.contains("Tasks:"));
    let code = section(&script, "Code");
    let at = |line: &str| {
        let found = code.iter().position(|one| *one == line);
        found.unwrap_or_else(|| panic!("{line}"))
    };
    let page =
        at("Folder := CreateInputDirPage(wpWelcome, '설치 위치', '', '', False, '{#AppName}');");
    assert!(at("Folder.Values[0] := Offered();") > page);
    // The box is on that page, below the folder, and ticked from the start.
    assert!(at("Desktop.Parent := Folder.Surface;") > page);
    at("Desktop.Top := Folder.Edits[0].Top + Folder.Edits[0].Height + ScaleY(16);");
    at("Desktop.Caption := '바탕 화면에 바로가기 만들기';");
    at("Desktop.Checked := GetPreviousData('Desktop', '1') = '1';");
    let shortcut =
        r#"Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#ExeName}"; Check: WantsDesktop"#;
    assert!(section(&script, "Icons").contains(&shortcut));
    let named = at("if CurPageID = Folder.ID then");
    assert_eq!(
        code[named + 1],
        "WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);"
    );
    let run = r#"Filename: "{app}\{#ExeName}"; Description: "런처 켜기"; Flags: nowait postinstall skipifsilent"#;
    assert_eq!(section(&seen(&script, false), "Run"), [run]);
}

/// Which folder is offered and which ones do is the exe's to say, before anything is
/// copied, and Windows asks only after the friend has pressed the button.
#[test]
fn the_exe_is_asked_about_the_folder_before_anything_is_copied() {
    let script = script();
    let code = section(&script, "Code");
    let at = |line: &str| {
        let found = code.iter().position(|one| *one == line);
        found.unwrap_or_else(|| panic!("{line}"))
    };
    at("else if (AskSetup('default', '', Said) = 0) and (GetArrayLength(Said) = 1) then");
    let pressed = at("function CheckFolder(Sender: TWizardPage): Boolean;");
    assert_eq!(code[pressed + 4], "Problem := SetPlace('check');");
    let before = at("function PrepareToInstall(var NeedsRestart: Boolean): String;");
    assert_eq!(code[before + 2], "Result := SetPlace('write');");
    let rights = at("if (Code = NeedsRights) and (How = 'check') and not WizardSilent() then");
    assert_eq!(code[rights + 1], "Code := AskSetup('allow', Args, Said);");
    // Over an installation the folder is shown and stays.
    at("Result := ExtractFileDir(ProgramBefore)");
    at("Folder.Edits[0].Enabled := ProgramBeforeId = '';");
    at("Folder.Buttons[0].Enabled := ProgramBeforeId = '';");
    // The program is in `app` in the folder, as the launcher looks for itself.
    at("WizardForm.DirEdit.Text := AddBackslash(OneFolder) + 'app';");
    let own = Path::new(r"D:\one");
    let exe = own
        .join(mcsm_launcher::place::PROGRAM)
        .join(mcsm_launcher::place::EXE);
    assert_eq!(exe, Path::new(r"D:\one\app\oli-launcher.exe"));
    assert!(script.contains(r#"#define ExeName "oli-launcher.exe""#));
    at("OneFolderValue = 'OneFolder';");
    let icon = r"UninstallDisplayIcon={app}\{#ExeName}";
    assert!(section(&script, "Setup").contains(&icon));
}

#[test]
fn what_was_chosen_and_is_still_there_is_said_once_at_the_end() {
    let script = script();
    let code = section(&script, "Code");
    let words: Vec<usize> = (0..code.len())
        .filter(|&at| code[at].contains("일부를 지우지 못했습니다."))
        .collect();
    let [said] = words[..] else {
        panic!("{words:?}");
    };
    // With what to do about it, and the folder that is meant.
    let then = "+ #13#10 + 'PC를 다시 시작한 뒤 이 폴더를 지우세요.' + #13#10 + LeftIn,";
    assert!(code[said].contains(then), "{}", code[said]);
    assert_eq!(code[said - 1], "if Left then");
    let last = code.iter().rposition(|line| line.contains(" then Gone('"));
    assert!(last.unwrap() < said);
    // Whatever of a chosen folder is still there counts, but what is kept for a game.
    let check = "if (FileExists(Path) or DirExists(Path)) and not HoldsSaved(Path) then";
    let at = code.iter().position(|line| *line == check).unwrap();
    assert_eq!(code[at + 1..at + 3], ["begin", "Left := True;"]);
}

#[test]
fn where_nothing_is_chosen_the_data_folder_stays_as_it_is() {
    let script = script();
    let code = section(&script, "Code");
    let guard = "if not (RemoveDownloads or RemoveRecords or RemoveGames) then";
    let at = code.iter().position(|line| *line == guard).unwrap();
    assert_eq!(code[at + 1], "exit;");
    let first = code
        .iter()
        .position(|line| line.contains(" then Gone('") || line.contains("RemoveEmpty(Data())"));
    assert!(at < first.unwrap());
}

/// The removal takes the folders of the launcher by their names, where they are, and
/// nothing else that lies in the folder the friend chose.
#[test]
fn what_is_large_goes_from_the_one_folder_and_the_rest_from_its_own() {
    let script = script();
    let code = section(&script, "Code");
    let at = |line: &str| {
        let found = code.iter().position(|one| *one == line);
        found.unwrap_or_else(|| panic!("{line}"))
    };
    let above = at("function Above(Name: String): String;");
    let wanted = [
        "begin",
        "if (Name = 'state') or (Name = 'log') then",
        "Result := Data()",
        "else",
        "Result := Place();",
        "end;",
    ];
    assert_eq!(code[above + 1..above + 7], wanted);
    let place = at("function Place(): String;");
    assert_eq!(
        code[place + 2],
        "Result := ExtractFileDir(ExpandConstant('{app}'));"
    );
    at("Path := Above(Name) + '\\' + Name;");
    // As the launcher has them.
    let paths = Paths::placed(Path::new(r"X:\local"), Some(Path::new(r"D:\one")));
    for (folder, name) in [(&paths.state, "state"), (&paths.log, "log")] {
        assert_eq!(folder, &paths.root.join(name));
    }
    for folder in [
        &paths.games,
        &paths.minecraft,
        &paths.java,
        &paths.cache,
        &paths.tmp,
    ] {
        assert_eq!(folder.parent(), Some(Path::new(r"D:\one")));
    }
    // The folder itself goes only if nothing is left in it, and no folder is cleared
    // but by its name.
    let last = at("RemoveEmpty(Place());");
    assert_eq!(code[last - 1], "if CompareText(Place(), Data()) <> 0 then");
    let cleared: Vec<&&str> = code.iter().filter(|line| line.contains("Clear(")).collect();
    let known = [
        "procedure Clear(Path: String);",
        "Clear(Below)",
        "Clear(Path);",
    ];
    assert_eq!(cleared, known.iter().collect::<Vec<_>>());
    // A game folder the friend moved is told apart from those under `games` there.
    at("if (Lines[I] <> '') and not IsIn(Lines[I], Place() + '\\games') then");
}

/// Nothing is removed from a folder the setup did not take: the names of the launcher's
/// folders are those a player gives their own.
#[test]
fn only_beside_the_mark_of_the_setup_is_anything_removed() {
    let script = script();
    let code = section(&script, "Code");
    let at = |line: &str| {
        let found = code.iter().position(|one| *one == line);
        found.unwrap_or_else(|| panic!("{line}"))
    };
    let mark = mcsm_launcher::place::MARK;
    let made = at("function Made(): Boolean;");
    assert_eq!(
        code[made + 2],
        format!("Result := FileExists(Place() + '\\{mark}');")
    );
    let gone = at("procedure Gone(Name: String);");
    let guard = at("if (CompareText(Above(Name), Place()) = 0) and not Made() then");
    assert!(gone < guard && guard < at("Clear(Path);"));
    assert_eq!(code[guard + 1], "exit;");
    // The mark goes once nothing of the launcher's is beside it, and not before.
    let drop = at("procedure DropMark();");
    assert!(
        code[drop..]
            .iter()
            .any(|line| line.contains("DeleteFile(Place() + '\\"))
    );
    assert!(at("DropMark();") < at("RemoveEmpty(Place());"));
}

/// A trial setup must never land on the program of the real one, nor remove it.
#[test]
fn a_trial_setup_has_a_folder_of_its_own_and_takes_no_other_program() {
    let script = script();
    let (real, trial) = (seen(&script, false), seen(&script, true));
    let (real, trial) = (section(&real, "Code"), section(&trial, "Code"));
    let own = "Result := ExpandConstant('{localappdata}\\{#AppName}')";
    let asked = "else if (AskSetup('default', '', Said) = 0) and (GetArrayLength(Said) = 1) then";
    assert!(trial.contains(&own) && !real.contains(&own));
    assert!(real.contains(&asked) && !trial.contains(&asked));
    let taken = "if (ProgramBeforeId = '') and FileExists(AddBackslash(OneFolder) + 'app\\{#ExeName}') then";
    assert!(trial.contains(&taken) && !real.contains(&taken));
}

/// What was installed before there was a folder to choose has its program in no `app`:
/// the folder above it is no folder of the launcher's.
#[test]
fn an_installation_without_the_one_folder_is_not_installed_over() {
    let script = script();
    let code = section(&script, "Code");
    let at = code
        .iter()
        .position(|line| *line == "if CompareText(ExtractFileName(Before), 'app') <> 0 then");
    assert_eq!(code[at.unwrap() + 1], "exit;");
    let taken = code
        .iter()
        .position(|line| *line == "ProgramBefore := Before;");
    assert!(at < taken);
}

/// Words a friend who knows nothing of computers can act on.
#[test]
fn the_words_of_setup_say_what_to_do() {
    let script = script();
    let messages = section(&script, "Messages");
    for running in ["SetupAppRunningError", "UninstallAppRunningError"] {
        let line =
            format!("{running}=%1이(가) 켜져 있습니다.%n%n게임과 런처를 끄고 확인을 누르세요.");
        assert!(messages.contains(&line.as_str()), "{line}");
    }
    let code = section(&script, "Code");
    assert!(code.contains(&"Downloads := Choice(Form, 46, '받은 게임 파일', RemoveDownloads);"));
    // No path a friend cannot read is in the question.
    assert!(!script.contains("%LOCALAPPDATA%\\oli-launcher'"));
}

#[test]
fn setup_waits_for_a_launcher_that_runs_and_asks_for_no_rights() {
    let script = script();
    let setup = section(&script, "Setup");
    // The mutex `mcsm_core::single` makes for who runs.
    let mutex = format!("AppMutex={APP_ID}-running");
    assert!(setup.contains(&mutex.as_str()), "{setup:?}");
    assert!(setup.contains(&"PrivilegesRequired=lowest"), "{setup:?}");
    assert!(!script.contains("PrivilegesRequiredOverridesAllowed"));
    assert!(setup.contains(&"CloseApplications=no"), "{setup:?}");
}

#[test]
fn the_address_of_a_link_opens_the_launcher_and_goes_with_it() {
    let script = script();
    let registry = section(&script, "Registry");
    let key = format!(r#"Root: HKCU; Subkey: "Software\Classes\{APP_ID}"#);
    let named = |below: &str, value: &str| {
        let start = format!(r#"{key}{below}"; ValueType: string; "#);
        let found = registry
            .iter()
            .any(|line| line.starts_with(&start) && line.contains(value));
        assert!(found, "{below} {value} in {registry:#?}");
    };
    named("", r#"ValueData: "URL:{#AppName}"; Flags: uninsdeletekey"#);
    named("", r#"ValueName: "URL Protocol"; ValueData: """#);
    // The exe and what it is given, each in quotes of its own: an address with a
    // space in it stays one argument.
    named(
        r"\shell\open\command",
        r#"ValueData: """{app}\{#ExeName}"" ""%1""""#,
    );
    // Nothing of another user, and nothing that takes an administrator.
    assert!(
        registry.iter().all(|line| line.starts_with("Root: HKCU;")),
        "{registry:#?}"
    );
}

#[test]
fn every_folder_of_the_launcher_goes_only_by_its_own_question() {
    let script = script();
    let code = section(&script, "Code");
    let gone: BTreeSet<(&str, &str)> = code
        .iter()
        .filter_map(|line| {
            let (asked, folder) = line.strip_prefix("if Remove")?.split_once(" then Gone('")?;
            Some((folder.strip_suffix("');")?, asked))
        })
        .collect();
    assert_eq!(
        gone.iter().copied().collect::<Vec<_>>(),
        [
            ("cache", "Downloads"),
            ("games", "Games"),
            ("java", "Downloads"),
            ("log", "Records"),
            ("minecraft", "Downloads"),
            ("state", "Records"),
            ("tmp", "Downloads"),
        ]
    );
    // No folder the launcher makes is left out of the questions.
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    for folder in fs::read_dir(&paths.root).unwrap() {
        let name = folder.unwrap().file_name().into_string().unwrap();
        assert!(gone.iter().any(|(one, _)| *one == name), "{name}");
    }
    // Nor in another one.
    let one = temp.path().join("one");
    let paths = Paths::placed(temp.path(), Some(&one));
    paths.make().unwrap();
    for folder in fs::read_dir(&one).unwrap() {
        let name = folder.unwrap().file_name().into_string().unwrap();
        assert!(gone.iter().any(|(one, _)| *one == name), "{name}");
    }
    // What the friend made stays unless it is chosen.
    for kept in ["RemoveRecords := False;", "RemoveGames := False;"] {
        assert!(code.contains(&kept), "{kept}");
    }
    assert!(!code.contains(&"RemoveGames := True;"));
    assert!(!code.contains(&"RemoveRecords := True;"));
}

/// 게임 파일과 Java would take a game folder the friend set inside one of its folders.
#[test]
fn a_saved_game_folder_is_never_cleared() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    // As the launcher writes them.
    let (folder, id) = (paths.cache.join("내 월드"), id("lab"));
    fs::create_dir(&folder).unwrap();
    let mut choices = Choices::open(&paths).unwrap();
    let own = Own {
        folder: Some(folder.clone()),
        ..Own::default()
    };
    choices.set(&id, own);
    choices.save().unwrap();
    let list = paths.state.join(FOLDERS);
    let listed = || fs::read_to_string(&list).unwrap();
    // With the mark by which the installer knows UTF-8, one to a line.
    let lines: Vec<String> = listed()
        .strip_prefix('\u{feff}')
        .expect("the mark")
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        lines.contains(&folder.to_string_lossy().into_owned()),
        "{lines:?}"
    );
    // One that was set before there was such a list is in it from the next start.
    fs::remove_file(&list).unwrap();
    Choices::open(&paths).unwrap();
    assert!(listed().contains("내 월드"));
    // What cannot be read does not empty it.
    fs::write(paths.state.join("choices.json"), "no").unwrap();
    Choices::open(&paths).unwrap();
    assert!(listed().contains("내 월드"));
    // And the removal reads it there, before it takes a folder.
    let script = script();
    let code = section(&script, "Code");
    let read = format!(r"Data() + '\state\{FOLDERS}'");
    assert!(code.iter().any(|line| line.contains(&read)), "{read}");
    let at = |line: &str| {
        let found = code.iter().position(|one| *one == line);
        found.unwrap_or_else(|| panic!("{line}"))
    };
    assert!(at("if IsLink(Path) or IsSaved(Path) then") > at("procedure Clear(Path: String);"));
    // Where there are choices and no list of them can be read, a game folder could be
    // in any of the downloads: they stay, and that is said.
    at(r"Result := not FileExists(Data() + '\state\choices.json');");
    let asked = at("if not ReadSaved() and RemoveDownloads then");
    let stays = [
        "begin",
        "RemoveDownloads := False;",
        "Left := True;",
        "LeftIn := Place();",
        "end;",
    ];
    assert_eq!(code[asked + 1..asked + 6], stays);
    assert!(asked < at("if RemoveDownloads then Gone('minecraft');"));
}

/// What an update leaves beside the exe would keep the program's folder.
#[test]
fn what_an_update_leaves_goes_with_the_launcher() {
    let script = script();
    let exe = script
        .lines()
        .find_map(|line| line.strip_prefix("#define ExeName "))
        .unwrap()
        .trim_matches('"');
    let gone = section(&script, "UninstallDelete");
    for left in Places::of(Path::new(exe)).leftovers() {
        let line = format!(
            r#"Type: files; Name: "{{app}}\{{#ExeName}}{}""#,
            left.to_str().unwrap().strip_prefix(exe).unwrap()
        );
        assert!(gone.contains(&line.as_str()), "{line} not in {gone:#?}");
    }
}

/// The licenses go where the launcher goes, its own first among them. No other name is
/// taken: a file of the friend's may have it.
#[test]
fn setup_puts_only_the_licenses_beside_the_launcher() {
    let script = script();
    assert!(
        !script.contains("LicenseFile"),
        "nobody is asked to accept it"
    );
    let files: Vec<&str> = section(&script, "Files")
        .into_iter()
        .filter(|line| line.starts_with("Source:"))
        .collect();
    let app =
        r##"Source: "{#Exe}"; DestDir: "{app}"; DestName: "{#ExeName}"; Flags: ignoreversion"##;
    let texts = r#"Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion"#;
    assert_eq!(files, [app, texts]);
    let notices = include_str!("../../../THIRD-PARTY-NOTICES.txt");
    assert!(notices.contains("GNU GENERAL PUBLIC LICENSE"));
}

/// After a removal that left games or downloads, the next setup offers their folder:
/// only while the folder still bears the mark, and before the usual one.
#[test]
fn the_folder_a_removal_left_is_offered_while_it_bears_the_mark() {
    let script = seen(&script(), false);
    let code = section(&script, "Code");
    let at = |line: &str| {
        let found = code.iter().position(|one| *one == line);
        found.unwrap_or_else(|| panic!("{line}"))
    };
    let mark = mcsm_launcher::place::MARK;
    // The removal notes it after the mark went or stayed.
    let note = at("if Made() then");
    assert!(at("DropMark();") < note);
    assert!(
        code[note + 1]
            .starts_with("RegWriteStringValue(HKCU, 'Software\\{#AppName}', 'Kept', Place())")
    );
    let kept = at("function Kept(): String;");
    let read = "if not RegQueryStringValue(HKCU, 'Software\\{#AppName}', 'Kept', Result)";
    assert_eq!(code[kept + 2], read);
    assert_eq!(
        code[kept + 3],
        format!("or not FileExists(Result + '\\{mark}')")
    );
    let offered = at("else if Kept() <> '' then");
    assert_eq!(code[offered + 1], "Result := Kept()");
    assert!(
        offered
            < at("else if (AskSetup('default', '', Said) = 0) and (GetArrayLength(Said) = 1) then")
    );
    // A trial setup neither notes nor reads it.
    assert!(!seen(&self::script(), true).contains("'Kept'"));
}

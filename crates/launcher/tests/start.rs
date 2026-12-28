//! The official launcher is made to start the game, in a `.minecraft` that is only
//! made for the test and on a PC that is only told of.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use mcsm_launcher::Error;
use mcsm_launcher::start::{
    Game, Id, Installed, Launch, Official, Pc, Ready, Running, Start, Started,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const OLD: &str = "launcher_profiles.json";
const STORE: &str = "launcher_profiles_microsoft_store.json";
const VERSION: &str = "versions/oli-launcher/oli-launcher.json";
const OLD_PROGRAM: &str = r"C:\Program Files (x86)\Minecraft Launcher\MinecraftLauncher.exe";

/// Numbers no program keeps, escapes, spaces and fields nobody knows.
const LIST: &str = "{\r\n  \"zz\" : 123456789012345678901234567890.10,\r\n  \"profiles\" : {\r\n    \"b\\u0041\" : { \"name\":\"\\uD55C\\/글\",  \"lastUsed\" : \"1970-01-01T00:00:00.000Z\", \"x\":1E+2 },\r\n\t\"a\":{\"javaArgs\":\"-Xmx2G\",\"odd\":[ 1.0,null ]}\r\n  },\r\n  \"settings\" : {\"profiles\":{}, \"keepLauncherOpen\":true},\r\n  \"version\" : 6\r\n}\r\n";

type Hook = Box<dyn FnMut() + Send>;

#[derive(Default)]
struct FakePc {
    installed: Mutex<Vec<Installed>>,
    running: Mutex<Vec<Running>>,
    opened: Mutex<Vec<Installed>>,
    refuses: bool,
    hides_memory: bool,
    /// Is run each time someone looks at what runs.
    on_look: Mutex<Option<Hook>>,
    on_open: Mutex<Option<Hook>>,
}

impl Pc for FakePc {
    fn installed(&self) -> Vec<Installed> {
        self.installed.lock().unwrap().clone()
    }

    fn running(&self) -> io::Result<Vec<Running>> {
        if let Some(hook) = self.on_look.lock().unwrap().as_mut() {
            hook();
        }
        Ok(self.running.lock().unwrap().clone())
    }

    fn memory_mb(&self) -> Option<u32> {
        (!self.hides_memory).then_some(16 * 1024)
    }

    fn open(&self, launcher: &Installed) -> bool {
        if let Some(hook) = self.on_open.lock().unwrap().as_mut() {
            hook();
        }
        self.opened.lock().unwrap().push(launcher.clone());
        !self.refuses
    }
}

/// Of a process that nobody else is.
fn new_id() -> Id {
    static LAST: AtomicU32 = AtomicU32::new(0);
    let number = LAST.fetch_add(1, Ordering::Relaxed);
    Id {
        number,
        started: Some(u64::from(number)),
    }
}

struct Home {
    dir: TempDir,
    pc: Arc<FakePc>,
}

impl Home {
    /// With the old launcher, which has `LIST`.
    fn new() -> Home {
        let home = Home {
            dir: tempfile::tempdir().unwrap(),
            pc: Arc::new(FakePc {
                installed: Mutex::new(vec![Installed::Old(OLD_PROGRAM.into())]),
                ..FakePc::default()
            }),
        };
        fs::create_dir_all(home.minecraft()).unwrap();
        home.put(OLD, LIST);
        home
    }

    fn minecraft(&self) -> PathBuf {
        self.dir.path().join(".minecraft")
    }

    fn put(&self, name: &str, text: impl AsRef<[u8]>) {
        let path = self.minecraft().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.minecraft().join(name)).unwrap()
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_str(&self.text(name)).unwrap()
    }

    fn version(&self) -> Value {
        self.json("versions/oli-launcher/oli-launcher.json")
    }

    fn entry(&self, name: &str) -> Value {
        self.json(name)["profiles"]["oli-launcher"].clone()
    }

    fn backup(&self, name: &str) -> PathBuf {
        self.dir.path().join("backups").join(name)
    }

    fn official(&self) -> Official {
        Official::on(
            self.pc.clone(),
            self.minecraft(),
            self.dir.path().join("backups"),
        )
    }

    fn launch(&self, version: &str) -> Launch {
        Launch {
            version: version.into(),
            game_dir: self.dir.path().join("한글 폴더").join("my game"),
            address: "127.0.0.1:25599".parse().unwrap(),
            memory_mb: 4096,
            jvm: Vec::new(),
        }
    }

    async fn start(&self, version: &str) -> Result<Started, Error> {
        self.official().start(&self.launch(version)).await
    }

    fn runs(&self, name: &str, program: Option<&Path>) {
        self.pc.running.lock().unwrap().push(Running {
            id: new_id(),
            name: name.into(),
            program: program.map(Path::to_path_buf),
            folder: None,
        });
    }

    /// Java that works in a folder.
    fn java_in(&self, program: Option<&str>, folder: &Path) {
        self.pc.running.lock().unwrap().push(Running {
            id: new_id(),
            name: "javaw.exe".into(),
            program: program.map(PathBuf::from),
            folder: Some(folder.into()),
        });
    }

    fn on_look(&self, hook: impl FnMut() + Send + 'static) {
        *self.pc.on_look.lock().unwrap() = Some(Box::new(hook));
    }

    /// All that lies in `.minecraft`, with its contents.
    fn all(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else {
                    found.push((path.clone(), fs::read(&path).unwrap()));
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.minecraft(), &mut found);
        found.sort();
        found
    }
}

/// `text` without the one piece that was put into it, and that piece.
fn put_in(before: &str, after: &str) -> String {
    let (before, after) = (before.as_bytes(), after.as_bytes());
    let head = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let tail = before.len() - head;
    assert_eq!(&before[head..], &after[after.len() - tail..]);
    String::from_utf8(after[head..after.len() - tail].to_vec()).unwrap()
}

#[tokio::test]
async fn every_other_byte_of_the_list_stays_as_it_was() {
    let home = Home::new();
    home.start("26.4.1").await.unwrap();
    let after = home.text(OLD);
    assert!(put_in(LIST, &after).contains("oli-launcher"));

    let entry = home.entry(OLD);
    assert_eq!(entry["name"], "oli launcher");
    assert_eq!(entry["type"], "custom");
    assert_eq!(entry["lastVersionId"], "oli-launcher");
    assert_eq!(entry["javaArgs"], "-Xmx4096M");
    let used = entry["lastUsed"].as_str().unwrap();
    assert!(used.starts_with("20") && used.ends_with('Z') && used.len() == 24);
    assert_eq!(
        *home.pc.opened.lock().unwrap(),
        [Installed::Old(OLD_PROGRAM.into())]
    );
}

#[tokio::test]
async fn a_folder_with_korean_letters_and_spaces_is_written_whole() {
    let home = Home::new();
    home.start("26.4.1").await.unwrap();
    let dir = home.entry(OLD)["gameDir"].as_str().unwrap().to_owned();
    assert_eq!(PathBuf::from(dir), home.launch("").game_dir);
}

#[tokio::test]
async fn a_second_start_changes_only_our_entry_and_leaves_what_the_user_set_in_it() {
    let home = Home::new();
    home.start("26.4.1").await.unwrap();
    let mut text = home.text(OLD);
    let at = text.find("\"oli launcher\"").unwrap() + "\"oli launcher\"".len();
    text.insert_str(at, ", \"resolution\" : {\"width\":1.50}");
    home.put(OLD, &text);

    let mut launch = home.launch("26.4.1");
    launch.memory_mb = 2048;
    home.official().start(&launch).await.unwrap();
    let after = home.text(OLD);
    assert!(after.contains("{\"width\":1.50}"));
    assert_eq!(home.entry(OLD)["javaArgs"], "-Xmx2048M");
    assert_eq!(after.matches("\"oli-launcher\"").count(), 2, "{after}");

    home.official().remove().await.unwrap();
    assert_eq!(home.text(OLD), LIST);
}

#[tokio::test]
async fn removing_takes_away_only_what_is_ours() {
    for list in [
        LIST,
        r#"{"profiles":{}}"#,
        "{ \"profiles\" : {\n } }",
        r#"{"profiles":{"a":{}},"b":1}"#,
    ] {
        let home = Home::new();
        home.put(OLD, list);
        home.put("versions/1.20.1/1.20.1.json", "{}");
        let before = home.all();
        home.start("26.4.1").await.unwrap();
        assert_ne!(home.all(), before);
        home.put("versions/oli-launcher/oli-launcher.jar", "a jar");
        home.official().remove().await.unwrap();
        assert_eq!(home.all(), before);
        assert!(!home.minecraft().join("versions/oli-launcher").exists());
        // Once more there is nothing to do.
        home.official().remove().await.unwrap();
        assert_eq!(home.all(), before);
    }
}

#[tokio::test]
async fn our_entry_goes_from_wherever_the_launcher_has_put_it() {
    for (list, left) in [
        (
            r#"{"profiles":{"a":{} , "oli-launcher":{"x":1}, "b":{}}}"#,
            r#"{"profiles":{"a":{} , "b":{}}}"#,
        ),
        (
            r#"{"profiles":{"a":{}, "oli\u002dlauncher" : {} }}"#,
            r#"{"profiles":{"a":{} }}"#,
        ),
        (
            r#"{"profiles":{ "oli-launcher":{} , "b":{}}}"#,
            r#"{"profiles":{ "b":{}}}"#,
        ),
    ] {
        let home = Home::new();
        home.put(OLD, list);
        home.official().remove().await.unwrap();
        assert_eq!(home.text(OLD), left);
    }
}

#[tokio::test]
async fn a_list_that_is_not_understood_is_not_touched() {
    let strange: [&[u8]; 12] = [
        b"",
        b"{\"profiles\":{\"a\":{}}",
        b"[]",
        b"{}",
        b"{\"profiles\":[]}",
        b"{\"profiles\":{\"a\":1}}",
        b"{\"profiles\":{},\"profiles\":{}}",
        b"{\"profiles\":{\"oli-launcher\":{},\"oli-launcher\":{}}}",
        b"{\"profiles\":{\"oli-launcher\":[]}}",
        b"{\"profiles\":{}} x",
        b"{\"profiles\":{\"a\":{\"name\":\"\xff\"}}}",
        b"\xef\xbb\xbf{\"profiles\":{}}",
    ];
    for text in strange {
        let home = Home::new();
        home.put(OLD, text);
        let before = home.all();
        let failed = home.start("26.4.1").await.unwrap_err();
        assert!(matches!(failed, Error::StrangeProfiles(OLD)), "{failed:?}");
        assert!(home.official().remove().await.is_err());
        assert_eq!(home.all(), before);
        assert!(!home.backup(OLD).exists());
        assert!(home.pc.opened.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn both_lists_get_the_entry_and_one_that_is_strange_keeps_both_as_they_are() {
    let home = Home::new();
    home.pc
        .installed
        .lock()
        .unwrap()
        .insert(0, Installed::Store);
    home.put(STORE, "{\"profiles\":{\"s\":{}}}");
    home.start("26.4.1").await.unwrap();
    assert_eq!(home.entry(OLD), home.entry(STORE));
    assert_eq!(home.entry(STORE)["name"], "oli launcher");
    assert!(home.backup(OLD).exists() && home.backup(STORE).exists());
    assert_eq!(*home.pc.opened.lock().unwrap(), [Installed::Store]);

    let home = Home::new();
    home.put(STORE, "not a list");
    let before = home.all();
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(failed, Error::StrangeProfiles(STORE)));
    assert_eq!(home.all(), before);
}

#[tokio::test]
async fn the_launcher_that_was_used_is_opened_and_one_that_never_was_is_told() {
    let home = Home::new();
    home.pc
        .installed
        .lock()
        .unwrap()
        .insert(0, Installed::Store);
    home.start("26.4.1").await.unwrap();
    assert_eq!(
        *home.pc.opened.lock().unwrap(),
        [Installed::Old(OLD_PROGRAM.into())]
    );
    assert!(!home.minecraft().join(STORE).exists());

    let home = Home::new();
    *home.pc.installed.lock().unwrap() = vec![Installed::Store];
    let before = home.all();
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(failed, Error::NeverOpened));
    assert_eq!(home.all(), before);
}

#[tokio::test]
async fn the_list_is_kept_once_before_the_first_change() {
    let home = Home::new();
    home.start("26.4.1").await.unwrap();
    assert_eq!(fs::read_to_string(home.backup(OLD)).unwrap(), LIST);
    home.put(OLD, "{\"profiles\":{}}");
    home.start("26.4.1").await.unwrap();
    assert_eq!(fs::read_to_string(home.backup(OLD)).unwrap(), LIST);
}

#[tokio::test]
async fn what_is_written_into_the_list_meanwhile_is_not_lost() {
    let home = Home::new();
    let path = home.minecraft().join(OLD);
    let version = home.minecraft().join(VERSION);
    let mut done = false;
    home.on_look(move || {
        // The version is there: the next is the list, which was read already.
        if version.exists() && !done {
            done = true;
            fs::write(&path, "{\"profiles\":{\"new\":{\"n\":1.0}}}").unwrap();
        }
    });
    home.start("26.4.1").await.unwrap();
    let new = "{\"profiles\":{\"new\":{\"n\":1.0}}}";
    put_in(new, &home.text(OLD));
    assert_eq!(home.entry(OLD)["name"], "oli launcher");
    assert_eq!(fs::read_to_string(home.backup(OLD)).unwrap(), new);
}

#[tokio::test]
async fn a_list_that_never_rests_is_given_up_and_stays() {
    let home = Home::new();
    let path = home.minecraft().join(OLD);
    let mut looks = 0;
    home.on_look(move || {
        looks += 1;
        fs::write(&path, format!("{{\"profiles\":{{}},\"n\":{looks}}}")).unwrap();
    });
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(
        failed,
        Error::Core(mcsm_core::Error::ChangedOnDisk(_))
    ));
    assert!(!home.text(OLD).contains("oli-launcher"));
    assert!(
        !home
            .minecraft()
            .join("versions")
            .join("oli-launcher")
            .exists()
    );
    assert!(!home.backup(OLD).exists());
    assert!(home.pc.opened.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_open_launcher_is_seen_by_its_name_wherever_it_lies() {
    for (name, program) in [
        ("MinecraftLauncher.exe", Some(OLD_PROGRAM)),
        (
            "minecraftlauncher.EXE",
            Some(r"D:\mc\minecraftlauncher.EXE"),
        ),
        (
            "Minecraft.exe",
            Some(r"C:\XboxGames\Minecraft Launcher\Content\Minecraft.exe"),
        ),
        ("MinecraftLauncher.exe", None),
    ] {
        let home = Home::new();
        home.runs(name, program.map(Path::new));
        refuses(&home, Ready::LauncherOpen).await;
    }
    let home = Home::new();
    home.runs("Minecraft.Windows.exe", None);
    assert_eq!(home.official().ready(), Ready::Yes);
}

/// Nothing is written or taken away.
async fn refuses(home: &Home, why: Ready) {
    let before = home.all();
    assert_eq!(home.official().ready(), why);
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(failed, Error::NotReady(it) if it == why));
    assert!(matches!(home.official().remove().await, Err(Error::NotReady(it)) if it == why));
    assert_eq!(home.all(), before);
    assert!(home.pc.opened.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_game_is_ours_by_the_folder_it_works_in() {
    let packages = r"C:\Users\someone\AppData\Local\Packages\Microsoft.4297127D64EC6_8wekyb3d8bbwe";
    let java = r"runtime\java-runtime-epsilon\windows-x64\java-runtime-epsilon\bin\javaw.exe";
    let of_store = format!(r"{packages}\LocalCache\Local\{java}");

    // A Java of the user's own, in the folder our entry names.
    let home = Home::new();
    home.start("26.4.1").await.unwrap();
    home.pc.opened.lock().unwrap().clear();
    let ours = home.launch("").game_dir;
    let shouted = format!(r"{}\", ours.to_str().unwrap().to_uppercase());
    home.java_in(Some(r"D:\java\bin\javaw.exe"), Path::new(&shouted));
    refuses(&home, Ready::GameOpen).await;

    // In the folder that is about to be used, which nobody has told `ready` of.
    let home = Home::new();
    home.java_in(None, &ours_of(&home));
    assert_eq!(home.official().ready(), Ready::Yes);
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(failed, Error::NotReady(Ready::GameOpen)));

    // Another launcher's game, with the Java of the official one.
    let home = Home::new();
    home.java_in(
        Some(&of_store),
        Path::new(r"D:\Prism\instances\a\.minecraft"),
    );
    assert_eq!(home.official().ready(), Ready::Yes);

    // Windows does not tell the folder: the place of the program has to do.
    for (program, expected) in [
        (Some(Path::new(&of_store)), Ready::GameOpen),
        (Some(&*home.minecraft().join(java)), Ready::GameOpen),
        (Some(Path::new(r"D:\Prism\java\bin\javaw.exe")), Ready::Yes),
        (None, Ready::Yes),
    ] {
        home.pc.running.lock().unwrap().clear();
        home.runs("javaw.exe", program);
        assert_eq!(home.official().ready(), expected, "{program:?}");
    }
}

fn ours_of(home: &Home) -> PathBuf {
    home.launch("").game_dir
}

#[tokio::test]
async fn a_launcher_that_was_seen_running_is_known_once_it_is_closed() {
    let home = Home::new();
    home.pc.installed.lock().unwrap().clear();
    let official = home.official();
    assert_eq!(official.ready(), Ready::NoLauncher);
    let program = r"D:\mc\MinecraftLauncher.exe";
    home.runs("MinecraftLauncher.exe", Some(Path::new(program)));
    assert_eq!(official.ready(), Ready::LauncherOpen);
    home.pc.running.lock().unwrap().clear();
    assert_eq!(official.ready(), Ready::Yes);
    official.start(&home.launch("26.4.1")).await.unwrap();
    assert_eq!(
        *home.pc.opened.lock().unwrap(),
        [Installed::Old(program.into())]
    );
}

/// Has the launcher open once `when` says so.
fn opens_when(home: &Home, mut when: impl FnMut() -> bool + Send + 'static) {
    let pc = Arc::downgrade(&home.pc);
    let mut open = false;
    home.on_look(move || {
        if !open && when() {
            open = true;
            pc.upgrade().unwrap().running.lock().unwrap().push(Running {
                id: new_id(),
                name: "MinecraftLauncher.exe".into(),
                program: Some(OLD_PROGRAM.into()),
                folder: None,
            });
        }
    });
}

#[tokio::test]
async fn a_launcher_that_opens_before_any_write_keeps_everything_as_it_was() {
    // At the second look, before the version.
    let home = Home::new();
    let before = home.all();
    let mut looks = 0;
    opens_when(&home, move || {
        looks += 1;
        looks == 2
    });
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(failed, Error::NotReady(Ready::LauncherOpen)));
    assert_eq!(home.all(), before);

    // Once the version is there: that is taken back, also to what it was before.
    let home = Home::new();
    let version = home.minecraft().join(VERSION);
    opens_when(&home, move || version.exists());
    assert!(home.start("26.4.1").await.is_err());
    assert_eq!(
        home.all(),
        before
            .iter()
            .map(|(at, text)| { (home.minecraft().join(at.file_name().unwrap()), text.clone()) })
            .collect::<Vec<_>>()
    );
    assert!(!home.minecraft().join("versions/oli-launcher").exists());

    let home = Home::new();
    home.start("1.20.1").await.unwrap();
    let before = home.all();
    let version = home.minecraft().join(VERSION);
    opens_when(&home, move || {
        fs::read_to_string(&version).unwrap().contains("26.4.1")
    });
    assert!(home.start("26.4.1").await.is_err());
    assert_eq!(home.all(), before);
}

#[tokio::test]
async fn a_launcher_that_opens_while_we_remove_keeps_the_version() {
    let home = Home::new();
    home.start("26.4.1").await.unwrap();
    let list = home.minecraft().join(OLD);
    opens_when(&home, move || {
        !fs::read_to_string(&list).unwrap().contains("oli-launcher")
    });
    let failed = home.official().remove().await.unwrap_err();
    assert!(matches!(failed, Error::NotReady(Ready::LauncherOpen)));
    assert!(home.minecraft().join(VERSION).exists());
}

/// Breaks the list of the Store once the other one was changed.
fn breaks_the_second(home: &Home, changed: impl Fn(&str) -> bool + Send + 'static) {
    let (old, store) = (home.minecraft().join(OLD), home.minecraft().join(STORE));
    home.on_look(move || {
        if changed(&fs::read_to_string(&old).unwrap()) {
            fs::write(&store, "broken").unwrap();
        }
    });
}

#[tokio::test]
async fn when_the_second_list_fails_the_first_and_the_version_are_taken_back() {
    let home = Home::new();
    home.put(STORE, "{\"profiles\":{}}");
    home.start("1.20.1").await.unwrap();
    home.put("versions/oli-launcher/oli-launcher.jar", "of 1.20.1");
    let (list, version) = (home.text(OLD), home.text(VERSION));
    let mut launch = home.launch("26.4.1");
    launch.memory_mb = 1111;
    breaks_the_second(&home, |text| text.contains("1111"));
    let failed = home.official().start(&launch).await.unwrap_err();
    assert!(
        matches!(failed, Error::StrangeProfiles(STORE)),
        "{failed:?}"
    );
    assert_eq!(home.text(OLD), list);
    assert_eq!(home.text(VERSION), version);
    assert_eq!(
        home.text("versions/oli-launcher/oli-launcher.jar"),
        "of 1.20.1"
    );
    assert_eq!(home.text(STORE), "broken");

    // Removing: the entry comes back too, and the version was never gone.
    let home = Home::new();
    home.put(STORE, "{\"profiles\":{}}");
    home.start("1.20.1").await.unwrap();
    let list = home.text(OLD);
    breaks_the_second(&home, |text| !text.contains("oli-launcher"));
    assert!(home.official().remove().await.is_err());
    assert_eq!(home.text(OLD), list);
    assert!(home.minecraft().join(VERSION).exists());
}

#[tokio::test]
async fn what_someone_wrote_after_us_is_not_taken_back() {
    let home = Home::new();
    home.put(STORE, "{\"profiles\":{}}");
    let (old, store) = (home.minecraft().join(OLD), home.minecraft().join(STORE));
    let mut done = false;
    home.on_look(move || {
        let text = fs::read_to_string(&old).unwrap();
        if text.contains("oli-launcher") && !done {
            done = true;
            fs::write(&store, "broken").unwrap();
            fs::write(&old, text + " ").unwrap();
        }
    });
    assert!(home.start("26.4.1").await.is_err());
    assert!(home.text(OLD).ends_with(' '));
    // Its entry still names the version, so that stays too.
    assert!(home.minecraft().join(VERSION).exists());
}

#[tokio::test]
async fn a_jar_that_cannot_go_takes_all_back() {
    let home = Home::new();
    home.start("1.20.1").await.unwrap();
    let jar = "versions/oli-launcher/oli-launcher.jar";
    home.put(jar, "of 1.20.1");
    let before = home.all();
    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(home.minecraft().join(jar))
        .unwrap();
    assert!(home.start("26.4.1").await.is_err());
    drop(held);
    assert_eq!(home.all(), before);
    home.start("26.4.1").await.unwrap();
    assert!(!home.minecraft().join(jar).exists());
}

#[tokio::test]
async fn the_first_backup_is_what_the_first_change_that_worked_replaced() {
    let home = Home::new();
    let version = home.minecraft().join(VERSION);
    opens_when(&home, move || version.exists());
    assert!(home.start("26.4.1").await.is_err());
    assert!(!home.backup(OLD).exists());

    *home.pc.on_look.lock().unwrap() = None;
    home.pc.running.lock().unwrap().clear();
    let newer = r#"{"profiles":{"newer":{}}}"#;
    home.put(OLD, newer);
    home.start("26.4.1").await.unwrap();
    assert_eq!(fs::read_to_string(home.backup(OLD)).unwrap(), newer);

    // The other one is always of the last change.
    let last = home.text(OLD).replace("newer", "newest");
    home.put(OLD, &last);
    home.start("26.4.1").await.unwrap();
    assert_eq!(fs::read_to_string(home.backup(OLD)).unwrap(), newer);
    let kept = fs::read_to_string(home.backup(&format!("{OLD}.last"))).unwrap();
    assert_eq!(kept, last);
}

#[tokio::test]
async fn a_first_backup_that_a_crash_kept_from_being_made_is_made_later() {
    let home = Home::new();
    home.start("26.4.1").await.unwrap();
    fs::remove_file(home.backup(OLD)).unwrap();
    home.start("26.4.1").await.unwrap();
    assert_eq!(fs::read_to_string(home.backup(OLD)).unwrap(), LIST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_start_or_removal_has_its_turn_at_a_time_also_when_nobody_waits_for_it() {
    let home = Home::new();
    let official = home.official();
    let (inside, entered) = std::sync::mpsc::channel();
    let (go, may_go) = std::sync::mpsc::channel::<()>();
    let mut first = true;
    *home.pc.on_open.lock().unwrap() = Some(Box::new(move || {
        if first {
            first = false;
            inside.send(()).unwrap();
            may_go.recv().unwrap();
        }
    }));
    let start = tokio::spawn({
        let (official, launch) = (official.clone(), home.launch("1.20.1"));
        async move { official.start(&launch).await }
    });
    tokio::task::spawn_blocking(move || entered.recv().unwrap())
        .await
        .unwrap();
    // Nobody waits for the first one any more, but it is not done.
    start.abort();
    let _ = start.await;

    let dropped = {
        let (official, launch) = (official.clone(), home.launch("1.16.5"));
        tokio::spawn(async move { official.start(&launch).await })
    };
    let removing = tokio::spawn({
        let official = official.clone();
        async move { official.remove().await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!removing.is_finished());
    assert_eq!(home.version()["inheritsFrom"], "1.20.1");
    // One that is given up before its turn never comes.
    dropped.abort();
    let _ = dropped.await;
    go.send(()).unwrap();
    removing.await.unwrap().unwrap();
    assert_eq!(home.text(OLD), LIST);
    assert_eq!(home.pc.opened.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_link_where_we_write_is_refused() {
    fn junction(at: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([at, to])
            .output()
            .unwrap();
        assert!(made.status.success());
    }
    for (place, name) in [
        (OLD, OLD),
        (STORE, STORE),
        ("versions", "versions"),
        (r"versions\oli-launcher", r"versions\oli-launcher"),
    ] {
        let home = Home::new();
        let elsewhere = home.dir.path().join("elsewhere");
        let at = home.minecraft().join(place);
        if place == OLD {
            fs::remove_file(&at).unwrap();
            home.put(STORE, LIST);
            *home.pc.installed.lock().unwrap() = vec![Installed::Store];
        }
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        junction(&at, &elsewhere);
        fs::write(elsewhere.join("own"), "").unwrap();
        let failed = home.start("26.4.1").await.unwrap_err();
        assert!(
            matches!(failed, Error::Linked(it) if it == name),
            "{failed:?}"
        );
        let failed = home.official().remove().await.unwrap_err();
        assert!(
            matches!(failed, Error::Linked(it) if it == name),
            "{failed:?}"
        );
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
        for list in [OLD, STORE] {
            assert!(
                list == place || !home.minecraft().join(list).exists() || home.text(list) == LIST
            );
        }
        fs::remove_dir(&at).unwrap();
    }
}

#[tokio::test]
async fn the_memory_is_what_the_user_chose_and_no_more_than_there_is() {
    let home = Home::new();
    let mut launch = home.launch("1.12.2");
    let heap = [
        "-Xmx8G",
        "-Xms8G",
        "-Xmn1G",
        "-mx8G",
        "-ms8G",
        "-XX:MaxHeapSize=8G",
        "-XX:InitialHeapSize=8G",
        "-XX:MinHeapSize=8G",
        "-XX:SoftMaxHeapSize=8G",
        "-XX:MaxRAMPercentage=90",
        "-XX:InitialRAMPercentage=9",
        "-XX:MinRAMPercentage=9",
        "-XX:MaxRAMFraction=1",
        "-XX:MaxRAM=64G",
        "-XX:+AggressiveHeap",
        "-XX:NewSize=1G",
        "-XX:MaxNewSize=1G",
    ];
    let good = [
        "-Xss2M",
        "-XX:G1NewSizePercent=30",
        "-XX:G1HeapRegionSize=8M",
        "-XX:+UseG1GC",
    ];
    launch.jvm = heap.iter().chain(&good).map(|it| it.to_string()).collect();
    let started = home.official().start(&launch).await.unwrap();
    assert_eq!(started.left_out, heap);
    let args = home.entry(OLD)["javaArgs"].as_str().unwrap().to_owned();
    assert_eq!(args, format!("-Xmx4096M {}", good.join(" ")));

    launch.version = "26.4.1".into();
    launch.memory_mb = 1_000_000;
    let started = home.official().start(&launch).await.unwrap();
    assert_eq!(started.left_out, heap);
    assert_eq!(home.version()["arguments"]["jvm"], json!(good));
    assert_eq!(home.entry(OLD)["javaArgs"], "-Xmx16384M");
}

#[tokio::test]
async fn without_a_launcher_nothing_is_written() {
    let home = Home::new();
    home.pc.installed.lock().unwrap().clear();
    assert_eq!(home.official().ready(), Ready::NoLauncher);
    let before = home.all();
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(failed, Error::NotReady(Ready::NoLauncher)));
    assert_eq!(home.all(), before);
    // What was ours can still go.
    home.official().remove().await.unwrap();
}

#[tokio::test]
async fn a_launcher_that_does_not_open_is_told() {
    let mut home = Home::new();
    Arc::get_mut(&mut home.pc).unwrap().refuses = true;
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(failed, Error::NotOpened));
}

#[tokio::test]
async fn each_version_is_told_the_server_in_its_own_way() {
    let quick = json!(["--quickPlayMultiplayer", "127.0.0.1:25599"]);
    let server = json!(["--server", "127.0.0.1", "--port", "25599"]);
    for (version, arguments) in [
        ("26.4.1", &quick),
        ("1.20", &quick),
        ("1.20.1", &quick),
        ("1.20-pre1", &quick),
        ("26.5-snapshot-2", &quick),
        ("26.5-rc-1", &quick),
        ("23w14a", &quick),
        ("23w13a", &server),
        ("1.19.4", &server),
        ("1.16.5", &server),
        ("1.13", &server),
    ] {
        let home = Home::new();
        home.start(version).await.unwrap();
        let file = home.version();
        assert_eq!(file["id"], "oli-launcher");
        assert_eq!(file["inheritsFrom"], version);
        assert_eq!(&file["arguments"]["game"], arguments, "{version}");
        assert!(file.get("minecraftArguments").is_none());
    }
}

#[tokio::test]
async fn an_old_version_gets_its_whole_line_with_the_server_at_the_end() {
    // Not downloaded yet.
    let home = Home::new();
    home.start("1.12.2").await.unwrap();
    let file = home.version();
    assert_eq!(file["inheritsFrom"], "1.12.2");
    assert_eq!(
        file["minecraftArguments"],
        "--username ${auth_player_name} --version ${version_name} --gameDir ${game_directory} --assetsDir ${assets_root} --assetIndex ${assets_index_name} --uuid ${auth_uuid} --accessToken ${auth_access_token} --userType ${user_type} --versionType ${version_type} --server 127.0.0.1 --port 25599"
    );
    assert!(file.get("arguments").is_none());

    home.start("1.8.9").await.unwrap();
    let line = home.version()["minecraftArguments"].clone();
    assert!(
        line.as_str()
            .unwrap()
            .contains("--userProperties ${user_properties}")
    );

    // Downloaded: its own line counts.
    home.put(
        "versions/1.6.4/1.6.4.json",
        r#"{"id":"1.6.4","minecraftArguments":"--own ${x}"}"#,
    );
    home.start("1.6.4").await.unwrap();
    assert_eq!(
        home.version()["minecraftArguments"],
        "--own ${x} --server 127.0.0.1 --port 25599"
    );

    let failed = home.start("1.5.2").await.unwrap_err();
    assert!(matches!(failed, Error::NoVersion));
}

#[tokio::test]
async fn the_file_of_a_loader_is_copied_with_our_name_and_the_server() {
    let home = Home::new();
    let fabric = "fabric-loader-0.20.1-1.20.1";
    let own = r#"{"id":"fabric-loader-0.20.1-1.20.1","inheritsFrom":"1.20.1","mainClass":"net.fabricmc.Knot","arguments":{"game":["--a"],"jvm":["-DFabricMcEmu= net.minecraft.client.main.Main "]},"libraries":[{"name":"x:y:1"}]}"#;
    let path = format!("versions/{fabric}/{fabric}.json");
    home.put(&path, own);
    let mut launch = home.launch(fabric);
    launch.jvm = vec!["-XX:+UseZGC".into()];
    home.official().start(&launch).await.unwrap();
    let file = home.version();
    assert_eq!(file["id"], "oli-launcher");
    assert_eq!(file["inheritsFrom"], "1.20.1");
    assert_eq!(file["mainClass"], "net.fabricmc.Knot");
    assert_eq!(file["libraries"], json!([{"name":"x:y:1"}]));
    assert_eq!(
        file["arguments"],
        json!({
            "game": ["--a", "--quickPlayMultiplayer", "127.0.0.1:25599"],
            "jvm": ["-DFabricMcEmu= net.minecraft.client.main.Main ", "-XX:+UseZGC"],
        })
    );
    assert_eq!(home.text(&path), own);

    let forge = "1.12.2-forge-14.23.5.2864";
    home.put(
        &format!("versions/{forge}/{forge}.json"),
        r#"{"id":"f","inheritsFrom":"1.12.2","minecraftArguments":"--u ${x} --tweakClass t"}"#,
    );
    home.start(forge).await.unwrap();
    assert_eq!(
        home.version()["minecraftArguments"],
        "--u ${x} --tweakClass t --server 127.0.0.1 --port 25599"
    );
}

#[tokio::test]
async fn a_loader_that_is_not_there_or_a_name_that_leads_elsewhere_is_refused() {
    let home = Home::new();
    home.put("versions/no-game/no-game.json", r#"{"id":"no-game"}"#);
    home.put("versions/broken/broken.json", "{");
    home.put(
        "versions/oli-launcher/oli-launcher.json",
        r#"{"inheritsFrom":"1.20.1"}"#,
    );
    home.put("evil/evil.json", r#"{"inheritsFrom":"1.20.1"}"#);
    let before = home.all();
    for version in [
        "1.12.2-forge-14.23.5.2864",
        "fabric-loader-0.20.1-1.20.1",
        "no-game",
        "broken",
        "oli-launcher",
        "OLI-LAUNCHER",
        r"..\evil",
        "../evil",
        "..",
        "",
        "1.20.1 ",
        "99999999w14a",
        "4294967295w99z",
        "023w14a",
        "23w14",
        "23w1a4",
        "23w14ab",
        "1.+20",
        "1.20-snapshot-",
        "1.99999999999",
    ] {
        let failed = home.start(version).await.unwrap_err();
        assert!(matches!(failed, Error::NoVersion), "{version}: {failed:?}");
        assert_eq!(home.all(), before);
    }
}

#[tokio::test]
async fn the_game_of_another_version_does_not_stay_beside_ours() {
    let home = Home::new();
    let jar = home
        .minecraft()
        .join("versions/oli-launcher/oli-launcher.jar");
    home.start("1.20.1").await.unwrap();
    fs::write(&jar, "1.20.1").unwrap();
    home.start("1.20.1").await.unwrap();
    assert!(jar.exists());
    home.start("26.4.1").await.unwrap();
    assert!(!jar.exists());
}

#[tokio::test]
async fn options_for_java_go_where_a_space_does_not_break_them() {
    let options = [
        "-XX:+UseZGC",
        "-Dname=two words",
        "-Dquote=a\"b",
        "-Dtoken=${auth_access_token}",
        "-Dend=a b\\",
        "-Dline=a\nb",
    ];
    let home = Home::new();
    let mut launch = home.launch("26.4.1");
    launch.jvm = options.map(String::from).to_vec();
    let started = home.official().start(&launch).await.unwrap();
    assert_eq!(home.version()["arguments"]["jvm"], json!(options[..2]));
    assert_eq!(home.entry(OLD)["javaArgs"], "-Xmx4096M");
    assert_eq!(started.left_out, options[2..]);

    // The file of an old version has no place for them.
    launch.version = "1.12.2".into();
    let started = home.official().start(&launch).await.unwrap();
    assert_eq!(home.entry(OLD)["javaArgs"], "-Xmx4096M -XX:+UseZGC");
    assert_eq!(started.left_out, options[1..]);
}

#[tokio::test]
async fn an_address_of_the_new_family_is_written_as_each_way_wants_it() {
    let home = Home::new();
    let mut launch = home.launch("26.4.1");
    launch.address = "[::1]:25565".parse().unwrap();
    home.official().start(&launch).await.unwrap();
    assert_eq!(home.version()["arguments"]["game"][1], "[::1]:25565");
    launch.version = "1.16.5".into();
    home.official().start(&launch).await.unwrap();
    assert_eq!(home.version()["arguments"]["game"][1], "::1");
}

#[tokio::test]
async fn the_folder_of_the_game_tells_how_it_ended() {
    let home = Home::new();
    let game = home.launch("").game_dir;
    let (logs, reports) = (game.join("logs"), game.join("crash-reports"));
    fs::create_dir_all(&logs).unwrap();
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        logs.join("latest.log"),
        "[1] [Render thread/INFO]: Stopping!\n",
    )
    .unwrap();
    fs::write(reports.join("crash-2026-01-01_10.00.00-client.txt"), "").unwrap();

    let started = home.start("26.4.1").await.unwrap();
    assert_eq!(started.game(), Game::Waiting);
    let mut log = String::from("[1] [Render thread/INFO]: Setting user\n");
    log.push_str("[2] [Render thread/INFO]: [CHAT] <a> [x]: Stopping!\n");
    fs::write(logs.join("latest.log"), &log).unwrap();
    // Nobody has seen it run.
    assert_eq!(started.game(), Game::Waiting);
    home.java_in(None, &game);
    assert_eq!(started.game(), Game::Running);
    home.pc.running.lock().unwrap().clear();
    // Gone without a word.
    assert_eq!(started.game(), Game::Ended);
    // One that comes later is not it.
    home.java_in(None, &game);
    assert_eq!(started.game(), Game::Ended);
    fs::write(reports.join("crash-2026-01-01_10.01.00-client.txt"), "").unwrap();
    assert_eq!(started.game(), Game::Ended);

    home.pc.running.lock().unwrap().clear();
    let started = home.start("26.4.1").await.unwrap();
    log.push_str("[3] [Render thread/INFO]: Stopping!\r\n");
    fs::write(logs.join("latest.log"), &log).unwrap();
    assert_eq!(started.game(), Game::Ended);
    fs::write(reports.join("note.md"), "").unwrap();
    assert_eq!(started.game(), Game::Ended);
    let report = reports.join("crash-2026-01-01_10.05.00-client.txt");
    fs::write(&report, "").unwrap();
    assert_eq!(started.game(), Game::Crashed(report));
}

#[tokio::test]
async fn the_game_is_known_by_the_same_signs_whoever_asks() {
    // Windows does not tell where it works: the places of Java have to do, also that
    // beside a launcher which was only seen running.
    let home = Home::new();
    home.pc.installed.lock().unwrap().clear();
    let official = home.official();
    let launcher = Path::new(r"D:\mc\MinecraftLauncher.exe");
    home.runs("MinecraftLauncher.exe", Some(launcher));
    assert_eq!(official.ready(), Ready::LauncherOpen);
    for java in [
        home.minecraft().join(r"runtime\a\bin\javaw.exe"),
        r"D:\mc\runtime\a\bin\javaw.exe".into(),
    ] {
        home.pc.running.lock().unwrap().clear();
        let started = official.start(&home.launch("26.4.1")).await.unwrap();
        home.runs("javaw.exe", Some(&java));
        assert_eq!(official.ready(), Ready::GameOpen);
        assert_eq!(started.game(), Game::Running);
        // It is still the same one when Windows tells more or less of it.
        let mut running = home.pc.running.lock().unwrap();
        running[0].program = None;
        running[0].id.started = None;
        drop(running);
        assert_eq!(started.game(), Game::Running);
    }
}

#[tokio::test]
async fn a_number_that_was_given_again_is_another_process() {
    let home = Home::new();
    let started = home.start("26.4.1").await.unwrap();
    home.java_in(None, &ours_of(&home));
    assert_eq!(started.game(), Game::Running);
    home.pc.running.lock().unwrap()[0].id.started = Some(u64::MAX);
    assert_eq!(started.game(), Game::Ended);
}

#[tokio::test]
async fn a_start_whose_game_was_never_seen_does_not_take_that_of_the_next() {
    let home = Home::new();
    let official = home.official();
    let first = official.start(&home.launch("26.4.1")).await.unwrap();
    let second = official.start(&home.launch("26.4.1")).await.unwrap();
    let game = ours_of(&home);
    home.java_in(None, &game);
    fs::create_dir_all(game.join("logs")).unwrap();
    let log = "[3] [Render thread/INFO]: Stopping!\n";
    fs::write(game.join("logs/latest.log"), log).unwrap();
    assert_eq!(first.game(), Game::Waiting);
    assert_eq!(second.game(), Game::Ended);
}

#[tokio::test]
async fn a_refused_try_leaves_the_last_backup_alone() {
    let home = Home::new();
    home.start("1.20.1").await.unwrap();
    let last = home.backup(&format!("{OLD}.last"));
    assert_eq!(fs::read_to_string(&last).unwrap(), LIST);
    let version = home.minecraft().join(VERSION);
    opens_when(&home, move || {
        fs::read_to_string(&version).unwrap().contains("26.4.1")
    });
    assert!(home.start("26.4.1").await.is_err());
    assert_eq!(fs::read_to_string(&last).unwrap(), LIST);
    let kept: Vec<_> = fs::read_dir(home.backup("")).unwrap().collect();
    // The first, the last, and what the jar is of.
    assert_eq!(kept.len(), 3, "{kept:?}");
}

#[tokio::test]
async fn what_a_crash_left_of_a_backup_is_taken_up_or_thrown_away() {
    // After the exchange: it is what was replaced, and here the first one.
    let home = Home::new();
    home.start("26.4.1").await.unwrap();
    fs::remove_file(home.backup(OLD)).unwrap();
    let (last, next) = (format!("{OLD}.last"), format!("{OLD}.next"));
    fs::rename(home.backup(&last), home.backup(&next)).unwrap();
    home.start("26.4.1").await.unwrap();
    assert_eq!(fs::read_to_string(home.backup(OLD)).unwrap(), LIST);
    assert!(!home.backup(&next).exists());

    // Before it: the list is still that, so nothing was replaced.
    let kept = fs::read_to_string(home.backup(&last)).unwrap();
    fs::copy(home.minecraft().join(OLD), home.backup(&next)).unwrap();
    let version = home.minecraft().join(VERSION);
    opens_when(&home, move || {
        fs::read_to_string(&version).unwrap().contains("1.20.1")
    });
    assert!(home.start("1.20.1").await.is_err());
    assert_eq!(fs::read_to_string(home.backup(&last)).unwrap(), kept);
    assert!(!home.backup(&next).exists());
}

#[tokio::test]
async fn a_removal_that_stopped_anywhere_is_finished_by_the_next() {
    fn quiet(home: &Home) {
        *home.pc.on_look.lock().unwrap() = None;
        home.pc.running.lock().unwrap().clear();
    }
    async fn fails(home: &Home) {
        assert!(home.official().remove().await.is_err());
        quiet(home);
    }
    let gone = "versions/oli-launcher.gone";
    for stop in 0..5 {
        let home = Home::new();
        home.put(STORE, LIST);
        let before = home.all();
        home.start("26.4.1").await.unwrap();
        home.put("versions/oli-launcher/oli-launcher.jar", "a jar");
        home.put("versions/oli-launcher/natives/a.dll", "a part");
        let whole = |home: &Home| {
            let of = |it: &str| {
                home.minecraft()
                    .join("versions/oli-launcher")
                    .join(it)
                    .exists()
            };
            of("oli-launcher.json") && of("oli-launcher.jar") && of("natives/a.dll")
        };
        let (old, store) = (home.minecraft().join(OLD), home.minecraft().join(STORE));
        let named = |list: &Path| fs::read_to_string(list).unwrap().contains("oli-launcher");
        match stop {
            // The first list is changed, and neither the second nor back can be done.
            0 => {
                opens_when(&home, move || !named(&old));
                fails(&home).await;
                assert_eq!(home.text(OLD), LIST);
                assert_ne!(home.text(STORE), LIST);
                assert!(whole(&home));
            }
            // Both are, and the version is not begun.
            1 => {
                opens_when(&home, move || !named(&store));
                fails(&home).await;
                assert_eq!(home.text(STORE), LIST);
                assert!(whole(&home));
            }
            // The note of the jar cannot go.
            2 => {
                let note = home.backup("jar-of");
                fs::remove_file(&note).unwrap();
                fs::create_dir(&note).unwrap();
                fails(&home).await;
                assert!(whole(&home));
                fs::remove_dir(&note).unwrap();
            }
            // Something of the version is held: all of it stays, not half.
            3 => {
                use std::os::windows::fs::OpenOptionsExt;
                let held = fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(home.minecraft().join("versions/oli-launcher/natives/a.dll"))
                    .unwrap();
                fails(&home).await;
                assert!(whole(&home));
                drop(held);
            }
            // It has its other name and is half empty.
            _ => {
                home.official().remove().await.unwrap();
                home.put(&format!("{gone}/oli-launcher.jar"), "a jar");
            }
        }
        if stop == 4 {
            // A start in between is not in its way.
            home.start("1.20.1").await.unwrap();
        }
        home.official().remove().await.unwrap();
        assert_eq!(home.all(), before, "{stop}");
        assert!(!home.minecraft().join("versions/oli-launcher").exists());
        assert!(!home.minecraft().join(gone).exists());
    }
}

#[tokio::test]
async fn a_start_that_stopped_half_way_is_healed_by_the_next() {
    let home = Home::new();
    home.put(STORE, "{\"profiles\":{}}");
    home.start("1.20.1").await.unwrap();
    let old = home.minecraft().join(OLD);
    opens_when(&home, move || {
        fs::read_to_string(&old).unwrap().contains("1111")
    });
    let mut launch = home.launch("26.4.1");
    launch.memory_mb = 1111;
    assert!(home.official().start(&launch).await.is_err());
    // The first list could not go back, so the version stays with it.
    assert_eq!(home.entry(OLD)["javaArgs"], "-Xmx1111M");
    assert_eq!(home.entry(STORE)["javaArgs"], "-Xmx4096M");
    assert_eq!(home.version()["inheritsFrom"], "26.4.1");

    home.pc.running.lock().unwrap().clear();
    launch.version = "1.19.4".into();
    launch.memory_mb = 2222;
    home.official().start(&launch).await.unwrap();
    assert_eq!(home.entry(OLD), home.entry(STORE));
    assert_eq!(home.entry(OLD)["javaArgs"], "-Xmx2222M");
    assert_eq!(home.version()["inheritsFrom"], "1.19.4");
}

#[tokio::test]
async fn without_knowing_the_memory_of_the_pc_no_more_than_4_gb_is_taken() {
    let mut home = Home::new();
    Arc::get_mut(&mut home.pc).unwrap().hides_memory = true;
    let mut launch = home.launch("26.4.1");
    for (asked, given) in [(8192, "-Xmx4096M"), (2048, "-Xmx2048M")] {
        launch.memory_mb = asked;
        home.official().start(&launch).await.unwrap();
        assert_eq!(home.entry(OLD)["javaArgs"], given);
    }
}

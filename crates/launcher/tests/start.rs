//! The official launcher is made to start the game, in a `.minecraft` that is only
//! made for the test and on a PC that is only told of.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mcsm_launcher::Error;
use mcsm_launcher::start::{Game, Installed, Launch, Official, Pc, Ready, Running, Start, Started};
use serde_json::{Value, json};
use tempfile::TempDir;

const OLD: &str = "launcher_profiles.json";
const STORE: &str = "launcher_profiles_microsoft_store.json";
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
    /// Is run each time someone looks at what runs.
    on_look: Mutex<Option<Hook>>,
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

    fn open(&self, launcher: &Installed) -> bool {
        self.opened.lock().unwrap().push(launcher.clone());
        !self.refuses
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
            name: name.into(),
            program: program.map(Path::to_path_buf),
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

    home.official().remove().unwrap();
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
        home.official().remove().unwrap();
        assert_eq!(home.all(), before);
        assert!(!home.minecraft().join("versions/oli-launcher").exists());
        // Once more there is nothing to do.
        home.official().remove().unwrap();
        assert_eq!(home.all(), before);
    }
}

#[tokio::test]
async fn our_entry_goes_from_wherever_the_launcher_has_put_it() {
    for (list, left) in [
        (
            r#"{"profiles":{"a":{} , "oli-launcher":{"x":1}, "b":{}}}"#,
            r#"{"profiles":{"a":{}, "b":{}}}"#,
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
        home.official().remove().unwrap();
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
        assert!(home.official().remove().is_err());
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
    let mut looks = 0;
    home.on_look(move || {
        looks += 1;
        // The second look is the last before the list is exchanged.
        if looks == 2 {
            fs::write(&path, "{\"profiles\":{\"new\":{\"n\":1.0}}}").unwrap();
        }
    });
    home.start("26.4.1").await.unwrap();
    let after = home.text(OLD);
    put_in("{\"profiles\":{\"new\":{\"n\":1.0}}}", &after);
    assert_eq!(home.entry(OLD)["name"], "oli launcher");
    assert_eq!(
        fs::read_to_string(home.backup(OLD)).unwrap(),
        "{\"profiles\":{\"new\":{\"n\":1.0}}}"
    );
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
    assert!(home.pc.opened.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_launcher_that_opens_meanwhile_keeps_its_list() {
    let home = Home::new();
    let pc = Arc::downgrade(&home.pc);
    let mut looks = 0;
    home.on_look(move || {
        looks += 1;
        if looks == 2 {
            pc.upgrade().unwrap().running.lock().unwrap().push(Running {
                name: "MinecraftLauncher.exe".into(),
                program: Some(OLD_PROGRAM.into()),
            });
        }
    });
    let failed = home.start("26.4.1").await.unwrap_err();
    assert!(matches!(failed, Error::NotReady(Ready::LauncherOpen)));
    assert_eq!(home.text(OLD), LIST);
}

#[tokio::test]
async fn an_open_launcher_or_game_is_seen_by_name_and_place() {
    let store = r"C:\Program Files\WindowsApps\Microsoft.4297127D64EC6_2.1.3.0_x64__8wekyb3d8bbwe";
    let packages = r"C:\Users\someone\AppData\Local\Packages\Microsoft.4297127D64EC6_8wekyb3d8bbwe";
    let java = r"runtime\java-runtime-epsilon\windows-x64\java-runtime-epsilon\bin\javaw.exe";
    let of_store = format!(r"{store}\Minecraft.exe");
    let of_game = format!(r"{packages}\LocalCache\Local\{java}");
    let old_game = format!(r"C:\Program Files (x86)\Minecraft Launcher\{java}");
    let cases = [
        (
            "MinecraftLauncher.exe",
            Some(OLD_PROGRAM),
            Ready::LauncherOpen,
        ),
        (
            "minecraftlauncher.EXE",
            Some(OLD_PROGRAM),
            Ready::LauncherOpen,
        ),
        ("Minecraft.exe", Some(&*of_store), Ready::LauncherOpen),
        (
            "Minecraft.exe",
            Some(r"C:\XboxGames\Minecraft Launcher\Content\Minecraft.exe"),
            Ready::LauncherOpen,
        ),
        // Windows does not say where it is: rather asked once too often.
        ("MinecraftLauncher.exe", None, Ready::LauncherOpen),
        ("Minecraft.exe", Some(r"D:\other\Minecraft.exe"), Ready::Yes),
        (
            "MinecraftLauncher.exe",
            Some(r"D:\other\MinecraftLauncher.exe"),
            Ready::Yes,
        ),
        ("javaw.exe", Some(&*of_game), Ready::GameOpen),
        ("java.exe", Some(&*old_game), Ready::GameOpen),
        (
            "javaw.exe",
            Some(r"D:\Prism\java\bin\javaw.exe"),
            Ready::Yes,
        ),
        ("javaw.exe", None, Ready::Yes),
        ("other.exe", Some(&*of_store), Ready::Yes),
    ];
    for (name, program, expected) in cases {
        let home = Home::new();
        home.runs(name, program.map(Path::new));
        assert_eq!(home.official().ready(), expected, "{name} {program:?}");
        if expected != Ready::Yes {
            let before = home.all();
            let failed = home.start("26.4.1").await.unwrap_err();
            assert!(matches!(failed, Error::NotReady(why) if why == expected));
            assert!(matches!(home.official().remove(), Err(Error::NotReady(_))));
            assert_eq!(home.all(), before);
            assert!(home.pc.opened.lock().unwrap().is_empty());
        }
    }

    // An old launcher that was installed elsewhere, and the runtime in the folder.
    let home = Home::new();
    *home.pc.installed.lock().unwrap() =
        vec![Installed::Old(r"D:\mc\MinecraftLauncher.exe".into())];
    home.runs(
        "MinecraftLauncher.exe",
        Some(Path::new(r"d:\MC\MinecraftLauncher.exe")),
    );
    assert_eq!(home.official().ready(), Ready::LauncherOpen);
    let home = Home::new();
    home.runs("javaw.exe", Some(&home.minecraft().join(java)));
    assert_eq!(home.official().ready(), Ready::GameOpen);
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
    home.official().remove().unwrap();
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
    assert_eq!(started.game(), Game::Running);
    log.push_str("[3] [Render thread/INFO]: Stopping!\r\n");
    fs::write(logs.join("latest.log"), &log).unwrap();
    assert_eq!(started.game(), Game::Ended);
    fs::write(reports.join("note.md"), "").unwrap();
    assert_eq!(started.game(), Game::Ended);
    let report = reports.join("crash-2026-01-01_10.05.00-client.txt");
    fs::write(&report, "").unwrap();
    assert_eq!(started.game(), Game::Crashed(report));
}

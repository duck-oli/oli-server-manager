//! A trial with the files of the real publishers, by hand: each version and loader is
//! made ready, and then Java looks for its main class without running it. No game and
//! no loader is started.
//!
//! `OLI_TRIAL` names a folder for it, and `OLI_TRIAL_JDK` a JDK of Java 8, which makes
//! the small program that looks where Java itself cannot. `OLI_TRIAL_ONLY` names those
//! to try, such as `forge-1.20.1,vanilla-1.7.10`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_link::{Loader, LoaderKind};
use tokio_util::sync::CancellationToken;

use super::{Home, Jvm, Launch, Options, Ready, ready};
use crate::loaders::{self, Job, Web};

/// Looks for a class as Java does for the main one, without running any of it. It has a
/// package of its own: the game has classes in none, and they are signed.
const FIND: &str =
    "package trial; public class Find { public static void main(String[] name) throws Exception {
    Class.forName(name[0], false, Find.class.getClassLoader()).getMethod(\"main\", String[].class);
    System.out.println(\"found\");
} }";

/// The words Java is told.
fn words(jvm: &Jvm) -> Vec<String> {
    match jvm {
        Jvm::Words(words) => words.clone(),
        Jvm::File(text) => String::from_utf8(text.clone())
            .unwrap()
            .lines()
            .map(|line| {
                let word = &line[1..line.len() - 1];
                word.replace(r"\\", "\\").replace("\\\"", "\"")
            })
            .collect(),
    }
}

/// What came of looking, as the cells of a table.
fn look(ready: &Ready, tools: &Path) -> Result<String, String> {
    let words = words(&ready.jvm);
    let after = |names: &[&str]| -> Vec<&String> {
        let found = words.iter().zip(words.iter().skip(1));
        found
            .filter(|(word, _)| names.contains(&word.as_str()))
            .map(|(_, next)| next)
            .collect()
    };
    let (class_paths, module_paths) = (
        after(&["-cp", "-classpath", "--class-path"]),
        after(&["-p", "--module-path"]),
    );
    if class_paths.len() != 1 {
        return Err(format!("{} class paths", class_paths.len()));
    }
    let mut counts = Vec::new();
    for paths in [&class_paths, &module_paths] {
        let files: Vec<&str> = paths.iter().flat_map(|it| it.split(';')).collect();
        if let Some(missing) = files.iter().find(|file| !Path::new(file).is_file()) {
            return Err(format!("not there: {missing}"));
        }
        counts.push(files.len());
    }
    let mut command = Command::new(&ready.java);
    command.current_dir(&ready.game_dir);
    match &ready.jvm {
        Jvm::File(text) => {
            std::fs::write(ready.game_dir.join("trial.args"), text).unwrap();
            command.args(["--dry-run", "@trial.args", &ready.main_class]);
        }
        Jvm::Words(words) => {
            let with_tools = format!("{};{}", class_paths[0], tools.display());
            let words = words.iter().map(|word| match word == class_paths[0] {
                true => &with_tools,
                false => word,
            });
            command.args(words).args(["trial.Find", &ready.main_class]);
        }
    }
    let done = command.output().unwrap();
    let (out, err) = (
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr),
    );
    if !done.status.success() || (matches!(ready.jvm, Jvm::Words(_)) && !out.contains("found")) {
        return Err(format!("{}: {out}{err}", done.status));
    }
    Ok(format!(
        "{} | {} | {} | {}",
        counts[0],
        counts[1],
        ready.main_class,
        err.trim().replace('\n', " ")
    ))
}

#[tokio::test]
#[ignore = "fetches some GB from Mojang and the makers of the loaders"]
async fn java_finds_the_main_class_of_each_version_and_loader() {
    let root = PathBuf::from(std::env::var_os("OLI_TRIAL").expect("OLI_TRIAL"));
    let jdk = PathBuf::from(std::env::var_os("OLI_TRIAL_JDK").expect("OLI_TRIAL_JDK"));
    let only = std::env::var("OLI_TRIAL_ONLY").unwrap_or_default();
    let tools = root.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("Find.java"), FIND).unwrap();
    let made = Command::new(jdk.join("bin").join("javac.exe"))
        .args(["-d", ".", "Find.java"])
        .current_dir(&tools)
        .status();
    assert!(made.unwrap().success());

    let paths = mcsm_core::paths::Paths::with_roots(&root.join("home"), &root.join("local"));
    let outside = Arc::new(Web {
        http: Arc::new(Http::new(&paths).unwrap()),
        java: Arc::new(JavaStore::new(&paths)),
    });
    let (forge, neo) = (Some(LoaderKind::Forge), Some(LoaderKind::NeoForge));
    let (fabric, quilt) = (Some(LoaderKind::Fabric), Some(LoaderKind::Quilt));
    let cases = [
        ("vanilla", None, "1.7.10", None),
        ("vanilla", None, "1.12.2", None),
        ("vanilla", None, "1.16.5", None),
        ("vanilla", None, "1.20.1", None),
        ("vanilla", None, "26.4.1", None),
        ("forge", forge, "1.12.2", Some("14.23.5.2864")),
        ("forge", forge, "1.16.5", Some("36.2.42")),
        ("forge", forge, "1.20.1", Some("47.4.32")),
        ("forge", forge, "1.21.1", Some("52.1.22")),
        ("forge", forge, "26.4.1", Some("68.0.2")),
        ("neoforge", neo, "1.20.4", Some("20.4.253")),
        ("neoforge", neo, "1.21.1", Some("21.1.269")),
        ("neoforge", neo, "26.4.1", Some("26.4.1.7-beta")),
        ("fabric", fabric, "1.16.5", Some("0.20.1")),
        ("fabric", fabric, "1.20.1", Some("0.20.1")),
        ("fabric", fabric, "26.4.1", Some("0.20.1")),
        ("quilt", quilt, "1.16.5", Some("0.30.2")),
        ("quilt", quilt, "1.20.1", Some("0.30.2")),
        // The newest that has a file for it.
        ("quilt", quilt, "26.4.1", None),
    ];
    let mut wrong = 0;
    for (name, kind, game, version) in cases {
        let name = format!("{name}-{game}");
        if !only.is_empty() && !only.split(',').any(|it| it == name) {
            continue;
        }
        let began = Instant::now();
        // What is told on the way is not looked at.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let told = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let job = Job {
            minecraft: root.join("minecraft"),
            tmp: root.join("tmp"),
            notes: root.join("notes"),
            outside: outside.clone(),
            tx,
            cancel: CancellationToken::new(),
            seen: Arc::default(),
        };
        let made = async {
            let loader = match kind {
                Some(kind) => {
                    let version = version.map(str::to_owned);
                    let made = loaders::ready(game, &Loader { kind, version }, &job).await;
                    Some(made.map_err(|error| format!("loader: {error:?}"))?)
                }
                None => None,
            };
            let launch = Launch {
                game: game.to_owned(),
                loader,
                game_dir: root.join("games").join(&name),
                address: Some("127.0.0.1:25565".parse().unwrap()),
                memory_mb: 1024,
                jvm: Options::OfFriend(Vec::new()),
            };
            let ready = ready(&launch, &Home::default(), &job).await;
            look(&ready.map_err(|error| format!("game: {error:?}"))?, &tools)
        };
        let seen = made.await;
        drop(job);
        told.await.unwrap();
        wrong += usize::from(seen.is_err());
        let seconds = began.elapsed().as_secs();
        match seen {
            Ok(cells) => println!("| {name} | found | {seconds} | {cells} |"),
            Err(why) => println!("| {name} | WRONG | {seconds} | {why} |"),
        }
    }
    assert_eq!(wrong, 0);
}

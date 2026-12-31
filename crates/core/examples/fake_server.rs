//! Stands in for `java.exe` in the tests of running: prints what a Minecraft
//! server prints and obeys its console. Uses nothing but the standard library, so
//! that the tests can build it by themselves.
//!
//! What it does is told by its arguments, of which it ignores the rest:
//!
//! - `--ready-after <ms>` waits before it is ready.
//! - `--ready-when <file>` waits for a file in the current folder before that.
//! - `--port <n>` listens on `127.0.0.1` once it is ready, or on the address that
//!   `--at <ip>` names.
//! - `--answer-when <file>` answers there who is on it, once there is this file, or
//!   with what the file holds. While it holds `wait`, whoever asks is kept waiting.
//! - `--wrap` only starts the real server, itself without this, and waits for it.
//! - `--silent` does not print that it is ready.
//! - `--exit-before-ready` ends with code 0 instead of getting ready.
//! - `--crash <code>` leaves a crash report once it is ready, and ends.
//! - `--ignore-stop` does nothing when told to stop.
//! - `--stop-when <file>` waits for a file before it ends when told to stop.
//! - `--no-slash` does not know `/stop`, which it takes for `stop` otherwise.
//! - `--read-when <file>` waits for a file before it reads its console.
//! - `--close-input` closes its console and goes on.
//! - `--close-on-stop` closes its console when told to stop, and goes on.
//! - `--stop-code <code>` ends with this code when told to stop.
//! - `--world` keeps a world: it writes one number to two files of it in turn, over
//!   and over, unless it was told not to save. With the last write before an answer
//!   to `save-all`, and before it ends, both have the same. As the game does, it
//!   holds a lock on the `session.lock` of the world for as long as it runs.
//! - `--saves-when <file>` waits for a file before it answers `save-all`. Before
//!   that players write what it is about to say.
//! - `--saves-silently` never answers `save-all`.
//! - `--close-on-save` closes its console after it has answered `save-all`.
//! - `--exit-on-save` ends when told `save-all`, as when told to stop.
//! - `--system-chat` says what goes to all as 26.4.1 does, with that before it.
//! - `--says <text>` answers `save-all` with this, of which `_` stands for a space.
//! - `-version` prints what Java prints for it, and nothing else is done. With an
//!   agent it fails if there is a file `refuses-agents` beside the program. With a
//!   file `no-version` there it fails without a word, with `slow-version` it does
//!   not answer, with `is-21` it is a Java 21, and with `writes-at-version` it
//!   writes `left-by-version`.
//!
//! On its console, besides `stop`:
//!
//! - `echo <text>` prints the text as it is.
//! - `lines <n>` prints `line 1` to `line <n>`.
//! - `long <n>` prints one line of `n` letters.
//! - `ansi` prints Korean the way a Korean Windows without UTF-8 does.
//! - `args` prints its arguments, one a line.
//! - `leave` starts a program that keeps the console open and prints nothing. It is
//!   there once there is a file `left`. When a file `speak` appears it tries the
//!   console and writes to `spoke` what came of it, once no more can be typed.
//! - `exit-when <file>` waits until more is being typed, tells so with a file
//!   `typing`, reads no more and ends with code 0 once there is a file.
//! - `report` leaves a crash report, `exit <code>` ends.
//! - `save-off`, `save-all` and `save-on` do what they do in the game, and are noted
//!   in `saves.txt`.
//!
//! In the current folder it writes to `runs.txt` when it starts and ends. It ends
//! by itself when a file `end-of-test` appears there, and after two minutes at the
//! latest, so that no test leaves one running.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, Read, Write};
use std::mem::ManuallyDrop;
use std::net::TcpListener;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{Command, exit};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(120);

/// The world, if it has one. Locked while it is written to.
static WORLD: Mutex<Option<World>> = Mutex::new(None);

struct World {
    number: u64,
    saves: bool,
}

impl World {
    fn write(&mut self, files: &[&str]) {
        for file in files {
            // Someone may be reading it, which a real server gets over too.
            while std::fs::write(file, format!("{:020}", self.number)).is_err() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn save(&mut self) {
        self.number += 1;
        self.write(&HALVES);
    }
}

const HALVES: [&str; 2] = ["world/level.dat", "world/region.mca"];

fn keep_world() {
    std::fs::create_dir_all("world").unwrap();
    // As the game does it: written anew, and locked until the process ends.
    let lock = File::create("world/session.lock").unwrap();
    (&lock).write_all("\u{2603}".as_bytes()).unwrap();
    lock.try_lock().expect("the world is open elsewhere");
    std::mem::forget(lock);
    let mut world = World {
        number: 0,
        saves: true,
    };
    world.save();
    *WORLD.lock().unwrap() = Some(world);
    std::thread::spawn(|| {
        for half in HALVES.iter().cycle() {
            if let Some(world) = &mut *WORLD.lock().unwrap()
                && world.saves
            {
                world.number += 1;
                world.write(&[half]);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });
}

/// Does something with the world, if there is one.
fn with_world(work: impl FnOnce(&mut World)) {
    if let Some(world) = &mut *WORLD.lock().unwrap() {
        work(world);
    }
}

fn main() {
    std::thread::spawn(|| {
        let start = Instant::now();
        while start.elapsed() < LIFETIME && !Path::new("end-of-test").exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        exit(99);
    });
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |name: &str| args.iter().any(|arg| arg == name);
    let value = |name: &str| {
        let at = args.iter().position(|arg| arg == name)?;
        args.get(at + 1).cloned()
    };
    let number = |name: &str| value(name).map(|text| text.parse::<i32>().unwrap());

    if has("-version") {
        let exe = std::env::current_exe().unwrap();
        let agent = args.iter().any(|arg| arg.starts_with("-javaagent:"));
        if agent && exe.with_file_name("refuses-agents").exists() {
            exit(1);
        }
        let beside = |name: &str| exe.with_file_name(name).exists();
        if beside("no-version") {
            exit(1);
        }
        if beside("slow-version") {
            std::thread::sleep(LIFETIME);
        }
        if beside("writes-at-version") {
            std::fs::write(exe.with_file_name("left-by-version"), "").unwrap();
        }
        // Of the version that its folder says, such as `mojang-25-jre`.
        let folder = exe.ancestors().nth(2).and_then(|home| home.file_name());
        let folder = folder.map(|name| name.to_string_lossy().into_owned());
        let major = folder.and_then(|name| name.split('-').nth(1)?.parse::<u32>().ok());
        let major = if beside("is-21") {
            21
        } else {
            major.unwrap_or(25)
        };
        eprintln!("openjdk version \"{major}.0.1\"");
        exit(0);
    }
    if has("--wrap") {
        let args = args.iter().filter(|arg| *arg != "--wrap");
        let exe = std::env::current_exe().unwrap();
        let ended = Command::new(exe).args(args).status().unwrap();
        exit(ended.code().unwrap());
    }
    if has("--left-behind") {
        left_behind();
    }
    note("start");
    info("Starting minecraft server version 26.4.1");
    if has("--exit-before-ready") {
        end(0);
    }
    if let Some(wait) = number("--ready-after") {
        std::thread::sleep(Duration::from_millis(wait as u64));
    }
    if let Some(file) = value("--ready-when") {
        wait_for(&file);
    }
    let listener = number("--port").map(|port| {
        let at = value("--at").unwrap_or("127.0.0.1".to_string());
        TcpListener::bind((&*at, port as u16)).unwrap_or_else(|_| {
            info("**** FAILED TO BIND TO PORT!");
            end(1)
        })
    });
    if let (Some(listener), Some(file)) = (&listener, value("--answer-when")) {
        let listener = listener.try_clone().unwrap();
        std::thread::spawn(move || answer(&listener, &file));
    }
    if has("--world") {
        keep_world();
    }
    if !has("--silent") {
        info("Done (0.123s)! For help, type \"help\"");
    }
    if let Some(code) = number("--crash") {
        // Files are dated less exactly than processes.
        std::thread::sleep(Duration::from_millis(50));
        report();
        end(code);
    }

    // What is said to all, which 26.4.1 puts a prefix before.
    let say = |message: &str| match has("--system-chat") {
        true => info(&format!("System chat: {message}")),
        false => info(message),
    };
    if let Some(file) = value("--read-when") {
        wait_for(&file);
    }
    if has("--close-input") {
        close_input();
    }
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let (verb, what) = line.split_once(' ').unwrap_or((&line, ""));
        match verb {
            "/stop" if has("--no-slash") => info("Unknown command"),
            "stop" if has("--close-on-stop") => close_input(),
            "stop" | "/stop" if has("--ignore-stop") => info("no"),
            "stop" | "/stop" => {
                say("Stopping the server");
                if let Some(file) = value("--stop-when") {
                    wait_for(&file);
                }
                end(number("--stop-code").unwrap_or(0));
            }
            "save-off" | "save-on" => {
                saved(&line);
                with_world(|world| world.saves = verb == "save-on");
                say("Automatic saving is now something else");
            }
            "save-all" => {
                saved(&line);
                say("Saving the game (this may take a moment!)");
                if has("--exit-on-save") {
                    say("Stopping the server");
                    end(0);
                }
                if has("--saves-silently") {
                    continue;
                }
                if let Some(file) = value("--saves-when") {
                    info("<홍길동> Saved the game");
                    info("[Not Secure] <a> Saved the game");
                    info("[Server] Saved the game");
                    info("Saved the game, or did I?");
                    info("System chat: System chat: Saved the game");
                    say("[a: Saved the game]");
                    say("a Saved the game");
                    print("Saved the game");
                    std::fs::write("asked", "").unwrap();
                    wait_for(&file);
                }
                with_world(World::save);
                let text = value("--says").unwrap_or("Saved the game".to_string());
                say(&text.replace('_', " "));
                if has("--close-on-save") {
                    close_input();
                }
            }
            "echo" => print(what),
            "lines" => {
                let mut text = String::new();
                for n in 1..=what.parse().unwrap() {
                    text.push_str(&format!("line {n}\r\n"));
                }
                write(text.as_bytes());
            }
            "long" => print(&"x".repeat(what.parse().unwrap())),
            // "가나" in code page 949.
            "ansi" => write(b"\xb0\xa1\xb3\xaa\r\n"),
            "args" => args.iter().for_each(|arg| print(arg)),
            "leave" => {
                leave();
                wait_for("left");
            }
            "exit-when" => {
                // Past the lock and the buffer that this loop reads with.
                // SAFETY: the handle stays open, since the file is never dropped.
                let input = unsafe { File::from_raw_handle(std::io::stdin().as_raw_handle()) };
                ManuallyDrop::new(input).read_exact(&mut [0]).unwrap();
                std::fs::write("typing", "").unwrap();
                wait_for(what);
                end(0);
            }
            "report" => report(),
            "exit" => end(what.parse().unwrap()),
            _ => info("Unknown command"),
        }
    }
    // Like a real server it goes on without a console.
    loop {
        std::thread::sleep(LIFETIME);
    }
}

// It is meant to be left behind.
#[expect(clippy::zombie_processes)]
fn leave() {
    let exe = std::env::current_exe().unwrap();
    Command::new(exe).arg("--left-behind").spawn().unwrap();
}

fn left_behind() -> ! {
    std::fs::write("left", "").unwrap();
    wait_for("speak");
    let tried = |mut out: Box<dyn Write>| {
        let written = out.write_all(b"hello\n").and_then(|()| out.flush());
        if written.is_ok() { "open" } else { "closed" }
    };
    let out = tried(Box::new(std::io::stdout()));
    let err = tried(Box::new(std::io::stderr()));
    // Waits for good if the other end is still there.
    let mut left = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut left);
    // Reading would let a write that hangs go on, and then its line gets whole.
    let typed = match left.last() {
        None => "nothing",
        Some(b'\n') => "whole",
        Some(_) => "cut",
    };
    std::fs::write("spoke.tmp", format!("{out} {err} {typed}")).unwrap();
    std::fs::rename("spoke.tmp", "spoke").unwrap();
    exit(0)
}

/// Before there is the file it lets go of whoever asks, as a real server does that
/// still loads its world. One that stays holds up no other.
fn answer(listener: &TcpListener, file: &str) {
    for mut stream in listener.incoming().flatten() {
        let file = file.to_owned();
        std::thread::spawn(move || {
            while std::fs::read(&file).is_ok_and(|own| own == b"wait") {
                std::thread::sleep(Duration::from_millis(5));
            }
            if let Ok(own) = std::fs::read(&file) {
                let usual = br#"{"players":{"max":20,"online":0}}"#;
                let json = if own.is_empty() { &usual[..] } else { &own };
                let head = [json.len() as u8 + 2, 0, json.len() as u8];
                let _ = stream.write_all(&[&head[..], json].concat());
                // Until it has read that and goes.
                let _ = stream.take(1000).read_to_end(&mut Vec::new());
            }
        });
    }
}

fn close_input() -> ! {
    // SAFETY: nothing reads from it any more.
    drop(unsafe { OwnedHandle::from_raw_handle(std::io::stdin().as_raw_handle()) });
    info("closed");
    loop {
        std::thread::sleep(LIFETIME);
    }
}

fn wait_for(file: &str) {
    while !Path::new(file).exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn info(text: &str) {
    print(&format!("[12:00:00] [Server thread/INFO]: {text}"));
}

fn print(text: &str) {
    write(format!("{text}\r\n").as_bytes());
}

fn write(bytes: &[u8]) {
    // Java goes on too when no one reads what it prints.
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

fn report() {
    std::fs::create_dir_all("crash-reports").unwrap();
    let name = format!("crash-reports/crash-{}-server.txt", std::process::id());
    std::fs::write(name, "---- Minecraft Crash Report ----").unwrap();
}

fn note(what: &str) {
    append("runs.txt", &format!("{what} {}\n", std::process::id()));
}

fn saved(command: &str) {
    append("saves.txt", &format!("{command}\n"));
}

fn append(file: &str, line: &str) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .unwrap();
    // In one piece, since a test may read it at any time.
    file.write_all(line.as_bytes()).unwrap();
}

fn end(code: i32) -> ! {
    // Whatever it was told, as a real one does.
    with_world(World::save);
    note("end");
    exit(code)
}

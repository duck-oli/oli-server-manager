//! Stands in for `java.exe` in the tests of installing: does what it is told
//! instead of running an installer. Uses nothing but the standard library, so
//! that the tests can build it by themselves.
//!
//! Called as `java -jar <jar> <orders...>`, with any `-D` options before it. Orders
//! are also read from the lines of the "jar", which may be a zip that stores them as
//! they are, for tools whose arguments are not the test's to choose. What is
//! not an order is ignored. In order texts `|` starts a new line, and `¦` stands
//! for a `|` in the file, for a script that is written to be run later.
//!
//! Called with `--initSettings`, as a server that is to list its settings, the
//! orders are those in the jar or in the argument files it is started from.
//!
//! - `write=<file>:<text>` writes a file in the current folder.
//! - `temp=<file>:<text>` writes one in the folder for temporary files, and says
//!   which that is.
//! - `result=<file>:<text>` writes a file in the folder given as `--output-dir`.
//! - `readonly=<file>` makes a file that cannot be changed.
//! - `unchangeable=<file>` keeps one as it is from now on.
//! - `remove=<file>` removes one.
//! - `args=<file>` writes down the arguments and the current folder.
//! - `ls=<file>` writes down what lies in the current folder.
//! - `exe=<file>` writes down which program this is.
//! - `env=<file>:<name>` writes down an environment variable.
//! - `print=<n>` prints `line 1` to `line <n>`, `say=<text>` one line.
//! - `flood=<n>` prints `n` MiB without a line break.
//! - `ansi` prints Korean the way a Korean Windows without UTF-8 does.
//! - `child=<file>` starts a process that keeps `file` open for itself, and goes
//!   on once it does. It inherits the output and never ends by itself.
//! - `hold=<file>` keeps `file` open for itself; an error if it is taken.
//! - `disk-full` prints what Java does when the disk is full.
//! - `sleep=<ms>` waits, `wait` waits for good, `exit=<code>` ends.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, exit};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let at = args
        .iter()
        .position(|arg| !arg.starts_with("-D"))
        .unwrap_or(0);
    match args.get(at).map(String::as_str) {
        Some("-version") => {
            // Of the version that its folder says, such as `mojang-25-jre`.
            let exe = std::env::current_exe().unwrap();
            let folder = exe.ancestors().nth(2).and_then(|home| home.file_name());
            let folder = folder.map(|name| name.to_string_lossy().into_owned());
            let major = folder.and_then(|name| name.split('-').nth(1)?.parse::<u32>().ok());
            eprintln!("openjdk version \"{}.0.5\" 2026-10-20", major.unwrap_or(25));
        }
        Some("--keep") => {
            let _file = alone(Path::new(&args[1])).unwrap();
            forever();
        }
        Some("-jar") => {
            let jar = std::fs::read(&args[at + 1]).unwrap_or_default();
            let jar = String::from_utf8_lossy(&jar);
            let output = args
                .iter()
                .position(|arg| arg == "--output-dir")
                .map(|found| args[found + 1].clone())
                .unwrap_or_default();
            let mut held = Vec::new();
            for order in args[at + 2..].iter().map(String::as_str).chain(jar.lines()) {
                obey(order, &args, Path::new(&output), &mut held);
            }
        }
        _ if args.iter().any(|arg| arg == "--initSettings") => {
            let jar = args.iter().position(|arg| arg == "-jar");
            let jar = jar.map(|at| args[at + 1].as_str());
            let files = args.iter().filter_map(|arg| arg.strip_prefix('@'));
            let mut held = Vec::new();
            for file in jar.into_iter().chain(files) {
                let orders = std::fs::read_to_string(file).unwrap_or_default();
                for order in orders.lines() {
                    obey(order, &args, Path::new(""), &mut held);
                }
            }
        }
        _ => exit(2),
    }
}

// The child is meant to be left behind.
#[expect(clippy::zombie_processes)]
fn obey(order: &str, args: &[String], output: &Path, held: &mut Vec<File>) {
    let (verb, what) = order.split_once('=').unwrap_or((order, ""));
    match verb {
        "write" => write(Path::new(""), what),
        "temp" => {
            let folder = std::env::temp_dir();
            println!("temporary files go to {}", folder.display());
            write(&folder, what);
        }
        "result" => write(output, what),
        "readonly" => {
            write(Path::new(""), what);
            let mut permissions = std::fs::metadata(what).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(what, permissions).unwrap();
        }
        "unchangeable" => {
            let mut permissions = std::fs::metadata(what).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(what, permissions).unwrap();
        }
        "remove" => std::fs::remove_file(what).unwrap(),
        "args" => {
            let folder = std::env::current_dir().unwrap();
            let text = format!("{}\n{}", folder.display(), args.join("\n"));
            std::fs::write(what, text).unwrap();
        }
        "ls" => {
            let names: Vec<String> = std::fs::read_dir(".")
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            std::fs::write(what, names.join("\n")).unwrap();
        }
        "env" => {
            let (name, variable) = what.split_once(':').unwrap();
            let value = std::env::var(variable).unwrap_or_default();
            write(Path::new(""), &format!("{name}:{value}"));
        }
        "exe" => {
            let exe = std::env::current_exe().unwrap();
            std::fs::write(what, exe.display().to_string()).unwrap();
        }
        "print" => (1..=what.parse().unwrap()).for_each(|n: u32| println!("line {n}")),
        "say" => println!("{what}"),
        "flood" => {
            let block = vec![b'x'; 1 << 20];
            for _ in 0..what.parse().unwrap() {
                std::io::stdout().write_all(&block).unwrap();
            }
            println!();
        }
        // "가나" in code page 949.
        "ansi" => std::io::stdout()
            .write_all(b"\xb0\xa1\xb3\xaa\r\n")
            .unwrap(),
        "child" => {
            Command::new(std::env::current_exe().unwrap())
                .args(["--keep", what])
                .spawn()
                .unwrap();
            while !Path::new(what).exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        "hold" => match alone(Path::new(what)) {
            Ok(file) => held.push(file),
            Err(error) => {
                println!("not alone: {error}");
                exit(7);
            }
        },
        "disk-full" => {
            let text = std::io::Error::from_raw_os_error(112).to_string();
            let text = text.split(" (os error").next().unwrap().to_string();
            eprintln!("java.io.IOException: {text}");
        }
        "sleep" => std::thread::sleep(Duration::from_millis(what.parse().unwrap())),
        "wait" => forever(),
        "exit" => exit(what.parse().unwrap()),
        _ => {}
    }
}

fn write(folder: &Path, what: &str) {
    let (name, text) = what.split_once(':').unwrap_or((what, ""));
    let path = folder.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text.replace('|', "\r\n").replace('¦', "|")).unwrap();
}

/// Opens a file no one else can open meanwhile.
fn alone(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
}

fn forever() {
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

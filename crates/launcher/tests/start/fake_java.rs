//! Stands in for `java.exe` in the tests of starting the game: does what the lines of
//! `orders`, in the folder it is started in, tell it. Uses nothing but the standard
//! library, so that the tests can build it by themselves. Asked for its version alone,
//! it tells one: 16 where there is a file `is-16` beside it.
//!
//! - `args` writes down its arguments in `args.txt`, one a line, those of an argument
//!   file in its place, as Java reads it.
//! - `env=<name>` writes an environment variable to `env.txt`.
//! - `say=<text>` prints a line, and `fail=<text>` one as an error.
//! - `token` prints what follows `--accessToken`, whole and in two pieces.
//! - `report=<name>` writes a crash report.
//! - `wait` waits until there is a file `go`, `exit=<code>` ends.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(page: u32, flags: u32, from: *const u8, length: i32, to: *mut u16, room: i32) -> i32;
}

/// A text in the code page of Windows, which Java takes an argument file to be in.
fn from_ansi(bytes: &[u8]) -> String {
    let mut wide = vec![0u16; bytes.len()];
    let length = unsafe {
        MultiByteToWideChar(0, 0, bytes.as_ptr(), bytes.len() as i32, wide.as_mut_ptr(), wide.len() as i32)
    };
    String::from_utf16(&wide[..length as usize]).unwrap()
}

/// The words of an argument file in which every word is in quotes. As Java, this looks
/// at bytes, not at letters.
fn words(text: &[u8]) -> Vec<String> {
    let mut words = Vec::new();
    let mut bytes = text.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte == b'\n' {
            continue;
        }
        assert_eq!(byte, b'"', "a word without quotes");
        let mut word = Vec::new();
        loop {
            match bytes.next().expect("an open quote") {
                b'"' => break,
                b'\\' => word.push(match bytes.next().unwrap() {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'f' => 12,
                    other => other,
                }),
                b'\n' | b'\r' => panic!("a quote ends with its line"),
                other => word.push(other),
            }
        }
        words.push(from_ansi(&word));
    }
    words
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["-version"] {
        let other = std::env::current_exe().unwrap().with_file_name("is-16");
        let version = if other.exists() { "16.0.2" } else { "17.0.8" };
        eprintln!("openjdk version \"{version}\"");
        return;
    }
    let orders = std::fs::read_to_string("orders").unwrap_or_default();
    let mut out = std::io::stdout();
    for order in orders.lines() {
        let (verb, what) = order.split_once('=').unwrap_or((order, ""));
        match verb {
            "args" => {
                let mut all = Vec::new();
                for arg in &args {
                    match arg.strip_prefix('@') {
                        Some(file) if all.is_empty() => all.extend(words(&std::fs::read(file).unwrap())),
                        _ => all.push(arg.clone()),
                    }
                }
                std::fs::write("args.txt", all.join("\n")).unwrap();
            }
            "env" => std::fs::write("env.txt", std::env::var(what).unwrap_or_default()).unwrap(),
            "say" => writeln!(out, "{what}").unwrap(),
            "fail" => eprintln!("{what}"),
            "token" => {
                let at = args.iter().position(|arg| arg == "--accessToken").unwrap();
                let token = &args[at + 1];
                writeln!(out, "token:{token}:end").unwrap();
                let (one, other) = token.split_at(token.len() / 2);
                for part in [one, other] {
                    write!(out, "{part}").unwrap();
                    out.flush().unwrap();
                    std::thread::sleep(Duration::from_millis(50));
                }
                writeln!(out, "|").unwrap();
            }
            "report" => {
                std::fs::create_dir_all("crash-reports").unwrap();
                std::fs::write(Path::new("crash-reports").join(what), "a crash").unwrap();
            }
            "wait" => {
                // Not for good, should the test be gone.
                for _ in 0..3000 {
                    if Path::new("go").exists() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            "exit" => std::process::exit(what.parse().unwrap()),
            _ => panic!("no such order"),
        }
    }
}

//! What of a game's own words is shown to the friend, who may pass it on: what it
//! printed, which was taken down without the token, and the report of a crash. Of all
//! else in the folder nothing is read: an `hs_err_pid*.log` of Java's holds the whole
//! command, and the token with it, and the logs of old versions may.

use std::{
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
};

use crate::{account::Token, start::OUTPUT};

/// So many lines of the report, from its beginning, and of what was printed, from its
/// end, are passed on: a chat takes no more.
const SENT: (usize, usize) = (60, 100);
/// What a game prints where its picture cannot be drawn, by GLFW since 1.13 and by the
/// LWJGL before it. The numbers are GLFW's for no OpenGL at all, and for one too old.
const NO_PICTURE: [&str; 2] = [
    "does not appear to support OpenGL",
    "Pixel format not accelerated",
];
const GLFW: &str = "GLFW error";
const NO_OPENGL: [&str; 4] = ["65542", "65543", "0x10006", "0x10007"];
/// What Java prints where it gets no memory, or the game needs more than it was given.
const NO_MEMORY: [&str; 3] = [
    "java.lang.OutOfMemoryError",
    "Could not reserve enough space",
    "insufficient memory for the Java Runtime",
];

/// How much of each is shown, from its end and from its beginning.
const MOST: u64 = 256 * 1024;
const HIDDEN: &str = "***";
/// What the game says when it turns to a server, in every version from 1.7 to now, and
/// what stands before the words of others.
const JOINS: &str = "Connecting to ";
const CHAT: &str = "[CHAT]";
/// So many lines after it turned to a server a game that is sent off did not get in: later
/// it was in, and left.
const LINES_OF_JOINING: usize = 400;

/// A game that ended, for what is shown of it, and what of it nobody else is to know.
#[derive(Clone, Default)]
pub struct Ran {
    /// Where it ran, wherever the next one does.
    pub folder: PathBuf,
    /// The report it wrote.
    pub report: Option<PathBuf>,
    pub token: Option<Token>,
    /// Who played.
    pub player: Option<String>,
    /// Where it was sent to, without the ports.
    pub addresses: Vec<String>,
    /// Why it failed, once that was looked for.
    pub why: Option<Why>,
}

/// Why a game failed, where it says so itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The driver of the graphics card is too old for it, or there is none.
    Graphics,
    Memory,
}

/// Looks for it at the end of what a game that failed has printed.
pub fn why(ran: &Ran) -> Option<Why> {
    let printed = some_of(&ran.folder.join("logs").join(OUTPUT), true, "")?;
    // What is in the chat is no word of the game's.
    let lines = printed.lines().filter(|line| !line.contains(CHAT));
    lines.rev().find_map(|line| {
        let has = |words: &[&str]| words.iter().any(|word| line.contains(word));
        if has(&NO_PICTURE) || (line.contains(GLFW) && has(&NO_OPENGL)) {
            Some(Why::Graphics)
        } else if has(&NO_MEMORY) {
            Some(Why::Memory)
        } else {
            None
        }
    })
}

/// What of it is passed on: the beginning of the report, which says what broke, and the
/// end of what was printed.
pub fn to_send(ran: &Ran) -> String {
    let (report, printed) = parts(ran, home().as_deref());
    let report: Vec<&str> = report.lines().take(SENT.0).collect();
    let lines: Vec<&str> = printed.lines().collect();
    let printed = &lines[lines.len().saturating_sub(SENT.1)..];
    whole(&report.join("\n"), &printed.join("\n"))
}

/// What is shown of a game. Without its token its report is not shown, as nobody can say
/// that it is not in it.
pub fn read(ran: &Ran) -> String {
    read_under(ran, home().as_deref())
}

fn home() -> Option<String> {
    std::env::var("USERPROFILE").ok()
}

/// The report and what was printed, one after the other.
fn whole(report: &str, printed: &str) -> String {
    let parts = [report.trim(), printed.trim()];
    let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join("\n\n")
}

/// The same for whose profile is `home`.
fn read_under(ran: &Ran, home: Option<&str>) -> String {
    let (report, printed) = parts(ran, home);
    whole(&report, &printed)
}

/// The report and what was printed, without what nobody else is to know.
fn parts(ran: &Ran, home: Option<&str>) -> (String, String) {
    let (folder, token) = (&ran.folder, ran.token.as_ref());
    let secret = token.map(Token::expose).unwrap_or_default();
    let report = match (&ran.report, token) {
        (Some(report), Some(_)) => some_of(report, false, secret).unwrap_or_default(),
        _ => String::new(),
    };
    let printed = some_of(&folder.join("logs").join(OUTPUT), true, secret).unwrap_or_default();
    let without_places = |text: String| {
        let text = match token {
            Some(token) => text.replace(token.expose(), HIDDEN),
            None => text,
        };
        // The folder of the user can be anywhere. Before the name in it is left out,
        // without which it is not found any more.
        let text = match home {
            Some(home) => without_folder(&text, home),
            None => text,
        };
        without_user(&text)
    };
    let (report, printed) = (without_places(report), without_places(printed));
    let lines = report.lines().chain(printed.lines());
    let joined: Vec<String> = lines.filter_map(joined).map(str::to_owned).collect();
    let words = || ran.addresses.iter().chain(&joined).chain(&ran.player);
    let without_words = |text| words().fold(text, |text: String, word| without_word(&text, word));
    (without_words(report), without_words(printed))
}

/// The server that a line of the game says it turns to: also of a game that was started
/// by a launcher before, whose address nobody knows any more.
fn joined(line: &str) -> Option<&str> {
    let (before, after) = line.split_once(JOINS)?;
    let (host, port) = after.split_once(", ")?;
    let is_one = !host.contains(' ') && port.starts_with(|c: char| c.is_ascii_digit());
    (is_one && !before.contains(CHAT)).then_some(host)
}

/// The text without a folder, whichever way its strokes are written.
fn without_folder(text: &str, folder: &str) -> String {
    let ways = [
        folder.to_string(),
        folder.replace('\\', "/"),
        folder.replace('\\', r"\\"),
    ];
    ways.iter()
        .fold(text.to_string(), |text, way| without_word(&text, way))
}

/// The text without a word, where that is not a part of a longer one.
fn without_word(text: &str, word: &str) -> String {
    if word.is_empty() {
        return text.to_string();
    }
    let is_part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    // With letters of ASCII made small both are as long as before.
    let (small, word) = (text.to_ascii_lowercase(), word.to_ascii_lowercase());
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, _) in small.match_indices(&word) {
        let after = at + word.len();
        if text[..at].ends_with(is_part) || text[after..].starts_with(is_part) {
            continue;
        }
        out.push_str(&text[done..at]);
        out.push_str(HIDDEN);
        done = after;
    }
    out.push_str(&text[done..]);
    out
}

/// So much of a file, from its end or its beginning, by whole lines. It is never cut
/// within `secret`: of half of one nothing would be found to take out.
fn some_of(path: &Path, end: bool, secret: &str) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let skipped = end && length > MOST;
    // So much more is read than is shown that a secret over the cut is there whole.
    let over = secret.len() as u64;
    let start = match end {
        true => length.saturating_sub(MOST + over),
        false => 0,
    };
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut bytes = Vec::new();
    file.take(MOST + over).read_to_end(&mut bytes).ok()?;
    // Where a secret begins that lies over `cut`.
    let secret = secret.as_bytes();
    let over_cut = |cut: usize| {
        let first = cut.saturating_sub(secret.len().saturating_sub(1));
        (first..cut).find(|at| bytes[*at..].starts_with(secret))
    };
    let kept = if end {
        let cut = (length - start).saturating_sub(MOST) as usize;
        let cut = cut.min(bytes.len());
        &bytes[over_cut(cut).unwrap_or(cut)..]
    } else {
        let cut = bytes.len().min(MOST as usize);
        let whole = over_cut(cut).map_or(cut, |at| at + secret.len());
        &bytes[..whole]
    };
    let text = String::from_utf8_lossy(kept);
    // What it begins with is the rest of a line.
    let text = match (skipped, text.split_once('\n')) {
        (true, Some((_, rest))) => rest,
        _ => &text,
    };
    Some(text.to_string())
}

/// The text with the name of the Windows user left out of every path: what follows
/// `\Users\`, whichever way its strokes lean and however often they are written.
pub fn without_user(text: &str) -> String {
    let is_stroke = |c: char| matches!(c, '\\' | '/');
    // With letters of ASCII made small it is as long as before.
    let small = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    while let Some(found) = small[done..].find("users") {
        let at = done + found;
        let after = at + "users".len();
        out.push_str(&text[done..after]);
        done = after;
        let strokes = text[after..].len() - text[after..].trim_start_matches(is_stroke).len();
        if strokes == 0 || !text[..at].ends_with(is_stroke) {
            continue;
        }
        let name = &text[after + strokes..];
        // A name can have spaces in it. It ends with the path, or with what no name has.
        let ends = |c: char| is_stroke(c) || c.is_control() || "\"<>|:*?;".contains(c);
        let length = name.find(ends).unwrap_or(name.len());
        out.push_str(&text[after..after + strokes]);
        out.push_str(HIDDEN);
        done = after + strokes + length;
    }
    out.push_str(&text[done..]);
    out
}

/// Reads on in what a game prints, for whether it got into the server.
pub struct Listen {
    file: PathBuf,
    read: u64,
    rest: Vec<u8>,
    /// The lines since the game turned to a server.
    since: Option<usize>,
}

impl Listen {
    pub fn to(folder: &Path) -> Listen {
        Listen {
            file: folder.join("logs").join(OUTPUT),
            read: 0,
            rest: Vec::new(),
            since: None,
        }
    }

    /// Whether what has come since the last time says that the game was not let in.
    /// `None` if it says nothing of that, `Some(false)` when it tries anew. All that
    /// is there is read, a piece at a time.
    pub fn shut_out(&mut self) -> Option<bool> {
        let mut file = File::open(&self.file).ok()?;
        // What has come while it is read is for the next time.
        let end = file.metadata().ok()?.len();
        // A log that became shorter is another, and is read from its beginning.
        if end < self.read {
            (self.read, self.since) = (0, None);
            self.rest.clear();
        }
        file.seek(SeekFrom::Start(self.read)).ok()?;
        let mut left = file.take(end - self.read);
        let (mut new, mut said) = (Vec::new(), None);
        loop {
            new.clear();
            let piece = left.by_ref().take(MOST).read_to_end(&mut new);
            if piece.is_err() || new.is_empty() {
                return said;
            }
            self.read += new.len() as u64;
            self.rest.extend_from_slice(&new);
            said = self.hear_whole().or(said);
        }
    }

    /// Hears the lines that have their end.
    fn hear_whole(&mut self) -> Option<bool> {
        let mut said = None;
        if let Some(end) = self.rest.iter().rposition(|byte| *byte == b'\n') {
            let rest = self.rest.split_off(end + 1);
            let whole = std::mem::replace(&mut self.rest, rest);
            for line in whole.split(|byte| *byte == b'\n') {
                said = self.hear(&String::from_utf8_lossy(line)).or(said);
            }
        }
        // No line of a game is so long.
        if self.rest.len() as u64 > MOST {
            self.rest.clear();
        }
        said
    }

    fn hear(&mut self, line: &str) -> Option<bool> {
        if line.is_empty() {
            return None;
        }
        // What is in the chat is no word of the game's: anybody can write this there.
        if line.contains(JOINS) && !line.contains(CHAT) {
            self.since = Some(0);
            return Some(false);
        }
        let since = self.since.as_mut()?;
        *since += 1;
        let refused = line.contains("Couldn't connect to server")
            || (*since < LINES_OF_JOINING && line.contains("Client disconnected with reason"));
        // What is in the chat is no word of the game's.
        (refused && !line.contains(CHAT)).then(|| {
            self.since = None;
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn token() -> Token {
        serde_json::from_str("\"SECRET-0123\"").unwrap()
    }

    #[test]
    fn the_name_of_the_user_is_left_out_of_every_path() {
        for (text, shown) in [
            (
                r"at C:\Users\Hong Gildong\AppData\x.jar",
                r"at C:\Users\***\AppData\x.jar",
            ),
            (
                "file:///C:/users/hong/x and C:/Users/hong",
                "file:///C:/users/***/x and C:/Users/***",
            ),
            (
                r#"{"dir":"C:\\Users\\홍길동\\x"}"#,
                r#"{"dir":"C:\\Users\\***\\x"}"#,
            ),
            (r"C:\USERS\HONGGI~1\x", r"C:\USERS\***\x"),
            ("3 users / 20, users.json", "3 users / 20, users.json"),
            ("C:\\Users\\hong\nnext", "C:\\Users\\***\nnext"),
        ] {
            assert_eq!(without_user(text), shown);
        }
    }

    #[test]
    fn only_what_was_looked_through_is_shown() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        fs::create_dir_all(folder.join("logs")).unwrap();
        let report = folder.join("crash.txt");
        fs::write(&report, r"boom SECRET-0123 in C:\Users\hong\mods").unwrap();
        fs::write(folder.join("logs").join(OUTPUT), "printed\n").unwrap();
        fs::write(folder.join("logs/latest.log"), "Session ID SECRET-0123").unwrap();
        fs::write(folder.join("hs_err_pid1.log"), "--accessToken SECRET-0123").unwrap();
        let mut ran = Ran {
            folder: folder.into(),
            report: Some(report),
            token: Some(token()),
            ..Ran::default()
        };
        let shown = read(&ran);
        assert_eq!(shown, "boom *** in C:\\Users\\***\\mods\n\nprinted");
        // Nobody knows any more what was the token of that game.
        ran.token = None;
        assert_eq!(read(&ran), "printed");
        ran.folder = folder.join("none");
        assert_eq!(read(&ran), "");
    }

    #[test]
    fn who_played_and_where_is_left_out_and_the_rest_stays() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let printed = "Setting user: oli\nConnecting to 10.1.2.3, 25565\n\
                       [CHAT] <oli> Connecting to nowhere, ok\n\
                       /10.1.2.3:25565 oli가 PLAY.example.com에, polite 110.1.2.3\n";
        fs::write(temp.path().join("logs").join(OUTPUT), printed).unwrap();
        let mut ran = Ran {
            folder: temp.path().into(),
            player: Some("oli".into()),
            addresses: vec!["play.example.com".into(), "10.1.2.3".into()],
            ..Ran::default()
        };
        let shown = "Setting user: ***\nConnecting to ***, 25565\n\
                     [CHAT] <***> Connecting to nowhere, ok\n\
                     /***:25565 ***가 ***에, polite 110.1.2.3";
        assert_eq!(read(&ran), shown);
        // Of a game that an earlier launcher has started only its own words tell where.
        ran.addresses.clear();
        assert_eq!(read(&ran), shown.replace("***에", "PLAY.example.com에"));
    }

    #[test]
    fn the_folder_of_the_user_is_left_out_wherever_it_is() {
        let text = r"D:\Hong\mods, d:/hong/x, D:\\Hong\\y, D:\Hongdae";
        let shown = r"***\mods, ***/x, ***\\y, D:\Hongdae";
        assert_eq!(without_folder(text, r"D:\Hong"), shown);
    }

    #[test]
    fn the_profile_is_left_out_with_the_name_in_it() {
        let home = r"C:\Users\kim";
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let printed = format!(r"at {home}\mods, at C:\Users\hong\x");
        fs::write(temp.path().join("logs").join(OUTPUT), printed).unwrap();
        let ran = Ran {
            folder: temp.path().into(),
            ..Ran::default()
        };
        let shown = read_under(&ran, Some(home));
        assert_eq!(shown, r"at ***\mods, at C:\Users\***\x");
    }

    /// All that a chat takes: what broke, and what came right before.
    #[test]
    fn only_the_beginning_of_the_report_and_the_end_of_the_output_are_passed_on() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let lines = |name: &str, many: usize| {
            let lines = (1..=many).map(|at| format!("{name} {at} SECRET-0123\n"));
            lines.collect::<String>()
        };
        let report = temp.path().join("crash.txt");
        fs::write(&report, lines("report", 300)).unwrap();
        fs::write(temp.path().join("logs").join(OUTPUT), lines("printed", 300)).unwrap();
        let mut ran = Ran {
            folder: temp.path().into(),
            report: Some(report),
            token: Some(token()),
            ..Ran::default()
        };
        let sent = to_send(&ran);
        let sent: Vec<&str> = sent.lines().collect();
        assert_eq!(sent.len(), 161);
        assert_eq!((sent[0], sent[59]), ("report 1 ***", "report 60 ***"));
        assert_eq!((sent[60], sent[61]), ("", "printed 201 ***"));
        assert_eq!(sent[160], "printed 300 ***");
        // One that wrote no report, and one of which there is nothing.
        ran.report = None;
        assert_eq!(to_send(&ran).lines().count(), 100);
        ran.folder = temp.path().join("none");
        assert_eq!(to_send(&ran), "");
    }

    #[test]
    fn why_a_game_failed_is_read_from_the_end_of_what_it_printed() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let ran = Ran {
            folder: temp.path().into(),
            ..Ran::default()
        };
        assert_eq!(why(&ran), None, "it printed nothing");
        let opengl = "GLFW error 65542: WGL: The driver does not appear to support OpenGL";
        let init = "GLFW error during init: [0x10007]WGL: Requested OpenGL 3.2, got 1.1";
        for (line, reason) in [
            (opengl, Some(Why::Graphics)),
            (init, Some(Why::Graphics)),
            (
                "org.lwjgl.LWJGLException: Pixel format not accelerated",
                Some(Why::Graphics),
            ),
            (
                "Exception in thread \"main\" java.lang.OutOfMemoryError: Java heap space",
                Some(Why::Memory),
            ),
            (
                "Could not reserve enough space for 4194304KB object heap",
                Some(Why::Memory),
            ),
            (
                "# There is insufficient memory for the Java Runtime Environment to continue.",
                Some(Why::Memory),
            ),
            ("GLFW error 65539: Invalid window attribute", None),
            ("[CHAT] <a> OutOfMemoryError", None),
            ("java.lang.NoSuchMethodError: x", None),
        ] {
            let printed = format!("Loading 9 mods\n{line}\nat x.y(z)\n");
            fs::write(temp.path().join("logs").join(OUTPUT), printed).unwrap();
            assert_eq!(why(&ran), reason, "{line}");
        }
        // What it said long before was not its end.
        let long = format!("{opengl}\n{}", "a line\n".repeat(60_000));
        fs::write(temp.path().join("logs").join(OUTPUT), long).unwrap();
        assert_eq!(why(&ran), None);
    }

    #[test]
    fn a_long_log_is_shown_from_its_end() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let long = format!("{}the end", "a line\n".repeat(60_000));
        fs::write(temp.path().join("logs").join(OUTPUT), long).unwrap();
        let shown = read(&Ran {
            folder: temp.path().into(),
            ..Ran::default()
        });
        assert!(shown.starts_with("a line\n") && shown.ends_with("the end"));
        assert!(shown.len() as u64 <= MOST);
    }

    #[test]
    fn a_token_over_the_cut_of_what_is_shown_is_left_out_whole() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let report = temp.path().join("crash.txt");
        let ran = Ran {
            folder: temp.path().into(),
            report: Some(report.clone()),
            token: Some(token()),
            ..Ran::default()
        };
        // A report is shown from its beginning: the token lies over the end of that.
        let most = MOST as usize;
        let text = format!("{}SECRET-0123 and on", "a".repeat(most - 5));
        fs::write(&report, text).unwrap();
        // What was printed is shown from its end: it lies over the beginning of that.
        let text = format!("before\nSECRET-0123{}", "b".repeat(most - 5));
        fs::write(temp.path().join("logs").join(OUTPUT), text).unwrap();
        let shown = read(&ran);
        assert!(!shown.contains("SECR") && !shown.contains("0123"));
        assert!(shown.starts_with("aaa") && shown.ends_with("bbb"));
    }

    /// Who is in for long is not taken to be joining because somebody writes so.
    #[test]
    fn a_word_in_the_chat_is_no_join() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let log = temp.path().join("logs").join(OUTPUT);
        let mut listen = Listen::to(temp.path());
        let mut text = "[Render thread/INFO]: [CHAT] <a> Connecting to 1.2.3.4, 5\n".to_string();
        fs::write(&log, &text).unwrap();
        assert_eq!(listen.shut_out(), None);
        text.push_str("[Render thread/WARN]: Client disconnected with reason: Quitting\n");
        fs::write(&log, &text).unwrap();
        assert_eq!(listen.shut_out(), None);
    }

    #[test]
    fn it_is_heard_that_the_server_was_not_entered() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let log = temp.path().join("logs").join(OUTPUT);
        let mut listen = Listen::to(temp.path());
        assert_eq!(listen.shut_out(), None, "nothing is there yet");
        let mut text =
            "Loading 9 mods\n[Render thread/INFO]: Connecting to 127.0.0.1, 5".to_string();
        fs::write(&log, &text).unwrap();
        assert_eq!(listen.shut_out(), None, "the line has no end yet");
        text.push_str("123\n");
        fs::write(&log, &text).unwrap();
        assert_eq!(listen.shut_out(), Some(false));
        text.push_str("[CHAT] <a> Client disconnected with reason: x\n");
        fs::write(&log, &text).unwrap();
        assert_eq!(listen.shut_out(), None, "someone said it");
        text.push_str("[Render thread/WARN]: Client disconnected with reason: 화이트리스트\n");
        fs::write(&log, &text).unwrap();
        assert_eq!(listen.shut_out(), Some(true));
        // One that has played for long was in.
        text.push_str("Connecting to 127.0.0.1, 5123\n");
        text.push_str(&"[CHAT] hello\n".repeat(LINES_OF_JOINING));
        text.push_str("Client disconnected with reason: Server closed\n");
        fs::write(&log, &text).unwrap();
        assert_eq!(listen.shut_out(), Some(false));
    }

    /// A game can print much at once and then nothing for long.
    #[test]
    fn all_that_is_there_is_read_and_a_log_begun_anew_from_its_start() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let log = temp.path().join("logs").join(OUTPUT);
        let mut listen = Listen::to(temp.path());
        let much = "[main/INFO]: a mod says hello\n".repeat(MOST as usize / 8);
        let turns = "Connecting to 127.0.0.1, 5123\n";
        let refused = "[Render thread/WARN]: Couldn't connect to server\n";
        fs::write(&log, format!("{turns}{much}{refused}half a li")).unwrap();
        assert_eq!(listen.shut_out(), Some(true));
        // Shorter than what was read: it is another.
        fs::write(&log, format!("{turns}{refused}")).unwrap();
        assert_eq!(listen.shut_out(), Some(true));
        assert_eq!(listen.shut_out(), None);
    }
}

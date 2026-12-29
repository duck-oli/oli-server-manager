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

/// How much of each is shown, from its end and from its beginning.
const MOST: u64 = 256 * 1024;
const HIDDEN: &str = "***";
/// So many lines after it turned to a server a game that is sent off did not get in: later
/// it was in, and left.
const LINES_OF_JOINING: usize = 400;

/// What is shown of the last game in `folder`, with the report it wrote. Without the
/// token of that game its report is not shown, as nobody can say that it is not in it.
pub fn read(folder: &Path, report: Option<&Path>, token: Option<&Token>) -> String {
    let mut text = String::new();
    if let (Some(report), Some(_)) = (report, token) {
        text.push_str(&some_of(report, false).unwrap_or_default());
        text.push('\n');
    }
    let printed = folder.join("logs").join(OUTPUT);
    text.push_str(&some_of(&printed, true).unwrap_or_default());
    let text = match token {
        Some(token) => text.replace(token.expose(), HIDDEN),
        None => text,
    };
    without_user(&text).trim().to_string()
}

/// So much of a file, from its end or its beginning, by whole lines.
fn some_of(path: &Path, end: bool) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let skipped = end && length > MOST;
    if skipped {
        file.seek(SeekFrom::Start(length - MOST)).ok()?;
    }
    let mut bytes = Vec::new();
    file.take(MOST).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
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
    /// `None` if it says nothing of that, `Some(false)` when it tries anew.
    pub fn shut_out(&mut self) -> Option<bool> {
        let mut new = Vec::new();
        if let Ok(mut file) = File::open(&self.file)
            && file.seek(SeekFrom::Start(self.read)).is_ok()
        {
            let _ = file.take(MOST).read_to_end(&mut new);
        }
        self.read += new.len() as u64;
        self.rest.extend(new);
        let mut said = None;
        while let Some(end) = self.rest.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.rest.drain(..=end).collect();
            said = self.hear(&String::from_utf8_lossy(&line)).or(said);
        }
        // No line of a game is so long.
        if self.rest.len() as u64 > MOST {
            self.rest.clear();
        }
        said
    }

    fn hear(&mut self, line: &str) -> Option<bool> {
        // As every version from 1.7 to now writes it.
        if line.contains("Connecting to ") {
            self.since = Some(0);
            return Some(false);
        }
        let since = self.since.as_mut()?;
        *since += 1;
        let refused = line.contains("Couldn't connect to server")
            || (*since < LINES_OF_JOINING && line.contains("Client disconnected with reason"));
        // What is in the chat is no word of the game's.
        (refused && !line.contains("[CHAT]")).then(|| {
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
        let shown = read(folder, Some(&report), Some(&token()));
        assert_eq!(shown, "boom *** in C:\\Users\\***\\mods\nprinted");
        // Nobody knows any more what was the token of that game.
        assert_eq!(read(folder, Some(&report), None), "printed");
        assert_eq!(read(&folder.join("none"), None, None), "");
    }

    #[test]
    fn a_long_log_is_shown_from_its_end() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("logs")).unwrap();
        let long = format!("{}the end", "a line\n".repeat(60_000));
        fs::write(temp.path().join("logs").join(OUTPUT), long).unwrap();
        let shown = read(temp.path(), None, None);
        assert!(shown.starts_with("a line\n") && shown.ends_with("the end"));
        assert!(shown.len() as u64 <= MOST);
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
}

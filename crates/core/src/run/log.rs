//! What the lines a server prints say.

/// What 26.4.1 says before all that is not the chat of someone: who joins and
/// leaves, and what comes of a command. Chat, `/say` and `/me` come without it.
const TO_ALL: &str = "System chat: ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
    /// What the user typed.
    Input,
}

/// Something a server says in its log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEvent {
    /// Players can join.
    Ready,
    Joined(String),
    Left(String),
}

/// A line as text: UTF-8, or else the code page of this Windows, which is CP949 on
/// a Korean one: that is what Java prints in there. Codes for colors are left out.
pub fn decode_line(raw: &[u8]) -> String {
    crate::output::decode(raw, false)
}

/// The level a line has by itself. One without a tag has that of the line before
/// it, which this cannot know, and counts as `Info`.
pub fn level_of(line: &str) -> Level {
    parse(line).map_or(Level::Info, |(level, _)| level)
}

/// What a line of the log says after its time, thread and level, and the prefix of
/// today's servers, or the whole of a line without them.
pub fn message_of(line: &str) -> &str {
    parse(line).map_or(line, |(_, message)| message)
}

/// What a line of the log says happened, as in
/// `[12:00:00] [Server thread/INFO]: Done (3.123s)! For help, type "help"`.
///
/// What players write comes with their name before it, and the whole line has to be
/// of the form, so that never matches.
pub fn event_of(line: &str) -> Option<LogEvent> {
    let (Level::Info, message) = parse(line)? else {
        return None;
    };
    if is_ready(message) {
        Some(LogEvent::Ready)
    } else if let Some(who) = message.strip_suffix(" joined the game") {
        // Said of someone who has changed their name.
        let name = match who.split_once(" (formerly known as ") {
            Some((name, old)) => old
                .strip_suffix(')')
                .filter(|old| is_name(old))
                .and(Some(name)),
            None => Some(who),
        };
        let name = name.filter(|name| is_name(name))?;
        Some(LogEvent::Joined(name.to_string()))
    } else {
        let name = message.strip_suffix(" left the game")?;
        is_name(name).then(|| LogEvent::Left(name.to_string()))
    }
}

/// Whether this can be the name of a player.
pub(crate) fn is_name(name: &str) -> bool {
    let odd = |c: char| c.is_whitespace() || c.is_control() || "<>[]".contains(c);
    (1..=32).contains(&name.chars().count()) && !name.contains(odd)
}

fn is_ready(message: &str) -> bool {
    // The number is written the way the PC's language does.
    message
        .strip_prefix("Done (")
        .and_then(|rest| rest.split_once("s)! For help, type \"help\""))
        .is_some_and(|(time, end)| {
            // Old versions name a second command.
            let is_whole = matches!(end, "" | " or \"?\"");
            is_whole
                && time.starts_with(char::is_numeric)
                && time.chars().all(|c| c.is_numeric() || ".,٫".contains(c))
        })
}

/// The level of a line of the log and what it says after its tags. `None` for a
/// line that has no level, such as one of a stack trace.
///
/// The tags are `[time] [thread/LEVEL]:` or `[time LEVEL]:`. Forge adds the
/// logger as a third one, Fabric as `(logger)` and without the colon. Before 1.7 a
/// line begins with `date time [LEVEL]`, CraftBukkit's without the date.
///
/// [`TO_ALL`] is taken off with the tags, once and only right after them: what
/// someone wrote has their name or a bracket before it.
pub(super) fn parse(line: &str) -> Option<(Level, &str)> {
    if let Some(rest) = after_time(line) {
        // One tag only: what follows may be what a player wrote.
        let (tag, message) = rest.strip_prefix('[')?.split_once("] ")?;
        return Some((tag_level(tag)?, message));
    }
    let mut level = None;
    let mut rest = line;
    while let Some((tag, after)) = rest
        .strip_prefix('[')
        .and_then(|inner| inner.split_once(']'))
    {
        level = level.or_else(|| tag_level(tag));
        // One space at most is between tags.
        rest = after.strip_prefix(' ').unwrap_or(after);
        if after.starts_with(':') {
            break;
        }
    }
    let level = level?;
    if let Some((_, after)) = rest
        .strip_prefix('(')
        .and_then(|inner| inner.split_once(") "))
    {
        rest = after;
    }
    let message = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    let message = match level {
        Level::Info => message.strip_prefix(TO_ALL).unwrap_or(message),
        _ => message,
    };
    Some((level, message))
}

/// What follows `2013-09-20 21:51:03 ` or `21:51:03 ` at the start of a line.
fn after_time(line: &str) -> Option<&str> {
    let is = |word: &str, form: &str| {
        word.len() == form.len()
            && word.bytes().zip(form.bytes()).all(|(is, form)| match form {
                b'0' => is.is_ascii_digit(),
                _ => is == form,
            })
    };
    let (mut word, mut rest) = line.split_once(' ')?;
    if is(word, "0000-00-00") {
        (word, rest) = rest.split_once(' ')?;
    }
    is(word, "00:00:00").then_some(rest)
}

fn tag_level(tag: &str) -> Option<Level> {
    match tag.rsplit(['/', ' ']).next()? {
        "TRACE" | "DEBUG" | "INFO" => Some(Level::Info),
        "WARN" | "WARNING" => Some(Level::Warn),
        "ERROR" | "FATAL" | "SEVERE" => Some(Level::Error),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_of_ready_is_known() {
        for line in [
            // Vanilla, from 1.7 on
            r#"[12:00:00] [Server thread/INFO]: Done (3.123s)! For help, type "help" or "?""#,
            r#"[12:00:00] [Server thread/INFO]: Done (3.123s)! For help, type "help""#,
            // Paper and Purpur
            r#"[12:00:00 INFO]: Done (13.123s)! For help, type "help""#,
            // Forge and NeoForge
            r#"[12:00:00] [Server thread/INFO] [minecraft/DedicatedServer]: Done (3.123s)! For help, type "help""#,
            r#"[26Dec2026 12:00:00.123] [Server thread/INFO] [net.minecraft.server.dedicated.DedicatedServer/]: Done (3.123s)! For help, type "help""#,
            // Fabric and Quilt
            r#"[12:00:00] [Server thread/INFO] (Minecraft) Done (3.123s)! For help, type "help""#,
            // Vanilla before 1.7, and CraftBukkit of that time
            r#"2013-09-20 21:51:03 [INFO] Done (3.123s)! For help, type "help" or "?""#,
            r#"21:51:03 [INFO] Done (3.123s)! For help, type "help" or "?""#,
            // Another language of the PC
            r#"[12:00:00] [Server thread/INFO]: Done (3,123s)! For help, type "help""#,
        ] {
            assert_eq!(event_of(line), Some(LogEvent::Ready), "{line}");
        }
    }

    #[test]
    fn what_players_write_is_not_ready() {
        for line in [
            r#"[12:00:00] [Server thread/INFO]: <a> Done (1s)! For help, type "help""#,
            r#"[12:00:00] [Server thread/INFO]: [Not Secure] <a> Done (1s)! For help, type "help""#,
            r#"[12:00:00] [Server thread/INFO]: [a] Done (1s)! For help, type "help""#,
            r#"[12:00:00] [Server thread/INFO]: * a Done (1s)! For help, type "help""#,
            r#"[12:00:00 INFO]: <a> [12:00:00 INFO]: Done (1s)! For help, type "help""#,
            r#"[12:00:00] [Server thread/INFO] (Minecraft) [Not Secure] <a> Done (1s)! For help, type "help""#,
            r#"2013-09-20 21:51:03 [INFO] <a> Done (1s)! For help, type "help""#,
            r#"2013-09-20 21:51:03 [INFO] [a] Done (1s)! For help, type "help""#,
            r#"2013-09-20 21:51:03 [WARNING] Done (1s)! For help, type "help""#,
            r#"a 21:51:03 [INFO] Done (1s)! For help, type "help""#,
            r#"Done (1s)! For help, type "help""#,
            r#"[a] Done (1s)! For help, type "help""#,
            r#"[12:00:00] [Server thread/INFO]: Done (a b)! For help (1s)! For help, type "help""#,
            "[12:00:00] [Server thread/INFO]: Done preparing level \"world\" (3.1s)",
            r#"[12:00:00] [Server thread/WARN]: Done (1s)! For help, type "help""#,
        ] {
            assert_eq!(event_of(line), None, "{line}");
        }
    }

    #[test]
    fn ready_ends_with_the_words_of_the_game() {
        for end in [
            "! For helpful diagnostics",
            "! For help",
            r#"! For help, type "help" now"#,
            r#"! For help, type "help" or "?" or more"#,
            r#"! For help, type "helpme""#,
            r#"! For help, ask "help""#,
        ] {
            let line = format!("[12:00:00] [Server thread/INFO]: Done (2s){end}");
            assert_eq!(event_of(&line), None, "{line}");
        }
    }

    #[test]
    fn levels_come_from_the_tag_only() {
        let level = |line| parse(line).map(|(level, _)| level);
        assert_eq!(level("[12:00:00] [main/FATAL]: x"), Some(Level::Error));
        assert_eq!(level("[12:00:00 WARN]: [ERROR] x"), Some(Level::Warn));
        assert_eq!(
            level("[12:00:00] [a/DEBUG] [b/ERROR]: x"),
            Some(Level::Info)
        );
        for line in [
            "",
            "\tat a.b(C.java:1)",
            "x [a/WARN]: y",
            "[a",
            "[a]",
            "[]:",
        ] {
            assert_eq!(level(line), None, "{line}");
        }
    }

    #[test]
    fn events_from_real_lines() {
        let joined = |name: &str| Some(LogEvent::Joined(name.into()));
        let left = |name: &str| Some(LogEvent::Left(name.into()));
        for (line, event) in [
            (
                r#"[12:00:01] [Server thread/INFO]: Done (5.123s)! For help, type "help""#,
                Some(LogEvent::Ready),
            ),
            (
                r#"[12:00:01 INFO]: Done (12,345s)! For help, type "help""#,
                Some(LogEvent::Ready),
            ),
            (
                "[12:00:01] [Server thread/INFO] [minecraft/MinecraftServer]: Mindeulle joined the game",
                joined("Mindeulle"),
            ),
            (
                "[12:00:01] [Server thread/INFO] (Minecraft) Mindeulle joined the game",
                joined("Mindeulle"),
            ),
            (
                "[12:00:01 INFO]: Mindeulle left the game",
                left("Mindeulle"),
            ),
            (
                "[12:00:01 INFO]: Neu (formerly known as Alt) joined the game",
                joined("Neu"),
            ),
        ] {
            assert_eq!(event_of(line), event, "{line}");
        }
    }

    #[test]
    fn chat_cannot_fake_events() {
        for line in [
            "[12:00:01 INFO]: <a> b joined the game",
            r#"[12:00:01 INFO]: <a> Done (1s)! For help, type "help""#,
            "[12:00:01] [Server thread/INFO]: [Not Secure] <a> b left the game",
            "[12:00:01] [Server thread/INFO]: * a b joined the game",
            "[12:00:01] [Server thread/INFO]: [a] joined the game",
            "[12:00:01] [Server thread/INFO]: a b joined the game",
            "[12:00:01] [Server thread/INFO]: a (b) joined the game",
            "[12:00:01] [Server thread/INFO]: a (formerly known as b c) joined the game",
            "[12:00:01] [Server thread/INFO]: a (formerly known as b) left the game",
            "[12:00:01] [Server thread/INFO]: a joined the game now",
            "[12:00:01] [Server thread/INFO]:  joined the game",
            "[12:00:01] [Server thread/WARN]: a joined the game",
            "a joined the game",
        ] {
            assert_eq!(event_of(line), None, "{line}");
        }
    }

    /// The tags of today's servers, before which 26.4.1 says `System chat: `.
    const TAGS: [&str; 4] = [
        "[12:00:01] [Server thread/INFO]: ",
        "[12:00:01 INFO]: ",
        "[12:00:01] [Server thread/INFO] [minecraft/MinecraftServer]: ",
        "[12:00:01] [Server thread/INFO] (Minecraft) ",
    ];

    #[test]
    fn what_the_server_says_to_all_reads_the_same_in_both_forms() {
        for tags in TAGS {
            for form in ["", "System chat: "] {
                let line = |message: &str| format!("{tags}{form}{message}");
                let saved = line("Saved the game");
                assert_eq!(message_of(&saved), "Saved the game", "{saved}");
                let joined = line("Mindeulle joined the game");
                let name = "Mindeulle".to_string();
                assert_eq!(event_of(&joined), Some(LogEvent::Joined(name)), "{joined}");
                let renamed = line("Neu (formerly known as Alt) joined the game");
                let name = "Neu".to_string();
                assert_eq!(
                    event_of(&renamed),
                    Some(LogEvent::Joined(name)),
                    "{renamed}"
                );
                let left = line("Mindeulle left the game");
                let name = "Mindeulle".to_string();
                assert_eq!(event_of(&left), Some(LogEvent::Left(name)), "{left}");
            }
        }
    }

    #[test]
    fn what_players_write_gains_nothing_by_the_prefix() {
        for what in ["Saved the game", "Stopping the server", "b joined the game"] {
            for form in ["", "System chat: "] {
                for said in [
                    format!("<a> {what}"),
                    format!("<a> System chat: {what}"),
                    format!("[Not Secure] <a> {what}"),
                    // By /say, /me, an answer to an admin, and to a team.
                    format!("[a] {what}"),
                    format!("* a {what}"),
                    format!("[a: {what}]"),
                    format!("-> [t] <a> {what}"),
                    // By a name, a sign or a plugin.
                    format!("a was slain by {what}"),
                    format!("a: {what}"),
                    format!("a System chat: {what}"),
                    // Only one is taken off, as it is written.
                    format!("System chat: System chat: {what}"),
                    format!("system chat: {what}"),
                    format!("System chat:{what}"),
                    format!("System chat:  {what}"),
                ] {
                    let line = format!("{}{form}{said}", TAGS[0]);
                    assert_ne!(message_of(&line), what, "{line}");
                    assert_eq!(event_of(&line), None, "{line}");
                }
            }
            for line in [
                // Without the tags, and as no server says it.
                format!("System chat: {what}"),
                format!("[a] System chat: {what}"),
                format!("[12:00:01] [Server thread/WARN]: System chat: {what}"),
                format!("2013-09-20 21:51:03 [INFO] System chat: {what}"),
            ] {
                assert_ne!(message_of(&line), what, "{line}");
                assert_eq!(event_of(&line), None, "{line}");
            }
        }
    }

    #[test]
    fn a_name_has_32_characters_at_most() {
        let line = |length| format!("[1 INFO]: {} joined the game", "가".repeat(length));
        assert!(event_of(&line(32)).is_some());
        assert_eq!(event_of(&line(33)), None);
    }

    #[test]
    fn decode_falls_back_to_cp949() {
        assert_eq!(decode_line("안녕".as_bytes()), "안녕");
        assert_eq!(decode_line(b"\x1b[33mhi\x1b[m"), "hi");
        // What comes in no UTF-8 is in the code page of the PC.
        // SAFETY: takes nothing.
        if unsafe { windows_sys::Win32::Globalization::GetACP() } == 949 {
            assert_eq!(decode_line(&[0xBE, 0xC8, 0xB3, 0xE7]), "안녕");
        }
    }

    #[test]
    fn the_message_is_what_follows_the_tags() {
        for (line, message) in [
            ("[12:00:00 INFO]: [Essentials] x", "[Essentials] x"),
            (
                "[12:00:00] [Server thread/INFO]: <a> [12:00:00 WARN]: b",
                "<a> [12:00:00 WARN]: b",
            ),
            ("[12:00:00] [Server thread/WARN] [minecraft/Server]: x", "x"),
            // A line without a level is shown as it is.
            ("\tat a.b(C.java:1)", "\tat a.b(C.java:1)"),
            ("[Essentials] x", "[Essentials] x"),
        ] {
            assert_eq!(message_of(line), message, "{line}");
        }
    }

    #[test]
    fn a_line_without_a_level_is_info() {
        assert_eq!(level_of("\tat a.b(C.java:1)"), Level::Info);
        assert_eq!(level_of("[12:00:00 WARN]: x"), Level::Warn);
    }
}

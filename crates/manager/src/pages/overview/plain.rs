//! Text that came from a server or its players, shown as words and nothing else.

/// The most of one line that is shown, so that none can slow the page. All of it
/// is in the logs folder.
const MAX_SHOWN: usize = 4000;
/// Says that a line goes on.
const CUT: &str = "… (나머지는 기록 파일에 있습니다)";

/// `text` without what colors, reorders or hides it, on one line and not longer
/// than `MAX_SHOWN`.
pub(crate) fn plain(text: &str) -> String {
    let mut shown = String::with_capacity(text.len().min(MAX_SHOWN * 4));
    let mut chars = text.chars().peekable();
    let mut count = 0;
    while let Some(c) = chars.next() {
        let (c, times) = match c {
            // How the game writes colors and styles.
            '§' if chars.peek().is_some_and(|next| is_style(*next)) => {
                chars.next();
                continue;
            }
            '\t' => (' ', 4),
            // Line and paragraph separators.
            '\u{2028}' | '\u{2029}' => (' ', 1),
            c if c.is_control() || is_hidden(c) => continue,
            c => (c, 1),
        };
        if count >= MAX_SHOWN {
            shown.push_str(CUT);
            break;
        }
        shown.extend(std::iter::repeat_n(c, times));
        count += times;
    }
    shown
}

fn is_style(c: char) -> bool {
    matches!(c.to_ascii_lowercase(), '0'..='9' | 'a'..='f' | 'k'..='o' | 'r' | 'x')
}

/// Characters that are not seen and change how others are. The joiners, which
/// make one picture out of several, are not among them.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{180e}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_stay_and_what_is_no_word_goes() {
        for (raw, shown) in [
            (
                "<솔방울> 광산 입구에 횃불 좀 놔줘 🔥",
                "<솔방울> 광산 입구에 횃불 좀 놔줘 🔥",
            ),
            ("a\u{1b}[31mb\u{7}c\0d", "a[31mbcd"),
            ("\tat a.b(C.java:1)", "    at a.b(C.java:1)"),
            // What turns the text around or hides in it.
            ("a\u{202e}b\u{2066}c\u{200b}d\u{feff}e\u{200f}f", "abcdef"),
            // It does not break a line.
            ("a\u{2028}b\nc", "a bc"),
            // The colors of the game.
            ("§a녹색 §L굵게 §r끝 §", "녹색 굵게 끝 §"),
            ("100§ 그대로", "100§ 그대로"),
            // Joiners make one picture out of several.
            ("👨\u{200d}👩", "👨\u{200d}👩"),
        ] {
            assert_eq!(plain(raw), shown, "{raw:?}");
        }
    }

    #[test]
    fn a_line_has_an_end() {
        let shown = plain(&"가".repeat(MAX_SHOWN));
        assert_eq!(shown.chars().count(), MAX_SHOWN);
        let shown = plain(&"가".repeat(100_000));
        assert!(shown.ends_with(CUT), "{}", &shown[shown.len() - 60..]);
        assert_eq!(shown.chars().count(), MAX_SHOWN + CUT.chars().count());
    }
}

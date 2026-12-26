//! Reading a file of arguments, such as `user_jvm_args.txt`, into the words that
//! the `java` command takes from it. The rules are those of its launcher,
//! `src/java.base/share/native/libjli/args.c` of JDK 21.

/// Where the launcher is in the text, by the names it has for it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    FindNext,
    InComment,
    InToken,
    InQuote,
    /// After a backslash in quotes.
    InEscape,
    /// At the start of a line that a quoted one goes on in.
    SkipLeadWs,
}

/// The words that `java` takes from an argument file with this text, its
/// oddities included: a `#` outside of quotes begins a comment also in the middle
/// of a word, which is then dropped, save for what of it was quoted.
/// Comments after a word at the launcher's 4096-byte read boundaries can differ.
pub(crate) fn arg_file_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut state = State::FindNext;
    // What of the word was put aside, at a quote or a backslash.
    let mut parts: Option<String> = None;
    // Where what is not put aside yet begins.
    let mut anchor = 0;
    let mut quote = '"';
    for (at, c) in text.char_indices() {
        let after = at + c.len_utf8();
        match state {
            State::FindNext | State::SkipLeadWs => {
                if matches!(c, ' ' | '\n' | '\r' | '\t' | '\x0c') {
                    continue;
                }
                state = if state == State::FindNext {
                    State::InToken
                } else {
                    State::InQuote
                };
                anchor = at;
            }
            State::InEscape => {
                if matches!(c, '\n' | '\r') {
                    state = State::SkipLeadWs;
                } else {
                    parts.get_or_insert_default().push(match c {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'f' => '\x0c',
                        other => other,
                    });
                    state = State::InQuote;
                }
                anchor = after;
                continue;
            }
            State::InComment => {
                if matches!(c, '\n' | '\r') {
                    state = State::FindNext;
                }
                continue;
            }
            State::InToken | State::InQuote => {}
        }
        let quoted = state == State::InQuote;
        match c {
            ' ' | '\t' | '\x0c' if quoted => {}
            // A line ends a word also in quotes.
            ' ' | '\t' | '\x0c' | '\n' | '\r' => {
                let mut word = parts.take().unwrap_or_default();
                word.push_str(&text[anchor..at]);
                words.push(word);
                state = State::FindNext;
            }
            '#' if !quoted => state = State::InComment,
            '\\' if quoted => {
                parts.get_or_insert_default().push_str(&text[anchor..at]);
                state = State::InEscape;
            }
            '\'' | '"' if !quoted || c == quote => {
                if anchor != at {
                    parts.get_or_insert_default().push_str(&text[anchor..at]);
                }
                anchor = after;
                if quoted {
                    state = State::InToken;
                } else {
                    quote = c;
                    state = State::InQuote;
                }
            }
            _ => {}
        }
    }
    if matches!(state, State::InToken | State::InQuote) {
        if anchor < text.len() {
            parts.get_or_insert_default().push_str(&text[anchor..]);
        }
        words.extend(parts);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_read_as_java_reads_them() {
        let cases: &[(&str, &[&str])] = &[
            // What parts words.
            (" a\tb\x0cc\r\nd\n\n e ", &["a", "b", "c", "d", "e"]),
            ("a\x0bb\u{a0}c", &["a\x0bb\u{a0}c"]),
            // Quotes of both kinds, also in the middle of a word.
            ("\"one two\" 'three four'", &["one two", "three four"]),
            ("-Dname=\"a b\"c", &["-Dname=a bc"]),
            ("'-Dk.q'='say \"hi\"'", &["-Dk.q=say \"hi\""]),
            ("\"it's\" x", &["it's", "x"]),
            // A backslash counts only in quotes.
            (r"C:\new\t a\ b", &[r"C:\new\t", "a\\", "b"]),
            (
                r#""a\nb\rc\td\fe" "f\qg\\h\"i""#,
                &["a\nb\rc\td\x0ce", "fqg\\h\"i"],
            ),
            // A line that goes on in the next, in quotes.
            ("\"one\\\n    two\" x", &["onetwo", "x"]),
            ("\"one \\\r\n\t two\"", &["one two"]),
            ("\"one\\\n\\ttwo\"", &["one\ttwo"]),
            // An open quote ends with its line, and with the file.
            ("\"open here\nnext\" word", &["open here", "next word"]),
            ("x 'open to the end", &["x", "open to the end"]),
            // Comments, but not in quotes.
            ("a #b c\nd # e\r\n#f\ng #h", &["a", "d", "g"]),
            ("\"a # b\" '#c' d", &["a # b", "#c", "d"]),
            // Java drops a word that a `#` is in, and keeps what of it was quoted
            // for the next one.
            ("ab#c\nd", &["d"]),
            ("\"ab\"#c\nd", &["abd"]),
            // Nothing in quotes is a word, but not as the last of the file.
            ("'' a \"\" b", &["", "a", "", "b"]),
            ("a ''", &["a"]),
            // A file that ends right after a backslash in quotes loses the word.
            ("a \"b\\", &["a"]),
            ("", &[]),
            ("   \n#only", &[]),
        ];
        let wrong: Vec<_> = cases
            .iter()
            .map(|(text, words)| (text, words, arg_file_words(text)))
            .filter(|(_, words, found)| found != *words)
            .collect();
        assert!(wrong.is_empty(), "text, expected, found: {wrong:#?}");
    }
}

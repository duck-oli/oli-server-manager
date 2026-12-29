//! Where a line of text may be broken.

use gpui_kit::SharedString;

/// Keeps a line from being broken inside a Korean word.
const JOINER: char = '\u{2060}';

/// `text` as it is to be drawn, so that it is wrapped only where words end.
/// Korean is otherwise broken between any two of its syllables. A word longer
/// than its line is still broken, and so is a path between its parts.
///
/// Only for what is drawn: what is read, copied or compared keeps `text`.
pub fn whole_words(text: impl Into<SharedString>) -> SharedString {
    let text: SharedString = text.into();
    if !text.chars().any(korean) {
        return text;
    }
    let mut kept = String::with_capacity(text.len() * 2);
    let mut before: Option<char> = None;
    for letter in text.chars() {
        let joined = before.is_some_and(|before| {
            (korean(before) || korean(letter)) && binds(before) && binds(letter)
        });
        if joined {
            kept.push(JOINER);
        }
        kept.push(letter);
        before = Some(letter);
    }
    kept.into()
}

/// A syllable, or a letter of one.
fn korean(letter: char) -> bool {
    matches!(letter, '가'..='힣' | 'ㄱ'..='ㆎ' | '\u{1100}'..='\u{11FF}')
}

/// Not what a line may be broken at.
fn binds(letter: char) -> bool {
    !letter.is_whitespace() && !matches!(letter, '/' | '\\')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(text: &str) -> String {
        whole_words(text.to_string()).replace('\u{2060}', "~")
    }

    #[test]
    fn the_letters_of_a_korean_word_hold_together() {
        assert_eq!(joined("끄세요 지금"), "끄~세~요 지~금");
        assert_eq!(joined("Java를 다시."), "Java~를 다~시~.");
        assert_eq!(joined("접속해(WAN)가"), "접~속~해~(WAN)~가");
    }

    #[test]
    fn other_text_is_left_as_it_is() {
        assert_eq!(joined("open the door"), "open the door");
    }

    #[test]
    fn a_path_may_still_break_between_its_parts() {
        assert_eq!(joined(r"D:\서버\새"), r"D:\서~버\새");
        assert_eq!(joined("https://예시/길"), "https://예~시/길");
    }
}

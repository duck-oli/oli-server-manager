//! The page a link leads to, `docs/pages/join/index.html`, takes for a link what
//! this crate takes: both are held to the same examples, each being what stands
//! after the `#`. The page's side is tried by `tools/join_page.test.mjs`.

use mcsm_link::Invite;
use serde_json::Value;

fn examples() -> Value {
    serde_json::from_str(include_str!("fixtures/links.json")).unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn list<'a>(examples: &'a Value, name: &str) -> impl Iterator<Item = &'a str> {
    examples[name].as_array().unwrap().iter().map(text)
}

#[test]
fn what_the_page_takes_is_a_link_here_too() {
    let examples = examples();
    let (page, scheme) = (text(&examples["page"]), text(&examples["scheme"]));
    for letters in list(&examples, "good") {
        // What the page gives to be copied is the link as the manager writes it.
        let written = format!("{page}{}", letters.trim().to_ascii_lowercase());
        for start in [page, scheme] {
            let link = format!("{start}{letters}");
            let read = Invite::read(&link).map(|invite| invite.link());
            assert_eq!(read.as_ref(), Some(&written), "{link:?}");
        }
    }
}

#[test]
fn what_the_page_refuses_is_no_link_here_either() {
    let examples = examples();
    for letters in list(&examples, "bad") {
        for start in [text(&examples["page"]), text(&examples["scheme"])] {
            let link = format!("{start}{letters}");
            assert_eq!(Invite::read(&link), None, "{link:?}");
        }
    }
}

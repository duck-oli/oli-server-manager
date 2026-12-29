//! What a settings file of a pack may not say: by it whoever made the pack
//! would say who has rights on the server, who can join it as whom, what the
//! server has Windows run, or where the world lies. Only a file that does so
//! is left out. What cannot be read cannot be told to be harmless.
//!
//! It is read in every way a server may read it: with what is merged in, with
//! keys that spell the way with dots, and with every one of two keys alike.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use saphyr_parser::{Event, Parser, ScalarStyle};

use crate::java::windows_name;

/// How deep maps and lists may be in one another, and how much of a file is
/// looked at on the way to one value: what is merged in can be merged again
/// and again.
const MAX_DEPTH: usize = 64;
const MAX_LOOKS: usize = 100_000;

/// What a value must not say.
#[derive(Clone, Copy)]
enum Not {
    /// Anything but that it is off.
    On,
    /// Anything but the usual, which is this.
    Other(&'static str),
}

/// The files in which a server can be told such, each with the way to the
/// value.
const WATCHED: [(&str, &[&str], Not); 7] = [
    // The file that is refused by its name, and no other in its place.
    (
        "bukkit.yml",
        &["settings", "permissions-file"],
        Not::Other("permissions.yml"),
    ),
    (
        "bukkit.yml",
        &["settings", "world-container"],
        Not::Other("."),
    ),
    ("spigot.yml", &["settings", "bungeecord"], Not::On),
    // The server hands this line to `cmd` when it restarts itself.
    (
        "spigot.yml",
        &["settings", "restart-script"],
        Not::Other("./start.sh"),
    ),
    (
        "config/paper-global.yml",
        &["proxies", "velocity", "enabled"],
        Not::On,
    ),
    (
        "config/paper-global.yml",
        &["proxies", "bungee-cord", "enabled"],
        Not::On,
    ),
    // What Paper read before the one above, and still takes over from it.
    (
        "paper.yml",
        &["settings", "velocity-support", "enabled"],
        Not::On,
    ),
];

/// Whether the file at `at` is one in which the server can be told such.
pub(super) fn is_watched(at: &str) -> bool {
    watched(at).next().is_some()
}

fn watched(at: &str) -> impl Iterator<Item = (&'static [&'static str], Not)> {
    let name = windows_name(Path::new(at));
    WATCHED
        .into_iter()
        .filter(move |(file, _, _)| windows_name(Path::new(file)) == name)
        .map(|(_, way, not)| (way, not))
}

/// Whether the file at `at`, which holds `bytes`, is one a server does not
/// get: it tells the server such, or cannot be read.
pub(super) fn opens_the_server(at: &str, bytes: &[u8]) -> bool {
    let Some(documents) = documents(&String::from_utf8_lossy(bytes)) else {
        return true;
    };
    watched(at).any(|(way, not)| {
        documents.iter().any(|document| {
            let (mut found, mut looks) = (Vec::new(), MAX_LOOKS);
            let looked = find(document, way, &mut looks, &mut found);
            looked.is_none() || found.iter().any(|value| says(value, not))
        })
    })
}

enum Node {
    /// A value as it is written, and whether without quotes.
    Scalar(String, bool),
    List(Vec<Rc<Node>>),
    Map(Vec<(Rc<Node>, Rc<Node>)>),
}

/// Whether `value` says what it must not.
fn says(value: &Node, not: Not) -> bool {
    let Node::Scalar(text, plain) = value else {
        // A switch is not on by a map or a list; the usual text it is not.
        return matches!(not, Not::Other(_));
    };
    let text = text.to_ascii_lowercase();
    let is_null = *plain && matches!(&*text, "" | "~" | "null");
    match not {
        Not::On => !is_null && !matches!(&*text, "false" | "no" | "off" | "0" | "n" | "f" | ""),
        Not::Other(usual) => !is_null && text != usual,
    }
}

/// All that `node` says at the end of `way`. `None` once more was looked at
/// than any file of settings needs.
fn find<'a>(
    node: &'a Node,
    way: &[&str],
    looks: &mut usize,
    found: &mut Vec<&'a Node>,
) -> Option<()> {
    *looks = looks.checked_sub(1)?;
    if way.is_empty() {
        found.push(node);
        return Some(());
    }
    let Node::Map(entries) = node else {
        return Some(());
    };
    for (key, value) in entries {
        *looks = looks.checked_sub(1)?;
        let Node::Scalar(key, _) = &**key else {
            continue;
        };
        if key == "<<" {
            match &**value {
                Node::List(merged) => {
                    for one in merged {
                        find(one, way, looks, found)?;
                    }
                }
                one => find(one, way, looks, found)?,
            }
            continue;
        }
        let names = key.split('.').count();
        if names <= way.len() && key.split('.').eq(way[..names].iter().copied()) {
            find(value, &way[names..], looks, found)?;
        }
    }
    Some(())
}

/// What each document of the YAML `text` holds. An alias is the very thing it
/// names, not a copy. `None` for what is no YAML.
fn documents(text: &str) -> Option<Vec<Rc<Node>>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut events = Parser::new_from_str(text).map(|read| read.ok().map(|(event, _)| event));
    let mut anchors = HashMap::new();
    let mut documents = Vec::new();
    loop {
        match events.next()?? {
            Event::StreamEnd => return Some(documents),
            Event::Nothing | Event::StreamStart | Event::DocumentStart(_) | Event::DocumentEnd => {}
            event => documents.push(node(event, &mut events, &mut anchors, 0)?.0),
        }
    }
}

/// The value that `first` begins, and how many levels there are under it. What
/// an alias names counts where the alias stands: nothing that is given is
/// deeper than [`MAX_DEPTH`], so that going through it, and letting it go, stay
/// within the stack.
fn node<'a>(
    first: Event<'a>,
    events: &mut impl Iterator<Item = Option<Event<'a>>>,
    anchors: &mut HashMap<usize, (Rc<Node>, usize)>,
    depth: usize,
) -> Option<(Rc<Node>, usize)> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut under = 0;
    let mut inner = |(node, below): (Rc<Node>, usize)| {
        under = under.max(below + 1);
        node
    };
    let (anchor, node) = match first {
        Event::Alias(anchor) => {
            let named = anchors
                .get(&anchor)
                .filter(|(_, below)| depth + below <= MAX_DEPTH);
            return named.cloned();
        }
        Event::Scalar(value, style, anchor, _) => {
            let plain = style == ScalarStyle::Plain;
            (anchor, Node::Scalar(value.into_owned(), plain))
        }
        Event::SequenceStart(anchor, _) => {
            let mut items = Vec::new();
            loop {
                match events.next()?? {
                    Event::SequenceEnd => break (anchor, Node::List(items)),
                    event => items.push(inner(node(event, events, anchors, depth + 1)?)),
                }
            }
        }
        Event::MappingStart(anchor, _) => {
            let mut entries = Vec::new();
            loop {
                let key = match events.next()?? {
                    Event::MappingEnd => break (anchor, Node::Map(entries)),
                    event => inner(node(event, events, anchors, depth + 1)?),
                };
                let value = events.next()??;
                entries.push((key, inner(node(value, events, anchors, depth + 1)?)));
            }
        }
        _ => return None,
    };
    let node = Rc::new(node);
    if anchor > 0 {
        anchors.insert(anchor, (node.clone(), under));
    }
    Some((node, under))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An alias is as deep as what it names: lines that each merge the one
    /// before are as deep as they are many, and going through them or letting
    /// them go takes a frame of the stack for each.
    #[test]
    fn what_is_deep_by_its_aliases_is_not_read_to_the_end_of_the_stack() {
        let mut text = String::from("k: &a {}\n");
        for line in 0..50_000 {
            let (to, of) = if line % 2 == 0 {
                ('b', 'a')
            } else {
                ('a', 'b')
            };
            text.push_str(&format!("k: &{to} {{<<: *{of}}}\n"));
        }
        text.push_str("<<: *a\n");
        // As small as the stack of a thread of tokio.
        let small = std::thread::Builder::new().stack_size(2 << 20);
        let read = small.spawn(move || opens_the_server("bukkit.yml", text.as_bytes()));
        assert!(read.unwrap().join().unwrap(), "it cannot be read");
    }

    #[test]
    fn an_alias_is_read_as_far_down_as_what_is_written() {
        let nested = |deep: usize| format!("a: &a {}{}\n", "[".repeat(deep), "]".repeat(deep));
        // The map of the document, the list in it, and what the alias names.
        let text = |deep| nested(deep) + "b: [*a]\n";
        assert!(!opens_the_server(
            "bukkit.yml",
            text(MAX_DEPTH - 1).as_bytes()
        ));
        assert!(opens_the_server("bukkit.yml", text(MAX_DEPTH).as_bytes()));
    }
}

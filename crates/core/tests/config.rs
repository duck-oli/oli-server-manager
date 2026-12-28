//! Reading and editing every settings file of a server.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use mcsm_core::Error;
use mcsm_core::config::{
    ConfigFile, Document, Entry, Format, Value, discover, has_links, load, read, save,
    save_changes, save_raw,
};
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use tempfile::TempDir;

#[path = "config/init.rs"]
mod init;

const PAPER: &str = "# Header\n\n_version: 32\n\nchunk-loading-basic:\n  # The maximum rate. Set to\n  # -1 to disable.\n  player-max-chunk-load-rate: 100.0\ncollisions:\n  enable-player-collisions: true  # keep\nlist:\n  - a\n  - 'b c'\n";

const FML: &str = "#Early window height\n[loader]\n\t#Version check\n\tversionCheck = true # keep\n\t#Threads\n\tmaxThreads = -1\n\tratio = 0.50\n\tfolder = 'mods'\n\tname = \"a b\"\n\tids = [\"a\", \"b\"]\n";

fn p<const N: usize>(keys: [&str; N]) -> Vec<String> {
    keys.map(String::from).to_vec()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn float(written: &str) -> Value {
    Value::Float(written.into())
}

fn list<const N: usize>(items: [&str; N]) -> Value {
    Value::List(items.map(String::from).to_vec())
}

fn yaml(source: &str) -> Document {
    Document::parse(Format::Yaml, source).unwrap()
}

fn toml(source: &str) -> Document {
    Document::parse(Format::Toml, source).unwrap()
}

/// The first entry whose last key is `name`.
fn find(d: &Document, name: &str) -> Entry {
    d.entries()
        .into_iter()
        .find(|entry| entry.path.last().is_some_and(|key| key == name))
        .unwrap_or_else(|| panic!("no entry {name}"))
}

/// Every entry but the one at `path`.
fn others(d: &Document, path: &[String]) -> Vec<Entry> {
    d.entries()
        .into_iter()
        .filter(|entry| entry.path != path)
        .collect()
}

fn file(path: &str, format: Format) -> ConfigFile {
    ConfigFile {
        path: path.into(),
        label: path.rsplit('/').next().unwrap().into(),
        format,
    }
}

fn put(dir: &Path, path: &str, contents: impl AsRef<[u8]>) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// The names in a folder, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn server(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, contents) in files {
        put(dir.path(), path, contents);
    }
    dir
}

#[test]
fn yaml_changes_only_the_value() {
    let mut d = yaml(PAPER);
    d.set(
        &p(["collisions", "enable-player-collisions"]),
        Value::Bool(false),
    )
    .unwrap();
    assert_eq!(
        d.text(),
        PAPER.replace("collisions: true  # keep", "collisions: false  # keep")
    );
}

#[test]
fn yaml_help_comes_from_comments() {
    let d = yaml(PAPER);
    let e = find(&d, "player-max-chunk-load-rate");
    assert_eq!(
        e.help.as_deref(),
        Some("The maximum rate. Set to -1 to disable.")
    );
    assert_eq!(e.value, float("100.0"));
    // A blank line ends a comment, so the header belongs to no entry.
    assert_eq!(find(&d, "_version").help, None);
    assert_eq!(
        d.entries()
            .into_iter()
            .map(|entry| (entry.path.join("/"), entry.value))
            .collect::<Vec<_>>(),
        [
            ("_version".to_string(), Value::Int(32)),
            (
                "chunk-loading-basic/player-max-chunk-load-rate".to_string(),
                float("100.0")
            ),
            (
                "collisions/enable-player-collisions".to_string(),
                Value::Bool(true)
            ),
            ("list".to_string(), list(["a", "b c"])),
        ]
    );
}

#[test]
fn yaml_text_is_quoted_when_needed() {
    let texts = [
        "yes",
        "1",
        "a: b",
        "# no",
        "",
        "안녕",
        "it's",
        "null",
        "no",
        "on",
        "off",
        "y",
        "n",
        "Y",
        "N",
        "Yes",
        "NULL",
        "~",
        "true",
        "False",
        "0",
        "-1",
        "+5",
        "0o17",
        "017",
        "0x1F",
        "0b10",
        "1_000",
        "1:30",
        "190:20:30.15",
        ".inf",
        "-.Inf",
        ".NaN",
        "1e5",
        "1.5",
        ".5",
        "5.",
        "2026-12-26",
        "2026-12-26T01:02:03Z",
        "2026-1-2 3:04:05",
        "<<",
        "=",
        "- a",
        "-",
        "? a",
        ": a",
        "a:",
        "a #b",
        "[a]",
        "{a}",
        "a, b",
        "&a",
        "*a",
        "!a",
        "|",
        ">",
        "%a",
        "@a",
        "`a",
        "'a",
        "\"a",
        " a",
        "a ",
        "\ta",
        "a\tb",
        "a\nb",
        "a\r\nb",
        "\\",
        "a\\b \"c\"",
        "---",
        "... x",
        "\u{1}\u{7f}\u{85}\u{2028}\u{feff}",
        "😀 §a",
        "\u{3000}a",
    ];
    for old in ["plain", "'single'", "\"double\""] {
        for flow in [false, true] {
            let source = if flow {
                format!("m: {{k: {old}, next: 1}}  # c\nz: 2\n")
            } else {
                format!("m:\n  k: {old}  # c\n  next: 1\nz: 2\n")
            };
            for new in texts {
                let mut d = yaml(&source);
                let path = p(["m", "k"]);
                d.set(&path, text(new))
                    .unwrap_or_else(|error| panic!("{new:?} over {old}: {error}"));
                let again = yaml(d.text());
                assert_eq!(find(&again, "k").value, text(new), "{new:?} over {old}");
                assert_eq!(others(&again, &path), others(&yaml(&source), &path));
                assert!(d.text().contains("# c\n"), "{}", d.text());
            }
        }
    }
    for s in [
        "yes", "1", "a: b", "# no", "", "안녕", "it's", "null", "~", "1:30", "0o17",
    ] {
        let mut d = yaml("k: old\n");
        d.set(&p(["k"]), text(s)).unwrap();
        // Text that YAML 1.1 would read as something else is never bare.
        if !matches!(s, "안녕" | "it's") {
            let written = &d.text()["k: ".len()..];
            assert!(written.starts_with(['\'', '"']), "{s:?}: {written:?}");
        }
    }
}

#[test]
fn yaml_quoting_style_is_kept() {
    let source = "a: plain\nb: 'single'\nc: \"double\"\n";
    let mut d = yaml(source);
    for key in ["a", "b", "c"] {
        d.set(&p([key]), text("new text")).unwrap();
    }
    assert_eq!(d.text(), "a: new text\nb: 'new text'\nc: \"new text\"\n");
    d.set(&p(["a"]), text("yes")).unwrap();
    d.set(&p(["b"]), text("it's")).unwrap();
    d.set(&p(["c"]), text("say \"x\"")).unwrap();
    assert_eq!(d.text(), "a: 'yes'\nb: 'it''s'\nc: \"say \\\"x\\\"\"\n");

    let mut d = yaml("a: yes\nb: Off\nc: TRUE\n");
    d.set(&p(["a"]), Value::Bool(false)).unwrap();
    d.set(&p(["b"]), Value::Bool(true)).unwrap();
    d.set(&p(["c"]), Value::Bool(false)).unwrap();
    assert_eq!(d.text(), "a: no\nb: On\nc: FALSE\n");
}

#[test]
fn parse_error_has_a_line() {
    let error = Document::parse(Format::Yaml, "a: 1\nb: [1\nc: 2\n").unwrap_err();
    assert!(error.line >= 2, "{error}");
    let error = Document::parse(Format::Toml, "a = 1\nb = [1\n").unwrap_err();
    assert!(error.line >= 2, "{error}");
}

#[test]
fn toml_keeps_comments_and_order() {
    let mut d = toml(FML);
    d.set(&p(["loader", "versionCheck"]), Value::Bool(false))
        .unwrap();
    assert_eq!(
        d.text(),
        FML.replace("versionCheck = true", "versionCheck = false")
    );
    assert_eq!(
        d.entries()
            .into_iter()
            .map(|entry| (entry.path.join("/"), entry.value))
            .collect::<Vec<_>>(),
        [
            ("loader/versionCheck".to_string(), Value::Bool(false)),
            ("loader/maxThreads".to_string(), Value::Int(-1)),
            ("loader/ratio".to_string(), float("0.50")),
            ("loader/folder".to_string(), text("mods")),
            ("loader/name".to_string(), text("a b")),
            ("loader/ids".to_string(), list(["a", "b"])),
        ]
    );
    assert_eq!(find(&d, "maxThreads").help.as_deref(), Some("Threads"));
    assert_eq!(find(&d, "folder").help, None);

    d.set(&p(["loader", "maxThreads"]), Value::Int(4)).unwrap();
    d.set(&p(["loader", "ratio"]), float("0.75")).unwrap();
    d.set(&p(["loader", "folder"]), text("more mods")).unwrap();
    d.set(&p(["loader", "name"]), text("a \"b\"\n\u{1}"))
        .unwrap();
    assert!(d.text().contains("folder = 'more mods'\n"), "{}", d.text());
    assert!(
        d.text().contains(r#"name = "a \"b\"\n\u0001""#),
        "{}",
        d.text()
    );
    d.set(&p(["loader", "folder"]), text("it's")).unwrap();
    assert!(d.text().contains("folder = \"it's\"\n"), "{}", d.text());
    let again = toml(d.text());
    assert_eq!(again.entries(), d.entries());
    assert_eq!(find(&again, "name").value, text("a \"b\"\n\u{1}"));
}

#[test]
fn a_toml_string_over_several_lines_is_not_help() {
    for source in [
        "long = \"\"\"\n# not a comment\"\"\"\nafter = 1\n",
        "long = '''\r\n# not a comment'''\r\nafter = 1\r\n",
        "\u{FEFF}list = [\"\"\"\n# not a comment\"\"\", \"b\"]\nafter = 1\n",
        "t = { s = \"\"\"\n# not a comment\"\"\" }\nafter = 1\n",
    ] {
        assert_eq!(find(&toml(source), "after").help, None, "{source:?}");
    }
    let d = toml("long = \"\"\"\nx\"\"\"\n# real\nafter = 1\n");
    assert_eq!(find(&d, "after").help.as_deref(), Some("real"));
}

#[test]
fn a_large_file_in_a_folder_is_named_by_its_path() {
    let large = vec![b'#'; 5 * 1024 * 1024 + 1];
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "config/paper-global.yml", &large);
    let f = file("config/paper-global.yml", Format::Yaml);
    for result in [
        read(dir.path(), &f),
        save(dir.path(), &f, &[(p(["a"]), Value::Int(2))]),
        save_raw(dir.path(), &f, "a: 1\n", "a: 2\n"),
    ] {
        match result {
            Err(Error::Parse { file, .. }) => assert_eq!(file, "config/paper-global.yml"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(fs::read(dir.path().join(&f.path)).unwrap(), large);
}

#[test]
fn list_can_be_edited() {
    let mut d = yaml(PAPER);
    d.set(&p(["list"]), list(["a", "b c", "새 값"])).unwrap();
    assert_eq!(d.text(), format!("{PAPER}  - 새 값\n"));
    assert_eq!(
        find(&yaml(d.text()), "list").value,
        list(["a", "b c", "새 값"])
    );

    // Each item keeps its comment, and the comments between stay.
    let source = "list:\n# top\n- a # 1\n# two\n- 'b' # 2\n- c # 3\nnext: 1\n";
    for (new, expected) in [
        (
            list(["b", "c"]),
            "list:\n# top\n# two\n- 'b' # 2\n- c # 3\nnext: 1\n",
        ),
        (
            list(["a", "x", "c"]),
            "list:\n# top\n- a # 1\n# two\n- 'x' # 2\n- c # 3\nnext: 1\n",
        ),
        (
            list(["z", "a", "b", "c"]),
            "list:\n# top\n- z\n- a # 1\n# two\n- 'b' # 2\n- c # 3\nnext: 1\n",
        ),
        (list([]), "list: []\n# top\n# two\nnext: 1\n"),
    ] {
        let mut d = yaml(source);
        d.set(&p(["list"]), new.clone()).unwrap();
        assert_eq!(d.text(), expected);
        assert_eq!(find(&yaml(d.text()), "list").value, new);
    }

    // A list in brackets stays one, and one without a last line break works.
    let mut d = yaml("a: [x, 'y']  # c\nb: []\nc:\n  - 1");
    d.set(&p(["a"]), list(["y", "z", "yes"])).unwrap();
    d.set(&p(["b"]), list(["a, b", "1"])).unwrap();
    d.set(&p(["c"]), list(["1", "2"])).unwrap();
    assert_eq!(
        d.text(),
        "a: ['y', 'z', 'yes']  # c\nb: ['a, b', '1']\nc:\n  - 1\n  - 2"
    );

    let mut d = yaml("a: [\n  x,\n  y,\n]\nz: 1\n");
    d.set(&p(["a"]), list(["y", "w"])).unwrap();
    assert_eq!(d.text(), "a: [\n  y,\n  w,\n]\nz: 1\n");

    let mut d = toml(FML);
    d.set(&p(["loader", "ids"]), list(["b", "c d", "새 값"]))
        .unwrap();
    assert_eq!(
        d.text(),
        FML.replace(r#"["a", "b"]"#, r#"["b", "c d", "새 값"]"#)
    );
    let mut d = toml("a = [\n    1,\n    2\n]\nb = []\n");
    d.set(&p(["a"]), list(["2", "3"])).unwrap();
    d.set(&p(["b"]), list(["x"])).unwrap();
    assert_eq!(d.text(), "a = [\n    2,\n    3\n]\nb = [\"x\"]\n");

    // A list of numbers or switches takes only those.
    let mut d = yaml("i: [1, 2]\nf: [1.5]\nb:\n- true\n");
    assert!(d.set(&p(["i"]), list(["1", "two"])).is_err());
    assert!(d.set(&p(["b"]), list(["yes please"])).is_err());
    assert_eq!(d.text(), "i: [1, 2]\nf: [1.5]\nb:\n- true\n");
    d.set(&p(["f"]), list(["1.5", "3"])).unwrap();
    assert_eq!(d.text(), "i: [1, 2]\nf: [1.5, 3.0]\nb:\n- true\n");
}

/// Every list of up to three of four items, repeats included.
fn lists() -> Vec<Vec<String>> {
    let mut lists = vec![Vec::new()];
    let mut last = lists.clone();
    for _ in 0..3 {
        last = last
            .iter()
            .flat_map(|list: &Vec<String>| {
                ["a", "b", "c", "d"].map(|item| [&list[..], &[item.to_string()]].concat())
            })
            .collect();
        lists.extend(last.clone());
    }
    lists
}

#[test]
fn any_list_can_become_any_other() {
    for old in lists().into_iter().filter(|old| !old.is_empty()) {
        let block: String = old
            .iter()
            .map(|item| format!("- {item} # {item}\n"))
            .collect();
        for source in [
            format!("k:\n# top\n{block}next: 1\n"),
            format!("k:\n{}", block.trim_end()),
            format!("k: [{}]\nnext: 1\n", old.join(", ")),
        ] {
            let before = yaml(&source);
            for new in lists() {
                let mut d = before.clone();
                let value = Value::List(new.clone());
                d.set(&p(["k"]), value.clone())
                    .unwrap_or_else(|error| panic!("{source:?} to {new:?}: {error}"));
                assert_eq!(find(&yaml(d.text()), "k").value, value, "{source:?}");
                // An item that was there and is once in both keeps its comment.
                for item in &new {
                    let once = |list: &[String]| list.iter().filter(|&i| i == item).count() == 1;
                    if once(&old) && once(&new) && source.contains("# a") {
                        let line = format!("- {item} # {item}");
                        assert!(
                            d.text().contains(&line),
                            "{source:?} to {new:?}: {}",
                            d.text()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_large_server_properties_is_refused() {
    let large = vec![b'#'; 5 * 1024 * 1024 + 1];
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "server.properties", &large);
    let f = file("server.properties", Format::Properties);
    let changes = [(p(["motd"]), text("x"))];
    for result in [
        load(dir.path()).map(drop),
        save_changes(dir.path(), &Default::default()).map(drop),
        read(dir.path(), &f).map(drop),
        save(dir.path(), &f, &changes).map(drop),
        save_raw(dir.path(), &f, "", "motd=x\n").map(drop),
    ] {
        assert!(matches!(result, Err(Error::Parse { .. })), "{result:?}");
    }
    assert_eq!(
        fs::read(dir.path().join("server.properties")).unwrap(),
        large
    );
    assert_eq!(names(dir.path()), ["server.properties"]);
}

#[test]
fn complex_values_are_shown_not_edited() {
    let source = "maps:\n  - a: 1\n    b: 2\nnested:\n  - - x\nempty: {}\nanchored: &one 1\nalias: *one\nmerged:\n  <<: *one\n  plain: 1\ntagged: !!str 2\ntagmap: !thing\n  x: 1\nblock: |\n  # not a comment\n  two\nafter: 1\nfolded: one\n  two\nquoted: 'one\n  two'\nnothing:\ntilde: ~\nhex: 0x1F\ndate: 2026-12-26\nnull-list:\n  - a\n  -\ncommented: [a, # why\n  b]\n? [complex, key]\n: 1\n";
    let d = yaml(source);
    for name in [
        "maps",
        "nested",
        "empty",
        "anchored",
        "alias",
        "<<",
        "tagged",
        "tagmap",
        "block",
        "folded",
        "quoted",
        "nothing",
        "tilde",
        "hex",
        "date",
        "null-list",
        "commented",
        "[complex, key]",
    ] {
        assert_eq!(find(&d, name).value, Value::Complex, "{name}");
        let path = find(&d, name).path;
        for value in [text("x"), Value::Int(1), list(["x"]), Value::Complex] {
            let mut d = d.clone();
            assert!(d.set(&path, value).is_err(), "{name}");
            assert_eq!(d.text(), source);
        }
    }
    assert_eq!(find(&d, "after").help, None);
    assert_eq!(find(&d, "plain").value, Value::Int(1));
    assert_eq!(find(&d, "after").value, Value::Int(1));

    let source = "date = 2026-12-26\ndeep = { a = { b = 1 } }\nlists = [[1]]\nmaps = [{ a = 1 }]\nlong = \"\"\"\nx\"\"\"\nempty = {}\nflat = { a = 1, b = \"x\" }\n[[rules]]\nx = 1\n[nothing]\n";
    let mut d = toml(source);
    for name in [
        "date", "deep", "lists", "maps", "long", "empty", "rules", "nothing",
    ] {
        assert_eq!(find(&d, name).value, Value::Complex, "{name}");
        let path = find(&d, name).path;
        assert!(d.set(&path, text("x")).is_err(), "{name}");
    }
    assert_eq!(d.text(), source);
    d.set(&p(["flat", "b"]), text("y")).unwrap();
    assert_eq!(d.text(), source.replace("b = \"x\"", "b = \"y\""));
}

#[test]
fn a_decimal_takes_no_whole_number_it_would_round() {
    for mut d in [yaml("a: 1.5\n"), toml("a = 1.5\n")] {
        let before = d.text().to_string();
        // One more than 2 to the 53rd, the first a 64-bit float cannot hold.
        for value in [
            Value::Int(9007199254740993),
            Value::Int(-9007199254740993),
            float("9007199254740993"),
            float("9007199254740993.0"),
            float("9007199254740993."),
            float("99999999999999999999"),
        ] {
            let refused = d.set(&p(["a"]), value.clone());
            assert!(
                matches!(refused, Err(Error::BadValue { .. })),
                "{value:?} {refused:?}"
            );
            assert_eq!(d.text(), before, "{value:?}");
        }
        d.set(&p(["a"]), Value::Int(9007199254740992)).unwrap();
        assert_eq!(find(&d, "a").value, float("9007199254740992.0"));
        // With an exponent it is a decimal by the writer's own choice.
        d.set(&p(["a"]), float("9007199254740993e0")).unwrap();
    }
}

#[test]
fn a_trailing_point_is_valid_only_in_yaml() {
    let mut yaml = yaml("a: 1.5\n");
    yaml.set(&p(["a"]), float("5.")).unwrap();
    assert_eq!(yaml.text(), "a: 5.\n");

    let mut toml = toml("a = 1.5\n");
    let result = toml.set(&p(["a"]), float("5."));
    assert!(matches!(result, Err(Error::BadValue { .. })), "{result:?}");
    assert_eq!(toml.text(), "a = 1.5\n");
}

#[test]
fn a_yaml_value_can_change_its_kind() {
    // Paper writes `default` where it also takes a number or a switch.
    let source = "a: default  # keep\nb: 'quoted'\nc: 5\nd: true\ne: 2.5\nf: {g: DISABLED, h: 1}\n";
    let mut d = yaml(source);
    d.set(&p(["a"]), Value::Int(10)).unwrap();
    assert_eq!(d.text(), source.replace("default  # keep", "10  # keep"));
    assert_eq!(find(&d, "a").value, Value::Int(10));
    d.set(&p(["a"]), text("default")).unwrap();
    assert_eq!(d.text(), source);
    d.set(&p(["a"]), Value::Bool(false)).unwrap();
    assert_eq!(d.text(), source.replace("default  # keep", "false  # keep"));

    let mut d = yaml(source);
    for (key, value) in [
        ("b", Value::Int(5)),
        ("c", text("5")),
        ("d", text("default")),
        ("e", Value::Bool(true)),
    ] {
        d.set(&p([key]), value.clone()).unwrap();
        assert_eq!(find(&yaml(d.text()), key).value, value);
    }
    d.set(&p(["f", "g"]), Value::Bool(false)).unwrap();
    d.set(&p(["f", "h"]), float("5")).unwrap();
    assert_eq!(
        d.text(),
        "a: default  # keep\nb: 5\nc: '5'\nd: default\ne: true\nf: {g: false, h: 5.0}\n"
    );

    // A fraction that gets a whole number stays a fraction.
    let mut d = yaml(source);
    d.set(&p(["e"]), Value::Int(2)).unwrap();
    assert_eq!(find(&d, "e").value, float("2.0"));
    for (key, value) in [("e", "1e5"), ("c", "4"), ("a", ".inf")] {
        d.set(&p([key]), float(value)).unwrap();
    }
    assert_eq!(find(&d, "e").value, float("1.0e+5"));
    assert_eq!(find(&d, "c").value, float("4.0"));
    assert_eq!(find(&d, "a").value, float(".inf"));
}

#[test]
fn a_value_keeps_its_type() {
    // In YAML lists stay lists, single values stay single, and a number has to
    // be one.
    let source = "i: 1\nf: 1.0\nt: word\nl: [a]\n";
    let mut d = yaml(source);
    for (key, value) in [
        ("f", float("two")),
        ("f", float("1:30")),
        ("t", float("word")),
        ("t", list(["a"])),
        ("i", Value::Complex),
        ("l", text("a")),
        ("l", Value::Int(1)),
    ] {
        let refused = d.set(&p([key]), value.clone());
        assert!(
            matches!(refused, Err(Error::BadValue { .. })),
            "{key} {value:?}"
        );
    }
    assert!(d.set(&p(["missing"]), Value::Int(1)).is_err());
    assert!(d.set(&p(["i", "deeper"]), Value::Int(1)).is_err());
    assert_eq!(d.text(), source);

    let source = "b = true\ni = 0x1F\nf = 1.0\nt = \"word\"\n";
    let mut d = toml(source);
    for (key, value) in [
        ("b", text("false")),
        ("b", Value::Int(0)),
        ("i", text("2")),
        ("i", float("2.0")),
        ("i", Value::Bool(true)),
        ("f", text("2.0")),
        ("f", Value::Bool(true)),
        ("f", float("1.0 # x")),
        ("f", float("'1.0'")),
        ("t", Value::Int(2)),
        ("t", Value::Bool(true)),
    ] {
        let refused = d.set(&p([key]), value.clone());
        assert!(
            matches!(refused, Err(Error::BadValue { .. })),
            "{key} {value:?}"
        );
    }
    assert_eq!(d.text(), source);
    d.set(&p(["f"]), Value::Int(3)).unwrap();
    d.set(&p(["i"]), Value::Int(31)).unwrap();
    assert_eq!(d.text(), source.replace("f = 1.0", "f = 3.0"));
}

#[test]
fn keys_may_hold_dots_spaces_colons_and_hangul() {
    let mut d = yaml("\"a.b c:d\":\n  '한 글': 1\n  minecraft:stone: 2\n");
    d.set(&p(["a.b c:d", "한 글"]), Value::Int(3)).unwrap();
    d.set(&p(["a.b c:d", "minecraft:stone"]), Value::Int(4))
        .unwrap();
    assert_eq!(
        d.text(),
        "\"a.b c:d\":\n  '한 글': 3\n  minecraft:stone: 4\n"
    );

    let mut d = toml("[\"a.b c:d\"]\n\"한 글\" = 1\n");
    d.set(&p(["a.b c:d", "한 글"]), Value::Int(3)).unwrap();
    assert_eq!(d.text(), "[\"a.b c:d\"]\n\"한 글\" = 3\n");
}

#[test]
fn guesses_are_parse_errors() {
    for (source, line) in [
        ("a: 1\nb: 2\na: 3\n", 3),
        ("m:\n  x: 1\n  'x': 2\n", 3),
        ("a: 1\n---\nb: 2\n", 2),
        ("a: 1\n...\nb: 2\n", 3),
    ] {
        let error = Document::parse(Format::Yaml, source).unwrap_err();
        assert_eq!(error.line, line, "{source:?}: {error}");
    }
    let error = Document::parse(Format::Toml, "a = 1\na = 2\n").unwrap_err();
    assert_eq!(error.line, 2, "{error}");
    // One document that says where it starts is one document.
    assert_eq!(yaml("---\na: 1\n").entries().len(), 1);
    assert!(yaml("").entries().is_empty());
    assert!(yaml("# only a comment\n").entries().is_empty());
}

#[test]
fn deep_and_large_text_is_refused_quickly() {
    let deep = [
        (Format::Yaml, "[".repeat(1_000_000)),
        (Format::Yaml, "- ".repeat(1_000_000)),
        (Format::Yaml, "{a: ".repeat(1_000_000)),
        (
            Format::Yaml,
            format!("a: {}1{}", "[".repeat(100), "]".repeat(100)),
        ),
        (Format::Toml, format!("a = {}", "[".repeat(1_000_000))),
        (Format::Toml, format!("a = {}", "{a = ".repeat(100_000))),
        (Format::Toml, format!("{}a = 1", "a.".repeat(1_000_000))),
        (Format::Toml, format!("[{}a]\n", "a.".repeat(1_000_000))),
        // Long keys over many entries would take gigabytes of paths.
        (Format::Yaml, {
            let outer: String = (0..30)
                .map(|depth| format!("{}{}:\n", " ".repeat(depth), "k".repeat(1000)))
                .collect();
            let inner: String = (0..50_000)
                .map(|n| format!("{}{n}: 1\n", " ".repeat(30)))
                .collect();
            outer + &inner
        }),
    ];
    for (format, source) in deep {
        assert!(
            Document::parse(format, &source).is_err(),
            "{:?}",
            &source[..20]
        );
    }
    let large = "#".repeat(5 * 1024 * 1024 + 1);
    for format in [Format::Yaml, Format::Toml, Format::Properties, Format::Raw] {
        assert!(Document::parse(format, &large).is_err());
    }
}

#[test]
fn damaged_text_never_panics() {
    let sources = [
        (Format::Yaml, PAPER.to_string()),
        (
            Format::Yaml,
            "a: {b: [1, 'x'], c: \"d\"}\n&e f: *g\n? h\n: |\n  i\n".to_string(),
        ),
        (Format::Toml, FML.to_string()),
    ];
    let pieces = [
        "", "\n", "\r\n", " ", ":", "-", "[", "]", "{", "}", "'", "\"", "#", "&a", "*a", "|", "?",
        ",", "\t", "=", ".", "\\", "\u{feff}", "한", "---\n", "!x ",
    ];
    // A fixed series of damage, so that a failure can be seen again.
    let mut seed = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    for (format, source) in &sources {
        let chars: Vec<char> = source.chars().collect();
        for _ in 0..3000 {
            let mut damaged = chars.clone();
            for _ in 0..1 + next(4) {
                let at = next(damaged.len() + 1);
                let until = (at + next(3)).min(damaged.len());
                damaged.splice(at..until, pieces[next(pieces.len())].chars());
            }
            let damaged: String = damaged.into_iter().collect();
            let Ok(d) = Document::parse(*format, &damaged) else {
                continue;
            };
            for entry in d.entries() {
                let new = match &entry.value {
                    Value::Bool(value) => Value::Bool(!value),
                    Value::Int(_) => Value::Int(7),
                    Value::Float(_) => float("7.5"),
                    Value::Text(_) => text("yes: 'x'"),
                    Value::List(items) => {
                        Value::List(items.iter().rev().skip(1).cloned().collect())
                    }
                    Value::Complex => continue,
                };
                let mut changed = d.clone();
                // A refusal is fine; a change to anything else is not.
                if changed.set(&entry.path, new).is_ok() {
                    let again = Document::parse(*format, changed.text()).unwrap();
                    assert_eq!(
                        others(&again, &entry.path),
                        others(&d, &entry.path),
                        "{damaged:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn crlf_and_bom_survive() {
    for (format, path, before, after) in [
        (
            Format::Yaml,
            "bukkit.yml",
            "\u{FEFF}# h\r\n\r\na: 1\r\nl:\r\n- x\r\nk: 2\r\n",
            "\u{FEFF}# h\r\n\r\na: 5\r\nl:\r\n- x\r\n- z\r\nk: 2\r\n",
        ),
        (
            Format::Toml,
            "config/fml.toml",
            "\u{FEFF}# h\r\n\r\na = 1\r\nl = [\"x\"]\r\nk = 2\r\n",
            "\u{FEFF}# h\r\n\r\na = 5\r\nl = [\"x\", \"z\"]\r\nk = 2\r\n",
        ),
    ] {
        let dir = server(&[(path, before)]);
        let f = file(path, format);
        let d = read(dir.path(), &f).unwrap();
        assert_eq!(d.text(), before);
        assert_eq!(d.entries()[0].path, p(["a"]));
        assert_eq!(d.entries()[0].help, None);
        let changes = [(p(["a"]), Value::Int(5)), (p(["l"]), list(["x", "z"]))];
        let saved = save(dir.path(), &f, &changes).unwrap();
        assert_eq!(saved.text(), after);
        assert_eq!(fs::read(dir.path().join(path)).unwrap(), after.as_bytes());
    }
    // The last item of a list that has no line break after it.
    let mut d = yaml("l:\r\n- x");
    d.set(&p(["l"]), list(["x", "z"])).unwrap();
    assert_eq!(d.text(), "l:\r\n- x\r\n- z");
}

#[test]
fn save_merges_with_server_edits() {
    let dir = server(&[("config/paper-global.yml", "a: 1\nb: 2\n")]);
    let f = file("config/paper-global.yml", Format::Yaml);
    let path = dir.path().join(&f.path);
    read(dir.path(), &f).unwrap();
    fs::write(&path, "# by the server\na: 1\nb: 3\nc: 4\n").unwrap();
    let saved = save(dir.path(), &f, &[(p(["a"]), Value::Int(9))]).unwrap();
    let expected = "# by the server\na: 9\nb: 3\nc: 4\n";
    assert_eq!(saved.text(), expected);
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    let folder = dir.path().join("config");
    assert_eq!(names(&folder), ["paper-global.yml", "paper-global.yml.bak"]);
    let backup = folder.join("paper-global.yml.bak");
    assert_eq!(
        fs::read_to_string(&backup).unwrap(),
        "# by the server\na: 1\nb: 3\nc: 4\n"
    );
    // A save that changes nothing keeps the last real backup.
    save(dir.path(), &f, &[(p(["a"]), Value::Int(9))]).unwrap();
    assert_eq!(
        fs::read_to_string(&backup).unwrap(),
        "# by the server\na: 1\nb: 3\nc: 4\n"
    );
}

/// What `tracing` wrote while this was the subscriber's writer.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_backup_that_cannot_be_written_is_logged_without_a_path() {
    let dir = server(&[("spigot.yml", "a: 1\n")]);
    // A folder where the backup should go cannot be replaced by a file.
    fs::create_dir_all(dir.path().join("spigot.yml.bak/kept")).unwrap();
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let f = file("spigot.yml", Format::Yaml);
    tracing::subscriber::with_default(subscriber, || {
        save(dir.path(), &f, &[(p(["a"]), Value::Int(2))]).unwrap();
    });
    assert_eq!(
        fs::read_to_string(dir.path().join("spigot.yml")).unwrap(),
        "a: 2\n"
    );
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("WARN"), "{log}");
    assert!(log.contains("spigot.yml.bak"), "{log}");
    assert!(log.contains("kind="), "{log}");
    let folder = dir.path().file_name().unwrap().to_str().unwrap();
    assert!(!log.contains(folder), "{log}");
    assert_eq!(names(dir.path()), ["spigot.yml", "spigot.yml.bak"]);
}

#[test]
fn a_change_that_cannot_be_made_writes_nothing() {
    let dir = server(&[("spigot.yml", "a: 1\nb: word\n")]);
    let f = file("spigot.yml", Format::Yaml);
    for changes in [
        vec![(p(["a"]), Value::Int(2)), (p(["b"]), list(["x"]))],
        vec![(p(["a"]), Value::Int(2)), (p(["gone"]), Value::Int(1))],
    ] {
        assert!(matches!(
            save(dir.path(), &f, &changes),
            Err(Error::BadValue { .. })
        ));
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("spigot.yml")).unwrap(),
        "a: 1\nb: word\n"
    );
    assert_eq!(names(dir.path()), ["spigot.yml"]);
    let missing = file("bukkit.yml", Format::Yaml);
    assert!(matches!(read(dir.path(), &missing), Err(Error::Io { .. })));
    assert!(matches!(
        save(dir.path(), &missing, &[(p(["a"]), Value::Int(2))]),
        Err(Error::Io { .. })
    ));
    assert_eq!(names(dir.path()), ["spigot.yml"]);
}

#[test]
fn a_damaged_file_is_named_and_left_alone() {
    let large = vec![b'#'; 5 * 1024 * 1024 + 1];
    for (contents, line) in [
        (&b"a: 1\nb: \xFF\n"[..], 2),
        (&b"a: 1\nb: [\n"[..], 3),
        (&large[..], 1),
    ] {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "bukkit.yml", contents);
        let f = file("bukkit.yml", Format::Yaml);
        for result in [
            read(dir.path(), &f),
            save(dir.path(), &f, &[(p(["a"]), Value::Int(2))]),
        ] {
            match result {
                Err(Error::Parse { file, source }) => {
                    assert_eq!(file, "bukkit.yml");
                    assert!(source.line >= line, "{source}");
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(fs::read(dir.path().join("bukkit.yml")).unwrap(), contents);
        assert_eq!(names(dir.path()), ["bukkit.yml"]);
    }
}

#[test]
fn server_properties_are_read_and_saved_like_task_11() {
    let dir = tempfile::tempdir().unwrap();
    let f = file("server.properties", Format::Properties);
    let d = read(dir.path(), &f).unwrap();
    assert_eq!(find(&d, "server-port").value, text("25565"));
    assert!(names(dir.path()).is_empty());

    // Latin-1, as Task 11 reads it, with the header the server writes.
    put(
        dir.path(),
        "server.properties",
        b"#Minecraft server properties\n#Fri Dec 26\nmotd=\xA7a\n\n# Players\n# at once\nmax-players=20\n",
    );
    let d = read(dir.path(), &f).unwrap();
    assert_eq!(find(&d, "motd").value, text("§a"));
    assert_eq!(find(&d, "motd").help, None);
    assert_eq!(
        find(&d, "max-players").help.as_deref(),
        Some("Players at once")
    );

    let changes = [
        (p(["max-players"]), Value::Int(8)),
        (p(["pvp"]), Value::Bool(false)),
    ];
    let saved = save(dir.path(), &f, &changes).unwrap();
    assert_eq!(find(&saved, "max-players").value, text("8"));
    assert_eq!(find(&saved, "pvp").value, text("false"));
    assert_eq!(find(&saved, "motd").value, text("§a"));
    assert_eq!(
        names(dir.path()),
        ["server.properties", "server.properties.bak"]
    );
    for bad in [list(["a"]), Value::Complex] {
        assert!(matches!(
            save(dir.path(), &f, &[(p(["motd"]), bad)]),
            Err(Error::BadValue { .. })
        ));
    }
    assert!(save(dir.path(), &f, &[(p(["a", "b"]), Value::Int(1))]).is_err());

    let mut d = read(dir.path(), &f).unwrap();
    d.set(&p(["motd"]), text("안녕")).unwrap();
    assert_eq!(find(&d, "motd").value, text("안녕"));
}

#[test]
fn raw_save_detects_changes() {
    let dir = server(&[("arclight.conf", "a {\n  b = 1\n}\n")]);
    let f = file("arclight.conf", Format::Raw);
    let original = read(dir.path(), &f).unwrap().text().to_string();
    let path = dir.path().join("arclight.conf");
    fs::write(&path, "by the server\n").unwrap();
    let result = save_raw(dir.path(), &f, &original, "mine\n");
    assert!(matches!(result, Err(Error::ChangedOnDisk(changed)) if changed == path));
    assert_eq!(fs::read_to_string(&path).unwrap(), "by the server\n");
    assert_eq!(names(dir.path()), ["arclight.conf"]);

    let saved = save_raw(dir.path(), &f, "by the server\n", "mine\n").unwrap();
    assert_eq!(saved.text(), "mine\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine\n");
    assert_eq!(
        fs::read_to_string(dir.path().join("arclight.conf.bak")).unwrap(),
        "by the server\n"
    );
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        save_raw(dir.path(), &f, "mine\n", "again\n"),
        Err(Error::ChangedOnDisk(_))
    ));
    assert!(!path.exists());
}

#[test]
fn raw_save_refuses_text_that_does_not_parse() {
    for (path, format, original, edited) in [
        ("bukkit.yml", Format::Yaml, "a: 1\n", "a: 1\nb: [\n"),
        ("config/fml.toml", Format::Toml, "a = 1\n", "a = 1\nb = \n"),
    ] {
        let dir = server(&[(path, original)]);
        let f = file(path, format);
        match save_raw(dir.path(), &f, original, edited) {
            Err(Error::Parse { file, source }) => {
                assert_eq!(file, path);
                assert!(source.line >= 2, "{source}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fs::read_to_string(dir.path().join(path)).unwrap(), original);
        assert_eq!(names(dir.path().join(path).parent().unwrap()).len(), 1);
    }
}

#[test]
fn raw_save_of_server_properties() {
    let dir = tempfile::tempdir().unwrap();
    let f = file("server.properties", Format::Properties);
    // Without the file the basic entries are the original.
    let basic = read(dir.path(), &f).unwrap().text().to_string();
    save_raw(dir.path(), &f, &basic, "motd=a\n").unwrap();
    put(dir.path(), "server.properties", b"motd=\xA7a\n");
    let original = read(dir.path(), &f).unwrap().text().to_string();
    let saved = save_raw(dir.path(), &f, &original, "motd=§b\n").unwrap();
    assert_eq!(find(&saved, "motd").value, text("§b"));
    assert_eq!(
        fs::read(dir.path().join("server.properties")).unwrap(),
        "motd=§b\n".as_bytes()
    );
}

/// Arclight on each of its loaders, with what 26.1.2 really leaves there.
#[test]
fn discover_what_arclight_has() {
    let common = [
        "server.properties",
        "bukkit.yml",
        "spigot.yml",
        "commands.yml",
        "config/paper-global.yml",
        "config/paper-world-defaults.yml",
        "arclight.conf",
    ];
    for loader in [
        &[][..],
        &["config/fml.toml", "config/forge-common.toml"],
        &[
            "config/fml.toml",
            "config/neoforge-common.toml",
            "config/neoforge-server.toml",
        ],
    ] {
        let expected = [&common[..], loader].concat();
        let files: Vec<_> = expected.iter().map(|path| (*path, "")).collect();
        let dir = server(&files);
        put(dir.path(), "help.yml", "");
        put(dir.path(), "permissions.yml", "");
        let found = discover(dir.path(), ServerKind::Arclight);
        let found: Vec<&str> = found.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(found, expected);
    }
}

#[test]
fn discover_by_kind() {
    let every = [
        "server.properties",
        "bukkit.yml",
        "spigot.yml",
        "commands.yml",
        "config/paper-global.yml",
        "config/paper-world-defaults.yml",
        "paper.yml",
        "purpur.yml",
        "arclight.conf",
        "config/fml.toml",
        "config/forge-common.toml",
        "config/NeoForge-server.toml",
        "config/other-mod.toml",
        "config/forge.cfg",
        "my world/serverconfig/b-server.toml",
        "my world/serverconfig/A-server.toml",
        "my world/serverconfig/forge-common.toml",
        "world/serverconfig/not-this.toml",
        "usercache.json",
    ];
    let dir = server(&every.map(|path| (path, "")));
    put(dir.path(), "server.properties", "level-name=my world\n");
    let found = |kind| -> Vec<String> {
        discover(dir.path(), kind)
            .into_iter()
            .map(|file| file.path)
            .collect()
    };
    let base = ["server.properties"];
    let bukkit = [
        "server.properties",
        "bukkit.yml",
        "spigot.yml",
        "commands.yml",
    ];
    let paper = [
        "config/paper-global.yml",
        "config/paper-world-defaults.yml",
        "paper.yml",
    ];
    let forge = [
        "server.properties",
        "config/fml.toml",
        "config/forge-common.toml",
        "config/NeoForge-server.toml",
        "my world/serverconfig/A-server.toml",
        "my world/serverconfig/b-server.toml",
        "my world/serverconfig/forge-common.toml",
    ];
    for kind in [ServerKind::Vanilla, ServerKind::Fabric, ServerKind::Quilt] {
        assert_eq!(found(kind), base, "{kind:?}");
    }
    for kind in [ServerKind::Forge, ServerKind::NeoForge] {
        assert_eq!(found(kind), forge, "{kind:?}");
    }
    assert_eq!(found(ServerKind::Spigot), bukkit);
    assert_eq!(found(ServerKind::Paper), [&bukkit[..], &paper].concat());
    assert_eq!(
        found(ServerKind::Purpur),
        [&bukkit[..], &paper, &["purpur.yml"]].concat()
    );
    assert_eq!(
        found(ServerKind::Arclight),
        [&bukkit[..], &paper[..2], &["arclight.conf"], &forge[1..]].concat()
    );

    let formats: Vec<Format> = discover(dir.path(), ServerKind::Arclight)
        .into_iter()
        .map(|file| file.format)
        .collect();
    assert_eq!(
        formats,
        [
            Format::Properties,
            Format::Yaml,
            Format::Yaml,
            Format::Yaml,
            Format::Yaml,
            Format::Yaml,
            Format::Raw,
            Format::Toml,
            Format::Toml,
            Format::Toml,
            Format::Toml,
            Format::Toml,
            Format::Toml,
        ]
    );
    let files = discover(dir.path(), ServerKind::Forge);
    assert!(files[1..].iter().all(|file| file.format == Format::Toml));
    let labels: Vec<&str> = files.iter().map(|file| file.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "server.properties",
            "fml.toml",
            "config/forge-common.toml",
            "NeoForge-server.toml",
            "A-server.toml",
            "b-server.toml",
            "my world/serverconfig/forge-common.toml",
        ]
    );

    // Only files that exist, and a folder is not one.
    let empty = tempfile::tempdir().unwrap();
    fs::create_dir(empty.path().join("bukkit.yml")).unwrap();
    assert!(discover(empty.path(), ServerKind::Paper).is_empty());
    put(empty.path(), "world/serverconfig/x.toml", "");
    assert_eq!(
        discover(empty.path(), ServerKind::Forge)[0].path,
        "world/serverconfig/x.toml"
    );
}

#[test]
fn a_world_outside_the_server_folder_is_ignored() {
    let outer = server(&[
        ("away/serverconfig/x.toml", ""),
        ("server/world/serverconfig/y.toml", ""),
    ]);
    let dir = outer.path().join("server");
    let absolute = outer
        .path()
        .join("away")
        .to_str()
        .unwrap()
        .replace('\\', "/");
    for name in [
        "../away".to_string(),
        "..\\\\away".to_string(),
        "world/../../away".to_string(),
        absolute,
        "/away".to_string(),
    ] {
        put(&dir, "server.properties", format!("level-name={name}\n"));
        let paths: Vec<String> = discover(&dir, ServerKind::Forge)
            .into_iter()
            .map(|file| file.path)
            .collect();
        assert_eq!(paths, ["server.properties"], "{name}");
    }
    put(&dir, "server.properties", "level-name=\n");
    assert_eq!(discover(&dir, ServerKind::Forge).len(), 2);
}

fn junction(link: &Path, to: &Path) {
    // `mklink` takes a `/` for the start of an option.
    let plain = |path: &Path| path.components().collect::<std::path::PathBuf>();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([plain(link), plain(to)])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// The settings folder of one server can be that of another one.
#[test]
fn settings_behind_a_link_are_neither_listed_nor_read_nor_written() {
    const NAME: &str = "config/paper-global.yml";
    let outer = server(&[
        ("other/config/paper-global.yml", PAPER),
        ("other/config/paper-global.yml.bak", "older"),
        ("other/config/forge-a.toml", FML),
        ("other/serverconfig/forge-b.toml", FML),
        ("paper/server.properties", "level-name=world\n"),
        ("paper/bukkit.yml", PAPER),
        ("forge/server.properties", "level-name=world\n"),
    ]);
    let other = outer.path().join("other");
    let (paper, forge) = (outer.path().join("paper"), outer.path().join("forge"));
    junction(&paper.join("config"), &other.join("config"));
    junction(&forge.join("world"), &other);
    let paths = |dir: &Path, kind| -> Vec<String> {
        discover(dir, kind)
            .into_iter()
            .map(|file| file.path)
            .collect()
    };
    assert_eq!(
        paths(&paper, ServerKind::Paper),
        ["server.properties", "bukkit.yml"]
    );
    assert_eq!(paths(&forge, ServerKind::Forge), ["server.properties"]);
    assert!(has_links(&paper, ServerKind::Paper));
    assert!(has_links(&forge, ServerKind::Forge));
    assert!(!has_links(&other, ServerKind::Paper));

    let file = ConfigFile {
        path: NAME.to_string(),
        label: String::new(),
        format: Format::Yaml,
    };
    let is_link = |result: mcsm_core::Result<Document>| {
        assert!(matches!(result, Err(Error::Link { .. })), "{result:?}");
    };
    is_link(read(&paper, &file));
    let change = (
        p(["collisions", "enable-player-collisions"]),
        Value::Bool(false),
    );
    is_link(save(&paper, &file, &[change]));
    is_link(save_raw(&paper, &file, PAPER, "mine: 1\n"));
    let there = |name: &str| fs::read_to_string(other.join("config").join(name)).unwrap();
    assert_eq!(there("paper-global.yml"), PAPER);
    assert_eq!(there("paper-global.yml.bak"), "older");
    assert_eq!(fs::read_dir(other.join("config")).unwrap().count(), 3);
}

/// Neither the file nor the backup beside it is written where a link leads. Windows
/// lets only some users make links to files; a junction in their place is one too.
#[test]
fn a_backup_that_is_a_link_holds_the_save_back() {
    let dir = server(&[("server.properties", "pvp=true\n"), ("away/kept", "")]);
    junction(
        &dir.path().join("server.properties.bak"),
        &dir.path().join("away"),
    );
    let file = discover(dir.path(), ServerKind::Vanilla).remove(0);
    let saved = save(
        dir.path(),
        &file,
        &[(p(["pvp"]), Value::Text("false".into()))],
    );
    assert!(matches!(saved, Err(Error::Link { .. })), "{saved:?}");
    let now = fs::read_to_string(dir.path().join("server.properties")).unwrap();
    assert_eq!(now, "pvp=true\n");
}

/// The `server.json` of a server of this version of the game.
fn server_of(dir: &Path, game: &str) {
    let config = ServerConfig {
        schema: 1,
        id: "a".into(),
        name: "a".into(),
        kind: ServerKind::Paper,
        loader: None,
        game: game.into(),
        build: "7".into(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 1024,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".into(),
        },
        color: 0,
        settings_ready: false,
    };
    put(dir, "server.json", serde_json::to_vec(&config).unwrap());
}

#[test]
fn a_server_without_the_file_has_the_whitelist_as_its_version_does() {
    let f = file("server.properties", Format::Properties);
    let cases = [
        (Some("26.4.1"), "true"),
        (Some("26.3"), "true"),
        (Some("26.2"), "false"),
        (Some("1.21.4"), "false"),
        (None, "false"),
    ];
    for (game, on) in cases {
        let dir = tempfile::tempdir().unwrap();
        if let Some(game) = game {
            server_of(dir.path(), game);
        }
        let shown = read(dir.path(), &f).unwrap();
        let line = format!("white-list={on}\r\n");
        assert!(shown.text().contains(&line), "{game:?}: {}", shown.text());
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.get("white-list"), Some(on), "{game:?}");
        // What stands in for the file is what is edited as text.
        save_raw(dir.path(), &f, shown.text(), "motd=typed\n").unwrap();
    }
}

#[test]
fn a_server_json_that_cannot_be_read_names_no_version() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "server.json", "{\"game\":\"26.4.1\"");
    let loaded = load(dir.path()).unwrap();
    assert_eq!(loaded.get("white-list"), Some("false"));
}

#[test]
fn saving_another_setting_of_a_server_without_the_file_leaves_the_whitelist_on() {
    let f = file("server.properties", Format::Properties);
    let dir = tempfile::tempdir().unwrap();
    server_of(dir.path(), "26.4.1");
    save(dir.path(), &f, &[(p(["motd"]), text("hello"))]).unwrap();
    let written = fs::read_to_string(dir.path().join("server.properties")).unwrap();
    assert!(written.contains("motd=hello"), "{written}");
    assert!(written.contains("white-list=true"), "{written}");

    let dir = tempfile::tempdir().unwrap();
    server_of(dir.path(), "26.4.1");
    let port = [("server-port".to_string(), "25570".to_string())];
    save_changes(dir.path(), &port.into()).unwrap();
    let written = fs::read_to_string(dir.path().join("server.properties")).unwrap();
    assert!(written.contains("white-list=true"), "{written}");
}

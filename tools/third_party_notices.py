"""Writes THIRD-PARTY-NOTICES.txt: the license of the server manager and the launcher,
and the license texts of all that goes into their exes and was made by others.

    python tools/third_party_notices.py

Run it after `Cargo.lock`, `rust-toolchain.toml`, a font or the icons change. It
needs no network, only what a build has downloaded: the sources of the crates and
the Rust toolchain with its documentation. A crate without a text ends it with an
error and leaves the file as it was.
"""

import html
import json
import os
import re
import subprocess
import sys
import textwrap
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NOTICES = ROOT / "THIRD-PARTY-NOTICES.txt"
TARGET = "x86_64-pc-windows-msvc"
# With what they link of this repository, such as `mcsm-link`.
APPS = ["mcsm-manager", "mcsm-launcher"]
OWN = "oli server manager, oli launcher"
SOURCE_CODE = "https://github.com/duck-oli/oli-server-manager"
FONTS = ROOT / "crates" / "ui" / "assets" / "fonts"

LICENSE_FILE = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense)", re.I)
SOURCE = {".rs", ".c", ".h", ".py", ".go", ".html", ".svg"}
# Nothing below these is part of what is linked.
NOT_LINKED = {
    "tests", "test", "testing", "test_fonts", "test-data", "testdata", "examples",
    "benches", "bench", "fuzz", "docs", "doc", "ci", "scripts", "target",
}
RULE = "=" * 78


def run(*command):
    done = subprocess.run(command, cwd=ROOT, capture_output=True, encoding="utf-8")
    if done.returncode != 0:
        sys.exit(f"{command[0]} {command[1]}: {done.stderr.strip()}")
    return done.stdout


def linked_crates():
    """The crates of others that are linked into the exes for Windows, as Cargo
    tells of them: not what only tests, builds or macros use.

    `crates/manager/tests/notices.rs` asks in the same way.
    """
    packages = [word for app in APPS for word in ("--package", app)]
    tree = run("cargo", "tree", *packages, "--edges", "normal,no-proc-macro",
               "--target", TARGET, "--prefix", "none", "--format", "{p}",
               "--offline", "--locked")
    linked = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    metadata = json.loads(
        run("cargo", "metadata", "--format-version", "1", "--offline", "--locked",
            "--filter-platform", TARGET)
    )
    crates = [
        package for package in metadata["packages"]
        if package["source"] and (package["name"], f"v{package['version']}") in linked
    ]
    return sorted(crates, key=lambda crate: (crate["name"], crate["version"]))


def read(path):
    data = path.read_bytes()
    try:
        return data.decode("utf-8-sig")
    except UnicodeDecodeError:
        return data.decode("cp1252")


def files_of(crate):
    """The license files in a crate, also those of code it brought along."""
    folder = Path(crate["manifest_path"]).parent
    found = []
    for at, folders, names in os.walk(folder):
        folders[:] = sorted(name for name in folders if name.lower() not in NOT_LINKED)
        for name in sorted(names):
            path = Path(at) / name
            if LICENSE_FILE.match(name) and path.suffix.lower() not in SOURCE:
                found.append(path)
    named = crate["license_file"]
    if named and (folder / named) not in found:
        found.append(folder / named)
    return [text for text in map(read, found) if text.strip()]


def standard_texts(crate, standard):
    """The texts of the licenses a crate names but does not hold."""
    texts = []
    who = ", ".join(crate["authors"])
    if not who:
        who = f"the authors of {crate['name']} ({crate['repository']})"
    for name in re.split(r"\s*(?:/|\bOR\b|\bAND\b|[()])\s*", crate["license"] or ""):
        path = standard / f"{name}.txt"
        if name and path.is_file():
            text = read(path)
            text = re.sub(r"<year>\s*", "", text)
            texts.append(re.sub(r"<(copyright holders?|owner)>", lambda _: who, text))
        elif name:
            return []
    return texts


def plain(markup):
    return html.unescape(re.sub(r"<[^>]+>", "", markup))


def rust_library(sysroot):
    """What Rust's own library is made of, with the texts its toolchain has."""
    page = read(sysroot / "share" / "doc" / "rust" / "COPYRIGHT-library.html")
    own, _, others = page.partition("Out-of-tree dependencies</h2>")
    if not others:
        sys.exit("COPYRIGHT-library.html is not as expected")
    own = own[own.rindex("<h2", 0, own.index("In-tree files")):]
    own = re.sub(r"\n\s*\n+", "\n\n", plain(own)).strip()
    licenses = sysroot / "share" / "doc" / "cargo"
    release = run("rustc", "--version").split()[1]
    parts = [(f"Rust standard library {release}",
              [own, read(licenses / "LICENSE-MIT"), read(licenses / "LICENSE-APACHE")])]
    libraries = sysroot / "lib" / "rustlib" / TARGET / "lib"
    names = {path.name[3:].rsplit("-", 1)[0] for path in libraries.glob("lib*.rlib")}
    for section in re.split(r"<h3[^>]*>", others)[1:]:
        title, _, body = section.partition("</h3>")
        name, version = re.search(r"([\w-]+?)-(\d[\w.+-]*)\s*$", plain(title)).groups()
        if name.replace("-", "_") in names:
            texts = [plain(text) for text in re.findall(r"<pre>(.*?)</pre>", body, re.S)]
            if not texts:
                sys.exit(f"no license text for {name} of Rust's library")
            parts.append((f"{name} {version} (in the Rust standard library)", texts))
    return parts


def main():
    sysroot = Path(run("rustc", "--print", "sysroot").strip())
    standard = sysroot / "share" / "doc" / "rust" / "licenses"
    crates = linked_crates()

    parts = [
        (OWN, [read(ROOT / "LICENSE")]),
        ("Pretendard (font)", [read(FONTS / "Pretendard-LICENSE.txt")]),
        ("D2Coding (font)", [read(FONTS / "D2Coding-LICENSE.txt")]),
    ]
    missing, filled = [], []
    for crate in crates:
        name = f"{crate['name']} {crate['version']}"
        texts = files_of(crate)
        if crate["name"] == "gpui-kit-assets":
            if not any("Lucide" in text for text in texts):
                missing.append(f"{name}: Lucide")
            parts.append(("Lucide (icons)", texts))
            # What it holds is the license of the icons, not its own.
            texts = []
        if not texts:
            texts = standard_texts(crate, standard)
            filled.append(f"{name}: {crate['license']}")
        if not texts:
            missing.append(f"{name}: {crate['license']}")
        parts.append((name, texts))
    if missing:
        sys.exit("no license text for\n  " + "\n  ".join(missing))
    library = rust_library(sysroot)
    parts += library

    # Equal but for spaces and line breaks is equal.
    texts = {}
    for name, own in parts:
        for text in own:
            text = "\n".join(line.rstrip() for line in text.splitlines()).strip("\n")
            _, names = texts.setdefault(" ".join(text.split()), (text, []))
            if name not in names:
                names.append(name)

    out = [
        f"{OWN}: GPL-3.0-only, {SOURCE_CODE}",
        "",
        "THIRD-PARTY NOTICES",
        "",
        "What is in oli server manager and oli launcher and was made by others, and the",
        "licenses it is under. Where there is a choice of licenses, all of them are here.",
        "Made by tools/third_party_notices.py; do not edit.",
        "",
        "Fonts and icons",
        "",
        "  Pretendard: SIL Open Font License 1.1",
        "  D2Coding: SIL Open Font License 1.1",
        "  Lucide: ISC, and MIT for those from Feather",
        "",
        "Rust crates",
        "",
        *(f"  {crate['name']} {crate['version']}: {crate['license'] or 'see its text'}"
          for crate in crates),
        "",
        "Rust standard library",
        "",
        *(f"  {name}" for name, _ in library),
        "",
    ]
    for text, names in texts.values():
        out += [RULE, textwrap.fill("For " + ", ".join(names), 78), RULE, "", text, ""]
    NOTICES.write_text("\n".join(out), encoding="utf-8", newline="\n")
    print(f"{len(crates)} crates, {len(library)} parts of Rust's library, "
          f"{len(texts)} texts, {NOTICES.stat().st_size // 1024} KB")
    print("Without a text of their own, given the standard one:")
    print("\n".join(f"  {line}" for line in filled))


if __name__ == "__main__":
    main()

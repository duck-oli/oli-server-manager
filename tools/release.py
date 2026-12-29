"""Builds a version of one of the two apps and its installer, signs it and puts it on
GitHub as a draft.

    python tools/release.py                     the server manager: builds and signs only
    python tools/release.py --upload NOTES.md   also makes the draft release
    python tools/release.py --upload NOTES.md --prerelease
                                                the same, marked as a pre-release
    python tools/release.py --launcher          the launcher instead, with or without
                                                --upload and --prerelease

Each app has a repository, releases and a version of its own, and a run is of one of
them. The server manager's version is that of `Cargo.toml`, and its releases are in this
code's repository, duck-oli/oli-server-manager. The launcher's is that of
`crates/launcher/Cargo.toml`, and its releases are in duck-oli/oli-launcher, which has
no code: the tag is made on its main branch, and the notes say which commit of this
repository it was built from. What fits together is told by the number of the words that
the two apps speak, see `crates/link/src/words.rs`, and by no version of an app.

With which features the exe and its parts are built is written beside it, as
features-<package>.txt, and one with a feature that is for trying out only is not built.

What is uploaded is asked for again. Nothing is deleted on GitHub: while a draft or a
release of the version is there, nothing is built or uploaded. What a run that broke
has left is removed by hand.

A draft is not seen by the apps that are out: they get the version once someone
publishes it on GitHub. A pre-release they do not get even then, only who downloads it
there.

People download the installer, the apps that are out the bare exe. The installer needs
Inno Setup 6, for all users of this PC or for this one.

The key is made once with `cargo run -p mcsm-core --example sign_update`. It is
only on this PC, in %USERPROFILE%\\.oli-release. Without it the apps that are out
take no new version any more, so keep a copy somewhere safe.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent.parent
KEY = Path.home() / ".oli-release" / "update-key.pk8"
# Where the code of both is.
SOURCE = "duck-oli/oli-server-manager"


class App(NamedTuple):
    """One of the two apps: where its releases are and what they are made of."""
    repo: str
    package: str
    # The file that has its version, and the table of it.
    cargo: str
    table: str
    # The exe, the manifest and, with `.sig`, the signature as in
    # `crates/core/src/update.rs`; the setup file as `script` names it.
    exe: str
    setup: str
    manifest: str
    script: str
    # What `sign_update` is told after the folder.
    signed_as: tuple
    # What the folder of its files begins with: both apps can have the same number.
    folder: str
    # The branch the tag is made on. None for the commit that was built, which only the
    # repository of the code has.
    branch: str | None

    @property
    def files(self):
        return [self.setup, self.exe, self.manifest, f"{self.manifest}.sig"]


MANAGER = App(
    SOURCE, "mcsm-manager", "Cargo.toml", "workspace.package", "oli-server-manager.exe",
    "oli-server-manager-setup.exe", "update.json", "installer.iss", (), "", None)
# The page of a link, docs/pages/join, fetches its setup file from the newest release.
LAUNCHER = App(
    "duck-oli/oli-launcher", "mcsm-launcher", "crates/launcher/Cargo.toml", "package",
    "oli-launcher.exe", "oli-launcher-setup.exe", "launcher-update.json", "launcher.iss",
    ("launcher",), "launcher-", "main")
# LOAD_LIBRARY_SEARCH_SYSTEM32, which `crates/manager/build.rs` sets.
SYSTEM32_ONLY = 0x800
# The features that are for trying out only: with them an exe lets itself be clicked
# from outside, or takes updates from where the environment says.
NEVER = {"driver", "test-support", "update-rehearsal"}
# What the exes are for. Named to cargo each time, so that what a setting of this PC
# says of it changes nothing.
TARGET = "x86_64-pc-windows-msvc"


def of(package):
    """What cargo is told of the exe of a package, alike where its parts and their
    features are looked at and where it is built: what was looked at is what is
    built. No feature is named for either, so both have the ones a part has by
    itself."""
    return ["--locked", "--package", package, "--target", TARGET]


def run(*command, env=None):
    if subprocess.run(command, cwd=ROOT, env=env).returncode != 0:
        sys.exit(f"{command[0]} {command[1]} failed")


def ask(*command, env=None, shown=False):
    """What a command says, or None if it fails. With `shown`, what it says beside
    that is seen as it comes."""
    done = subprocess.run(command, cwd=ROOT, env=env, stdout=subprocess.PIPE,
                          stderr=None if shown else subprocess.PIPE, encoding="utf-8")
    return done.stdout.strip() if done.returncode == 0 else None


def version(app):
    text = (ROOT / app.cargo).read_text(encoding="utf-8")
    # In its table: no line before it begins another one.
    found = re.search(rf'^\[{re.escape(app.table)}\]\n(?:(?!\[).*\n)*?version = "(\d+\.\d+\.\d+)"$',
                      text, re.M)
    return found[1] if found else sys.exit(f"no version in {app.cargo}")


def release_of(app, tag, field):
    """What GitHub says of the release of a tag, also a draft one; None if there is
    none."""
    said = ask("gh", "release", "view", tag, "--repo", app.repo, "--json", field)
    return None if said is None else json.loads(said)[field]


def removal(app, tag):
    return f"gh release delete {tag} --repo {app.repo}"


def check_source(app, tag):
    """What goes out is what everyone can read on GitHub. Returns the commit."""
    if ask("git", "status", "--porcelain") != "":
        sys.exit("there are changes that are not committed")
    run("git", "fetch", "--quiet", "origin", "master")
    commit = ask("git", "rev-parse", "HEAD")
    if commit != ask("git", "rev-parse", "origin/master"):
        sys.exit("this is not the master of GitHub")
    draft = release_of(app, tag, "isDraft")
    if draft:
        sys.exit(f"a draft of {tag} is there already. If it is to be made anew, remove it "
                 f"by hand first:\n    {removal(app, tag)}")
    if draft is not None:
        sys.exit(f"a release of {tag} is there already")
    return commit


def features(package, out):
    """Writes down what the exe of a package is built of and with which features, and
    refuses one that has what is for trying out only. Looked at in the parts of this
    app and in the kit of its windows: elsewhere such a word means something else."""
    listed = ask("cargo", "tree", *of(package), "--edges", "normal", "--prefix", "none",
                 "--format", "{p}|{f}")
    parts = {}
    for line in (listed or "").splitlines():
        # The name and the version, without the folder a part of this app lies in.
        found = re.match(r"(\S+ v\S+)[^|]*\|([^ ]*)", line)
        if found:
            parts[found[1]] = found[2]
    own = [part for part in parts if part.startswith(f"{package} ")]
    if not own:
        sys.exit(f"cargo does not say what {package} is built of")
    (out / f"features-{package}.txt").write_text(
        "".join(f"{part}: {parts[part]}".rstrip() + "\n" for part in sorted(parts)),
        encoding="utf-8")
    for part in sorted(parts):
        wrong = NEVER & set(parts[part].split(","))
        if wrong and part.startswith(("mcsm-", "gpui-kit")):
            sys.exit(f"{package} would be built with {', '.join(sorted(wrong))} of "
                     f"{part}: that is for trying out only")


def build(package):
    """The exe of a package, without the names of folders of this PC, and with what it
    needs of the Visual C++ runtime in it. It is the file that this very build names
    as its exe, and never one that only lies where one is expected: an exe of an
    earlier build can lie there."""
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    flags = [
        f"--remap-path-prefix={cargo}=cargo",
        f"--remap-path-prefix={ROOT}=app",
        "-Clink-arg=/PDBALTPATH:%_PDB%",
        "-Ctarget-feature=+crt-static",
    ]
    # The same for what is written in C, which names its own files too.
    env = os.environ | {
        "CARGO_ENCODED_RUSTFLAGS": "\x1f".join(flags),
        "CFLAGS_x86_64_pc_windows_msvc": f"/d1trimfile:{Path.home()}\\",
    }
    # A folder nothing else is built into.
    target = ROOT / "target" / "release-only"
    said = ask("cargo", "build", "--release", *of(package), "--target-dir", str(target),
               "--message-format=json", env=env, shown=True)
    if said is None:
        sys.exit(f"cargo could not build {package}")
    named = []
    for line in said.splitlines():
        try:
            one = json.loads(line)
        except ValueError:
            continue
        if not isinstance(one, dict) or one.get("reason") != "compiler-artifact":
            continue
        of_it = one.get("target") or {}
        if of_it.get("name") == package and "bin" in (of_it.get("kind") or []):
            named.append(one.get("executable"))
    if len(named) != 1 or not named[0] or not Path(named[0]).is_file():
        sys.exit(f"cargo does not name the one exe of {package} that it built")
    return Path(named[0])


def inno():
    """The compiler of Inno Setup."""
    for folder, below in (("LOCALAPPDATA", "Programs"), ("ProgramFiles(x86)", ""),
                          ("ProgramFiles", "")):
        found = Path(os.environ.get(folder, ""), below, "Inno Setup 6", "ISCC.exe")
        if folder in os.environ and found.is_file():
            return found
    sys.exit("Inno Setup 6 is not on this PC")


def build_setup(compiler, number, out, script, exe, setup):
    """The installer around the very exe that was checked."""
    # What an earlier run left must not be taken for this one.
    (out / setup).unlink(missing_ok=True)
    run(str(compiler), "/Q", f"/DVersion={number}", f"/DExe={out / exe}", f"/O{out}",
        str(ROOT / "tools" / script))
    check_name(out / setup)
    return hashlib.sha256((out / setup).read_bytes()).hexdigest()


def in_file(data, address, length=1):
    """Where in the file of an exe of 64 bits lies what Windows loads to this address.
    None if the file does not have all of it."""
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    sections, optional_size = struct.unpack_from("<H12xH", data, pe + 6)
    for number in range(sections):
        at = pe + 24 + optional_size + number * 40
        _, start, size, raw = struct.unpack_from("<4I", data, at + 8)
        if start <= address and address + length <= start + size:
            return address - start + raw
    return None


def directory(data, entry):
    """Where in the file one of the directories of an exe of 64 bits begins, as its
    header says. None if it has none."""
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    optional = pe + 24
    if data[pe:pe + 4] != b"PE\0\0" or data[optional:optional + 2] != b"\x0b\x02":
        sys.exit("this is no exe of 64 bits")
    found = struct.unpack_from("<I", data, optional + 112 + entry * 8)[0]
    return in_file(data, found) if found else None


def dll_flags(data):
    """Where Windows looks for the DLLs that an exe names. 0 is everywhere, beside the
    exe first."""
    # Entry 10 is the load configuration, with the field `DependentLoadFlags`.
    config = directory(data, 10)
    return 0 if config is None else struct.unpack_from("<H", data, config + 78)[0]


def has_manifest(data):
    """Whether an exe has the manifest that Windows takes for it. Without one, a file
    that lies beside the exe counts as its manifest and can name other DLLs."""
    # Entry 2 is the resources: folders in each other, by kind, name and language.
    resources = directory(data, 2)
    if resources is None:
        return False

    def numbered(folder):
        """The entries of a folder that have a number for a name: it, and where."""
        named, count = struct.unpack_from("<2H", data, resources + folder + 12)
        return [struct.unpack_from("<2I", data, resources + folder + 16 + at * 8)
                for at in range(named, named + count)]

    folder = 0
    # RT_MANIFEST, and in it CREATEPROCESS_MANIFEST_RESOURCE_ID.
    for wanted in (24, 1):
        # The highest bit says that it is a folder.
        folder = next((to & 0x7FFFFFFF for number, to in numbered(folder)
                       if number == wanted and to >> 31), None)
        if folder is None:
            return False
    for _, to in numbered(folder):
        if not to >> 31:
            address, size = struct.unpack_from("<2I", data, resources + to)
            at = in_file(data, address, size)
            if at is not None and data[at:at + size].strip(b"\0 \t\r\n"):
                return True
    return False


def check(exe):
    """Looks at the very file that is signed."""
    data = exe.read_bytes()
    if dll_flags(data) != SYSTEM32_ONLY:
        sys.exit("the exe would load a DLL that lies beside it")
    if not has_manifest(data):
        sys.exit("the exe has no manifest: one that lies beside it would count")
    if b"mcsm_update_feed" in data.lower():
        sys.exit("this exe takes updates from anywhere: it is for trying out only")
    check_name(exe)


def check_name(file):
    data = file.read_bytes().lower()
    name = Path.home().name.lower()
    for spelled in (name.encode(), name.encode("utf-16-le")):
        if spelled in data:
            sys.exit(f"{file.name} holds the name of the user of this PC")


def sign(exe, number, out, *which):
    """Writes the manifest of an exe and its signature. `which` is nothing for the
    server manager and "launcher" for the launcher."""
    run("cargo", "run", "--quiet", "--locked", "--package", "mcsm-core", "--example",
        "sign_update", "--", "sign", str(KEY), str(exe), number, str(out), *which)


def draft(app, tag, out, notes, digest, commit, prerelease):
    """`digest` is that of the setup file."""
    told = out / "notes.md"
    text = f"{notes.read_text(encoding='utf-8-sig').rstrip()}\n\n`{app.setup}` SHA-256: `{digest}`\n"
    if app.branch:
        # The release is not where the code is: it says which of the code it is.
        text += f"\n빌드한 소스: https://github.com/{SOURCE}/commit/{commit}\n"
    told.write_text(text, encoding="utf-8")
    run("gh", "release", "create", tag, *(str(out / name) for name in app.files),
        "--repo", app.repo, "--target", app.branch or commit, "--draft",
        *(["--prerelease"] if prerelease else []),
        "--title", tag, "--notes-file", str(told))


def check_draft(app, tag, out):
    """The draft has all of the files, each as long as the one here."""
    assets = release_of(app, tag, "assets")
    if assets is None:
        sys.exit(f"GitHub does not say what the draft of {tag} has")
    there = {one["name"]: one["size"] for one in assets}
    missing = [name for name in app.files if there.get(name) != (out / name).stat().st_size]
    if missing:
        sys.exit(f"missing or cut short in the draft of {tag}: {', '.join(missing)}. "
                 f"Remove the draft by hand and run this again:\n    {removal(app, tag)}")


def main():
    parser = argparse.ArgumentParser(description=" ".join(__doc__.splitlines()[:2]))
    parser.add_argument("--upload", metavar="NOTES", type=Path)
    parser.add_argument("--prerelease", action="store_true")
    parser.add_argument("--launcher", action="store_true")
    given = parser.parse_args()
    app = LAUNCHER if given.launcher else MANAGER
    notes = given.upload
    if given.prerelease and not notes:
        sys.exit("--prerelease goes with --upload")
    if not KEY.is_file():
        sys.exit("the key is not on this PC")
    if notes and not notes.is_file():
        sys.exit("there are no such notes")
    compiler = inno()
    number = version(app)
    tag = f"v{number}"
    commit = check_source(app, tag) if notes else None
    out = ROOT / "target" / "releases" / f"{app.folder}{tag}"
    out.mkdir(parents=True, exist_ok=True)
    # Before anything is built or signed.
    features(app.package, out)
    built = build(app.package)
    shutil.copyfile(built, out / app.exe)
    check(out / app.exe)
    sign(out / app.exe, number, out, *app.signed_as)
    digest = build_setup(compiler, number, out, app.script, app.exe, app.setup)
    print(f"{tag} is in {out.relative_to(ROOT)}")
    print(f"SHA-256 of {app.setup}: {digest}")
    if notes:
        draft(app, tag, out, notes, digest, commit, given.prerelease)
        check_draft(app, tag, out)
        print("It is a draft: publish it on GitHub to give it to everyone.")


if __name__ == "__main__":
    main()

"""Builds a version of the app and its installer, signs it and puts it on GitHub as a
draft.

    python tools/release.py                     builds and signs only
    python tools/release.py --upload NOTES.md   also makes the draft release
    python tools/release.py --upload NOTES.md --prerelease
                                                the same, marked as a pre-release
    python tools/release.py --launcher          also builds, checks and signs the
                                                launcher and its setup file, which
                                                are four more files of the draft with
                                                --upload

The page of a link, docs/pages/join, fetches the launcher's setup file from the newest
release: once that page is out, every release needs --launcher, and once the newest
release has the launcher's files, one without it is refused.

What is uploaded is asked for again. Nothing is deleted on GitHub: while a draft or a
release of the version is there, nothing is built or uploaded. What a run that broke
has left is removed by hand.

A draft is not seen by the apps that are out: they get the version once someone
publishes it on GitHub. A pre-release they do not get even then, only who downloads it
there. The version is that of `Cargo.toml`.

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

ROOT = Path(__file__).resolve().parent.parent
REPO = "duck-oli/oli-server-manager"
KEY = Path.home() / ".oli-release" / "update-key.pk8"
# As in `crates/core/src/update.rs`.
EXE = "oli-server-manager.exe"
SETUP = "oli-server-manager-setup.exe"
FILES = [SETUP, EXE, "update.json", "update.json.sig"]
# The launcher's: the exe as `tools/launcher.iss` names it, its setup file as the page
# of a link does, and its manifest, which is its own.
LAUNCHER_EXE = "oli-launcher.exe"
LAUNCHER_SETUP = "oli-launcher-setup.exe"
LAUNCHER_FILES = [LAUNCHER_SETUP, LAUNCHER_EXE, "launcher-update.json",
                  "launcher-update.json.sig"]
# LOAD_LIBRARY_SEARCH_SYSTEM32, which `crates/manager/build.rs` sets.
SYSTEM32_ONLY = 0x800


def run(*command, env=None):
    if subprocess.run(command, cwd=ROOT, env=env).returncode != 0:
        sys.exit(f"{command[0]} {command[1]} failed")


def ask(*command):
    done = subprocess.run(command, cwd=ROOT, capture_output=True, encoding="utf-8")
    return done.stdout.strip() if done.returncode == 0 else None


def version():
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    found = re.search(r'^\[workspace\.package\]\nversion = "(\d+\.\d+\.\d+)"$', text, re.M)
    return found[1] if found else sys.exit("no version in Cargo.toml")


def release_of(tag, field):
    """What GitHub says of the release of a tag, also a draft one; None if there is
    none."""
    said = ask("gh", "release", "view", tag, "--repo", REPO, "--json", field)
    return None if said is None else json.loads(said)[field]


def removal(tag):
    return f"gh release delete {tag} --repo {REPO}"


def launcher_is_out():
    """Whether the newest published release has the launcher's files."""
    listed = ask("gh", "release", "list", "--repo", REPO, "--exclude-drafts",
                 "--exclude-pre-releases", "--json", "tagName,isLatest")
    if listed is None:
        sys.exit("GitHub does not say what the releases are")
    for newest in (one["tagName"] for one in json.loads(listed) if one["isLatest"]):
        assets = release_of(newest, "assets")
        if assets is None:
            sys.exit(f"GitHub does not say what {newest} has")
        return any(one["name"] in LAUNCHER_FILES for one in assets)
    return False


def check_source(tag, launcher):
    """What goes out is what everyone can read on GitHub."""
    if ask("git", "status", "--porcelain") != "":
        sys.exit("there are changes that are not committed")
    run("git", "fetch", "--quiet", "origin", "master")
    if ask("git", "rev-parse", "HEAD") != ask("git", "rev-parse", "origin/master"):
        sys.exit("this is not the master of GitHub")
    draft = release_of(tag, "isDraft")
    if draft:
        sys.exit(f"a draft of {tag} is there already. If it is to be made anew, remove it "
                 f"by hand first:\n    {removal(tag)}")
    if draft is not None:
        sys.exit(f"a release of {tag} is there already")
    # The launcher's feed and the page of a link point at the newest release.
    if not launcher and launcher_is_out():
        sys.exit("the newest release has the launcher: give --launcher")


def build(package):
    """The exe of a package, without the names of folders of this PC, and with what it
    needs of the Visual C++ runtime in it."""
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
    run("cargo", "build", "--release", "--locked", "--package", package,
        "--target-dir", str(target), env=env)
    return target / "release" / f"{package}.exe"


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


def draft(tag, out, notes, digests, files, prerelease):
    """`digests` are those of the setup files, by their names."""
    told = out / "notes.md"
    listed = "".join(f"`{name}` SHA-256: `{digest}`\n" for name, digest in digests.items())
    told.write_text(f"{notes.read_text(encoding='utf-8-sig').rstrip()}\n\n{listed}",
                    encoding="utf-8")
    run("gh", "release", "create", tag, *(str(out / name) for name in files),
        "--repo", REPO, "--target", ask("git", "rev-parse", "HEAD"), "--draft",
        *(["--prerelease"] if prerelease else []),
        "--title", tag, "--notes-file", str(told))


def check_draft(tag, out, files):
    """The draft has all of the files, each as long as the one here."""
    assets = release_of(tag, "assets")
    if assets is None:
        sys.exit(f"GitHub does not say what the draft of {tag} has")
    there = {one["name"]: one["size"] for one in assets}
    missing = [name for name in files if there.get(name) != (out / name).stat().st_size]
    if missing:
        sys.exit(f"missing or cut short in the draft of {tag}: {', '.join(missing)}. "
                 f"Remove the draft by hand and run this again:\n    {removal(tag)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--upload", metavar="NOTES", type=Path)
    parser.add_argument("--prerelease", action="store_true")
    parser.add_argument("--launcher", action="store_true")
    given = parser.parse_args()
    notes = given.upload
    if given.prerelease and not notes:
        sys.exit("--prerelease goes with --upload")
    if not KEY.is_file():
        sys.exit("the key is not on this PC")
    if notes and not notes.is_file():
        sys.exit("there are no such notes")
    compiler = inno()
    number = version()
    tag = f"v{number}"
    if notes:
        check_source(tag, given.launcher)
    exe = build("mcsm-manager")
    out = ROOT / "target" / "releases" / tag
    out.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(exe, out / EXE)
    check(out / EXE)
    sign(out / EXE, number, out)
    files = list(FILES)
    digests = {SETUP: build_setup(compiler, number, out, "installer.iss", EXE, SETUP)}
    if given.launcher:
        shutil.copyfile(build("mcsm-launcher"), out / LAUNCHER_EXE)
        check(out / LAUNCHER_EXE)
        sign(out / LAUNCHER_EXE, number, out, "launcher")
        files += LAUNCHER_FILES
        digests[LAUNCHER_SETUP] = build_setup(
            compiler, number, out, "launcher.iss", LAUNCHER_EXE, LAUNCHER_SETUP)
    print(f"{tag} is in {out.relative_to(ROOT)}")
    for name, digest in digests.items():
        print(f"SHA-256 of {name}: {digest}")
    if notes:
        draft(tag, out, notes, digests, files, given.prerelease)
        check_draft(tag, out, files)
        print("It is a draft: publish it on GitHub to give it to everyone.")


if __name__ == "__main__":
    main()

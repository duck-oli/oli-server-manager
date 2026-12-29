"""What `tools/release.py` builds, checks, signs and uploads, with every outside command
replaced: nothing is built, no key is read and GitHub is not asked.

    python tools/release_test.py

The signing itself, with a key made in the test, is tried in `crates/core/tests/update.rs`.
"""

import contextlib
import io
import json
import re
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import release  # noqa: E402

MANAGER_FILES = [
    "oli-server-manager-setup.exe", "oli-server-manager.exe", "update.json", "update.json.sig",
]
LAUNCHER_FILES = [
    "oli-launcher-setup.exe", "oli-launcher.exe", "launcher-update.json",
    "launcher-update.json.sig",
]


class GitHub:
    """The releases of the repository, as `gh` tells of them."""

    def __init__(self, **releases):
        # By the tag: (whether it is a draft, its files with their sizes).
        self.releases = releases
        self.latest = None
        # The files that do not arrive, or arrive short.
        self.lost, self.cut = [], []
        # All that was run, and each exe that was built.
        self.ran = []

    def ask(self, *command):
        if command[:3] == ("gh", "release", "list"):
            return json.dumps([
                {"tagName": tag, "isLatest": tag == self.latest}
                for tag, (draft, _) in self.releases.items() if not draft])
        if command[:3] == ("gh", "release", "view"):
            tag, field = command[3], command[command.index("--json") + 1]
            if tag not in self.releases:
                return None
            draft, files = self.releases[tag]
            assets = [{"name": name, "size": size} for name, size in files.items()]
            return json.dumps({field: {"isDraft": draft, "assets": assets}[field]})
        raise AssertionError(command)

    def run(self, command):
        self.ran.append(command)
        assert command[:3] != ("gh", "release", "delete"), "it deletes"
        if command[:3] == ("gh", "release", "create"):
            assert command[3] not in self.releases, "one is there beside it"
            files = [Path(name) for name in command[4:command.index("--repo")]]
            self.releases[command[3]] = (True, {
                file.name: file.stat().st_size - (file.name in self.cut)
                for file in files if file.name not in self.lost})


class Made:
    """One run of `release.py` in a folder of its own."""

    def __init__(self, folder, *args, github=None):
        self.github = github or GitHub()
        root = Path(folder)
        (root / "Cargo.toml").write_text(
            '[workspace.package]\nversion = "7.8.9"\n', encoding="utf-8")
        key = root / "a-key"
        key.write_bytes(b"not read by anyone here")
        notes = root / "notes-in.md"
        notes.write_text("what is new", encoding="utf-8")
        self.commands, self.checked = [], []

        def run(*command, env=None):
            self.commands.append(command)
            if "sign_update" in command:
                at = command.index("sign")
                out = Path(command[at + 4])
                name = "launcher-update.json" if command[at + 5:] else "update.json"
                (out / name).write_text("{}", encoding="utf-8")
                (out / f"{name}.sig").write_text("signed", encoding="utf-8")
            self.github.run(command)

        def build(package):
            self.github.ran.append(("build", package))
            built = root / f"{package}.exe"
            built.write_bytes(package.encode())
            return built

        def build_setup(compiler, number, out, script, exe, setup):
            (out / setup).write_bytes(script.encode())
            return f"digest of {setup}"

        def ask(*command):
            if command[0] == "gh":
                return self.github.ask(*command)
            return "" if command[:2] == ("git", "status") else "abc"

        replaced = {
            "ROOT": root, "KEY": key, "run": run, "build": build, "build_setup": build_setup,
            "inno": lambda: "iscc", "check": lambda exe: self.checked.append(exe.name),
            "ask": ask,
        }
        given = ["release.py", *(str(notes) if arg == "NOTES" else arg for arg in args)]
        with mock.patch.multiple(release, **replaced), mock.patch.object(sys, "argv", given), \
                contextlib.redirect_stdout(io.StringIO()):
            release.main()

    def signed(self):
        """Of each signing: the exe, and what follows the folder."""
        found = []
        for command in self.commands:
            if "sign_update" in command:
                at = command.index("sign")
                found.append((Path(command[at + 2]).name, command[at + 5:]))
        return found

    def uploaded(self):
        for command in self.commands:
            if command[:3] == ("gh", "release", "create"):
                end = command.index("--repo")
                return sorted(Path(name).name for name in command[4:end])
        return None


class Release(unittest.TestCase):
    def made(self, *args, github=None):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        return Made(folder.name, *args, github=github)

    def refused(self, *args, github):
        with self.assertRaises(SystemExit) as fault:
            self.made(*args, github=github)
        return str(fault.exception)

    def test_a_draft_without_all_of_its_files_is_a_fault_that_names_them(self):
        for lost, cut in [(["oli-launcher.exe", "update.json"], []), ([], ["update.json.sig"])]:
            github = GitHub()
            github.lost, github.cut = lost, cut
            said = self.refused("--launcher", "--upload", "NOTES", github=github)
            # The next run would stop at this draft.
            self.assertIn("gh release delete v7.8.9 ", said)
            for name in LAUNCHER_FILES + MANAGER_FILES:
                # Not as a part of another name: `update.json` is in `update.json.sig`.
                named = re.search(rf"(?<![\w.-]){re.escape(name)}(?![\w-]|\.\w)", said)
                self.assertEqual(bool(named), name in lost + cut, f"{name}: {said}")

    def test_what_is_there_of_the_tag_stops_it_before_anything_is_made(self):
        removal = "gh release delete v7.8.9 --repo duck-oli/oli-server-manager"
        for draft, word in [(True, "draft"), (False, "release")]:
            github = GitHub(**{"v7.8.9": (draft, {"update.json": 1})})
            said = self.refused("--launcher", "--upload", "NOTES", github=github)
            self.assertIn(f"a {word} of v7.8.9 is there already", said)
            # A draft is for who knows whose it is to remove; a release is not.
            self.assertEqual(removal in said, draft, said)
            made = [one for one in github.ran
                    if one[0] == "build" or one[:2] in [("cargo", "run"), ("gh", "release")]]
            self.assertEqual(made, [], said)
            self.assertEqual(github.releases, {"v7.8.9": (draft, {"update.json": 1})})

    def test_once_the_launcher_is_out_it_is_in_every_release(self):
        with_it = (False, dict.fromkeys(MANAGER_FILES + LAUNCHER_FILES, 1))
        without = (False, dict.fromkeys(MANAGER_FILES, 1))
        github = GitHub(**{"v7.8.8": with_it})
        github.latest = "v7.8.8"
        said = self.refused("--upload", "NOTES", github=github)
        self.assertIn("--launcher", said)
        self.assertEqual(list(github.releases), ["v7.8.8"])
        # As long as the newest one has none of it, or there is none, it may be left out.
        for before in [{"v7.8.7": with_it, "v7.8.8": without}, {"v7.8.8": without}, {}]:
            github = GitHub(**before)
            github.latest = "v7.8.8" if before else None
            self.made("--upload", "NOTES", github=github)
            self.assertIn("v7.8.9", github.releases)

    def test_without_the_launcher_it_makes_what_it_always_did(self):
        made = self.made("--upload", "NOTES")
        self.assertEqual(made.signed(), [("oli-server-manager.exe", ())])
        self.assertEqual(made.checked, ["oli-server-manager.exe"])
        self.assertEqual(made.uploaded(), sorted(MANAGER_FILES))

    def test_the_launcher_is_checked_and_signed_and_goes_out_with_its_files(self):
        made = self.made("--launcher", "--upload", "NOTES")
        self.assertEqual(made.signed(), [
            ("oli-server-manager.exe", ()),
            ("oli-launcher.exe", ("launcher",)),
        ])
        self.assertEqual(made.checked, ["oli-server-manager.exe", "oli-launcher.exe"])
        self.assertEqual(made.uploaded(), sorted(MANAGER_FILES + LAUNCHER_FILES))

    def test_without_upload_nothing_goes_out(self):
        made = self.made("--launcher")
        self.assertEqual(len(made.signed()), 2)
        self.assertIsNone(made.uploaded())

    def test_the_names_are_those_the_apps_ask_for(self):
        source = (release.ROOT / "crates" / "core" / "src" / "update.rs").read_text(
            encoding="utf-8")
        block = re.search(r"pub const LAUNCHER: App = App \{(.*?)\};", source, re.S)[1]
        named = dict(re.findall(r'(\w+): "([^"]+)"', block))
        self.assertEqual(
            sorted([named["exe"], named["manifest"], named["signature"], "oli-launcher-setup.exe"]),
            sorted(LAUNCHER_FILES))


if __name__ == "__main__":
    unittest.main()

"""What `tools/release.py` builds, checks, signs and uploads, with every outside command
replaced: nothing is built, no key is read and GitHub is not asked.

    python tools/release_test.py

The signing itself, with a key made in the test, is tried in `crates/core/tests/update.rs`.
"""

import contextlib
import io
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


class Made:
    """One run of `release.py` in a folder of its own."""

    def __init__(self, folder, *args):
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

        def build(package):
            built = root / f"{package}.exe"
            built.write_bytes(package.encode())
            return built

        def build_setup(compiler, number, out, script, exe, setup):
            (out / setup).write_bytes(script.encode())
            return f"digest of {setup}"

        def ask(*command):
            return "" if command[:2] == ("git", "status") else "abc"

        replaced = {
            "ROOT": root, "KEY": key, "run": run, "build": build, "build_setup": build_setup,
            "inno": lambda: "iscc", "check": lambda exe: self.checked.append(exe.name),
            "check_source": lambda tag: None, "ask": ask,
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
    def made(self, *args):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        return Made(folder.name, *args)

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

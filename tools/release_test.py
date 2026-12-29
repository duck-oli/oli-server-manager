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
MANAGER_REPO = "duck-oli/oli-server-manager"
LAUNCHER_REPO = "duck-oli/oli-launcher"
# The versions of the made-up folder: the workspace's, which is the manager's, and the
# launcher's own.
MANAGER_TAG = "v7.8.9"
LAUNCHER_TAG = "v4.5.6"
COMMIT = "0123abc"
# Which app each run is of: what it is given, where it goes, its tag and its files.
APPS = [
    ((), MANAGER_REPO, MANAGER_TAG, MANAGER_FILES),
    (("--launcher",), LAUNCHER_REPO, LAUNCHER_TAG, LAUNCHER_FILES),
]


class GitHub:
    """The releases of the repositories, as `gh` tells of them."""

    def __init__(self, releases=None):
        # By the repository and the tag: (whether it is a draft, its files with their
        # sizes).
        self.releases = dict(releases or {})
        # The files that do not arrive, or arrive short.
        self.lost, self.cut = [], []
        # All that was run, and each exe that was built.
        self.ran = []
        # Of each release that was made: what stood in it.
        self.notes = {}

    def ask(self, *command):
        if command[:3] == ("gh", "release", "view"):
            tag, repo = command[3], command[command.index("--repo") + 1]
            field = command[command.index("--json") + 1]
            if (repo, tag) not in self.releases:
                return None
            draft, files = self.releases[repo, tag]
            assets = [{"name": name, "size": size} for name, size in files.items()]
            return json.dumps({field: {"isDraft": draft, "assets": assets}[field]})
        raise AssertionError(command)

    def run(self, command):
        self.ran.append(command)
        assert command[:3] != ("gh", "release", "delete"), "it deletes"
        if command[:3] == ("gh", "release", "create"):
            made = command[command.index("--repo") + 1], command[3]
            assert made not in self.releases, "one is there beside it"
            files = [Path(name) for name in command[4:command.index("--repo")]]
            self.releases[made] = (True, {
                file.name: file.stat().st_size - (file.name in self.cut)
                for file in files if file.name not in self.lost})
            told = Path(command[command.index("--notes-file") + 1])
            self.notes[made] = told.read_text(encoding="utf-8")


def tree(package, own="", kit="assets"):
    """What `cargo tree` says a package is built of, with these features of its own and
    of the kit of its windows."""
    return "\n".join([
        f"{package} v7.8.9 (C:\\Users\\somebody\\app\\crates\\x)|{own}",
        f"gpui-kit v1.1.0|{kit}",
        "tokio v1.55.0|default,rt",
        "tokio v1.55.0|default,rt (*)",
        # Of another maker, where the word means something else.
        "other v1.0.0|driver",
    ])


class Made:
    """One run of `release.py` in a folder of its own."""

    def __init__(self, folder, *args, github=None, changed="", ahead=False, trees=None,
                 named=None):
        self.github = github or GitHub()
        self.trees = trees or {}
        # With it cargo itself is stood in for and the build is the tool's own: the
        # exes that the build names in its messages, or what it says instead.
        self.named = named
        root = Path(folder)
        self.root = root
        (root / "Cargo.toml").write_text(
            '[workspace.package]\nversion = "7.8.9"\n', encoding="utf-8")
        launcher = root / "crates" / "launcher"
        launcher.mkdir(parents=True)
        (launcher / "Cargo.toml").write_text(
            '[package]\nname = "mcsm-launcher"\n# Its own.\nversion = "4.5.6"\n'
            '\n[dependencies]\nother = { version = "1.0.0" }\n', encoding="utf-8")
        key = root / "a-key"
        key.write_bytes(b"not read by anyone here")
        notes = root / "notes-in.md"
        notes.write_text("what is new", encoding="utf-8")
        self.commands, self.checked, self.compiled, self.asked = [], [], [], []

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
            self.compiled.append((script, number, exe))
            (out / setup).write_bytes(script.encode())
            return f"digest of {setup}"

        def ask(*command, env=None, shown=False):
            if command[0] == "gh":
                return self.github.ask(*command)
            if command[:2] == ("cargo", "build"):
                self.commands.append(command)
                self.github.ran.append(("build", command[command.index("--package") + 1]))
                return self.named(root, command) if callable(self.named) else self.named
            if command[:2] == ("cargo", "tree"):
                self.asked.append(command)
                package = command[command.index("--package") + 1]
                return self.trees.get(package, tree(package))
            if command[:2] == ("git", "status"):
                return changed
            if command == ("git", "rev-parse", "HEAD") and ahead:
                return "another"
            return COMMIT

        replaced = {
            "ROOT": root, "KEY": key, "run": run, "build": build, "build_setup": build_setup,
            "inno": lambda: "iscc", "check": lambda exe: self.checked.append(exe.name),
            "ask": ask,
        }
        if self.named is not None:
            del replaced["build"]
        given = ["release.py", *(str(notes) if arg == "NOTES" else arg for arg in args)]
        with mock.patch.multiple(release, **replaced), mock.patch.object(sys, "argv", given), \
                contextlib.redirect_stdout(io.StringIO()):
            release.main()

    def signed(self):
        """Of each signing: the exe, the version, and what follows the folder."""
        found = []
        for command in self.commands:
            if "sign_update" in command:
                at = command.index("sign")
                found.append((Path(command[at + 2]).name, command[at + 3], command[at + 5:]))
        return found

    def created(self):
        """Of the release that was made: its tag, repository, target and files, and
        whether it is a draft and a pre-release. None if none was made."""
        for command in self.commands:
            if command[:3] == ("gh", "release", "create"):
                end = command.index("--repo")
                return {
                    "tag": command[3],
                    "repo": command[end + 1],
                    "target": command[command.index("--target") + 1],
                    "files": sorted(Path(name).name for name in command[4:end]),
                    "draft": "--draft" in command,
                    "prerelease": "--prerelease" in command,
                }
        return None

    def made_anything(self):
        return [one for one in self.github.ran
                if one[0] == "build" or one[:2] in [("cargo", "run"), ("gh", "release")]]


class Release(unittest.TestCase):
    def made(self, *args, **how):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        return Made(folder.name, *args, **how)

    def refused(self, *args, **how):
        with self.assertRaises(SystemExit) as fault:
            self.made(*args, **how)
        return str(fault.exception)

    def test_the_features_of_the_exe_are_written_down(self):
        for args, package, folder in [
            ((), "mcsm-manager", "v7.8.9"),
            (("--launcher",), "mcsm-launcher", "launcher-v4.5.6"),
        ]:
            made = self.made(*args, "--upload", "NOTES")
            out = made.root / "target" / "releases" / folder
            told = (out / f"features-{package}.txt").read_text(encoding="utf-8")
            # Each part once, in order, and without the folders of this PC.
            self.assertEqual(told.splitlines(), [
                "gpui-kit v1.1.0: assets",
                f"{package} v7.8.9:",
                "other v1.0.0: driver",
                "tokio v1.55.0: default,rt",
            ])
            # It is for who builds, and is not uploaded.
            self.assertNotIn(f"features-{package}.txt", made.created()["files"])

    def test_an_exe_with_what_is_for_trying_out_only_is_not_built(self):
        for args, package, own, kit, word in [
            ((), "mcsm-manager", "driver", "assets,driver", "driver"),
            ((), "mcsm-manager", "update-rehearsal", "assets", "update-rehearsal"),
            (("--launcher",), "mcsm-launcher", "", "assets,driver", "driver"),
            (("--launcher",), "mcsm-launcher", "update-rehearsal", "assets", "update-rehearsal"),
            (("--launcher",), "mcsm-launcher", "", "assets,test-support", "test-support"),
        ]:
            github = GitHub()
            trees = {package: tree(package, own, kit)}
            said = self.refused(*args, "--upload", "NOTES", github=github, trees=trees)
            self.assertIn(word, said)
            self.assertIn(package, said)
            made = [one for one in github.ran
                    if one[0] == "build" or one[:2] in [("cargo", "run"), ("gh", "release")]]
            self.assertEqual(made, [], said)
        # Cargo does not say.
        said = self.refused(trees={"mcsm-manager": "abc"})
        self.assertIn("mcsm-manager", said)

    def test_what_is_looked_at_is_what_is_built_and_what_is_built_is_signed(self):
        target = "x86_64-pc-windows-msvc"

        def named(root, command):
            """As cargo builds with a target: below a folder of that name. An exe of
            an earlier build lies where one without a target would be."""
            folder = Path(command[command.index("--target-dir") + 1])
            old = folder / "release" / "mcsm-manager.exe"
            new = folder / command[command.index("--target") + 1] / "release" / old.name
            for exe, content in [(old, b"of an earlier build"), (new, b"of this build")]:
                exe.parent.mkdir(parents=True, exist_ok=True)
                exe.write_bytes(content)
            return "\n".join(json.dumps(said) for said in [
                {"reason": "compiler-artifact", "target": {"name": "other", "kind": ["lib"]},
                 "executable": None},
                {"reason": "compiler-artifact",
                 "target": {"name": "mcsm-manager", "kind": ["bin"]}, "executable": str(new)},
                {"reason": "build-finished", "success": True},
            ])

        made = self.made(named=named)
        out = made.root / "target" / "releases" / "v7.8.9"
        self.assertEqual((out / "oli-server-manager.exe").read_bytes(), b"of this build")
        self.assertEqual(made.signed(), [("oli-server-manager.exe", "7.8.9", ())])
        # Both are told the same of what it is: the parts, for which Windows.
        [looked] = [one for one in made.asked if one[:2] == ("cargo", "tree")]
        [built] = [one for one in made.commands if one[:2] == ("cargo", "build")]
        same = ["--locked", "--package", "mcsm-manager", "--target", target]
        for command in (looked, built):
            at = command.index("--locked")
            self.assertEqual(list(command[at:at + len(same)]), same, command)
        self.assertIn("--message-format=json", built)

    def test_an_exe_that_the_build_does_not_name_is_not_signed(self):
        other = json.dumps({"reason": "compiler-artifact", "executable": "a.exe",
                            "target": {"name": "mcsm-launcher", "kind": ["bin"]}})
        mine = other.replace("mcsm-launcher", "mcsm-manager")
        for said in ["", "not what cargo says", other, f"{mine}\n{mine}", None]:
            github = GitHub()
            # Also with one lying where a build without a target puts it.
            def named(root, command, said=said):
                old = root / "target" / "release-only" / "release" / "mcsm-manager.exe"
                old.parent.mkdir(parents=True, exist_ok=True)
                old.write_bytes(b"of an earlier build")
                return said
            told = self.refused("--upload", "NOTES", github=github, named=named)
            self.assertIn("mcsm-manager", told)
            self.assertEqual([one for one in github.ran if "sign_update" in one], [])
            self.assertEqual(github.releases, {})

    def test_without_the_launcher_it_makes_the_manager_alone(self):
        made = self.made("--upload", "NOTES")
        self.assertEqual(made.signed(), [("oli-server-manager.exe", "7.8.9", ())])
        self.assertEqual(made.checked, ["oli-server-manager.exe"])
        self.assertEqual(made.compiled, [("installer.iss", "7.8.9", "oli-server-manager.exe")])
        self.assertNotIn(("build", "mcsm-launcher"), made.github.ran)
        self.assertEqual(made.created(), {
            "tag": MANAGER_TAG, "repo": MANAGER_REPO, "target": COMMIT,
            "files": sorted(MANAGER_FILES), "draft": True, "prerelease": False,
        })
        notes = made.github.notes[MANAGER_REPO, MANAGER_TAG]
        self.assertIn("what is new", notes)
        self.assertIn("digest of oli-server-manager-setup.exe", notes)

    def test_the_launcher_goes_out_alone_to_its_own_repository(self):
        made = self.made("--launcher", "--upload", "NOTES")
        self.assertEqual(made.signed(), [("oli-launcher.exe", "4.5.6", ("launcher",))])
        self.assertEqual(made.checked, ["oli-launcher.exe"])
        self.assertEqual(made.compiled, [("launcher.iss", "4.5.6", "oli-launcher.exe")])
        self.assertNotIn(("build", "mcsm-manager"), made.github.ran)
        # The commit built from is of the other repository: the tag is made on the main
        # branch of the launcher's.
        self.assertEqual(made.created(), {
            "tag": LAUNCHER_TAG, "repo": LAUNCHER_REPO, "target": "main",
            "files": sorted(LAUNCHER_FILES), "draft": True, "prerelease": False,
        })
        notes = made.github.notes[LAUNCHER_REPO, LAUNCHER_TAG]
        self.assertIn("what is new", notes)
        self.assertIn("digest of oli-launcher-setup.exe", notes)
        self.assertIn(f"https://github.com/{MANAGER_REPO}/commit/{COMMIT}", notes)

    def test_a_pre_release_is_marked_as_one(self):
        for args, repo, tag, _ in APPS:
            made = self.made(*args, "--upload", "NOTES", "--prerelease")
            self.assertTrue(made.created()["prerelease"], (repo, tag))

    def test_without_upload_nothing_goes_out(self):
        for args, *_ in APPS:
            made = self.made(*args)
            self.assertEqual(len(made.signed()), 1)
            self.assertIsNone(made.created())

    def test_the_releases_of_one_app_say_nothing_of_the_other(self):
        # Whatever is there in the other repository, also under the same tag.
        for args, repo, tag, _ in APPS:
            other = MANAGER_REPO if repo == LAUNCHER_REPO else LAUNCHER_REPO
            there = {(other, tag): (False, dict.fromkeys(MANAGER_FILES + LAUNCHER_FILES, 1))}
            made = self.made(*args, "--upload", "NOTES", github=GitHub(there))
            self.assertIn((repo, tag), made.github.releases)
            self.assertEqual(made.github.releases[other, tag], there[other, tag])

    def test_a_draft_without_all_of_its_files_is_a_fault_that_names_them(self):
        for args, repo, tag, files in APPS:
            for lost, cut in [(files[1:3], []), ([], files[3:])]:
                github = GitHub()
                github.lost, github.cut = lost, cut
                said = self.refused(*args, "--upload", "NOTES", github=github)
                # The next run would stop at this draft.
                self.assertIn(f"gh release delete {tag} --repo {repo}", said)
                for name in files:
                    # Not as a part of another name: `update.json` is in `update.json.sig`.
                    named = re.search(rf"(?<![\w.-]){re.escape(name)}(?![\w-]|\.\w)", said)
                    self.assertEqual(bool(named), name in lost + cut, f"{name}: {said}")

    def test_what_is_there_of_the_tag_stops_it_before_anything_is_made(self):
        for args, repo, tag, _ in APPS:
            removal = f"gh release delete {tag} --repo {repo}"
            for draft, word in [(True, "draft"), (False, "release")]:
                there = {(repo, tag): (draft, {"a-file": 1})}
                github = GitHub(there)
                said = self.refused(*args, "--upload", "NOTES", github=github)
                self.assertIn(f"a {word} of {tag} is there already", said)
                # A draft is for who knows whose it is to remove; a release is not.
                self.assertEqual(removal in said, draft, said)
                self.assertEqual(github.ran, [("git", "fetch", "--quiet", "origin", "master")])
                self.assertEqual(github.releases, there)

    def test_only_what_is_on_github_goes_out(self):
        for args, *_ in APPS:
            for how, word in [({"changed": " M a-file"}, "not committed"),
                              ({"ahead": True}, "not the master")]:
                github = GitHub()
                said = self.refused(*args, "--upload", "NOTES", github=github, **how)
                self.assertIn(word, said)
                self.assertEqual(github.releases, {})
                self.assertNotIn("build", [one[0] for one in github.ran])

    def test_the_names_are_those_the_apps_ask_for(self):
        source = (release.ROOT / "crates" / "core" / "src" / "update.rs").read_text(
            encoding="utf-8")
        block = re.search(r"pub const LAUNCHER: App = App \{(.*?)\};", source, re.S)[1]
        named = dict(re.findall(r'(\w+): "([^"]+)"', block))
        self.assertEqual(
            sorted([named["exe"], named["manifest"], named["signature"], "oli-launcher-setup.exe"]),
            sorted(LAUNCHER_FILES))
        for constant, repo in [("RELEASES", MANAGER_REPO), ("LAUNCHER_RELEASES", LAUNCHER_REPO)]:
            found = re.search(rf'pub const {constant}: &str = "([^"]+)";', source)
            self.assertEqual(found and found[1], f"https://github.com/{repo}/releases")

    def test_the_launcher_of_this_repository_has_a_version_of_its_own(self):
        launcher = (release.ROOT / release.LAUNCHER.cargo).read_text(encoding="utf-8")
        self.assertIn(f'\nversion = "{release.version(release.LAUNCHER)}"\n', launcher)
        workspace = (release.ROOT / "Cargo.toml").read_text(encoding="utf-8")
        self.assertIn(f'version = "{release.version(release.MANAGER)}"', workspace)


if __name__ == "__main__":
    unittest.main()

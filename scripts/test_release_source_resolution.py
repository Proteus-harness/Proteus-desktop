"""Source selection with no Git subprocesses or remote lookup."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import call, patch

import sources


class SourceResolutionTests(unittest.TestCase):
    def test_related_selections_use_one_manifest_but_the_next_build_sees_edits(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(sources, "ROOT", Path(tmp)), patch.dict(os.environ, clear=True):
            root = Path(tmp)
            manifest = root / "repositories.json"
            for name in ("left", "right"):
                (root / name).mkdir()
                (root / name / "marker").touch()
            def select(directory):
                spec = {"env": "PROTEUS_TEST_INPUT", "local": directory, "marker": "marker"}
                manifest.write_text(json.dumps(dict.fromkeys(("modules", "extensions"), spec)))

            select("left")
            lookup = sources.source_resolver()
            self.assertEqual(lookup("modules"), root / "left")
            select("right")
            self.assertEqual(lookup("extensions"), root / "left")
            self.assertEqual(sources.resolve("extensions"), root / "right")

    def test_malformed_delivery_pin_does_not_touch_git_or_create_checkout(self):
        for entry in ({"rev": "main"}, {"rev": "1234abcd"}, {"rev": "A" * 40},
                      {"rev": "a" * 39 + "z"}, {"rev": 42}, {"rev": None}, {}):
            with self.subTest(entry=entry), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                (root / "repositories.json").write_text(json.dumps({"extensions": {
                    "env": "PROTEUS_TEST_EXTENSIONS", "local": "sibling",
                    "marker": "Cargo.toml", "url": "file:///not-fetched", **entry,
                }}))
                with (
                    patch.object(sources, "ROOT", root),
                    patch.object(subprocess, "run", side_effect=AssertionError("Git called")) as git,
                    patch.object(subprocess, "check_output", side_effect=AssertionError("Git status called")) as status,
                    self.assertRaisesRegex(SystemExit, "extensions must pin a full commit SHA"),
                ):
                    sources.resolve("extensions", pinned=True)
                git.assert_not_called()
                status.assert_not_called()
                self.assertFalse((root / "build").exists())

    def test_unpinned_override_does_not_need_a_delivery_pin(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            local = root / "an ordinary worktree"
            local.mkdir()
            (local / "Cargo.toml").touch()
            (root / "repositories.json").write_text(json.dumps({"extensions": {
                "env": "PROTEUS_TEST_EXTENSIONS", "local": "sibling", "marker": "Cargo.toml",
                "rev": "development-branch",
            }}))
            with (patch.object(sources, "ROOT", root),
                  patch.dict(os.environ, {"PROTEUS_TEST_EXTENSIONS": str(local)}),
                  patch.object(subprocess, "run") as git):
                self.assertEqual(sources.resolve("extensions"), local)
            git.assert_not_called()

    def test_pinned_cached_source_does_not_inspect_the_development_sibling(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            checkout = root / "build/sources/extensions"
            checkout.mkdir(parents=True)
            sibling = root / "development-sibling"
            sibling.symlink_to(sibling.name)
            revision = "1" * 40
            (root / "repositories.json").write_text(json.dumps({"extensions": {
                "env": "PROTEUS_TEST_EXTENSIONS",
                "local": sibling.name,
                "marker": "Cargo.toml",
                "rev": revision,
            }}))
            with (
                patch.object(sources, "ROOT", root),
                patch.object(Path, "resolve", autospec=True, side_effect=Path.resolve) as resolve,
                patch.object(subprocess, "run", side_effect=[
                    subprocess.CompletedProcess([], 0, stdout=os.fsencode(checkout) + b"\n"),
                    subprocess.CompletedProcess([], 0, stdout=b"commit\n"),
                    subprocess.CompletedProcess([], 0),
                ]) as git,
                patch.object(subprocess, "check_output", return_value=b"") as status,
                patch.dict(os.environ, {"PROTEUS_TEST_EXTENSIONS": str(root / "override")}),
            ):
                self.assertEqual(sources.resolve("extensions", pinned=True), checkout)

        self.assertEqual(resolve.call_args_list, [call(checkout), call(checkout)])
        status.assert_called_once_with(
            ["git", "status", "--porcelain", "-z", "--no-renames", "--untracked-files=no"], cwd=checkout)
        self.assertEqual(git.call_args_list, [
            call(["git", "rev-parse", "--show-toplevel"], cwd=checkout,
                 stdout=subprocess.PIPE, stderr=subprocess.DEVNULL),
            call(["git", "cat-file", "-t", revision], cwd=checkout,
                 stdout=subprocess.PIPE, stderr=subprocess.DEVNULL),
            call(["git", "checkout", "--detach", revision], cwd=checkout,
                 check=True, stdout=subprocess.DEVNULL),
        ])

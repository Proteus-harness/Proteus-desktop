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
                patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0)) as git,
                patch.object(subprocess, "check_output", return_value="") as status,
                patch.dict(os.environ, {"PROTEUS_TEST_EXTENSIONS": str(root / "override")}),
            ):
                self.assertEqual(sources.resolve("extensions", pinned=True), checkout)

        resolve.assert_not_called()
        status.assert_called_once_with(
            ["git", "status", "--porcelain", "--untracked-files=no"], cwd=checkout, text=True)
        self.assertEqual(git.call_args_list, [
            call(["git", "cat-file", "-e", revision + "^{commit}"], cwd=checkout,
                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL),
            call(["git", "checkout", "--detach", revision], cwd=checkout,
                 check=True, stdout=subprocess.DEVNULL),
        ])

"""Test the shared source inventory through both real portable installers."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import portable
import portable_modules


class TrackedSourcesTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="portable tracked sources ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        # The real installer calls git ls-files itself. Isolate it as well as
        # fixture setup from the caller's index, repository and Git configuration.
        git_env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        git_env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                       GIT_CEILING_DIRECTORIES=str(self.root))
        self.enterContext(patch.dict(os.environ, git_env, clear=True))
        self.core = self.root / "core"
        self.modules = self.root / "modules"
        self.stage = self.root / "stage"
        self.build = self.root / "fake-built-core"
        self.build.write_bytes(b"fixture binary")
        for repo in (self.core, self.modules):
            repo.mkdir()
            self.git(repo, "init", "--template=", "-q")
            (repo / "LICENSE").write_text(repo.name)

    @staticmethod
    def git(repo, *args):
        subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True)

    @staticmethod
    def put(root, path, data, mode=0o644):
        file = root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(data)
        file.chmod(mode)
        return file

    def install_core(self):
        with patch.object(portable, "build_binary", return_value=self.build):
            portable.install_core(self.stage, self.core, [])

    def test_real_installers_copy_current_tracked_bytes_and_modes_only(self):
        config = "configs/nested/space ☕\nfixture.toml"
        contents = self.put(self.core, config, b"index revision")
        self.git(self.core, "add", "--", config)
        contents.write_bytes(b"current worktree")
        contents.chmod(0o755)
        self.put(self.core, "configs/untracked.toml", b"not for portable")
        self.put(self.stage, "share/configs/obsolete.toml", b"previous package")
        self.install_core()
        self.assertEqual((self.stage / "share" / config).read_bytes(), b"current worktree")
        self.assertEqual((self.stage / "share" / config).stat().st_mode & 0o777, 0o755)
        self.assertFalse((self.stage / "share/configs/untracked.toml").exists())
        self.assertFalse((self.stage / "share/configs/obsolete.toml").exists())

        sdk = "examples/modules/hook-process"
        adapter = "hook/claude-command-hooks"
        worker = b"// inert fixture"
        pin = json.dumps({"sha256": {"worker.mjs": hashlib.sha256(worker).hexdigest()}}).encode()
        self.put(self.core, f"{sdk}/worker.mjs", worker)
        self.put(self.modules, f"{adapter}/sdk-pin.json", pin)
        self.put(self.modules, f"{adapter}/inspect.mjs", b"// inert fixture")
        self.put(self.modules, f"{adapter}/untracked.txt", b"not for portable")
        self.git(self.core, "add", "--", sdk)
        self.git(self.modules, "add", "--", f"{adapter}/sdk-pin.json", f"{adapter}/inspect.mjs")
        portable_modules.assemble(self.core, self.modules, self.stage)
        self.assertEqual((self.stage / "share/modules/hook-process/worker.mjs").read_bytes(), worker)
        self.assertEqual((self.stage / "share/modules/hook-process/LICENSE").read_text(), "core")
        self.assertEqual((self.stage / "share/modules/claude-command-hooks/LICENSE").read_text(), "modules")
        self.assertFalse((self.stage / "share/modules/claude-command-hooks/untracked.txt").exists())
        self.assertTrue((self.stage / "bin/proteus-hook-worker").stat().st_mode & 0o111)

        (self.core / sdk / "worker.mjs").write_bytes(b"pin mismatch")
        with self.assertRaisesRegex(SystemExit, "Portable hook SDK pin mismatch"):
            portable_modules.assemble(self.core, self.modules, self.stage)

    @unittest.skipUnless(sys.platform.startswith("linux"), "raw Linux filesystem name")
    def test_core_preserves_tracked_config_filename_bytes(self):
        raw_name = b"profile-\xff.toml"
        name = Path("configs") / os.fsdecode(raw_name)
        contents = b"fixture config"
        self.put(self.core, name, contents, mode=0o640)
        self.git(self.core, "add", "--", name)
        self.install_core()

        installed, = (self.stage / "share/configs").iterdir()
        self.assertEqual(os.fsencode(installed.name), raw_name)
        self.assertEqual(installed.read_bytes(), contents)
        self.assertEqual(installed.stat().st_mode & 0o777, 0o640)

    def test_core_may_have_no_configs_but_hook_inventory_is_required(self):
        self.install_core()
        self.assertTrue((self.stage / "bin/proteus").is_file())
        self.assertFalse((self.stage / "share/configs").exists())
        with self.assertRaisesRegex(SystemExit, "No tracked module sources"):
            portable_modules.assemble(self.core, self.modules, self.stage)


if __name__ == "__main__":
    unittest.main()

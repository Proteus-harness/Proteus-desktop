"""Test the shared source inventory through both real portable installers."""
import hashlib
import json
import os
import shutil
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

from _fixture_source import isolated_git_root
import portable
import portable_modules


class TrackedSourcesTests(unittest.TestCase):
    def setUp(self):
        self.root = isolated_git_root(self, "portable tracked sources ")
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
            portable.install_core(self.stage, self.core, [], None)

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
        for name in ("entry.mjs", "config.mjs", "matcher.mjs", "sdk.mjs"):
            self.put(self.modules, f"{adapter}/src/{name}", b"// inert adapter file")
        self.git(self.modules, "add", "--", f"{adapter}/src")
        fixture = "tests/fixtures/worker-wire.mjs"
        self.put(self.modules, f"{adapter}/tests/worker.test.mjs", b"// uses worker-wire")
        self.put(self.modules, fixture, b"// shared wire")
        self.put(self.modules, "tests/fixtures/unrelated.mjs", b"// unrelated")
        self.put(self.modules, f"{adapter}/untracked.txt", b"not for portable")
        self.git(self.core, "add", "--", sdk)
        self.git(self.modules, "add", "--", f"{adapter}/sdk-pin.json", f"{adapter}/inspect.mjs")
        self.git(self.modules, "add", "--", f"{adapter}/tests", "tests/fixtures")
        portable_modules.assemble(self.core, self.modules, self.stage)
        portable_modules.verify_hooks(self.stage, required=True)
        self.assertEqual((self.stage / "share" / fixture).read_bytes(), b"// shared wire")
        self.assertFalse((self.stage / "share/tests/fixtures/unrelated.mjs").exists())
        self.assertEqual((self.stage / "share/modules/hook-process/worker.mjs").read_bytes(), worker)
        self.assertEqual((self.stage / "share/modules/hook-process/LICENSE").read_text(), "core")
        self.assertEqual((self.stage / "share/modules/claude-command-hooks/LICENSE").read_text(), "modules")
        self.assertFalse((self.stage / "share/modules/claude-command-hooks/untracked.txt").exists())
        self.assertTrue((self.stage / "bin/proteus-hook-worker").stat().st_mode & 0o111)

        (self.core / sdk / "worker.mjs").write_bytes(b"pin mismatch")
        portable_modules.assemble(self.core, self.modules, self.stage)
        with self.assertRaisesRegex(SystemExit, "Portable hook SDK pin mismatch"):
            portable_modules.verify_hooks(self.stage, required=True)

    def test_unmerged_index_stages_copy_the_current_worktree_file_once(self):
        name = "configs/in-progress.toml"
        current = self.put(self.core, name, b"local resolution before git add", mode=0o640)
        # A normal unresolved merge has up to three index entries for one name.
        entries = []
        for stage, content in enumerate((b"base", b"ours", b"theirs"), start=1):
            oid = subprocess.check_output(["git", "hash-object", "-w", "--stdin"],
                                          cwd=self.core, input=content).strip()
            entries.append(b"100644 " + oid + f" {stage}\t{name}\n".encode())
        subprocess.run(["git", "update-index", "--index-info"], cwd=self.core,
                       input=b"".join(entries), check=True)

        with patch.object(shutil, "copy2", wraps=shutil.copy2) as copy:
            self.install_core()
        destination = self.stage / "share" / name
        self.assertEqual(sum(call.args == (current, destination) for call in copy.call_args_list), 1)
        self.assertEqual(destination.read_bytes(), current.read_bytes())
        self.assertEqual(destination.stat().st_mode & 0o777, 0o640)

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

    def test_reused_hook_fixture_cannot_write_through_a_link_outside_the_stage(self):
        self.put(self.modules, "hook/claude-command-hooks/tests/worker.test.mjs", b"// worker")
        self.put(self.modules, "tests/fixtures/worker-wire.mjs", b"// wire")
        self.git(self.modules, "add", "--", "hook", "tests")
        (self.stage / "share").mkdir(parents=True)
        outside = self.root / "outside"
        outside.mkdir()
        (self.stage / "share/tests").symlink_to(outside, target_is_directory=True)
        with self.assertRaisesRegex(SystemExit, "Unexpected link in portable hook fixture path"):
            portable_modules.assemble(self.core, self.modules, self.stage)
        self.assertEqual(list(outside.iterdir()), [])

    def test_hook_launcher_requires_files_copied_from_the_index(self):
        sdk, adapter = "examples/modules/hook-process", "hook/claude-command-hooks"
        worker = b"// inert worker"
        self.put(self.core, f"{sdk}/worker.mjs", worker)
        self.put(self.modules, f"{adapter}/sdk-pin.json",
                 json.dumps({"sha256": {"worker.mjs": hashlib.sha256(worker).hexdigest()}}).encode())
        self.put(self.modules, f"{adapter}/inspect.mjs", b"// untracked inspector")
        self.git(self.core, "add", "--", sdk)
        self.git(self.modules, "add", "--", f"{adapter}/sdk-pin.json")

        with self.assertRaisesRegex(SystemExit, "proteus-claude-hooks-inspect requires packaged file"):
            portable_modules.assemble(self.core, self.modules, self.stage)
        self.assertFalse((self.stage / "bin/proteus-claude-hooks-inspect").exists())

        self.git(self.modules, "add", "--", f"{adapter}/inspect.mjs")
        portable_modules.assemble(self.core, self.modules, self.stage)
        self.assertTrue((self.stage / "bin/proteus-claude-hooks-inspect").is_file())

    def test_hook_launcher_rejects_a_directory_as_its_worker(self):
        self.put(self.stage, "share/modules/hook-process/worker.mjs/README", b"fixture")
        with self.assertRaisesRegex(SystemExit, "proteus-hook-worker requires packaged file"):
            portable_modules.install_launcher(self.stage, "proteus-hook-worker",
                                              "share/modules/hook-process/worker.mjs")
        self.assertFalse((self.stage / "bin/proteus-hook-worker").exists())

if __name__ == "__main__":
    unittest.main()

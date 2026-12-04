"""Compare source records with the prior exact Git checkout checks."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from release_metadata import source_record


class SourceRecordTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="proteus-provenance-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        git_env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        git_env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                       GIT_CEILING_DIRECTORIES=str(self.root))
        self.enterContext(patch.dict(os.environ, git_env, clear=True))

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root).strip()

    def initialize(self, object_format="sha1"):
        self.git("init", "-q", "--template=", f"--object-format={object_format}")
        name = "# branch.oid " + "0" * 40
        (self.root / name).write_bytes(b"tracked source")
        (self.root / ".gitignore").write_text("scratch/\n")
        self.git("add", ".")
        self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "commit", "-qm", "base")
        self.revision = self.git("rev-parse", "HEAD").decode("ascii")
        return name

    def assert_status(self, *, dirty):
        expected = {"repository": "https://github.com/Proteus-harness/Proteus-core.git",
                    "commit": self.revision, "dirty": dirty}
        self.assertEqual(bool(self.git("status", "--porcelain", "--untracked-files=normal")), dirty)
        self.assertEqual(source_record("Proteus-core", self.root), expected)

    def test_clean_detached_and_dirty_checkout_records(self):
        name = self.initialize()
        self.assert_status(dirty=False)
        self.git("checkout", "-q", "--detach", "HEAD")
        (self.root / "scratch").mkdir()
        (self.root / "scratch/ignored").touch()
        self.assert_status(dirty=False)
        (self.root / "untracked\nname").touch()
        self.assert_status(dirty=True)
        (self.root / "untracked\nname").unlink()
        self.git("mv", "--", name, "renamed\nname")
        self.assert_status(dirty=True)

    def test_sha256_checkout_keeps_full_revision(self):
        self.initialize("sha256")
        self.assert_status(dirty=False)
        self.assertEqual(len(self.revision), 64)

    def test_unborn_repository_is_rejected(self):
        self.git("init", "-q", "--template=")
        with self.assertRaises(subprocess.CalledProcessError) as failed:
            source_record("Proteus-core", self.root)
        self.assertEqual(failed.exception.cmd, ["git", "rev-parse", "HEAD"])


if __name__ == "__main__":
    unittest.main()

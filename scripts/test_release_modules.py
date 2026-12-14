"""Standalone releases reuse portable workers, manifests and nested notices."""
import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest

from release_archive import linux_archive_stem
from release_modules import package_modules


class ReleaseModulesTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.bundle = self.root / "portable.tar.gz"
        self.version = "0.2.1"
        self.files = {
            "bin/proteus": b"core",
            "share/modules/hook-process/worker.mjs": b"sdk",
        }
        for name in ("hook-pack", "hook-pack-extra"):
            command = f"bin/proteus-{name}-module"
            self.files[command] = name.encode()
            self.files[f"share/modules/{name}/module.json"] = json.dumps({
                "id": name, "version": self.version, "command": [command],
                "sha256": hashlib.sha256(self.files[command]).hexdigest(),
            }).encode()
            self.files[f"share/modules/{name}/licenses/upstream/LICENSE"] = b"notice"

    def package(self):
        with tarfile.open(self.bundle, "w:gz") as tar:
            for path, content in self.files.items():
                info = tarfile.TarInfo(f"Proteus/{path}")
                info.mode = 0o755 if path.startswith("bin/") else 0o644
                info.size = len(content)
                tar.addfile(info, io.BytesIO(content))
        return package_modules(self.bundle, self.root, self.version)

    def test_each_package_contains_exactly_its_worker_and_resources(self):
        paths = self.package()
        self.assertEqual(len(paths), 2)
        for path, name in zip(paths, ("hook-pack", "hook-pack-extra"), strict=True):
            stem = linux_archive_stem(f"Proteus-module-{name}", self.version)
            self.assertEqual(path, self.root / f"{stem}.tar.gz")
            command = f"bin/proteus-{name}-module"
            expected = {f"Proteus/{k}": v for k, v in self.files.items()
                        if k == command or k.startswith(f"share/modules/{name}/")}
            with tarfile.open(path) as tar:
                self.assertEqual({m.name: tar.extractfile(m).read() for m in tar}, expected)
                self.assertEqual(tar.getmember(f"Proteus/{command}").mode, 0o755)
        before = [p.read_bytes() for p in paths]
        self.assertEqual([p.read_bytes() for p in self.package()], before)

    def test_incomplete_or_changed_workers_block_release(self):
        worker = "bin/proteus-hook-pack-module"
        self.files[worker] = b"changed"
        with self.assertRaisesRegex(SystemExit, "Invalid module executable"):
            self.package()
        del self.files[worker]
        with self.assertRaisesRegex(SystemExit, "Missing module executables"):
            self.package()

    def test_wrong_version_or_unsafe_resource_blocks_release(self):
        self.version = "0.3.0"
        with self.assertRaisesRegex(SystemExit, "version"):
            self.package()
        self.version = "0.2.1"
        self.files["share/modules/hook-pack/../other"] = b"other"
        with self.assertRaisesRegex(SystemExit, "Invalid module file"):
            self.package()

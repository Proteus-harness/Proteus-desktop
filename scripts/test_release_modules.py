"""Standalone releases reuse portable workers, manifests and nested notices."""
import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from release_archive import linux_archive_stem
from release_modules import split_release


class ReleaseModulesTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.bundle = self.root / "portable.tar.gz"
        self.version = "0.2.1"
        (self.root / "Cargo.toml").write_text(f'[workspace.metadata.proteus]\nrelease-version="{self.version}"\n')
        self.catalog = self.root / "proteus-catalog.json"
        self.entries = [{"id": name, "kind": "process_module", "version": self.version}
                        for name in ("hook-pack", "hook-pack-extra")]
        self.catalog.write_text(json.dumps({"format": 1, "entries": self.entries}))
        self.files = {
            "bin/proteus": b"core",
            "bin/proteus-tui": b"tui",
            "share/configs/config.toml": b"config",
            "share/install.py": b"install",
            "share/release-sources.json": b"{}",
            "share/modules/hook-process/worker.mjs": b"sdk",
        }
        for entry in self.entries:
            name = entry["id"]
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
        cli, modules = split_release(self.bundle, self.root, self.version, modules_source=self.root)
        with tarfile.open(cli) as tar:
            self.assertEqual({m.name: tar.extractfile(m).read() for m in tar},
                             {f"Proteus/{k}": v for k, v in self.files.items()})
        return modules

    def test_release_uses_catalog_package_version_not_bundle_tag(self):
        path = "share/modules/hook-pack/module.json"
        module = json.loads(self.files[path])
        module["version"] = "0.1.7-alpha.2+local.5"
        self.files[path] = json.dumps(module).encode()
        with self.assertRaisesRegex(SystemExit, "hook-pack: catalog version .*module.json version"):
            self.package()
        self.entries[0]["version"] = module["version"]
        self.catalog.write_text(json.dumps({"format": 1, "entries": self.entries}))
        archive = self.package()[0]
        self.assertIn(f"-{self.version}-linux-", archive.name)
        with tarfile.open(archive) as tar:
            self.assertEqual(tar.extractfile("Proteus/" + path).read(), self.files[path])

    def test_each_package_contains_exactly_its_worker_and_resources(self):
        self.files["share/modules/hook-pack/licenses/имя/LICENSE"] = b"nested"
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

    def test_split_streams_workers_and_preserves_out_of_order_raw_manifests(self):
        worker = "bin/proteus-hook-pack-module"
        manifest = "share/modules/hook-pack/module.json"
        data = b"content" * 150_000
        self.files[worker] = data
        spec = json.loads(self.files[manifest])
        spec["sha256"] = hashlib.sha256(data).hexdigest()
        self.files[manifest] = b"  " + json.dumps(spec, indent=3).encode() + b"\r\n"
        self.files = dict(reversed(self.files.items()))
        with patch.object(tarfile, "open", wraps=tarfile.open) as opened:
            paths = self.package()
        cli = self.root / (linux_archive_stem("Proteus-cli", self.version) + ".tar.gz")
        self.assertEqual([c.args[0] for c in opened.call_args_list if c.args[1:] == ("r:gz",)],
                         [self.bundle, cli])
        with tarfile.open(paths[0]) as tar:
            self.assertEqual(tar.extractfile("Proteus/" + worker).read(), data)
            self.assertEqual(tar.extractfile("Proteus/" + manifest).read(), self.files[manifest])

    def test_missing_cli_entry_precedes_malformed_or_oversized_manifest(self):
        path = "share/modules/hook-pack/module.json"
        self.files[path] = b" " * (128 * 1024 + 1)
        with self.assertRaisesRegex(SystemExit, "Invalid module manifest"):
            self.package()
        del self.files["bin/proteus-tui"]
        for invalid in (b"not json", b" " * (128 * 1024 + 1)):
            self.files[path] = invalid
            with self.assertRaisesRegex(SystemExit, "Incomplete CLI package"):
                self.package()

    def test_complete_but_wrong_module_set_rejected_before_standalone_archives(self):
        self.entries[1]["id"] = "missing-worker"
        self.catalog.write_text(json.dumps({"format": 1, "entries": self.entries}))
        with self.assertRaisesRegex(SystemExit, "inventory differs: missing=.*missing-worker.*extra=.*hook-pack-extra"):
            self.package()
        self.assertFalse(list(self.root.glob("Proteus-module-*.tar.gz")))

    def test_invalid_or_outdated_source_catalog_blocks_release(self):
        for entries in ([], [*self.entries, self.entries[0]], [{**self.entries[0], "version": "0.1.0"}]):
            with self.subTest(entries=entries), self.assertRaisesRegex(SystemExit, "Invalid release module catalog"):
                self.catalog.write_text(json.dumps({"format": 1, "entries": entries}))
                self.package()
        self.catalog.unlink()
        with self.assertRaisesRegex(SystemExit, "Invalid release module catalog"):
            self.package()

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
        for path in ("../other", "nested/.git/HEAD", "invalid-\udcfe", "имя\nстрока"):
            key = f"share/modules/hook-pack/{path}"
            self.files[key] = b"other"
            with self.subTest(path=path), self.assertRaisesRegex(SystemExit, "Invalid module file"):
                self.package()
            del self.files[key]

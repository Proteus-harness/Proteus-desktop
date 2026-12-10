"""Check SVG comparison provenance with inert manifest bytes."""
import hashlib
import importlib.util
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

PIL_AVAILABLE = importlib.util.find_spec("PIL") is not None


@unittest.skipUnless(PIL_AVAILABLE, "Pillow is required to load the comparison tool")
class CompareManifestTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        source = Path(__file__).with_name("tools") / "compare.py"
        spec = importlib.util.spec_from_file_location("svg_compare_manifest", source)
        cls.compare = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.compare)

    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.manifest = self.root / "extensions/memory-svg/extension.json"
        self.manifest.parent.mkdir(parents=True)

    def save(self, data):
        self.manifest.write_bytes(data)
        return {"extension_manifest_sha256": hashlib.sha256(data).hexdigest()}

    def test_hash_and_decoding_use_one_read(self):
        manifest = {"name": "Тест", "command": ["python", "renderer.py", str(self.root / "rendered.jsonl")]}
        raw = (json.dumps(manifest, indent=2) + "\n").replace("\n", "\r\n").encode("ascii")
        report = self.save(raw)
        open_path = io.open
        reads = []

        def observe(path, *args, **kwargs):
            if path == self.manifest:
                reads.append(path)
            return open_path(path, *args, **kwargs)

        with patch.object(io, "open", side_effect=observe):
            result = self.compare.normalized_manifest(self.root, report)
        self.assertEqual(
            result, {**manifest, "command": ["python", "renderer.py", "<run>/rendered.jsonl"]},
        )
        self.assertEqual(reads, [self.manifest])
        self.assertEqual(self.manifest.read_bytes(), raw)

    def test_hash_mismatch_wins_over_invalid_json(self):
        self.save(b"not a manifest")
        with self.assertRaisesRegex(ValueError, "Installed manifest hash changed"):
            self.compare.normalized_manifest(self.root, {"extension_manifest_sha256": "0" * 64})
        report = self.save(b"not a manifest")
        with self.assertRaises(json.JSONDecodeError):
            self.compare.normalized_manifest(self.root, report)

    def test_hash_valid_does_not_waive_receipt_destination(self):
        report = self.save(b'{"command": ["python", "renderer.py", "wrong.jsonl"]}')
        with self.assertRaisesRegex(ValueError, "Unexpected renderer receipt destination"):
            self.compare.normalized_manifest(self.root, report)


if __name__ == "__main__":
    unittest.main()

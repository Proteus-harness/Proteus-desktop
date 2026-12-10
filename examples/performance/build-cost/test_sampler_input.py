"""The build-cost runner must sample with the requested Core checkout."""
import hashlib
import importlib
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import run


class SamplerInputTests(unittest.TestCase):
    def test_missing_or_shadowed_sampler_is_not_used(self):
        with tempfile.TemporaryDirectory() as temporary, patch.dict(sys.modules):
            sys.modules.pop("proc_sampler", None)
            root = Path(temporary)
            selected = root / "core/examples/performance/common/proc_sampler.py"
            other = root / "proc_sampler.py"
            other.write_text("TAG = 'ambient'\n")
            selected.parent.mkdir(parents=True)
            with patch.object(sys, "path", [str(selected.parent), str(root), *sys.path]):
                with self.assertRaisesRegex(SystemExit, "--core-source"):
                    run.sampler_record(root / "core")
                selected.write_bytes(b"TAG = 'selected'\n")
                importlib.invalidate_caches()
                self.assertEqual(run.sampler_record(root / "core"), {
                    "path": str(selected), "source_sha256": hashlib.sha256(selected.read_bytes()).hexdigest(),
                })
                self.assertEqual(importlib.import_module("proc_sampler").TAG, "selected")
            with patch.object(sys, "path", [str(root), str(selected.parent), *sys.path]):
                sys.modules.pop("proc_sampler")
                with self.assertRaisesRegex(SystemExit, "--core-source"):
                    run.sampler_record(root / "core")

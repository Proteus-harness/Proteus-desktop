"""Exercise smoke summary formatting without running the Portable probe."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import smoke_portable


class ReleaseSmokeReportTests(unittest.TestCase):
    def test_pass_summary_exposes_the_scope_written_to_json(self):
        report = {"status": "passed", "checks": ["one", "two"],
                  "scope": "synthetic fixture; no native window"}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive, extensions, output = (root / name for name in
                                            ("fixture.tar.gz", "extensions", "reports/smoke.json"))
            stdout = io.StringIO()
            with (
                patch.object(smoke_portable, "probe", return_value=report) as probe,
                patch.object(sys, "argv", ["smoke_portable.py", str(archive), "--extensions-source",
                                          str(extensions), "--report", str(output)]),
                redirect_stdout(stdout),
            ):
                smoke_portable.main()

            probe.assert_called_once_with(archive.resolve(), extensions.resolve())
            self.assertEqual(json.loads(output.read_text()), report)
            self.assertIn("PASS: 2 relocated portable checks", stdout.getvalue())
            self.assertIn(report["scope"], stdout.getvalue())

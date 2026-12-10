"""Exercise smoke summary formatting without running the Portable probe."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch
from urllib.error import HTTPError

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


class SmokeRequestsTests(unittest.TestCase):
    def test_probe_reuses_one_direct_client_without_carrying_auth_between_requests(self):
        client = Mock()
        origin = "http://127.0.0.1:1234"
        error = HTTPError(origin + "/sessions", 401, "unauthorized", {}, None)
        client.open.side_effect = [io.BytesIO(b'{"ok":true}'), error, io.BytesIO()]
        with patch.object(smoke_portable.urllib.request, "build_opener", return_value=client) as build:
            request = smoke_portable.requests_to(origin, "fixture-token")
            self.assertEqual(request("/resume", {"id": "fixture"}), {"ok": True})
            with self.assertRaises(HTTPError) as caught:
                request("/sessions", authenticated=False)
            self.assertIs(caught.exception, error)
            self.assertIsNone(request("/health", authenticated=False))

        build.assert_called_once()
        self.assertEqual(build.call_args.args[0].proxies, {})
        first, second, third = client.open.call_args_list
        self.assertEqual([call.kwargs for call in (first, second, third)], [{"timeout": 30}] * 3)
        resume, sessions, health = (call.args[0] for call in (first, second, third))
        self.assertEqual([req.full_url for req in (resume, sessions, health)],
                         [origin + path for path in ("/resume", "/sessions", "/health")])
        self.assertEqual([req.get_method() for req in (resume, sessions, health)], ["POST", "GET", "GET"])
        self.assertEqual(json.loads(resume.data), {"id": "fixture"})
        self.assertEqual([req.get_header("Content-type") for req in (resume, sessions, health)],
                         ["application/json"] * 3)
        self.assertEqual(resume.get_header("Authorization"), "Bearer fixture-token")
        self.assertIsNone(sessions.get_header("Authorization"))
        self.assertIsNone(health.get_header("Authorization"))

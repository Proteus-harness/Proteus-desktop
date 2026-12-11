"""Exercise smoke summary formatting without running the Portable probe."""
from contextlib import redirect_stdout
import io
import json
import os
import os
from pathlib import Path
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch
from urllib.error import HTTPError

import smoke_portable


class SmokeReadinessDeadlineTests(unittest.TestCase):
    def test_partial_record_never_outlives_its_deadline(self):
        reader, writer = os.pipe()
        with os.fdopen(reader, encoding="utf-8") as stream, os.fdopen(writer, "wb", buffering=0) as source:
            source.write(b'{"type":')
            # A regression to blocking readline must fail this test, not hang it.
            stop = threading.Timer(0.5, source.close)
            stop.start()
            try:
                with self.assertRaisesRegex(RuntimeError, "readiness timeout: staged.log"):
                    smoke_portable._read_ready_line(stream, Path("staged.log"), timeout=0.05)
            finally:
                stop.cancel()
                stop.join()


class ReleaseSmokeReportTests(unittest.TestCase):
    def test_wire_probe_accepts_falsey_json_but_not_empty_or_truncated_output(self):
        smoke_portable.check_wire_output('  \r\nnull\nfalse\n0\n{}\n')
        with self.assertRaisesRegex(AssertionError, "no JSON reports"):
            smoke_portable.check_wire_output('  \r\n\t')
        with self.assertRaises(json.JSONDecodeError):
            smoke_portable.check_wire_output('{}\n[')

    def test_relocated_extension_inventory_must_match_the_full_source_selection(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            installed = root / "installed"
            for directory in (root / "packages", installed):
                for name in ("one", "two"):
                    (directory / name).mkdir(parents=True)
                    (directory / name / "extension.json").write_text("{}")
            # Ancillary directories without a package manifest aren't shipped.
            (root / "packages/docs").mkdir()
            smoke_portable.verify_extension_inventory(root, installed)
            (installed / "one/extension.json").unlink()
            with self.assertRaisesRegex(SystemExit, r"missing=\['one'\]"):
                smoke_portable.verify_extension_inventory(root, installed)
            (installed / "two").rename(installed / "unexpected")
            with self.assertRaisesRegex(SystemExit, r"extra=\['unexpected'\]"):
                smoke_portable.verify_extension_inventory(root, installed)
            with self.assertRaises(SystemExit):
                smoke_portable.verify_extension_inventory(root / "absent", root / "empty")

    def test_empty_extension_source_never_selects_the_current_directory(self):
        for override, option in (("", []), ("/valid", ["--extensions-source", ""])):
            with self.subTest(option=option), \
                 patch.dict(os.environ, {"PROTEUS_EXTENSIONS_SOURCE": override}), \
                 patch.object(sys, "argv", ["smoke_portable.py", "archive", *option]), \
                 patch.object(smoke_portable, "probe") as probe:
                with self.assertRaisesRegex(SystemExit, "is empty"):
                    smoke_portable.main()
                probe.assert_not_called()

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

    def test_menu_fields_belong_to_the_main_group_at_the_relocated_path(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            entry = root / "fixture.desktop"
            launcher = root / "50%\\tool\u2028folder" / "proteus-native"
            target = str(launcher).replace("\\", "\\\\")
            valid = f"TryExec={target}\nIcon=fixture\n"
            entry.write_text("[Desktop Entry]\n" + valid)
            smoke_portable.verify_menu_entry(entry, launcher, "fixture")
            for group in ("Desktop Action Other", "DEFAULT"):
                entry.write_text(f"[Desktop Entry]\nName=fixture\n[{group}]\n" + valid)
                with self.subTest(group=group), self.assertRaisesRegex(AssertionError, "Wrong TryExec or Icon"):
                    smoke_portable.verify_menu_entry(entry, launcher, "fixture")

    def test_write_failure_keeps_previous_report_visible_and_cleans_staging(self):
        report = {"status": "passed", "checks": ["new"], "scope": "fixture"}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            output = root / "current.json"
            old = '{"status":"passed","checks":["previous"]}\n'
            output.write_text(old)
            output.chmod(0o640)
            alias = root / "alias.json"
            alias.symlink_to(output.name)
            during = []
            write = Path.write_text

            def interrupted(path, data, *args, **kwargs):
                write(path, data[:6], *args, **kwargs)
                during.append(output.read_text())
                raise OSError("fixture: write interrupted")

            argv = ["smoke_portable.py", "unused.tar.gz", "--report", str(alias)]
            with patch.object(smoke_portable, "probe", return_value=report), patch.object(sys, "argv", argv):
                with patch.object(Path, "write_text", interrupted), self.assertRaisesRegex(OSError, "interrupted"):
                    smoke_portable.main()
                self.assertEqual(during, [old])
                self.assertEqual(output.read_text(), old)
                self.assertEqual(set(root.iterdir()), {alias, output})
                with redirect_stdout(io.StringIO()):
                    smoke_portable.main()
            self.assertTrue(alias.is_symlink())
            self.assertEqual(json.loads(alias.read_text()), report)
            self.assertEqual(output.stat().st_mode & 0o777, 0o640)


class SmokeVersionTests(unittest.TestCase):
    def test_compare_release_field_not_a_prefix_suffix_or_revision(self):
        for label in ("proteus", "Proteus native"):
            for expected, actual in (
                ("0.1.0-alpha.3", "0.1.0-alpha.30"),
                ("0.1.0", "0.1.0-alpha.3"),
                ("1.2.3", "11.2.3"),
            ):
                with self.subTest(label=label, expected=expected, actual=actual):
                    smoke_portable.check_release_version(f"{label} {expected} (abc123)\n", expected)
                    with self.assertRaises(AssertionError):
                        smoke_portable.check_release_version(f"{label} {actual} ({expected})\n", expected)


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


class SmokeJournalSnapshotTests(unittest.TestCase):
    def test_exact_and_append_after_prefix_across_chunk_boundaries(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "journal.jsonl"
            for length in (0, 1, 65535, 65536, 65537, 131074):
                original = (bytes(range(256)) * (1 + length // 256))[:length]
                cases = [original, original[:-1], original + b"x", original + b"x" * 70000]
                for offset in (0, 65535, 65536, length - 1):
                    if 0 <= offset < length:
                        changed = bytearray(original)
                        changed[offset] ^= 1
                        cases.append(bytes(changed) + b"x")
                for candidate in cases:
                    path.write_bytes(candidate)
                    for appended in (False, True):
                        with self.subTest(length=length, size=len(candidate), appended=appended):
                            expected = (candidate.startswith(original) and len(candidate) > length
                                        if appended else candidate == original)
                            self.assertEqual(smoke_portable.matches_journal(path, original, appended=appended),
                                             expected)

    def test_unreadable_suffix_still_fails_when_growth_is_expected(self):
        class Interrupted(io.BytesIO):
            def read(self, size=-1):
                if self.tell() >= 3:
                    raise OSError("fixture interrupted suffix")
                return super().read(size)

        journal = Mock()
        journal.open.return_value = Interrupted(b"abcde")
        with self.assertRaisesRegex(OSError, "interrupted suffix"):
            smoke_portable.matches_journal(journal, b"ab", appended=True)

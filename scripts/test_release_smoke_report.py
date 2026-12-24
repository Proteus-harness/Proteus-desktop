"""Exercise smoke summary formatting without running the Portable probe."""
from contextlib import redirect_stdout
from contextlib import closing, nullcontext
import hashlib
import io
import json
import os
import shutil
import subprocess
from pathlib import Path
import sys
import tarfile
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch
from urllib.error import HTTPError

from release_archive import open_archive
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


class SmokeLogTailTests(unittest.TestCase):
    def test_utf8_failure_tail_reads_only_the_end_of_a_long_log(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "startup.log"
            data = ("prefix: still starting\n".encode() * 300_000
                    + "界🙂\r\n".encode() * 6_000 + b"last: \xff\rfailure")
            path.write_bytes(data)
            with path.open(encoding="utf-8", errors="replace") as opened:
                real_tail = opened.read()[-smoke_portable.DIAGNOSTIC_CHARS:]
                opened.seek(0)
                buffer = Mock(wraps=opened.buffer)
                stream = Mock(wraps=opened, buffer=buffer, encoding=opened.encoding)
                with patch.object(Path, "open", return_value=nullcontext(stream)):
                    self.assertEqual(smoke_portable.log_tail(path), real_tail)
            self.assertEqual(stream.read.call_count, 0)
            buffer.read.assert_called_once_with(4 * (smoke_portable.DIAGNOSTIC_CHARS + 1))

    def test_locale_decoder_and_universal_newlines_remain_available(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "startup.log"
            path.write_bytes(b"\xff\r\n" * 8000)
            with path.open(encoding="latin-1", errors="replace") as opened:
                with patch.object(Path, "open", return_value=nullcontext(opened)):
                    self.assertEqual(
                        smoke_portable.log_tail(path),
                        ("ÿ\n" * 8000)[-smoke_portable.DIAGNOSTIC_CHARS:],
                    )


class ReleaseArchiveDigestTests(unittest.TestCase):
    def test_ordinary_archive_sha_uses_complete_reader_capture(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "portable.tar.gz"
            body = b"ordinary portable data"
            with open_archive(archive) as tar:
                member = tarfile.TarInfo("Proteus/share/example.txt")
                member.size = len(body)
                tar.addfile(member, io.BytesIO(body))
            expected = hashlib.sha256(archive.read_bytes()).hexdigest()
            with archive.open("rb") as stream:
                captured = smoke_portable._ArchiveDigest(stream)
                with tarfile.open(archive, fileobj=captured) as tar:
                    tar.extractall(root / "relocated", filter="data")
                with patch.object(hashlib, "file_digest", wraps=hashlib.file_digest) as reread:
                    self.assertEqual(captured.sha256(), expected)
                reread.assert_not_called()
            self.assertEqual((root / "relocated/Proteus/share/example.txt").read_bytes(), body)

    def test_unread_or_rewound_unchanged_archive_keeps_raw_descriptor_fallback(self):
        with tempfile.TemporaryDirectory() as temporary:
            archive = Path(temporary) / "portable.tar.gz"
            for change in ("unread", "rewound"):
                with self.subTest(change=change):
                    data = b"original archive bytes"
                    archive.write_bytes(data)
                    with archive.open("rb") as stream:
                        captured = smoke_portable._ArchiveDigest(stream)
                        captured.read(1 if change == "unread" else -1)
                        if change == "rewound":
                            captured.seek(0)
                            captured.read(1)
                        with patch.object(hashlib, "file_digest", wraps=hashlib.file_digest) as reread:
                            self.assertEqual(captured.sha256(), hashlib.sha256(data).hexdigest())
                        reread.assert_called_once_with(stream, "sha256")


    def test_archive_rebuilt_in_place_cannot_certify_unextracted_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "portable.tar.gz"

            def save(body):
                with open_archive(archive) as tar:
                    member = tarfile.TarInfo("Proteus/share/example.txt")
                    member.size = len(body)
                    tar.addfile(member, io.BytesIO(body))

            original = b"archive actually extracted"
            save(original)
            with archive.open("rb") as stream:
                captured = smoke_portable._ArchiveDigest(stream)
                with tarfile.open(archive, fileobj=captured) as tar:
                    tar.extractall(root / "relocated", filter="data")
                save(b"different archive rebuilt in place")
                self.assertEqual((root / "relocated/Proteus/share/example.txt").read_bytes(), original)
                with self.assertRaisesRegex(RuntimeError, "Portable archive changed during extraction"):
                    captured.sha256()

    def test_archive_changed_while_fallback_hashes_is_not_certified(self):
        with tempfile.TemporaryDirectory() as temporary:
            archive = Path(temporary) / "portable.tar.gz"
            archive.write_bytes(b"original")
            file_digest = hashlib.file_digest

            def hash_then_update(stream, algorithm):
                digest = file_digest(stream, algorithm)
                archive.write_bytes(b"updated archive")
                return digest

            with archive.open("rb") as stream:
                captured = smoke_portable._ArchiveDigest(stream)
                captured.read(1)  # Force the existing full-descriptor fallback.
                with patch.object(hashlib, "file_digest", side_effect=hash_then_update):
                    with self.assertRaisesRegex(RuntimeError, "Portable archive changed during extraction"):
                        captured.sha256()


class RelocatedProfileFixtureTests(unittest.TestCase):
    def test_read_only_launcher_version_then_explicitly_seeds_relative_prompt(self):
        scripts = Path(smoke_portable.__file__).parent
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            portable = root / "relocated bundle"
            config_home = root / "isolated profile"
            share = portable / "share"
            prompt = share / "configs/prompts/codex-default.md"
            prompt.parent.mkdir(parents=True)
            prompt.write_text("Synthetic prompt.\n", encoding="utf-8")
            (share / "configs/config.toml").write_text("# synthetic profile\n")
            for filename in ("system_proxy.py", "proteus-native"):
                destination = share if filename.endswith(".py") else portable
                shutil.copy2(scripts / "portable" / filename, destination / filename)
            for filename in ("install.py", "settings-migration.py"):
                shutil.copy2(scripts / filename, share / filename)

            native = portable / "bin/proteus-native"
            native.parent.mkdir()
            native.write_text("#!/bin/sh\n[ \"$1\" = --version ] || exit 99\nprintf 'Proteus Native 0.2.2\\n'\n")
            native.chmod(0o755)
            env = {**os.environ, "HOME": str(root), "PROTEUS_CONFIG_HOME": str(config_home),
                   "http_proxy": "http://unused.invalid:9"}

            def command(args):
                return subprocess.check_output(list(map(str, args)), cwd=root, env=env,
                                               text=True, timeout=10)

            smoke_portable.check_release_version(
                command([portable / "proteus-native", "--version"]), "0.2.2")
            self.assertFalse(config_home.exists(), "version must not create profiles")

            overlay = smoke_portable.relocated_profile_fixture(portable, config_home, command)
            self.assertEqual(overlay, config_home / "configs/fixtures/release-smoke.toml")
            self.assertFalse(overlay.exists(), "the caller writes the synthetic overlay")
            inherited = overlay.parent / "../prompts/codex-default.md"
            self.assertEqual(inherited.read_bytes(), prompt.read_bytes())
            self.assertFalse((portable / "share/configs/fixtures/release-smoke.toml").exists())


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
            (root / "packages/docs/demo").mkdir(parents=True)
            (root / "packages/docs/demo/extension.json").write_text("{}")
            smoke_portable.verify_extension_inventory(root, installed)
            for filename, value in (("extension.json", '{"title":"Updated"}'), ("LICENSE-GPL", "license")):
                with self.subTest(filename=filename):
                    (root / "packages/one" / filename).write_text(value)
                    with self.assertRaisesRegex(SystemExit, "one/" + filename):
                        smoke_portable.verify_extension_inventory(root, installed)
                    (installed / "one" / filename).write_text(value)
                    smoke_portable.verify_extension_inventory(root, installed)
            (installed / ".extra").mkdir()
            hidden = installed / ".extra/extension.json"
            hidden.write_text("{}")
            with self.assertRaisesRegex(SystemExit, r"extra=\['\.extra'\]"):
                smoke_portable.verify_extension_inventory(root, installed)
            hidden.unlink()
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

    def test_hardlinked_report_keeps_the_shared_inode(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "smoke.json"
            path.write_text("old")
            alias = path.with_name("alias.json")
            alias.hardlink_to(path)
            smoke_portable.publish_report(path, {"status": "passed"})
            self.assertTrue(alias.samefile(path))
            self.assertEqual(json.loads(alias.read_text()), {"status": "passed"})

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
    def test_literal_and_chunked_records_preserve_order_and_reject_corruption(self):
        with closing(smoke_portable.sqlite3.connect(':memory:')) as db:
            db.execute('CREATE TABLE conversation_chunks (key BLOB PRIMARY KEY, body BLOB)')

            def put(data):
                key = hashlib.sha256(data).digest()
                db.execute('INSERT INTO conversation_chunks VALUES (?, ?)', (key, data))
                return key

            body = b'a' * 8192 + b'b' * 8192
            self.assertEqual(smoke_portable.conversation_body(db, bytes(48) + body), body)
            first = put(body[:8192])
            root = put(first + put(body[8192:]))
            packed = b'\x80' + bytes(47) + len(body).to_bytes(4, 'big') + b'\x01' + root
            self.assertEqual(smoke_portable.conversation_body(db, packed), body)
            db.execute('UPDATE conversation_chunks SET body=? WHERE key=?', (b'changed', first))
            with self.assertRaisesRegex(AssertionError, 'digest mismatch'):
                smoke_portable.conversation_body(db, packed)

    def test_cold_read_and_append_preserve_every_committed_record(self):
        original = [b"one", b"two"]
        for rows in (original, original[:1], original + [b"three"], [b"changed", b"two", b"three"]):
            with patch.object(smoke_portable, "conversation_records", return_value=rows):
                for appended in (False, True):
                    expected = rows == (original + [b"three"] if appended else original)
                    self.assertEqual(smoke_portable.matches_journal(None, original, appended=appended), expected)

    def test_unreadable_database_is_not_an_empty_history(self):
        with tempfile.TemporaryDirectory() as folder:
            session = Path(folder)
            (session / ".conversation").mkdir()
            (session / ".conversation/conversation.sqlite").write_bytes(b"broken")
            with self.assertRaises(smoke_portable.sqlite3.DatabaseError):
                smoke_portable.conversation_records(session)

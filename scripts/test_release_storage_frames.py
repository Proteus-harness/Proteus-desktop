"""Portable's storage check consumes UTF-8 JSONL, independent of the host locale."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from storage_compatibility import _set_mode


class StorageFrameTests(unittest.TestCase):
    def invoke(self, root, frames):
        # Emit inert Core response records (no real session, model or permission changes).
        emit = "import sys; sys.stdout.buffer.write(bytes.fromhex(sys.argv[1]))"
        return _set_mode([sys.executable, "-c", emit, frames.hex()], "plan", root, os.environ)

    def test_unicode_separators_inside_a_path_are_data(self):
        path = "/чаты/one\u0085two\u2028three\u2029four"
        records = [
            {"type": "response", "id": "mode", "ok": True, "output": {"mode": "plan"}},
            {"type": "response", "id": "config", "ok": True, "output": {"session_dir": path}},
        ]
        with tempfile.TemporaryDirectory() as root:
            encoded = [json.dumps(record, ensure_ascii=False).encode() for record in records]
            for newline, last in ((b"\n", b"\n"), (b"\r\n", b"\r\n"), (b"\n", b"")):
                with self.subTest(newline=newline, last=last):
                    self.assertEqual(self.invoke(root, newline.join(encoded) + last), Path(path))

    def test_stdio_does_not_decode_utf8_with_the_ascii_host_locale(self):
        # Set the locale before Python starts; changing just LANG inside a running
        # test would leave its process locale and UTF-8 mode unchanged.
        case = "test_release_storage_frames.StorageFrameTests.test_unicode_separators_inside_a_path_are_data"
        subprocess.run([sys.executable, "-m", "unittest", "-q", case], cwd=Path(__file__).parent,
                       env={**os.environ, "LC_ALL": "C", "PYTHONUTF8": "0", "PYTHONCOERCECLOCALE": "0"},
                       capture_output=True, check=True)

    def test_interior_blank_line_still_is_not_a_json_record(self):
        with tempfile.TemporaryDirectory() as root:
            with self.assertRaises(json.JSONDecodeError):
                self.invoke(root, b'{}\n\n{}\n')

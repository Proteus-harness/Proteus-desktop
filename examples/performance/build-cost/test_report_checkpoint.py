"""Build-cost reports are checkpoints; never expose a partially written update."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from run import save


class ReportCheckpointTests(unittest.TestCase):
    def test_completed_reports_match_the_original_json_format(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / 'report.json'
            for runs in ([], [{'cmd': 'сборка'}]):
                record = {'runs': runs}
                save(path, record)
                self.assertEqual(path.read_text(), json.dumps(record, ensure_ascii=False, indent=2) + '\n')
                self.assertEqual(list(path.parent.iterdir()), [path])
                if not runs:
                    path.chmod(0o600)
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)

    def test_file_size_limit_preserves_previous_checkpoint_or_no_report(self):
        # The limit is real, but private to this Linux subprocess.
        attempt = """\
import errno, resource, signal, sys
from pathlib import Path
from run import save
signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
resource.setrlimit(resource.RLIMIT_FSIZE, (4096, 4096))
try:
    save(Path(sys.argv[1]), {"runs": ["x" * 20000]})
except OSError as exc:
    if exc.errno != errno.EFBIG:
        raise
else:
    raise AssertionError("large report unexpectedly published")
"""
        for have_previous in (False, True):
            with self.subTest(have_previous=have_previous), tempfile.TemporaryDirectory() as work:
                path = Path(work) / 'report.json'
                previous = b'{"runs": ["completed"]}\n'
                if have_previous:
                    path.write_bytes(previous)
                subprocess.run([sys.executable, '-c', attempt, str(path)],
                               cwd=Path(__file__).parent, check=True)
                if have_previous:
                    self.assertEqual(path.read_bytes(), previous)
                self.assertEqual(set(path.parent.iterdir()), {path} if have_previous else set())

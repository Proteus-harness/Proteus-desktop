"""The smoke gate must use the shipped helper, not the Desktop checkout's helper."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import smoke_portable


class RelocatedSettingsTests(unittest.TestCase):
    def test_packaged_helper_round_trips_preferences_without_replacing_local_tabs(self):
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            portable = work / "relocated Proteus"
            share = portable / "share"
            share.mkdir(parents=True)
            shutil.copy2(Path(__file__).with_name("settings-migration.py"), share)
            smoke_portable.relocated_settings(
                portable, work, lambda argv: subprocess.run(
                    argv, cwd=work, capture_output=True, check=True, timeout=10))

    def test_helper_that_reports_success_without_restoring_is_not_enough(self):
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            with self.assertRaisesRegex(AssertionError, "relocated settings transfer"):
                smoke_portable.relocated_settings(work / "Proteus", work, lambda _argv: "")

"""Build sampling cadence and CLI validation, without a real compiler."""
import contextlib
import io
import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import Mock, call, patch

from run import main, sample_build


class BuildSamplingTests(unittest.TestCase):
    def test_waits_until_next_sample_or_exit_then_records_final_sample(self):
        for exit_code in (0, 3):
            with self.subTest(exit_code=exit_code):
                process, recorder = Mock(), Mock()
                process.poll.side_effect = [None, None]
                process.wait.side_effect = [subprocess.TimeoutExpired("test", 5), exit_code]
                sample_build(process, recorder, 5)
                self.assertEqual(process.wait.call_args_list, [call(timeout=5)] * 2)
                self.assertEqual(recorder.sample.call_count, 3)

    def test_already_finished_build_has_one_final_sample(self):
        process, recorder = Mock(), Mock()
        process.poll.return_value = 3
        sample_build(process, recorder, 5)
        process.wait.assert_not_called()
        recorder.sample.assert_called_once_with()

    def test_nonfinite_intervals_fail_before_creating_output(self):
        for interval in ("nan", "inf"):
            with self.subTest(interval=interval), patch.object(
                sys, "argv", ["run.py", "--output", "unused", "--interval", interval]
            ), patch.object(Path, "mkdir") as mkdir, contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    main()
                self.assertEqual(error.exception.code, 2)
                mkdir.assert_not_called()

"""A failed initial /proc read must not abandon the standalone build process."""
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from run import measure


class RecorderInitializationTests(unittest.TestCase):
    def test_initial_sampler_failure_stops_and_reaps_the_build(self):
        real_popen = subprocess.Popen
        children = []

        def spawn(_command, **options):
            self.assertTrue(options['start_new_session'])
            child = real_popen([sys.executable, '-c', 'import time; time.sleep(60)'], **options)
            children.append(child)
            return child

        missing_stat = FileNotFoundError('fixture: cannot read initial process stat')
        sampler = SimpleNamespace(Tree=Mock(side_effect=missing_stat), Recorder=Mock())
        try:
            with tempfile.TemporaryDirectory() as directory, \
                    patch.dict(sys.modules, proc_sampler=sampler), patch.object(subprocess, 'Popen', spawn):
                args = SimpleNamespace(output=Path(directory), portable_flags=[], jobs=1)
                with self.assertRaises(FileNotFoundError) as caught:
                    measure(args, 1, os.environ.copy())
                self.assertIs(caught.exception, missing_stat)
                self.assertFalse((args.output / 'run-01/report.json').exists())
            self.assertIn(children[0].returncode, (-signal.SIGTERM, -signal.SIGKILL))
            sampler.Recorder.assert_not_called()
        finally:
            # Keep the stock (failing) implementation safe to test too.
            for child in children:
                if child.poll() is None:
                    child.kill()
                child.wait()

    def test_timeout_escalation_also_waits_for_the_launcher(self):
        child = Mock(pid=747)
        child.wait.side_effect = [subprocess.TimeoutExpired('fixture', 10), -signal.SIGKILL]
        interrupted = KeyboardInterrupt()
        sampler = SimpleNamespace(Tree=Mock(side_effect=interrupted), Recorder=Mock())
        with tempfile.TemporaryDirectory() as directory, patch.dict(sys.modules, proc_sampler=sampler), \
                patch.object(subprocess, 'Popen', return_value=child), patch.object(os, 'killpg') as kill:
            args = SimpleNamespace(output=Path(directory), portable_flags=[], jobs=1)
            with self.assertRaises(KeyboardInterrupt) as caught:
                measure(args, 1, os.environ.copy())
            self.assertIs(caught.exception, interrupted)
        self.assertEqual([event.args for event in kill.call_args_list],
                         [(747, signal.SIGTERM), (747, signal.SIGKILL)])
        self.assertEqual([event.kwargs for event in child.wait.call_args_list], [{'timeout': 10}, {}])

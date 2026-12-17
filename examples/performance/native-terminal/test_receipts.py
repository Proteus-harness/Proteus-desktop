"""Exercise the terminal receipt loop without starting Native or a socket."""
from argparse import Namespace
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Event, RLock
import unittest
from unittest.mock import patch

import run as runner


class ReceiptTests(unittest.TestCase):
    def test_idle_ticks_reuse_the_trace_but_keep_live_and_final_receipts(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            args = Namespace(output=root, native=root / "fake-native",
                             terminal=root / "terminal", timeout=200)
            args.native.write_bytes(b"never executed")
            args.terminal.mkdir()
            (root / "control").mkdir()
            connected, stopping = Event(), Event()
            lock = RLock()
            # The first poll has to write the initial empty trace, not skip it.
            fixture = Namespace(origin="synthetic", workspace=str(root), token="synthetic",
                                lock=lock, errors=[], trace=[], connected=connected,
                                stopping=stopping, start=lambda: None,
                                metrics=lambda: {"request_count": len(fixture.trace),
                                                 "snapshot_seq": 0})
            process = Namespace(pid=42, poll=lambda: None)

            original_save = runner.helpers.save
            trace_saves = []
            state_saves = []
            trace_path = root / "trace.json"
            polls = 0

            def trace_bytes():
                return (json.dumps(fixture.trace, ensure_ascii=False, indent=2) + "\n").encode()

            def save(path, value):
                if path.name == "trace.json":
                    trace_saves.append(trace_bytes())
                elif path.name == "state.json":
                    state_saves.append(dict(value))
                original_save(path, value)

            def sleep(interval):
                nonlocal polls
                self.assertEqual(interval, .1)
                self.assertEqual(trace_path.read_bytes(), trace_bytes())
                polls += 1
                if polls == 25:
                    connected.set()  # state must change even with unchanged trace
                if polls == 50:
                    with lock:
                        fixture.trace.append({"kind": "http_request", "note": "пинг"})
                if polls == 100:
                    (root / "control/stop").touch()
                    trace_path.unlink()  # teardown must still publish the final receipt

            with (
                patch.object(runner, "prepare", return_value=(fixture, {})),
                patch.object(runner, "enable_subreaper"),
                patch.object(runner, "reap_adopted", return_value=[]),
                patch.object(runner.helpers.signal, "signal"),
                patch.object(runner.helpers.subprocess, "Popen", return_value=process),
                patch.object(runner.helpers, "launched_executable", return_value={}),
                patch.object(runner.helpers, "stop_native"),
                patch.object(runner.helpers, "close_fixture"),
                patch.object(runner.time, "sleep", side_effect=sleep),
                patch.object(runner.helpers, "save", side_effect=save),
                redirect_stdout(io.StringIO()),
            ):
                runner.run(args)

            self.assertEqual(polls, 100)
            self.assertEqual(trace_path.read_bytes(), trace_bytes())
            self.assertEqual(len(state_saves), 102)
            self.assertEqual(state_saves[25]["status"], "starting")
            self.assertEqual(state_saves[26]["status"], "running")
            self.assertEqual(state_saves[-1]["status"], "stopped")
            self.assertEqual(state_saves[-1], json.loads((root / "report.json").read_bytes()))
            self.assertFalse((root / "samples.jsonl").exists())
            self.assertNotIn("root_start_ticks", state_saves[-1])
            self.assertEqual(len(trace_saves), 3, "trace publications")
            self.assertEqual(trace_saves, [b"[]\n", trace_bytes(), trace_bytes()])

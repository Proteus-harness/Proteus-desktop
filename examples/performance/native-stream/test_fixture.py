"""Transport/control checks; these do not claim to validate native rendering."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import time
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import ProxyHandler, Request, build_opener

from fixture_server import Fixture, MESSAGE_ID, THREAD_ID, message
from run import advance, check_copy, digest, finish_fixture, launched_executable, save, stop_native
from scenario import BOOT, CHILD_ID, EXPECTED, PRIMARY, STAGES, emit_stage
from status_demo import ANSWER, advance_control, begin, transcript


# This only bounds idle fixture teardown, not the HTTP/SSE checks or deadlines.
TEST_SHUTDOWN_POLL_INTERVAL = 0.02


class TransportTests(unittest.TestCase):
    def prepare_fixture(self, *, serve):
        self.directory = TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.output = Path(self.directory.name)
        self.fixture = Fixture(self.output / "workspace", self.output / "session",
                               "synthetic-test-token", [message(BOOT, 1)],
                               shutdown_poll_interval=TEST_SHUTDOWN_POLL_INTERVAL)
        if serve:
            self.fixture.start()
            self.addCleanup(self.fixture.close)
            self.client = build_opener(ProxyHandler({}))
        else:
            self.addCleanup(self.fixture.server.server_close)

    def request(self, path, token="synthetic-test-token"):
        return self.client.open(Request(self.fixture.origin + path,
                                       headers={"Authorization": "Bearer " + token}),
                                timeout=3)

    def test_authenticated_sse_order_and_unhealed_byte_expectation(self):
        self.prepare_fixture(serve=True)
        with self.request("/events?" + urlencode({"session_dir": self.fixture.session})) as stream:
            def read_event():
                while True:
                    line = stream.readline()
                    self.assertTrue(line, "SSE closed unexpectedly")
                    if line.startswith(b"data: "):
                        return json.loads(line[6:])["event"]

            snapshot = read_event()
            self.assertEqual(snapshot["snapshot"]["root_thread_id"], THREAD_ID)
            self.assertEqual(snapshot["snapshot"]["transcript"][0]["text"], BOOT)
            events = []
            counts = {"burst": 67, "barrier": 1, "continuation": 3, "hold": 1}
            for stage in STAGES:
                emit_stage(self.fixture, stage)
                events.extend(read_event() for _ in range(counts[stage]))
            envelopes = [event["envelope"] for event in events if event["type"] == "runtime"]
            self.assertEqual([event["seq"] for event in envelopes],
                             list(range(1, len(envelopes) + 1)))
            primary = [event["event"]["AssistantTextDelta"] for event in envelopes
                       if event["thread_id"] == THREAD_ID
                       and "AssistantTextDelta" in event["event"]
                       and event["event"]["AssistantTextDelta"]["message_id"] == MESSAGE_ID]
            self.assertEqual(len(primary), 65)  # 64 burst, one continuation.
            self.assertEqual(primary[32]["offset"], len("Ж00 Ж01 Ж02 Ж03 Ж04 Ж05 Ж06 Ж07 ".encode()))
            self.assertLess(primary[32]["offset"], primary[31]["offset"])
            text = b""
            for delta in primary[:64]:
                text = text[:delta["offset"]] + delta["text"].encode()
            self.assertEqual(text.decode(), PRIMARY)
            child = [event for event in envelopes if event["thread_id"] == CHILD_ID]
            self.assertEqual(len(child), 2)
            self.assertIn("TurnStarted", child[0]["event"])
            self.assertFalse(any("TurnStarted" in event["event"] for event in envelopes
                                 if event["thread_id"] == THREAD_ID))
            self.assertEqual(child[1]["event"]["AssistantTextDelta"]["message_id"], MESSAGE_ID)
            self.assertFalse(any(event["type"] == "session_snapshot" for event in events))
            self.assertFalse(any("AssistantMessageCompleted" in event["event"] for event in envelopes))
            names = [next(iter(event["event"])) for event in envelopes]
            barrier = names.index("ToolCallRequested")
            self.assertEqual(names[barrier - 1], "AssistantTextDelta")
            self.assertEqual(names[barrier + 1:], ["AssistantTextDelta"] * 3 + ["ToolCallRequested"])
            self.assertEqual(envelopes[-1]["event"]["ToolCallRequested"]["call"]["name"],
                             "freezeprobe")
            self.assertEqual(EXPECTED["hold"], EXPECTED["continuation"])
            # Set stop before closing the SSE client: this disconnect is intentional.
            self.fixture.stopping.set()

    def test_transport_rejects_invalid_auth(self):
        self.prepare_fixture(serve=True)
        with self.assertRaises(HTTPError) as caught:
            self.request("/bootstrap", token="wrong")
        self.assertEqual(caught.exception.code, 400)
        caught.exception.close()
        self.assertTrue(any("Invalid fixture token" in error for error in self.fixture.errors))

    def test_scoped_context_and_catalog_queries(self):
        self.prepare_fixture(serve=True)
        scope = urlencode({"session_dir": self.fixture.session})
        with self.request(f"/context?{scope}&view=usage") as response:
            self.assertEqual(json.load(response), {"latest_usage": None})
        with self.request(f"/context?{scope}") as response:
            self.assertIn("history", json.load(response))
        with self.request(f"/config?{scope}&catalog=active") as response:
            self.assertEqual(json.load(response), self.fixture.config())
        self.assertFalse(self.fixture.errors)
        for path in (f"/context?{scope}&view=other", f"/context?{scope}&view=",
                     f"/context?{scope}&view=usage&view=usage", "/context?view=usage",
                     f"/config?{scope}&catalog=unknown", f"/config/local?{scope}&catalog=active"):
            with self.subTest(path=path), self.assertRaises(HTTPError) as caught:
                self.request(path)
            self.assertEqual(caught.exception.code, 400)
            caught.exception.close()

    def test_transport_prohibits_healing(self):
        self.prepare_fixture(serve=False)
        with self.assertRaisesRegex(RuntimeError, "heal"):
            self.fixture.runtime("AssistantMessageCompleted", {"text": PRIMARY})
        self.fixture.connected.set()
        with self.assertRaisesRegex(RuntimeError, "heal"):
            self.fixture.emit({"type": "session_snapshot", "snapshot": {}})


class ControlTests(unittest.TestCase):
    def test_code_block_geometry_preferences_are_private_and_validated(self):
        from code_blocks import prepare_preferences
        with TemporaryDirectory() as directory:
            output = Path(directory)
            for scale, radius in ((100, 16), (125, 32), (75, 0), (200, 32)):
                receipt = prepare_preferences(output, scale, radius)
                path = Path(receipt["preferences_path"])
                self.assertEqual(path, output / "xdg-config/dev.proteus.native/preferences.json")
                self.assertEqual(json.loads(path.read_text()), {
                    "view": {"scale": scale, "surface_radius": radius}})
                self.assertEqual(receipt["view_preferences"], {"scale": scale, "surface_radius": radius})
                self.assertEqual(receipt["preferences_sha256"], digest(path))
            before = path.read_bytes()
            for scale, radius in ((101, 16), (125, -1), (125, 33)):
                with self.subTest(scale=scale, radius=radius), self.assertRaises(ValueError):
                    prepare_preferences(output, scale, radius)
                self.assertEqual(path.read_bytes(), before)
            for option, value in (("--scale", "101"), ("--surface-radius", "33")):
                invalid_output = output / "invalid-cli"
                result = subprocess.run([sys.executable, str(Path(__file__).with_name("code_blocks.py")),
                                         "--check-fixture", "--output", str(invalid_output), option, value],
                                        capture_output=True, text=True, timeout=3)
                self.assertEqual(result.returncode, 2)
                self.assertFalse(invalid_output.exists(), "Invalid CLI must fail before creating output")

    def test_code_block_wire_keeps_copy_oracle_and_optional_tool_sources(self):
        from code_blocks import check_fixture, expected, transcript
        for tool_previews, plain_previews in ((False, False), (True, False), (False, True), (True, True)):
            with self.subTest(tool_previews=tool_previews, plain_previews=plain_previews), TemporaryDirectory() as directory:
                output = Path(directory)
                expected(output, tool_previews=tool_previews, plain_previews=plain_previews)
                check_fixture(output, tool_previews=tool_previews, plain_previews=plain_previews)
                state = json.loads((output / "state.json").read_text())
                self.assertEqual(state["rows"], 5 if tool_previews else 1)
                self.assertEqual(state["tool_previews"], tool_previews)
                self.assertEqual(state["plain_previews"], plain_previews)
                self.assertEqual(state["view_preferences"], {"scale": 100, "surface_radius": 16})
                self.assertEqual(state["preferences_sha256"], digest(Path(state["preferences_path"])))
                self.assertEqual((output / "expected/initial/rust.txt").read_bytes(),
                                 'let emoji = "☕ 🚀";\nprintln!("{emoji}");\n'.encode())
                self.assertEqual((output / "expected/updated/rust.txt").read_bytes(),
                                 'let emoji = "☕ 🚀";\nprintln!("{emoji}");\nprintln!("updated");\n'.encode())
                rows = transcript(tool_previews=tool_previews, plain_previews=plain_previews)
                self.assertEqual(rows[0]["message_id"], MESSAGE_ID)
                self.assertEqual(rows[0]["text"].splitlines().count("```"), 9 if plain_previews else 5)
                initial = output / "expected/initial"
                updated = output / "expected/updated"
                names = {path.stem for path in initial.iterdir()}
                base_names = {"message", "rust", "text", "markdown", "unicode", "long"}
                self.assertEqual(names, base_names | ({"plain-paragraph", "plain-lines", "plain-short-lines", "plain-markdown"}
                                                      if plain_previews else set()))
                if plain_previews:
                    paragraph = (initial / "plain-paragraph.txt").read_text()
                    self.assertEqual(len(paragraph.splitlines()), 1, "Wrapping needs one long logical line")
                    self.assertGreater(len(paragraph), 1000)
                    self.assertIn("кириллицей и пробелами", paragraph)
                    self.assertIn(" ", paragraph)
                    self.assertGreater(len((initial / "long.txt").read_text().splitlines()[0]), 180)
                    self.assertEqual((updated / "long.txt").read_bytes(), b'let payload = "updated";\n')
                    lines = (initial / "plain-lines.txt").read_bytes()
                    self.assertEqual(len(lines.splitlines()), 80, "Must exceed the tool preview line limit")
                    self.assertEqual((updated / "plain-lines.txt").read_bytes(),
                                     lines + "Обновлённая строка: тот же блок и message id.\n".encode())
                    self.assertEqual((initial / "plain-short-lines.txt").read_bytes(), b"x\n" * 80,
                                     "Narrow source must retain room for the full reveal header")
                    literal = (initial / "plain-markdown.txt").read_text()
                    self.assertIn("**жирный исходник**", literal)
                    self.assertIn("| --- | --- |", literal)
                    self.assertIn("- [ ]", literal)
                    self.assertIn("```md\n" + literal + "```", rows[0]["text"])
                    for name in ("plain-paragraph", "plain-short-lines", "plain-markdown"):
                        self.assertEqual((initial / (name + ".txt")).read_bytes(),
                                         (updated / (name + ".txt")).read_bytes())
                tools = [row for row in rows if row["role"] == "system"]
                self.assertEqual([row["tool"]["call_id"] for row in tools],
                                 ["preview-short", "preview-long", "preview-search"]
                                 if tool_previews else [])
                if tool_previews:
                    self.assertEqual([row["tool"]["name"] for row in tools],
                                     ["read_file", "exec_command", "grep"])
                    self.assertEqual(len(tools[0]["tool"]["result"].splitlines()), 2)
                    self.assertEqual(len(tools[1]["tool"]["result"].splitlines()), 80)
                    self.assertEqual(len(tools[1]["tool"]["args"]["cmd"].splitlines()), 24)
                    self.assertEqual(rows[-1]["role"], "assistant")
                    self.assertEqual(rows[-1]["message_id"], "00000000-0000-0000-0000-0000000003e7")
                    self.assertEqual(rows[-1]["text"], "AFTER TOOL GROUP · неподвижный маркер")
                    self.assertEqual(rows[-1]["timestamp_ms"], 1793059200004)
                else:
                    self.assertFalse((output / "expected/tools").exists())

    def test_code_block_fixture_selects_only_ready_markdown_renderer(self):
        from code_blocks import select_renderer
        with TemporaryDirectory() as directory:
            root = Path(directory)
            installed, output = root / "installed", root / "output"
            package = installed / "markdown-render"
            (package / "bin").mkdir(parents=True)
            output.mkdir()
            (installed / "unrelated-badge").mkdir()
            manifest = package / "extension.json"
            save(manifest, {"id": "markdown-render", "command": ["bin/markdown-render"],
                            "surfaces": {"content": {"formats": ["text/markdown"]}}})
            executable = package / "bin/markdown-render"
            executable.write_text("#!/bin/sh\nexit 0\n")
            executable.chmod(0o700)
            receipt = select_renderer(output, installed)
            selected = Path(receipt["selected_extensions"])
            self.assertEqual([path.name for path in selected.iterdir()], ["markdown-render"])
            self.assertTrue((selected / "markdown-render").is_symlink())
            self.assertEqual((selected / "markdown-render").resolve(), package)
            self.assertEqual(receipt["renderer_manifest_sha256"], digest(manifest))
            self.assertEqual(receipt["renderer_executable_sha256"], digest(executable))

    def test_stage_order_and_exact_copy_receipt(self):
        with TemporaryDirectory() as directory:
            output = Path(directory)
            (output / "control").mkdir()
            save(output / "state.json", {"stage": "ready", "status": "running"})
            with self.assertRaisesRegex(RuntimeError, "Next stage"):
                advance(SimpleNamespace(output=output, stage="continuation"))
            advance(SimpleNamespace(output=output, stage="burst"))
            self.assertTrue((output / "control/burst").exists())
            save(output / "state.json", {"stage": "barrier", "status": "running"})
            clipboard = output / "clipboard.txt"
            clipboard.write_bytes(EXPECTED["barrier"]["primary"].encode())
            args = SimpleNamespace(output=output, stage="barrier", row="primary", file=clipboard)
            check_copy(args)
            self.assertTrue(json.loads((output / "copy-barrier-primary.json").read_text())["passed"])
            clipboard.write_bytes(clipboard.read_bytes() + b"\n")
            with self.assertRaisesRegex(RuntimeError, "Clipboard bytes differ"):
                check_copy(args)
            self.assertFalse(json.loads((output / "copy-barrier-primary.json").read_text())["passed"])
            save(output / "state.json", {"stage": "continuation", "status": "running"})
            with self.assertRaisesRegex(ValueError, "Message text is still streaming"):
                check_copy(SimpleNamespace(output=output, stage="continuation", row="secondary",
                                           file=clipboard))
            save(output / "state.json", {"stage": "hold", "status": "running"})
            clipboard.write_bytes(EXPECTED["hold"]["secondary"].encode())
            check_copy(SimpleNamespace(output=output, stage="hold", row="secondary", file=clipboard))
            self.assertTrue(json.loads((output / "copy-hold-secondary.json").read_text())["passed"])

    def test_large_wrong_copy_still_hashes_every_byte_without_loading_the_file(self):
        with TemporaryDirectory() as directory:
            output = Path(directory)
            save(output / "state.json", {"stage": "barrier", "status": "running"})
            clipboard = output / "clipboard.bin"
            data = EXPECTED["barrier"]["primary"].encode() + b"x" * (256 * 1024 + 1)
            clipboard.write_bytes(data)
            args = SimpleNamespace(output=output, stage="barrier", row="primary", file=clipboard)
            with patch.object(Path, "read_bytes", side_effect=AssertionError("whole-file read")):
                with self.assertRaisesRegex(RuntimeError, "Clipboard bytes differ"):
                    check_copy(args)
            receipt = json.loads((output / "copy-barrier-primary.json").read_text())
            self.assertFalse(receipt["passed"])
            self.assertEqual(receipt["actual_bytes"], len(data))
            self.assertEqual(receipt["actual_sha256"], hashlib.sha256(data).hexdigest())

    def test_byte_comparison_across_blocks_does_not_accept_prefixes(self):
        from run import inspect_capture

        with TemporaryDirectory() as directory:
            path = Path(directory) / "blob"
            expected = b"a" * (64 * 1024) + b"tail"
            for actual in (expected, expected[:-1], expected + b"x", expected[:-1] + b"X", b""):
                with self.subTest(size=len(actual), suffix=actual[-5:]):
                    path.write_bytes(actual)
                    self.assertEqual(inspect_capture(path, expected), (
                        actual == expected, len(actual), hashlib.sha256(actual).hexdigest(),
                    ))
            self.assertEqual(inspect_capture(path, b""), (True, 0, hashlib.sha256(b"").hexdigest()))


class StatusTransportTests(unittest.TestCase):
    def check_stages(self, stages, *, completed_plan=False):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            control = root / "control"
            control.mkdir()
            fixture = Fixture(root / "workspace", root / "session", "status-test-token",
                              transcript(), allow_completion=True,
                              shutdown_poll_interval=TEST_SHUTDOWN_POLL_INTERVAL).start()
            client = build_opener(ProxyHandler({}))
            request = Request(fixture.origin + "/events?" + urlencode({"session_dir": fixture.session}),
                              headers={"Authorization": "Bearer status-test-token"})
            try:
                with client.open(request, timeout=3) as stream:
                    def read():
                        while True:
                            line = stream.readline()
                            self.assertTrue(line, "Status SSE closed unexpectedly")
                            if line.startswith(b"data: "):
                                return json.loads(line[6:])["event"]

                    snapshot = read()
                    self.assertEqual(len(snapshot["snapshot"]["transcript"]), 21)
                    with self.assertRaisesRegex(RuntimeError, "second snapshot"):
                        fixture.emit({"type": "session_snapshot", "snapshot": {}})
                    begin(fixture, completed_plan=completed_plan)
                    self.assertEqual(read()["execution"]["active"]["status"], "running")
                    self.assertIn("TurnStarted", read()["envelope"]["event"])
                    if completed_plan:
                        call = read()["envelope"]["event"]["ToolCallRequested"]["call"]
                        result = read()["envelope"]["event"]["ToolFinished"]["result"]
                        self.assertEqual(call["name"], "update_plan")
                        self.assertEqual(call["surface"], "function")
                        self.assertIsNone(call["raw_arguments"])
                        self.assertEqual(len(call["args"]["plan"]), 2)
                        self.assertTrue(all(step["status"] == "completed" and step["step"]
                                            for step in call["args"]["plan"]))
                        self.assertEqual(result["call_id"], call["id"])
                        self.assertTrue(result["ok"])
                        self.assertEqual(result["output"], "Plan updated")
                        self.assertEqual(result["content"], [])
                        self.assertIsNone(result["error"])
                        self.assertEqual(result["metadata"], {
                            "plan": call["args"]["plan"],
                            "explanation": call["args"]["explanation"],
                            "completed": 2, "in_progress": 0, "pending": 0})
                        self.assertEqual(fixture.active["status"], "running")
                    stage, events = "thinking", []
                    counts = {"answer": 1, "complete": 1, "finish": 1}
                    for command in stages:
                        (control / command).touch()
                        previous = stage
                        stage = advance_control(fixture, control, stage)
                        count = counts[command] + (command == "finish" and previous == "writing")
                        events.extend(read() for _ in range(count))
                        with fixture.lock:
                            enqueued = sum(row["kind"] == "event_enqueued" for row in fixture.trace)
                        self.assertEqual(advance_control(fixture, control, stage), stage)
                        with fixture.lock:
                            self.assertEqual(sum(row["kind"] == "event_enqueued"
                                                 for row in fixture.trace), enqueued,
                                             "Persistent control files must not resend events")
                        if stage == "completed":
                            self.assertEqual(fixture.active["status"], "running",
                                             "Completion must be separable from terminal execution")
                    self.assertEqual(stage, "finished")
                    self.assertIsNone(events[-1]["execution"]["active"])
                    self.assertEqual(events[-1]["execution"]["last"]["status"], "success")
                    self.assertFalse(any(event["type"] == "session_snapshot" for event in events))
                    if "answer" in stages:
                        delta, completed = [event["envelope"]["event"] for event in events[:-1]]
                        self.assertEqual(delta["AssistantTextDelta"], {
                            "offset": 0, "message_id": MESSAGE_ID, "phase": None, "text": ANSWER})
                        self.assertEqual(completed["AssistantMessageCompleted"], {
                            "message_id": MESSAGE_ID, "phase": None, "text": ANSWER})
                        self.assertIn("\n", ANSWER)
                    else:
                        self.assertEqual(len(events), 1, "Thinking-only finish must not invent text")
                    fixture.stopping.set()
            finally:
                fixture.close()

    def test_thinking_only_finish_has_no_assistant_event(self):
        self.check_stages(("finish",))

    def test_answer_completion_preserves_wire_identity_and_terminal_order(self):
        for stages in (("answer", "finish"), ("answer", "complete", "finish")):
            with self.subTest(stages=stages):
                self.check_stages(stages)

    def test_completed_plan_stays_running_until_answer_and_execution_finish(self):
        self.check_stages(("answer", "complete", "finish"), completed_plan=True)


class TeardownTests(unittest.TestCase):
    def test_close_failure_keeps_primary_and_restores_both_handlers(self):
        attempts = []
        primary = RuntimeError("scenario failed")

        def close():
            attempts.append("close")
            raise OSError("fixture not quiet")

        def restore_int():
            attempts.append("sigint")
            raise ValueError("cannot restore sigint")

        fixture = SimpleNamespace(stopping=SimpleNamespace(set=lambda: attempts.append("stopping")),
                                  close=close)
        signals = SimpleNamespace(restore_steps=lambda: [
            ("restore_signal_sigint", restore_int),
            ("restore_signal_sigterm", lambda: attempts.append("sigterm")),
        ])
        state = {}
        with self.assertRaises(RuntimeError) as error:
            try:
                raise primary
            finally:
                finish_fixture(fixture, None, signals, state, lambda: attempts.append("receipt"),
                               primary)
        self.assertIs(error.exception, primary)
        self.assertEqual(attempts, ["stopping", "close", "sigint", "sigterm"])
        self.assertEqual(state["status"], "failed")
        self.assertEqual(state["teardown_errors"], [
            "fixture_close: OSError: fixture not quiet",
            "restore_signal_sigint: ValueError: cannot restore sigint",
        ])


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux /proc executable provenance")
class ProvenanceTests(unittest.TestCase):
    def test_wrapper_exec_records_actual_image_separately(self):
        sleeper = Path(shutil.which("sleep")).resolve()
        with TemporaryDirectory() as directory:
            launcher = Path(directory) / "wrapper"
            # A real wrapper exec, without a GUI or product build.
            launcher.write_text("#!/bin/sh\nexec " + str(sleeper) + " 10\n")
            launcher.chmod(0o700)
            process = subprocess.Popen([str(launcher)], start_new_session=True)
            try:
                until = time.monotonic() + 3
                while os.readlink(f"/proc/{process.pid}/exe") != str(sleeper):
                    self.assertIsNone(process.poll())
                    self.assertLess(time.monotonic(), until)
                    time.sleep(.01)
                receipt = launched_executable(process.pid)
                self.assertEqual(receipt["executable"], str(sleeper))
                self.assertEqual(receipt["executable_sha256"], digest(sleeper))
                self.assertNotEqual(receipt["executable_sha256"], digest(launcher))
            finally:
                stop_native(process)

    def test_interpreter_parent_is_not_misattributed_as_native(self):
        process = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(10)"],
                                   start_new_session=True)
        try:
            with self.assertRaisesRegex(RuntimeError, "wrapper must exec Native"):
                launched_executable(process.pid)
        finally:
            stop_native(process)


if __name__ == "__main__":
    unittest.main()

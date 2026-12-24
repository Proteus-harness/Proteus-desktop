#!/usr/bin/env python3
"""Paged synthetic chat: mixed row heights, per-turn dates and remote scrollbar seeks."""
import argparse
from datetime import datetime, timedelta
import json
import os
from pathlib import Path
import secrets
import subprocess
import time
from urllib.parse import parse_qs, urlsplit

from fixture_server import Fixture, SESSION_ID, message, require
from run import (StopSignals, delivered, digest, finish_fixture, launched_executable, prepare_output,
                 private_environment, record_delivery as record)

REVISION = "synthetic-history-v1"
PAGE = 50


def make_rows(now=None, *, long_tools=False):
    now = now or datetime.now().astimezone()
    rows = []
    for turn in range(120):
        date = now if turn == 119 else now - timedelta(days=1)
        stamp = int(date.replace(hour=14, minute=32, second=0, microsecond=0).timestamp() * 1000)
        # A middle band is much taller than the initial viewport used to
        # estimate the global track. Page crossings must keep their anchor.
        paragraphs = 12 if 40 <= turn < 80 else 1
        parts = [("user", f"ХОД {turn + 1:03d} · синтетический вопрос"),
                 ("assistant", f"ХОД {turn + 1:03d} · промежуточный ответ"),
                 ("system", ""), ("system", ""),
                 ("assistant", f"ХОД {turn + 1:03d} · завершённый ответ.\n\n" +
                  "\n\n".join("Текст для проверки прокрутки: строка должна сохранять положение."
                                  for _ in range(paragraphs)))]
        for part, (role, text) in enumerate(parts):
            row = message(text, 1000 + len(rows), role=role)
            row["timestamp_ms"] = stamp + part * 1000
            if part in (2, 3):
                row.update(message_id=None, tool={
                    "call_id": f"history-{turn}-{part}", "name": "read_file",
                    "args": {"path": f"synthetic/{turn}-{part}.txt"},
                    "effective_args": None, "status": "done",
                    "result": "SYNTHETIC RESULT", "metadata": None})
            rows.append(row)
    if long_tools:
        for index in range(200, 500):
            rows[index].update(role="system", text="", message_id=None, tool={
                "call_id": f"long-chain-{index}", "name": "read_file",
                "args": {"path": f"synthetic/chain/{index}.txt"}, "effective_args": None,
                "status": "done", "result": "SYNTHETIC RESULT", "metadata": None})
    return rows


class HistoryFixture(Fixture):
    def __init__(self, workspace, session, token, *, delay=0.2, long_tools=False, unpaged=False, transcript=None):
        # A supplied transcript replaces the base snapshot. For a generated
        # unpaged snapshot, copy only the rows the fixture will keep.
        rows = [] if transcript is not None else make_rows(long_tools=long_tools)
        if unpaged and transcript is None:
            rows = rows[-26:]
        super().__init__(workspace, session, token, rows)
        self.delay = delay
        if transcript is not None:
            require(isinstance(transcript, list) and transcript and all(isinstance(row, dict) for row in transcript),
                    "Transcript must be a nonempty list of public message DTOs")
            self.transcript = transcript
            unpaged = len(transcript) <= PAGE
        self.unpaged = unpaged
        if unpaged and transcript is None:
            self.transcript[5].update(role="assistant", tool=None,
                text="LONG UNPAGED REPLY\n\n```text\n" + "\n".join(
                    f"Абзац {index}: длинный ответ для проверки прокрутки без страниц. " * 5
                    for index in range(90)) + "\n```\n")

    def start(self):
        self.thread.start()
        self.emit({"type": "session_snapshot", "snapshot": {
            "session_id": SESSION_ID, "stream_id": secrets.token_hex(16),
            # A real idle restored Core session has no runtime root yet.
            "seq": 0, "root_thread_id": None,
            "transcript": self.transcript if self.unpaged else self.transcript[-PAGE:],
            "history": None if self.unpaged else {"revision": REVISION,
                "before": len(self.transcript) - PAGE, "base": None},
            "execution": {"active": None, "last": None}}})
        return self

    def handle(self, handler, method):
        parsed = urlsplit(handler.path)
        if parsed.path not in ("/history/page", "/history/turns"):
            return super().handle(handler, method)
        require(not self.unpaged, "Unpaged fixture must not request history")
        require(method == "GET", "History only supports GET")
        require(handler.headers.get("Authorization") == "Bearer " + self.token, "Invalid token")
        query = parse_qs(parsed.query, strict_parsing=True)
        session = query.pop("session_dir", None)
        revision = query.pop("revision", None)
        require(session == [self.session] and revision == [REVISION], "Wrong history identity")
        if parsed.path == "/history/turns":
            require(not query, "Unexpected turn query")
            handler.reply(200, {"revision": REVISION, "total": len(self.transcript),
                                "user_rows": [i for i, row in enumerate(self.transcript) if row["role"] == "user"]})
            return
        limits = query.pop("limit", [str(PAGE)])
        require(len(limits) == 1 and 0 < int(limits[0]) <= 100, "Unexpected history limit")
        require(set(query) == {"before"} and len(query["before"]) == 1, "Unexpected history query")
        before = int(query["before"][0])
        require(0 < before <= len(self.transcript), "History bound exceeded")
        start = max(0, before - int(limits[0]))
        self.record("history_page", start=start, before=before)
        time.sleep(self.delay)
        handler.reply(200, {"revision": REVISION, "start": start, "total": len(self.transcript),
                            "messages": self.transcript[start:before], "base": None})


def run(args):
    transcript = json.loads(args.transcript.read_text()) if args.transcript else None
    fixture = HistoryFixture(args.output / "workspace", args.output / "session", secrets.token_hex(24),
                             long_tools=args.long_tools, unpaged=args.unpaged, transcript=transcript).start()
    process = None
    state = {"status": "starting", "rows": len(fixture.transcript), "page_rows": PAGE,
             "long_tools": args.long_tools,
             "unpaged": fixture.unpaged,
             "launcher": str(args.native), "launcher_sha256": digest(args.native),
             "source_sha256": {name: digest(Path(__file__).with_name(name)) for name in
                               ("history_demo.py", "fixture_server.py", "run.py", "status_demo.py")}}

    signals = StopSignals()
    primary = None
    try:
        env = os.environ.copy()
        env.update(private_environment(args.output))
        if args.preferences:
            from run import save
            preferences = json.loads(args.preferences.read_text())
            allowed = {"theme", "themes", "fonts", "motion", "hints", "label_truncation", "view"}
            (args.output / "xdg-config/dev.proteus.native").mkdir(mode=0o700, exist_ok=True)
            save(args.output / "xdg-config/dev.proteus.native/preferences.json",
                 {key: value for key, value in preferences.items() if key in allowed})
        if args.extensions:
            from code_blocks import select_renderer
            state.update(select_renderer(args.output, args.extensions))
            env["PROTEUS_EXTENSIONS_DIR"] = state["selected_extensions"]
        with (args.output / "native.log").open("w") as log:
            process = subprocess.Popen([str(args.native), str(args.output / "workspace"),
                                        "--origin", fixture.origin, "--token", fixture.token],
                                       env=env, stdout=log, stderr=log, start_new_session=True)
            state["pid"] = process.pid
            started = time.monotonic()
            last_report = None
            while not signals.requested and not (args.output / "control/stop").exists():
                if fixture.errors:
                    raise RuntimeError("; ".join(fixture.errors))
                if process.poll() is not None:
                    raise RuntimeError(f"Native exited ({process.returncode}); see native.log")
                if time.monotonic() - started > args.timeout:
                    raise TimeoutError("History demo deadline reached")
                if fixture.connected.is_set() and state["status"] == "starting":
                    delivered(fixture)
                    state.update(launched_executable(process.pid), status="running")
                    print("READY", flush=True)
                # This demo only appends trace rows after preparing its snapshot;
                # report state changes at READY and otherwise follows that trace.
                with fixture.lock:
                    report = (state["status"], len(fixture.trace))
                if report != last_report:
                    record(args.output, fixture, state)
                    last_report = report
                time.sleep(.1)
        state["status"] = "stopped"
    except BaseException as exc:
        primary = exc
        state.update(status="failed", error=str(exc))
        raise
    finally:
        def receipt():
            state["fixture_errors"] = fixture.errors
            record(args.output, fixture, state)

        finish_fixture(fixture, process, signals, state, receipt, primary,
                       receipt_requires=("fixture_stopping", "stop_native", "fixture_close"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--long-tools", action="store_true", help="One 300-tool folded run crossing six pages")
    parser.add_argument("--unpaged", action="store_true", help="26 rows, no cursor, one very long earlier reply")
    parser.add_argument("--extensions", type=Path, help="Installed ready packages; use their Markdown renderer")
    parser.add_argument("--transcript", type=Path, help="Local public-message DTO array for private replay; never commit real data")
    parser.add_argument("--preferences", type=Path, help="Copy only appearance/view preferences into the isolated profile")
    args = parser.parse_args()
    args.native = args.native.resolve(strict=True)
    require(args.native.is_file() and os.access(args.native, os.X_OK), "Ready executable required")
    require(10 <= args.timeout <= 1800, "Timeout must be 10..1800")
    args.output = args.output.resolve()
    prepare_output(args.output)
    run(args)


if __name__ == "__main__":
    main()

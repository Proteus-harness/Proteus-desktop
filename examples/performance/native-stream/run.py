#!/usr/bin/env python3
"""Launch a ready Native against a bounded synthetic loopback SSE transport."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import sys
import time


def save(path, value):
    temporary = path.with_suffix(path.suffix + ".new")
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")
    temporary.replace(path)


def delivered(fixture, *, signals=None):
    """Wait for this stage's last enqueue, not a later concurrent event."""
    with fixture.lock:
        last = next(row["trace_seq"] for row in reversed(fixture.trace)
                    if row["kind"] == "event_enqueued")
    # trace_seq is one-based. Only rows appended after the enqueue can
    # acknowledge it; don't rescan the trace on every poll.
    cursor = last
    until = time.monotonic() + 5
    while True:
        # Status checks its deadline first. An interruptible stream stage
        # instead accepts an already-written event before testing the stop.
        if signals is None and time.monotonic() >= until:
            raise TimeoutError("Status SSE delivery did not finish")
        with fixture.lock:
            while cursor < len(fixture.trace):
                row = fixture.trace[cursor]
                if row["kind"] == "event_written" and row["enqueued_trace_seq"] == last:
                    return
                cursor += 1
        if signals is not None:
            if signals.requested or fixture.errors or time.monotonic() > until:
                raise TimeoutError("Stage SSE delivery did not finish")
        elif fixture.errors:
            raise RuntimeError("; ".join(fixture.errors))
        time.sleep(.02)


def record_delivery(output, fixture, state):
    with fixture.lock:
        state["events_written"] = sum(row["kind"] == "event_written" for row in fixture.trace)
        save(output / "trace.json", fixture.trace)
    save(output / "state.json", state)


def private_environment(output, *, extensions="empty-extensions"):
    return {key: str(output / name) for key, name in (
        ("HOME", "home"), ("PROTEUS_HOME", "runtime"), ("PROTEUS_CONFIG_HOME", "config"),
        ("XDG_CONFIG_HOME", "xdg-config"), ("XDG_DATA_HOME", "xdg-data"),
        ("XDG_CACHE_HOME", "xdg-cache"), ("PROTEUS_EXTENSIONS_DIR", extensions))}


def prepare_output(output, *, scenario_dirs=("session",), extensions="empty-extensions"):
    """Reserve a fresh run and create the same private paths the child receives."""
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    env = private_environment(output, extensions=extensions)
    for name in ("control", "workspace", *scenario_dirs):
        (output / name).mkdir(mode=0o700)
    for path in env.values():
        Path(path).mkdir(mode=0o700)
    return env


def save_fixture_preferences(output):
    prefs = output / "xdg-config/dev.proteus.native"
    prefs.mkdir(mode=0o700)
    save(prefs / "preferences.json", {"motion": "off", "preferred_agent": "proteus"})


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def redacted_sampler(path, module_name):
    spec = importlib.util.spec_from_file_location(module_name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    class RedactedTree(module.Tree):
        def _observe(self, pid, start):
            row = super()._observe(pid, start)
            if row:
                argv = row.get("argv", [])
                for index, arg in enumerate(argv):
                    if index and argv[index - 1] == "--token":
                        argv[index] = "<redacted>"
                    elif arg.startswith("--token="):
                        argv[index] = "--token=<redacted>"
            return row

    return RedactedTree, module.Recorder


def sample_controls(control, recorder, marked_samples):
    """Sample each named marker once and keep the periodic sample last."""
    phase_file = control / "phase"
    if phase_file.exists():
        phase = phase_file.read_text().strip()
        if re.fullmatch(r"[a-zA-Z0-9_-]{1,64}", phase) and phase != recorder.phase:
            recorder.mark(phase)
    for marker in sorted(control.glob("mark-*")):
        label = marker.name[5:]
        if re.fullmatch(r"[a-zA-Z0-9_-]{1,64}", label) and label not in marked_samples:
            recorder.mark(label)
            marked_samples[label] = recorder.sample()
    recorder.sample()


def launched_executable(pid):
    """Fingerprint the running image, after any same-PID wrapper exec."""
    proc_exe = Path(f"/proc/{pid}/exe")
    path = os.readlink(proc_exe)
    name = Path(path).name
    if re.fullmatch(r"(?:python(?:\d+(?:\.\d+)*)?|pypy\d*|node(?:-\d+)?|"
                    r"bash|dash|sh|zsh|fish|env|busybox|perl|ruby|lua(?:[\d.]+)?)", name):
        raise RuntimeError("Launched PID still belongs to an interpreter/launcher; "
                           "the wrapper must exec Native in its own PID")
    with proc_exe.open("rb") as stream:
        stat = os.fstat(stream.fileno())
        if stream.read(4) != b"\x7fELF":
            raise RuntimeError("Launched executable is not a native Linux ELF image")
        stream.seek(0)
        checksum = hashlib.file_digest(stream, "sha256").hexdigest()
    current = proc_exe.stat()
    if (os.readlink(proc_exe) != path or
            (current.st_dev, current.st_ino) != (stat.st_dev, stat.st_ino)):
        raise RuntimeError("Launched executable changed while recording provenance")
    return {"executable": path, "executable_sha256": checksum,
            "executable_verified_at_ns": time.monotonic_ns()}


class StopSignals:
    """Request a stop per run and expose both handlers to ordered cleanup."""

    def __init__(self):
        self.requested = False

        def request(_signum, _frame):
            self.requested = True

        self._previous = {sig: signal.signal(sig, request) for sig in (signal.SIGINT, signal.SIGTERM)}

    def restore_steps(self):
        return [(f"restore_signal_{sig}", lambda sig=sig, handler=handler: signal.signal(sig, handler))
                for sig, handler in self._previous.items()]


def stop_native(process):
    # Attach mode with an empty extension directory launches no backend/worker.
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(process.pid, sig)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=3)
            return
        except subprocess.TimeoutExpired:
            continue
    raise RuntimeError("Native process did not exit")


def hold_parser(description, native_help):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--native", type=Path, help=native_help)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=600)
    parser.add_argument("--check-fixture", action="store_true")
    return parser


def prepare_hold(parser, *, max_timeout, scenario_dirs):
    """Validate even smoke runs before reserving their output directory."""
    args = parser.parse_args()
    if not 10 <= args.timeout <= max_timeout:
        parser.error(f"--timeout must be between 10 and {max_timeout} seconds")
    if args.native:
        args.native = args.native.resolve(strict=True)
        if not os.access(args.native, os.X_OK):
            parser.error("--native must be executable")
    args.output = args.output.resolve()
    prepare_output(args.output, scenario_dirs=scenario_dirs)
    return args


def hold_demo(args, fixture, tick, *, script, checks, deadline, ready, instructions=None):
    """Serve a readonly demo, optionally launch Native, and keep its audit on failure."""
    process = None
    started = time.monotonic()
    env = private_environment(args.output)
    argv = ([str(args.native), fixture.workspace, "--origin", fixture.origin,
             "--token", fixture.token] if args.native else None)
    save(args.output / "launch.json", {"argv": argv, "env": env, "origin": fixture.origin,
                                      "workspace": fixture.workspace,
                                      "token": fixture.token})
    state = {"status": "serving", "session": fixture.session, "origin": fixture.origin,
             "native_verified": False, "checks": checks,
             "source_sha256": {name: digest(Path(__file__).with_name(name)) for name in
                               (script, "fixture_server.py", "run.py")}}

    signals = StopSignals()
    primary = None
    try:
        if argv:
            with (args.output / "native.log").open("w") as log:
                process = subprocess.Popen(argv, env={**os.environ, **env}, stdout=log, stderr=log,
                                           start_new_session=True)
            state.update(pid=process.pid, launcher=str(args.native),
                         launcher_sha256=digest(args.native))
        serving = {"origin": fixture.origin, "launch": str(args.output / "launch.json")}
        if instructions is not None:
            serving["instructions"] = instructions
        print("SERVING " + json.dumps(serving), flush=True)
        while not signals.requested and not (args.output / "control/stop").exists():
            if process and process.poll() is not None:
                raise RuntimeError(f"Native exited early ({process.returncode}); see native.log")
            if time.monotonic() - started > args.timeout:
                raise TimeoutError(deadline)
            if fixture.connected.is_set() and state["status"] == "serving":
                if process:
                    state.update(launched_executable(process.pid))
                state["status"] = "connected"
                print(ready, flush=True)
            tick(args.output, fixture, state)
            time.sleep(.25)
        state["status"] = "stopped"
    except BaseException as exc:
        primary = exc
        state.update(status="failed", error=type(exc).__name__ + ": " + str(exc))
        raise
    finally:
        def receipt():
            # Failed requests remain reviewable even when the audit rejects them.
            save(args.output / "trace.json", fixture.trace)
            state.update(fixture_errors=fixture.errors, elapsed_s=time.monotonic() - started)
            save(args.output / "state.json", state)

        finish_fixture(fixture, process, signals, state, receipt, primary,
                       receipt_requires=("fixture_stopping", "fixture_close"))


def close_fixture(fixture):
    if fixture.thread.ident is None:
        fixture.server.server_close()
    else:
        fixture.close()


def reap_adopted(owner, *, parse_all):
    """After Native exits, stop/reap only children adopted by this fixture."""
    reaped, deadline = [], time.monotonic() + 4
    while True:
        while True:
            try:
                pid, status = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                return reaped
            if not pid:
                break
            reaped.append({"pid": pid, "wait_status": status})
        children = Path(f"/proc/{os.getpid()}/task/{os.getpid()}/children").read_text().split()
        pids = map(int, children)
        # SVG parses the whole list first; Terminal handles one child at a time.
        if parse_all:
            pids = list(pids)
        for pid in pids:
            try:
                os.kill(pid, signal.SIGKILL if time.monotonic() > deadline - 2 else signal.SIGTERM)
            except ProcessLookupError:
                pass
        if time.monotonic() > deadline:
            raise RuntimeError(f"Owned {owner} children did not reap")
        time.sleep(.02)


def teardown(state, steps, *, preserve_failure=False, primary=None, receipt_requires=()):
    """Attempt each owned cleanup; do not write a receipt without its required inputs."""
    first_failure = None
    failed = set()
    errors = []
    for name, operation in steps:
        if name == "state_receipt" and not failed.isdisjoint(receipt_requires):
            continue
        try:
            operation()
        except BaseException as exc:
            if preserve_failure and first_failure is None:
                first_failure = exc
            if receipt_requires:
                failed.add(name)
            errors.append(f"{name}: {type(exc).__name__}: {exc}")
            state.update(status="failed", teardown_error="; ".join(errors), teardown_errors=list(errors))
    if not errors:
        return
    detail = "Fixture teardown failed: " + "; ".join(errors)
    if not preserve_failure:
        raise RuntimeError(detail)
    original = primary if primary is not None else first_failure
    if hasattr(original, "add_note"):
        original.add_note(detail)
    if primary is None:
        raise original


def finish_fixture(fixture, process, signals, state, receipt, primary, *,
                   receipt_requires=("fixture_close",)):
    """Finish an already started demo without losing its primary error."""
    teardown(state, [
        ("fixture_stopping", fixture.stopping.set),
        ("stop_native", lambda: stop_native(process) if process is not None else None),
        ("fixture_close", fixture.close),
        ("state_receipt", receipt),
        *signals.restore_steps(),
    ], preserve_failure=True, primary=primary, receipt_requires=receipt_requires)


def run_observed(args, fixture, env, state, started, *, tick, sampler=None,
                 append_only_trace=False, update_receipts=None, reaper=None):
    """Own the child from launch through reports, with optional memory sampling."""
    process = tree = recorder = None

    trace_size = None

    def record(*, final=False):
        nonlocal trace_size
        with fixture.lock:
            state.update(fixture.metrics(), fixture_errors=list(fixture.errors))
            size = len(fixture.trace) if append_only_trace else None
            if not append_only_trace or final or size != trace_size:
                save(args.output / "trace.json", fixture.trace)
                trace_size = size
        if update_receipts is not None:
            update_receipts(not final)
        save(args.output / "state.json", state)

    signals = StopSignals()
    try:
        if reaper is not None:
            enable, reap = reaper
            if enable is not None:
                enable()
        fixture.start()
        argv = [str(args.native), fixture.workspace, "--origin", fixture.origin, "--token", fixture.token]
        save(args.output / "launch.json", {"argv": argv[:-1] + ["<redacted>"], "env": env})
        with (args.output / "native.log").open("w") as log:
            process = subprocess.Popen(argv, env={**os.environ, **env}, cwd=fixture.workspace,
                                       stdout=log, stderr=log, start_new_session=True)
        state["pid"] = process.pid
        if sampler is not None:
            Tree, Recorder = sampler()
            tree = Tree(process.pid, root_group="gui")
            state["root_start_ticks"] = tree.root_start
            recorder = Recorder(tree, args.output / "samples.jsonl")
            recorder.mark("startup")
        record()
        print("STARTED " + json.dumps({"pid": process.pid, "output": str(args.output)}), flush=True)
        while not signals.requested and not (args.output / "control/stop").exists():
            if fixture.errors:
                raise RuntimeError("; ".join(fixture.errors))
            tick(process, recorder)
            if sampler is not None:
                sample_controls(args.output / "control", recorder, state["marked_samples"])
            record()
            time.sleep(.1)
        state["status"] = "stopped"
    except BaseException as exc:
        state.update(status="failed", error=f"{type(exc).__name__}: {exc}")
        raise
    finally:
        fixture.stopping.set()
        steps = [("stop_native", lambda: stop_native(process) if process else None)]
        if reaper is not None:
            steps.append(("reap_children", lambda: state.update(reaped_children=reap())))
        if recorder:
            steps.extend([("sampler_mark", lambda: recorder.mark("teardown")),
                          ("sampler_sample", recorder.sample), ("sampler_close", recorder.close),
                          ("tree_totals", lambda: state.update(tree_totals=tree.totals()))])
        teardown(state, steps + [
            ("fixture_close", lambda: close_fixture(fixture)),
            *signals.restore_steps(),
            ("elapsed", lambda: state.update(elapsed_s=time.monotonic() - started)),
            ("state_receipt", lambda: record(final=True)),
            ("report_receipt", lambda: save(args.output / "report.json", state)),
        ])


# The sibling probes load this file by path for launch helpers only.
# Keep this fixture’s scenario and transport local to its own commands.
def advance(args):
    from scenario import STAGES

    state = json.loads((args.output / "state.json").read_text())
    if state["status"] != "running":
        raise RuntimeError("Fixture is not running")
    if args.stage != "stop":
        previous = state["stage"]
        expected = STAGES[0] if previous == "ready" else (
            STAGES[STAGES.index(previous) + 1] if previous != STAGES[-1] else None)
        if args.stage != expected:
            raise RuntimeError(f"Next stage is {expected!r}, not {args.stage!r}")
    # Exclusive creation prevents a second operator from silently advancing twice.
    (args.output / "control" / args.stage).touch(exist_ok=False)
    print("Requested " + args.stage, flush=True)


def inspect_capture(path, expected):
    """Compare exact bytes and hash the actual capture, even after a mismatch."""
    checksum = hashlib.sha256()
    size = 0
    matches = True
    with path.open("rb") as stream, memoryview(expected) as reference:
        while True:
            # A short expected capture needs at most one extra byte to
            # detect a longer file; after a mismatch, drain in full blocks.
            limit = min(64 * 1024, len(expected) - size + 1) if matches else 64 * 1024
            if not (chunk := stream.read(limit)):
                break
            end = size + len(chunk)
            matches = matches and chunk == reference[size:end]
            checksum.update(chunk)
            size = end
    return matches and size == len(expected), size, checksum.hexdigest()


def check_copy(args):
    from scenario import COPY_ROWS, EXPECTED

    state = json.loads((args.output / "state.json").read_text())
    if state["stage"] != args.stage or state["status"] != "running":
        raise RuntimeError("Copy must be checked while its stage is held live")
    if args.row not in COPY_ROWS.get(args.stage, ()):
        raise ValueError("Message text is still streaming and is not stable for this check")
    expected = EXPECTED[args.stage][args.row].encode()
    passed, actual_bytes, actual_sha256 = inspect_capture(args.file, expected)
    save(args.output / f"copy-{args.stage}-{args.row}.json", {
        "passed": passed, "stage": args.stage, "row": args.row,
        "source": str(args.file.resolve()), "at_ns": time.monotonic_ns(),
        "expected_bytes": len(expected), "actual_bytes": actual_bytes,
        "actual_sha256": actual_sha256,
        "expected_sha256": hashlib.sha256(expected).hexdigest(),
    })
    if not passed:
        raise RuntimeError("Clipboard bytes differ; no whitespace normalization is applied")
    print(f"PASS {args.stage}/{args.row}: {actual_bytes} exact UTF-8 bytes", flush=True)


def run(args):
    from fixture_server import Fixture, message
    from scenario import BOOT, EXPECTED, STAGES, emit_stage

    args.native = args.native.resolve(strict=True)
    if not os.access(args.native, os.X_OK):
        raise RuntimeError("--native must be an already-built executable")
    if not 10 <= args.timeout <= 1800:
        raise ValueError("--timeout must be between 10 and 1800 seconds")
    args.output = args.output.resolve()
    private = prepare_output(args.output)
    for stage, rows in EXPECTED.items():
        for row, text in rows.items():
            (args.output / f"expected-{stage}-{row}.txt").write_bytes(text.encode())
    fixture = Fixture(args.output / "workspace", args.output / "session",
                      secrets.token_hex(24), [message(BOOT, 1)]).start()
    process = None
    state = {"status": "starting", "stage": "ready", "origin": fixture.origin,
             "launcher": str(args.native), "launcher_sha256": digest(args.native),
             "source_sha256": {path.name: digest(path) for path in
                               Path(__file__).parent.glob("*.py")},
             "timeout_s": args.timeout, "events_written": 0}
    started = time.monotonic()

    signals = StopSignals()
    primary = None
    try:
        env = os.environ.copy()
        env.update(private)
        env["PROTEUS_STARTUP_TRACE"] = "1"
        with (args.output / "native.log").open("w") as log:
            process = subprocess.Popen([str(args.native), str(args.output / "workspace"),
                                        "--origin", fixture.origin, "--token", fixture.token],
                                       env=env, stdout=log, stderr=log, start_new_session=True)
            state["pid"] = process.pid
            save(args.output / "state.json", state)
            next_stage = 0
            while not signals.requested:
                if fixture.errors:
                    raise RuntimeError("; ".join(fixture.errors))
                if process.poll() is not None:
                    raise RuntimeError(f"Native exited early ({process.returncode}); see native.log")
                if time.monotonic() - started > args.timeout:
                    raise TimeoutError("Fixture deadline reached")
                if (args.output / "control/stop").exists():
                    break
                if fixture.connected.is_set() and state["status"] == "starting":
                    # A shebang/Python wrapper can exec a different Native at
                    # the same path/PID. Hash its actual kernel image at READY.
                    state.update(launched_executable(process.pid))
                    state["status"] = "running"
                    save(args.output / "state.json", state)
                    print("READY " + json.dumps(state), flush=True)
                if state["status"] == "running" and next_stage < len(STAGES):
                    stage = STAGES[next_stage]
                    if (args.output / "control" / stage).exists():
                        emit_stage(fixture, stage)
                        delivered(fixture, signals=signals)
                        state["stage"] = stage
                        state["stage_written_ns"] = time.monotonic_ns()
                        record_delivery(args.output, fixture, state)
                        print("STAGE " + stage, flush=True)
                        next_stage += 1
                time.sleep(.05)
        state["status"] = "stopped"
    except BaseException as exc:
        primary = exc
        state.update(status="failed", error=type(exc).__name__ + ": " + str(exc))
        raise
    finally:
        def receipt():
            state["fixture_errors"] = fixture.errors
            state["elapsed_s"] = time.monotonic() - started
            with fixture.lock:
                save(args.output / "trace.json", fixture.trace)
            save(args.output / "state.json", state)

        finish_fixture(fixture, process, signals, state, receipt, primary)


def main():
    from scenario import COPY_ROWS, STAGES

    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    launch = commands.add_parser("run")
    launch.add_argument("--native", type=Path, required=True)
    launch.add_argument("--output", type=Path, required=True)
    launch.add_argument("--timeout", type=float, default=600)
    control = commands.add_parser("advance")
    control.add_argument("--output", type=Path, required=True)
    control.add_argument("--stage", choices=(*STAGES, "stop"), required=True)
    check = commands.add_parser("check-copy")
    check.add_argument("--output", type=Path, required=True)
    check.add_argument("--stage", choices=COPY_ROWS, required=True)
    check.add_argument("--row", choices=("primary", "secondary"), default="primary")
    check.add_argument("--file", type=Path, required=True)
    args = parser.parse_args()
    {"run": run, "advance": advance, "check-copy": check_copy}[args.command](args)


def run_cli(main, *extra_errors):
    """Report expected CLI failures; only smoke demos opt in to assertion errors."""
    try:
        main()
    except (OSError, RuntimeError, ValueError, TimeoutError, *extra_errors) as exc:
        print(f"ERROR: {exc}", file=sys.stderr, flush=True)
        sys.exit(1)


if __name__ == "__main__":
    run_cli(main)

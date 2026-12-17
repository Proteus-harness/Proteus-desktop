#!/usr/bin/env python3
"""Native Terminal lifecycle fixture with Settings; no Cargo/Core/models."""
import argparse
import ctypes
import importlib.util
import json
import os
from pathlib import Path
import secrets
import shutil
import time

from fixture import TerminalFixture, TRANSPORT

HERE = Path(__file__).resolve().parent
STREAM = HERE.parent / "native-stream"
spec = importlib.util.spec_from_file_location("native_terminal_launch_helpers", STREAM / "run.py")
helpers = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helpers)
digest = helpers.digest


def prepare(args):
    env = helpers.prepare_output(args.output, extensions="extensions")
    # Own the installed copy; toggles/removal never alter the source portable.
    shutil.copytree(args.terminal, args.output / "extensions/terminal")
    helpers.save_fixture_preferences(args.output)
    fixture = TerminalFixture(args.output, secrets.token_hex(24))
    env.update(SHELL="/bin/sh", PROTEUS_STARTUP_TRACE="1", PYTHONDONTWRITEBYTECODE="1")
    return fixture, env


def enable_subreaper():
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(36, 1, 0, 0, 0):  # Linux PR_SET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), "Cannot enable fixture child subreaper")


def reap_adopted():
    return helpers.reap_adopted("terminal", parse_all=False)


def run(args):
    enable_subreaper()
    fixture, env = prepare(args)
    started = time.monotonic()
    state = {"status": "starting", "origin": fixture.origin,
             "launcher": str(args.native), "launcher_sha256": digest(args.native),
             "source_sha256": {path.name: digest(path) for path in HERE.glob("*.py")},
             "transport_sha256": digest(TRANSPORT),
             "launch_helpers_sha256": digest(STREAM / "run.py"),
             "terminal_files_sha256": {str(path.relative_to(args.terminal)): digest(path)
                 for path in args.terminal.rglob("*") if path.is_file()}}

    def tick(process, _recorder):
        if process.poll() is not None:
            state["native_exit"] = process.returncode
            raise RuntimeError(f"Native exited without a stop request ({process.returncode})")
        if time.monotonic() - started > args.timeout:
            raise TimeoutError("Terminal fixture deadline reached")
        if fixture.connected.is_set() and state["status"] == "starting":
            state.update(helpers.launched_executable(process.pid), status="running")
            print("READY · synthetic session + Settings; GUI acceptance is separate", flush=True)

    # The subreaper is already enabled. Trace rows are only appended under the lock.
    helpers.run_observed(args, fixture, env, state, started, tick=tick,
                         append_only_trace=True, reaper=(None, reap_adopted))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--native", type=Path, required=True, help="Ready Native executable")
    parser.add_argument("--terminal", type=Path, required=True, help="Ready Terminal package directory")
    parser.add_argument("--timeout", type=float, default=1800)
    args = parser.parse_args()
    args.native = args.native.resolve(strict=True)
    args.terminal = args.terminal.resolve(strict=True)
    args.output = args.output.resolve()
    if not args.native.is_file() or not os.access(args.native, os.X_OK):
        parser.error("--native must be an already-built executable")
    if not args.terminal.is_dir():
        parser.error("--terminal must be a ready package directory")
    manifest = json.loads((args.terminal / "extension.json").read_text())
    if manifest.get("id") != "terminal":
        parser.error("--terminal must identify the ready Terminal extension")
    if not args.output.is_relative_to((HERE.parents[2] / "build/verification").resolve()):
        parser.error("--output must be under Desktop build/verification")
    if not 10 <= args.timeout <= 7200:
        parser.error("--timeout must be between 10 and 7200 seconds")
    run(args)


if __name__ == "__main__":
    helpers.run_cli(main)

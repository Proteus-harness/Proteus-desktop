#!/usr/bin/env python3
"""Hold ready Native on 16 deterministic SVG revisions; never invokes Cargo."""
import argparse
import ctypes
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import sys
import time

from corpus import STAGES, manifest
from fixture import SvgFixture, TRANSPORT

HERE = Path(__file__).resolve().parent
STREAM = HERE.parent / "native-stream"
sys.path.insert(0, str(STREAM))
spec = importlib.util.spec_from_file_location("native_svg_launch_helpers", STREAM / "run.py")
helpers = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helpers)
sys.path.pop(0)
save, digest = helpers.save, helpers.digest
SAMPLER = HERE.parents[3] / "Proteus-core/examples/performance/common/proc_sampler.py"


def sampler():
    return helpers.redacted_sampler(SAMPLER, "native_svg_sampler")


def prepare(args):
    env = helpers.prepare_output(args.output, extensions="extensions")
    package = args.output / "extensions/memory-svg"
    package.mkdir(mode=0o700)
    for name in ("renderer.py", "corpus.py"):
        shutil.copyfile(HERE / name, package / name)
    save(package / "extension.json", {
        "protocol": 1, "id": "memory-svg", "title": "Synthetic SVG memory fixture",
        "description": "Deterministic SVG churn; benchmark only", "icon": "chart-column",
        "command": [str(Path(sys.executable).resolve()), "renderer.py", str(args.output / "rendered.jsonl")],
        "surfaces": {"content": {"languages": ["memory-svg"], "formats": ["text/markdown"]}},
        "required_features": ["surfaces.content.v1", "widgets.svg.v1"],
        "author": "Proteus Project"})
    corpus = manifest()
    save(args.output / "corpus.json", corpus)
    helpers.save_fixture_preferences(args.output)
    fixture = SvgFixture(args.output, secrets.token_hex(24))
    env.update(SHELL="/bin/sh", PROTEUS_STARTUP_TRACE="1", PYTHONDONTWRITEBYTECODE="1")
    # Keep validating against the corpus generated for this run, not a
    # file that could be replaced while the fixture is receiving receipts.
    return fixture, env, corpus["stages"]


def read_receipts(output, expected_stages):
    path = output / "rendered.jsonl"
    if not path.exists():
        return []
    if path.stat().st_size > 512 * 4096:
        raise RuntimeError("Renderer receipt file exceeds bound")
    data = path.read_bytes()
    # A producer can be interrupted between write and newline; parse complete lines only.
    lines = data.splitlines() if data.endswith(b"\n") else data.splitlines()[:-1]
    if len(lines) > 512:
        raise RuntimeError("Renderer receipt count exceeds bound")
    rows = [json.loads(line) for line in lines]
    for row in rows:
        stage = row["stage"]
        if (type(stage) is not int or not 0 <= stage < STAGES
                or row["svg_sha256"] != expected_stages[stage]["svg_sha256"]):
            raise RuntimeError("Renderer receipt differs from deterministic corpus")
    return rows


def enable_subreaper():
    # Extension processes use their own process group. Adopt/reap them if Native exits first.
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(36, 1, 0, 0, 0):  # Linux PR_SET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), "Cannot enable benchmark child subreaper")


def reap_adopted():
    reaped = []
    deadline = time.monotonic() + 4
    while True:
        while True:
            try:
                pid, status = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                return reaped
            if not pid:
                break
            reaped.append({"pid": pid, "wait_status": status})
        children_file = Path(f"/proc/{os.getpid()}/task/{os.getpid()}/children")
        children = [int(pid) for pid in children_file.read_text().split()]
        for pid in children:
            try:
                os.kill(pid, signal.SIGKILL if time.monotonic() > deadline - 2 else signal.SIGTERM)
            except ProcessLookupError:
                pass
        if time.monotonic() > deadline:
            raise RuntimeError("Owned renderer children did not reap")
        time.sleep(.02)


def run(args):
    fixture, env, expected_stages = prepare(args)
    started = time.monotonic()
    state = {"status": "starting", "stage": "connecting", "native_verified": False,
             "origin": fixture.origin, "launcher": str(args.native), "launcher_sha256": digest(args.native),
             "source_sha256": {path.name: digest(path) for path in HERE.glob("*.py")},
             "corpus_sha256": digest(args.output / "corpus.json"),
             "extension_manifest_sha256": digest(args.output / "extensions/memory-svg/extension.json"),
             "transport_sha256": digest(TRANSPORT), "launch_helpers_sha256": digest(STREAM / "run.py"),
             "sampler_sha256": digest(SAMPLER), "marked_samples": {}}

    def update_receipts(strict):
        try:
            receipts = read_receipts(args.output, expected_stages)
            state.update(renderer_receipts=len(receipts), rendered_stages=sorted({row["stage"] for row in receipts}))
        except (ValueError, RuntimeError, KeyError, TypeError) as exc:
            if strict:
                raise
            state.update(status="failed", receipt_error=f"{type(exc).__name__}: {exc}")

    consumed = set()

    def tick(process, recorder):
        if process.poll() is not None:
            state["native_exit"] = process.returncode
            raise RuntimeError(f"Native exited without a stop request ({process.returncode})")
        if time.monotonic() - started > args.timeout:
            raise TimeoutError("SVG fixture deadline reached")
        if fixture.connected.is_set() and state["status"] == "starting":
            state.update(helpers.launched_executable(process.pid), status="running", stage="svg-00")
            recorder.mark("svg-00")
            print("READY · stage 00 snapshot delivered; paint acceptance is separate", flush=True)
        controls = sorted((args.output / "control").glob("next-*"))
        fresh = [control for control in controls if control.name not in consumed]
        if fresh:
            if len(fresh) != 1 or not re.fullmatch(r"next-\d{2}", fresh[0].name):
                raise RuntimeError("Request one exact next-NN stage at a time")
            stage = int(fresh[0].name[5:])
            delivered = {row["stage"] for row in read_receipts(args.output, expected_stages)}
            if fixture.stage not in delivered:
                raise RuntimeError("Previous stage has no SVG callback receipt; wait for renderer")
            fixture.advance(stage)
            consumed.add(fresh[0].name)
            state["stage"] = f"svg-{stage:02d}"
            recorder.mark(state["stage"])
        if (args.output / "control/clear").exists() and state["stage"] != "cleared":
            if STAGES - 1 not in {row["stage"] for row in read_receipts(args.output, expected_stages)}:
                raise RuntimeError("Final stage has no SVG callback receipt; wait for renderer")
            fixture.clear()
            state["stage"] = "cleared"
            recorder.mark("cleared")

    helpers.run_sampled(args, fixture, env, state, started, sampler=sampler, tick=tick,
                        update_receipts=update_receipts, reaper=(enable_subreaper, reap_adopted))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--native", type=Path, required=True, help="Ready Native launcher; must exec ELF")
    parser.add_argument("--timeout", type=float, default=1200)
    args = parser.parse_args()
    if not 10 <= args.timeout <= 7200:
        parser.error("--timeout must be between 10 and 7200 seconds")
    args.native = args.native.resolve(strict=True)
    if not args.native.is_file() or not os.access(args.native, os.X_OK):
        parser.error("--native must be an already-built executable")
    args.output = args.output.resolve()
    if not args.output.is_relative_to((HERE.parents[2] / "build/verification").resolve()):
        parser.error("--output must be under Desktop build/verification")
    run(args)


if __name__ == "__main__":
    helpers.run_cli(main)

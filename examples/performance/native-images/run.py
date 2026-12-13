#!/usr/bin/env python3
"""Hold an already-built Native against deterministic images; no Cargo/Core/models."""
import argparse
import importlib.util
import os
from pathlib import Path
import secrets
import sys
import time

from fixture import ImageFixture, TRANSPORT, corpus, validate

HERE = Path(__file__).resolve().parent
STREAM = HERE.parent / "native-stream"
# Reuse the existing launch/provenance/owned-group teardown helpers.
sys.path.insert(0, str(STREAM))
spec = importlib.util.spec_from_file_location("native_images_launch_helpers", STREAM / "run.py")
helpers = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helpers)
sys.path.pop(0)
save, digest = helpers.save, helpers.digest
SAMPLER = HERE.parents[3] / "Proteus-core/examples/performance/common/proc_sampler.py"


def sampler():
    return helpers.redacted_sampler(SAMPLER, "native_images_sampler")


def prepare(args):
    env = helpers.prepare_output(args.output)
    manifest = corpus(args.output, args.images, args.width, args.height)
    save(args.output / "corpus.json", {"images": manifest,
         "encoded_bytes": sum(row["encoded_bytes"] for row in manifest),
         "decoded_rgba_bytes": sum(row["decoded_rgba_bytes"] for row in manifest)})
    helpers.save_fixture_preferences(args.output)
    fixture = ImageFixture(args.output, secrets.token_hex(24), manifest,
                           image_delay_ms=args.image_delay_ms)
    env.update(SHELL="/bin/sh", PROTEUS_STARTUP_TRACE="1")
    if args.extensions:
        env["PROTEUS_EXTENSIONS_DIR"] = str(args.extensions)
    return fixture, env


def run(args):
    fixture, env = prepare(args)
    started = time.monotonic()
    state = {"status": "starting", "stage": "connecting", "native_verified": False,
             "origin": fixture.origin, "images": args.images, "width": args.width,
             "height": args.height, "decoded_rgba_bytes": args.images * args.width * args.height * 4,
             "image_delay_ms": args.image_delay_ms,
             "launcher": str(args.native), "launcher_sha256": digest(args.native),
             "source_sha256": {path.name: digest(path) for path in HERE.glob("*.py")},
             "transport_sha256": digest(TRANSPORT), "launch_helpers_sha256": digest(STREAM / "run.py"),
             "sampler_sha256": digest(SAMPLER), "marked_samples": {}}

    def tick(process, recorder):
        if process.poll() is not None:
            state["native_exit"] = process.returncode
            when = "before SSE connection" if state["status"] == "starting" else "without a stop request"
            raise RuntimeError(f"Native exited {when} ({process.returncode})")
        if time.monotonic() - started > args.timeout:
            raise TimeoutError("Image fixture deadline reached")
        if fixture.connected.is_set() and state["status"] == "starting":
            state.update(helpers.launched_executable(process.pid), status="running", stage="images")
            recorder.mark("images")
            print("READY · initial image snapshot delivered; GUI acceptance is separate", flush=True)
        if state["stage"] == "images" and (args.output / "control/replace").exists():
            fixture.replace()
            state["stage"] = "replaced"
            recorder.mark("replaced")
            print("STAGE replaced · empty transcript snapshot enqueued", flush=True)

    helpers.run_sampled(args, fixture, env, state, started, sampler=sampler, tick=tick)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--native", type=Path, required=True, help="Ready Native executable; no builds")
    parser.add_argument("--extensions", type=Path, help="Optional ready extensions; defaults to empty")
    parser.add_argument("--images", type=int, default=16)
    parser.add_argument("--width", type=int, default=2048)
    parser.add_argument("--height", type=int, default=1024)
    parser.add_argument("--image-delay-ms", type=int, default=50,
                        help="Synthetic fetch hold, 0–250 ms; identical for before/after")
    parser.add_argument("--timeout", type=float, default=1200)
    args = parser.parse_args()
    try:
        validate(args.images, args.width, args.height)
    except ValueError as exc:
        parser.error(str(exc))
    if not 10 <= args.timeout <= 7200:
        parser.error("--timeout must be between 10 and 7200 seconds")
    if not 0 <= args.image_delay_ms <= 250:
        parser.error("--image-delay-ms must be between 0 and 250")
    args.native = args.native.resolve(strict=True)
    if not args.native.is_file() or not os.access(args.native, os.X_OK):
        parser.error("--native must be an already-built executable")
    if args.extensions:
        args.extensions = args.extensions.resolve(strict=True)
        if not args.extensions.is_dir():
            parser.error("--extensions must be a ready directory")
    args.output = args.output.resolve()
    verification = HERE.parents[2] / "build/verification"
    if not args.output.is_relative_to(verification.resolve()):
        parser.error("--output must be under Desktop build/verification")
    run(args)


if __name__ == "__main__":
    helpers.run_cli(main)

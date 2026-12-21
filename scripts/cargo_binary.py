"""Resolve one binary from Cargo's emitted artifacts, never a guessed target path."""

import json
from pathlib import Path
import subprocess
import sys


def build_binary(cwd, package, binary, flags, manifest, *, environ=None):
    """Build the selected binary and return the exact existing Cargo output.

    Cargo owns target-directory/profile/config resolution. The manifest binds the
    artifact to the requested package without parsing Cargo's opaque package_id.
    Keep the inherited environment, including Cargo target/cache configuration.
    """
    cwd = Path(cwd).resolve()
    manifest = Path(manifest).resolve()
    command = [
        "cargo", "build", "--locked", *flags, "-p", package, "--bin", binary,
        "--message-format=json-render-diagnostics",
    ]
    print("+", " ".join(command), flush=True)
    # Drain diagnostics as they arrive instead of retaining the full transcript.
    # Keep the previous UTF-8 decoding and universal-newline handling.
    environment = {} if environ is None else {"env": environ}
    with subprocess.Popen(
        command, cwd=cwd, stdout=subprocess.PIPE, encoding="utf-8", **environment,
    ) as process:
        try:
            assert process.stdout is not None
            selected_executable, finished, invalid = _scan_messages(process.stdout, cwd, binary, manifest)
            status = process.wait()
        except BaseException:
            process.kill()
            process.wait()
            raise
    if status:
        raise subprocess.CalledProcessError(status, command)
    if invalid or finished != 1 or selected_executable is None:
        raise SystemExit(
            f"Cargo did not emit exactly one valid executable and successful completion "
            f"for {package}/{binary}"
        )
    output = cwd / selected_executable
    if not output.is_file():
        raise SystemExit(f"Cargo executable does not exist: {output}")
    return output


def _scan_messages(stream, cwd, binary, manifest):
    """Forward diagnostics and retain only the requested artifact and verdict."""
    selected_executable = None
    finished = 0
    invalid = False
    for line in stream:
        line = line.removesuffix("\n")
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            print(line, file=sys.stderr)
            # Cargo JSON mode does not cover every build participant.
            # Keep malformed object records distinct from ordinary prose.
            if line.lstrip().startswith("{"):
                invalid = True
            continue
        match message:
            case {"reason": "build-finished", "success": True}:
                finished += 1
            case {"reason": "compiler-message", "message": dict() as details}:
                diagnostic = details.get("rendered")
                if diagnostic is not None and not isinstance(diagnostic, str):
                    invalid = True
                elif diagnostic:
                    print(diagnostic, end="" if diagnostic.endswith("\n") else "\n", file=sys.stderr)
            case {"reason": "compiler-artifact", "target": dict() as target, "profile": dict() as profile}:
                # A matching normal binary still needs the requested package's manifest.
                if target.get("name") != binary or target.get("kind") != ["bin"] or profile.get("test", False):
                    continue
                artifact_manifest = message.get("manifest_path")
                if not isinstance(artifact_manifest, str) or (cwd / artifact_manifest).resolve() != manifest:
                    continue
                executable = message.get("executable")
                if not isinstance(executable, str) or not executable or selected_executable is not None:
                    invalid = True
                else:
                    selected_executable = executable
            case {"reason": "build-finished" | "compiler-message" | "compiler-artifact"}:
                invalid = True  # A known event with a malformed payload or an unsuccessful build.
            case dict():
                pass  # Other Cargo events, such as build-script-executed.
            case _:
                invalid = True
    return selected_executable, finished, invalid

"""Resolve one binary from Cargo's emitted artifacts, never a guessed target path."""

import json
from pathlib import Path
import subprocess
import sys

from json_lines import output_lines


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
    # stderr stays attached for Cargo progress/errors. Buffer only its JSON
    # stdout so failed builds can still have all rendered diagnostics forwarded.
    # Cargo emits UTF-8 JSON regardless of the calling shell's locale.
    environment = {} if environ is None else {"env": environ}
    result = subprocess.run(
        command, cwd=cwd, stdout=subprocess.PIPE, encoding="utf-8", check=False,
        **environment,
    )
    selected_executable = None
    finished = 0
    invalid = False
    for line in output_lines(result.stdout):
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            print(line, file=sys.stderr)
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
    if result.returncode:
        raise subprocess.CalledProcessError(result.returncode, command, output=result.stdout)
    if invalid or finished != 1 or selected_executable is None:
        raise SystemExit(
            f"Cargo did not emit exactly one valid executable and successful completion "
            f"for {package}/{binary}"
        )
    output = cwd / selected_executable
    if not output.is_file():
        raise SystemExit(f"Cargo executable does not exist: {output}")
    return output

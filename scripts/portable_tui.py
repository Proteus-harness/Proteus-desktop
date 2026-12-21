"""Native OpenCode Rust frontend included with Core in the Linux portable."""
import os
from pathlib import Path
import subprocess
import sys
import tomllib

from component_names import OPENTUI_NOTICES


def tui_workspace(desktop, source, environ=None):
    """Resolve the Rust workspace and Cargo environment without staging OpenTUI."""
    workspace = source / "packages/cli-rs"
    env = dict(os.environ if environ is None else environ)
    if not env.get("RUSTUP_TOOLCHAIN"):
        # The standalone upstream workspace has its own rust-toolchain.toml.
        # Avoid downloading a second toolchain during a Desktop build.
        toolchain = tomllib.loads((desktop / "rust-toolchain.toml").read_text())
        env["RUSTUP_TOOLCHAIN"] = toolchain["toolchain"]["channel"]
    if target := env.get("PROTEUS_TUI_TARGET_DIR"):
        env["CARGO_TARGET_DIR"] = str(Path(target).expanduser().resolve())
    elif env.get("PROTEUS_FORGE_BINARY") and (target := env.get("CARGO_TARGET_DIR")):
        env["CARGO_TARGET_DIR"] = str(Path(target) / "tui")
    return workspace, env


def prepare_tui(desktop, source, build, environ=None):
    """Return the prepared workspace and environment using the pinned native archive."""
    if sys.platform != "linux":
        raise SystemExit("Building the Proteus portable with its native TUI requires Linux")
    workspace, env = tui_workspace(desktop, source, environ)
    if target := env.get("CARGO_BUILD_TARGET"):
        rust = subprocess.check_output(["rustc", "-vV"], cwd=workspace, env=env, text=True)
        if f"host: {target}" not in rust.splitlines():
            raise SystemExit("Linux portable requires a native build. Unset CARGO_BUILD_TARGET.")

    command = [sys.executable, "script/opentui_native.py"]
    if archive := env.get("PROTEUS_OPENTUI_ARCHIVE"):
        command += ["--archive", str(Path(archive).expanduser().resolve())]
    else:
        command += ["--cache-dir", str((build / "opentui").resolve())]
    if env.get("CARGO_NET_OFFLINE", "").lower() in ("1", "true", "yes", "on"):
        command.append("--offline")
    print("+", " ".join(command), flush=True)
    # The helper prints a filesystem path, which need not decode in this locale.
    output = subprocess.check_output(command, cwd=workspace, env=env)
    library = Path(os.fsdecode(output.removesuffix(b"\n")))
    for name in ("libopentui.a", "opentui.h", *OPENTUI_NOTICES):
        if not library.is_absolute() or not (library / name).is_file():
            raise SystemExit(f"Missing OpenTUI artifact: {library / name}")
    env["OPENTUI_LIB_DIR"] = str(library)
    return workspace, env

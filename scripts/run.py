#!/usr/bin/env python3
"""Build/run Desktop, using ready runtime components from an existing portable."""
import argparse
from itertools import takewhile
import os
from pathlib import Path
import subprocess
import sys

from sources import ROOT, resolve
from runtime_paths import executable, portable_destination, require_extensions, require_modules
from desktop_toolchain import prepare_desktop
from extension_packages import build_dev_packages


def options(args):
    # Only runner flags before `--` are consumed. All application arguments stay
    # in their original order, including flags unknown to this wrapper.
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    default_base = portable_destination(forge=True)
    parser.add_argument("--base", type=Path, default=ROOT / default_base,
                        help=f"existing portable runtime (default: {default_base})")
    parser.add_argument("--build-extensions", action="store_true",
                        help="explicitly rebuild source extension packages")
    arguments = iter(args)
    config, application = parser.parse_known_args(takewhile(lambda arg: arg != "--", arguments))
    application.extend(arguments)
    return config, application


def check_backend_modules(backend, base, explicit, *, path):
    # Backend::launch prepends the selected executable's parent before spawn.
    parent = str(backend.parent)
    if os.pathsep in parent:
        raise SystemExit(f"Cannot add backend directory to PATH: {parent}")
    path = os.pathsep.join((parent, path))
    if not explicit:
        require_modules(base, path=path)
        return
    # An explicit alias of the base executable still selects the base runtime.
    try:
        base_backend = (base / "bin/proteus").resolve()
    except (OSError, RuntimeError):
        base_backend = None
    if backend == base_backend:
        require_modules(base, path=path)
        return

    # Match the Native module inventory's layout for an independent backend.
    # A wrapper without adjacent metadata can select its own installation.
    parent = backend.parent
    root = parent.parent if parent.name == "bin" else parent
    modules = root / "share/modules"
    try:
        modules.lstat()
    except FileNotFoundError:
        return
    except OSError as error:
        raise SystemExit(f"Cannot inspect module metadata in {modules}: {error}") from error
    require_modules(root, path=path)


def uses_local_backend(application):
    # Match the value-taking options in src/launch.rs without rewriting them.
    agent = origin = None
    arguments = iter(application)
    for arg in arguments:
        if arg == "--agent":
            agent = next(arguments, None)
        elif arg == "--origin":
            origin = next(arguments, None)
        elif arg in ("--config", "--token"):
            next(arguments, None)
    return origin is None and agent != "codex"


def configure_runtime(config, application, env):
    base = config.base.expanduser().resolve()
    env["PATH"] = str(base / "bin") + os.pathsep + env.get("PATH", "")
    hint = "Provide an existing portable with --base PATH or set PROTEUS_BIN to a ready backend."
    if uses_local_backend(application):
        override = env.get("PROTEUS_BIN")
        backend = executable(str(base / "bin/proteus") if override is None else override, path=env["PATH"])
        if backend is None:
            raise SystemExit(f"Ready Proteus backend not found. {hint}")
        env["PROTEUS_BIN"] = str(backend)
        check_backend_modules(backend, base, explicit=override is not None, path=env["PATH"])
    if config.build_extensions:
        extensions = resolve("extensions")
        directory = build_dev_packages(extensions, env)
    else:
        extension_path = env.get("PROTEUS_EXTENSIONS_DIR", str(base / "share/extensions"))
        if extension_path == "":
            raise SystemExit("PROTEUS_EXTENSIONS_DIR is empty; unset it to use the base extensions or specify a directory.")
        directory = Path(extension_path).expanduser().resolve()
    require_extensions(
        directory, path=env["PATH"], native=ROOT,
        bundled=not config.build_extensions and "PROTEUS_EXTENSIONS_DIR" not in env,
        hint="Use --base PATH with ready extensions, set PROTEUS_EXTENSIONS_DIR, or explicitly pass --build-extensions.",
    )
    env["PROTEUS_EXTENSIONS_DIR"] = str(directory)


def main(args):
    config, application = options(args)
    env = os.environ.copy()
    # Native's src/version.rs exits before opening any runtime for either
    # exact standalone spelling. An explicit wrapper build still takes effect.
    version_only = application in (["--version"], ["-V"]) and not config.build_extensions
    if not version_only:
        configure_runtime(config, application, env)
    env = prepare_desktop(ROOT, environ=env)
    if version_only:
        print("Building Desktop to print its version.", file=sys.stderr)
    else:
        print("Building/running Desktop only; using installed Codex or ready Proteus runtime and extensions.",
              file=sys.stderr)
    return subprocess.call(["cargo", "run", "--locked", "-p", "proteus-native", "--", *application], cwd=ROOT, env=env)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

"""Copy tracked standalone module assets and their relocatable launchers."""
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess

from component_names import HOOK_LAUNCHERS, HOOK_WIRE_FIXTURE
from package_record import file_sha256


def require_node():
    from runtime_paths import NODE_MINIMUM

    version = subprocess.check_output(
        ["node", "-p", "process.versions.node"], text=True,
    ).strip()
    minimum = tuple(map(int, NODE_MINIMUM.split(".")))
    if tuple(map(int, version.split(".")[:len(minimum)])) < minimum:
        raise SystemExit(f"Portable hook modules require Node.js {NODE_MINIMUM}+ on PATH")


def install_launcher(portable, name, entry):
    if not (portable / entry).is_file():
        raise SystemExit(f"Portable hook launcher {name} requires packaged file: {entry}")
    wrapper = portable / "bin" / name
    wrapper.parent.mkdir(parents=True, exist_ok=True)
    wrapper.write_text(
        '#!/bin/sh\nset -eu\n'
        'here=$(dirname "$(readlink -f "$0")")\n'
        f'exec node "${{here}}/../{entry}" "$@"\n'
    )
    wrapper.chmod(wrapper.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def assemble(core, modules, portable):
    """Stage sources only. The final gate also covers retained and reused packages."""
    from sources import copy_tracked

    adapter = portable / "share/modules/claude-command-hooks"
    sdk = portable / "share/modules/hook-process"
    copy_tracked(modules, "hook/claude-command-hooks", adapter)
    if (adapter / "tests/worker.test.mjs").is_file():
        wire = portable / "share" / HOOK_WIRE_FIXTURE
        if wire.resolve() != portable.resolve() / "share" / HOOK_WIRE_FIXTURE:
            raise SystemExit("Unexpected link in portable hook fixture path")
        copy_tracked(modules, HOOK_WIRE_FIXTURE, wire)
    copy_tracked(core, "examples/modules/hook-process", sdk)
    for repository, target in ((modules, adapter), (core, sdk)):
        shutil.copy2(repository / "LICENSE", target / "LICENSE")
    for name, entry in HOOK_LAUNCHERS.items():
        install_launcher(portable, name, entry)


def verify_hooks(portable, *, required=False):
    """Check the delivered hook contract once, after staging or relocation, without Node."""
    root = portable.resolve()
    adapter = root / "share/modules/claude-command-hooks"
    sdk = root / "share/modules/hook-process"
    worker, inspector = "proteus-hook-worker", "proteus-claude-hooks-inspect"
    with_adapter = required or os.path.lexists(adapter) or os.path.lexists(root / "bin" / inspector)
    if not with_adapter and not os.path.lexists(root / "bin" / worker):
        return  # An older portable may not expose hooks at all.

    def member(path):
        if path.resolve() != path or not path.is_file() or not path.stat().st_size:
            raise SystemExit(f"Missing or invalid portable hook file: {path}; rebuild modules")
        return path

    try:
        for name, entry in HOOK_LAUNCHERS.items():
            if name == inspector and not with_adapter:
                continue
            launcher = member(root / "bin" / name)
            if not os.access(launcher, os.X_OK):
                raise SystemExit(f"Not executable: {launcher}; rebuild modules")
            member(root / entry)
        member(sdk / "LICENSE")
        if not with_adapter:
            return  # A standalone worker doesn't require the Claude adapter.
        member(adapter / "LICENSE")
        # The two entry points import these adapter siblings. An otherwise
        # complete retained bundle cannot start the hooks without them.
        for name in ("entry.mjs", "config.mjs", "matcher.mjs", "sdk.mjs"):
            member(adapter / "src" / name)
        if (adapter / "tests/worker.test.mjs").is_file():
            member(root / "share" / HOOK_WIRE_FIXTURE)
        pin = json.loads(member(adapter / "sdk-pin.json").read_text(encoding="utf-8"))
        hashes = pin.get("sha256") if isinstance(pin, dict) else None
        if not isinstance(hashes, dict) or "worker.mjs" not in hashes:
            raise SystemExit("Missing portable hook SDK pin; rebuild modules")
        for name, expected in hashes.items():
            if not name or Path(name).is_absolute() or ".." in Path(name).parts:
                raise SystemExit(f"Invalid portable hook SDK name: {name!r}")
            if file_sha256(member(sdk / name)) != expected:
                raise SystemExit(f"Portable hook SDK pin mismatch: {name}; rebuild modules")
    except (OSError, ValueError, RuntimeError) as error:
        raise SystemExit(f"Cannot verify portable hooks: {error}; rebuild modules") from error

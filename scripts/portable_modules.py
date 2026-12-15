"""Copy tracked standalone module assets and their relocatable launchers."""
import hashlib
import json
import shutil
import stat
import subprocess

from component_names import HOOK_LAUNCHERS, HOOK_WIRE_FIXTURE
from sources import copy_tracked
from runtime_paths import NODE_MINIMUM


def require_node():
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
    """Copy the hook SDK after portable's Node preflight, without enabling hooks."""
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
    pin = json.loads((adapter / "sdk-pin.json").read_text())
    for name, expected in pin["sha256"].items():
        if hashlib.sha256((sdk / name).read_bytes()).hexdigest() != expected:
            raise SystemExit(f"Portable hook SDK pin mismatch: {name}")
    for name, entry in HOOK_LAUNCHERS.items():
        install_launcher(portable, name, entry)

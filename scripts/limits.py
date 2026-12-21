"""Keeps heavy local builds from taking the whole machine.

`limit()` re-runs the calling script in a systemd user scope with a CPU and
memory cap, at the lowest CPU and disk priority, and caps cargo jobs. Defaults:
40% of the CPUs available to the process and of the memory. `PROTEUS_BUILD_SHARE=70` changes the share,
`PROTEUS_BUILD_SHARE=100` turns the cap off; CI (`CI` set) runs uncapped.
"""
import math
import os
import shutil
import subprocess
import sys

MARK = "PROTEUS_BUILD_LIMITED"


def memory_mib():
    try:
        with open("/proc/meminfo") as meminfo:
            for line in meminfo:
                if line.startswith("MemTotal:"):
                    return int(line.split()[1]) // 1024
    except OSError:
        pass
    return None


def user_scope_reachable():
    if not (sys.platform.startswith("linux") and os.environ.get("XDG_RUNTIME_DIR")
            and shutil.which("systemd-run")):
        return False
    systemctl = shutil.which("systemctl")
    if not systemctl:
        return True  # Cannot probe; keep using the configured scope runner.
    try:
        return subprocess.run(
            [systemctl, "--user", "show", "--property=Version", "--value"],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            timeout=2,
        ).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def limit():
    if os.environ.get(MARK) or os.environ.get("CI"):
        return
    share = int(os.environ.get("PROTEUS_BUILD_SHARE", "40"))
    if share >= 100:
        return
    os.environ[MARK] = "1"
    try:
        cpus = len(os.sched_getaffinity(0))
    except (AttributeError, OSError):
        cpus = os.cpu_count() or 1
    os.environ.setdefault("CARGO_BUILD_JOBS", str(max(1, math.ceil(cpus * share / 100))))
    command = [sys.executable, *sys.argv]
    if user_scope_reachable():
        properties = ["-p", f"CPUQuota={cpus * share}%"]
        memory = memory_mib()
        if memory:
            high = memory * share // 100
            properties += ["-p", f"MemoryHigh={high}M", "-p", f"MemoryMax={high + memory // 8}M"]
        command = ["systemd-run", "--user", "--scope", "--quiet", *properties, *command]
    if shutil.which("ionice"):
        command = ["ionice", "-c", "3", *command]
    if shutil.which("nice"):
        command = ["nice", "-n", "19", *command]
    try:
        os.execvp(command[0], command)
    except OSError:
        # No scope available: keep only the job cap and a low priority.
        os.nice(19)

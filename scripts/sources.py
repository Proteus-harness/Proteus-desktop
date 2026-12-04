"""Resolve build sources and copy tracked slices of their worktrees."""
import json
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parent.parent


def resolve(name):
    spec = json.loads((ROOT / "repositories.json").read_text())[name]
    override = os.environ.get(spec["env"])
    if override:
        path = Path(override).expanduser().resolve()
        if not (path / spec["marker"]).is_file():
            raise SystemExit(f"Invalid {spec['env']}: {path}")
        return path
    local = (ROOT / spec["local"]).resolve()
    if (local / spec["marker"]).is_file():
        return local
    path = ROOT / "build/sources" / name
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        subprocess.run(["git", "clone", "--no-checkout", spec["url"], str(path)], check=True)
    present = subprocess.run(["git", "cat-file", "-e", spec["rev"] + "^{commit}"], cwd=path,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0
    if not present:
        subprocess.run(["git", "fetch", "origin", spec["rev"]], cwd=path, check=True)
    subprocess.run(["git", "checkout", "--detach", spec["rev"]], cwd=path, check=True,
                   stdout=subprocess.DEVNULL)
    return path


def copy_tracked(repository, source, target, *, required=True):
    """Use tracked names but copy current worktree bytes and file metadata."""
    source = Path(source)
    tracked = subprocess.check_output(
        ["git", "ls-files", "-z", "--", str(source)], cwd=repository,
    )
    if required and not tracked:
        raise SystemExit(f"No tracked module sources found in {repository / source}")
    previous_parent = None
    for name in tracked.split(b"\0"):
        if name:
            relative = Path(name.decode())
            destination = target / relative.relative_to(source)
            parent = destination.parent
            if parent != previous_parent:
                parent.mkdir(parents=True, exist_ok=True)
                previous_parent = parent
            shutil.copy2(repository / relative, destination)

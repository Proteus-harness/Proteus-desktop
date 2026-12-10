"""Resolve build sources and copy tracked slices of their worktrees."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent


def _run_git(args, cwd):
    subprocess.run(args, cwd=cwd, check=True)


@contextmanager
def staged_checkout(destination, url, *, run=_run_git):
    """Publish a fresh source checkout only after its initial pin was materialized."""
    with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
        staged = Path(temporary) / "checkout"
        run(["git", "init", "--quiet", "--object-format=sha1", staged], Path(temporary))
        run(["git", "remote", "add", "origin", url], staged)
        yield staged
        staged.rename(destination)


def _detach(path, revision):
    subprocess.run(["git", "checkout", "--detach", revision], cwd=path, check=True,
                   stdout=subprocess.DEVNULL)


def require_source_pin(name, spec):
    """A release pin identifies one exact commit, not a movable Git revision."""
    revision = spec.get("rev")
    if not isinstance(revision, str) or not re.fullmatch(r"[0-9a-f]{40}", revision):
        raise SystemExit(f"{name} must pin a full commit SHA")
    return revision


def resolve(name, *, pinned=False):
    spec = json.loads((ROOT / "repositories.json").read_text())[name]
    override = os.environ.get(spec["env"])
    if override and not pinned:
        path = Path(override).expanduser().resolve()
        if not (path / spec["marker"]).is_file():
            raise SystemExit(f"Invalid {spec['env']}: {path}")
        return path
    local = ROOT / spec["local"]
    if not pinned:
        local = local.resolve()
        if (local / spec["marker"]).is_file():
            return local
    revision = require_source_pin(name, spec) if pinned else spec["rev"]
    path = ROOT / "build/sources" / name
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        with staged_checkout(path, spec["url"]) as staged:
            _run_git(["git", "fetch", "--depth=1", "origin", revision], staged)
            _detach(staged, revision)
        return path
    present = subprocess.run(["git", "cat-file", "-e", revision + "^{commit}"], cwd=path,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0
    if not present:
        _run_git(["git", "fetch", "origin", revision], path)
    if pinned and subprocess.check_output(
        ["git", "status", "--porcelain", "--untracked-files=no"], cwd=path, text=True,
    ).strip():
        raise SystemExit(f"Tracked changes in pinned source checkout: {path}")
    _detach(path, revision)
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
            relative = Path(os.fsdecode(name))
            destination = target / relative.relative_to(source)
            parent = destination.parent
            if parent != previous_parent:
                parent.mkdir(parents=True, exist_ok=True)
                previous_parent = parent
            shutil.copy2(repository / relative, destination)

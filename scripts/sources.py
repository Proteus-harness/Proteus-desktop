"""Resolve build sources and copy tracked slices of their worktrees."""
from contextlib import contextmanager
from itertools import groupby
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent


def run_logged(args, cwd=ROOT, **kwargs):
    command = list(map(str, args))
    print("+", " ".join(command), flush=True)
    subprocess.run(command, cwd=cwd, check=True, **kwargs)


def checkout_path(build, name):
    """Return the checkout shared by dev fallback, pinned CI and release smoke."""
    return build / "sources" / name


def release_source_path(value, name):
    """An absent release override has a default; an empty override must never select cwd."""
    if value == "":
        raise SystemExit(f"{name} is empty; unset it to use the default pinned checkout or specify a directory.")
    return Path(value)


def _run_git(args, cwd):
    subprocess.run(args, cwd=cwd, check=True)


@contextmanager
def source_checkout(destination, spec, *, run=_run_git):
    """Prepare one managed checkout at a time, publishing only a complete clone."""
    import fcntl

    destination.parent.mkdir(parents=True, exist_ok=True)
    # Keep this sibling inode after release: waiters and new builds must lock the same file.
    lock_path = destination.parent / f".{destination.name}.checkout.lock"
    with lock_path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if destination.exists():
            require_checkout_root(destination)
            yield destination, False
            return
        url = spec["url"]
        with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
            staged = Path(temporary) / "checkout"
            run(["git", "init", "--quiet", "--object-format=sha1", staged], Path(temporary))
            run(["git", "remote", "add", "origin", url], staged)
            yield staged, True
            staged.rename(destination)


def require_checkout_root(path):
    # Git may find an enclosing product checkout from an ordinary cache
    # directory. Do not accidentally use that other working tree.
    if path.is_dir():
        result = subprocess.run(
            ["git", "rev-parse", "--show-toplevel"], cwd=path,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        actual = os.fsdecode(result.stdout.removesuffix(b"\n"))
        if result.returncode == 0 and actual and Path(actual).resolve() == path.resolve():
            return
    raise SystemExit(f"Expected a managed Git checkout rooted at {path}; inspect it before retrying")


def require_source_pin(name, spec):
    """A release pin identifies one exact commit, not a movable Git revision."""
    revision = spec.get("rev")
    if not isinstance(revision, str) or not re.fullmatch(r"[0-9a-f]{40}", revision):
        raise SystemExit(f"{name} must pin a full commit SHA")
    return revision


def _commit_available(path, revision, *, pinned):
    # A local development ref may peel a tag; a release manifest records the
    # exact commit ID and must not silently use a different object's name.
    ref = revision if pinned else revision + "^{commit}"
    result = subprocess.run(["git", "cat-file", "-t", ref], cwd=path,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if result.returncode:
        return False
    if pinned and result.stdout != b"commit\n":
        raise SystemExit(f"Pinned revision {revision} is not a commit object: {path}")
    return True


def fetch_revision(path, revision, *, shallow, pinned, run=_run_git):
    """Fetch from the configured origin; a pin must name a commit, not a tag object."""
    depth = ["--depth=1"] if shallow else []
    run(["git", "fetch", *depth, "origin", revision], path)
    if pinned and not _commit_available(path, revision, pinned=True):
        raise SystemExit(f"Missing pinned commit {revision}: {path}")


def source_resolver(*, pinned=False):
    """Bind a group of component lookups to one repositories.json revision."""
    specs = json.loads((ROOT / "repositories.json").read_text())
    return lambda name: _resolve(name, specs[name], pinned=pinned)


def resolve(name, *, pinned=False):
    return source_resolver(pinned=pinned)(name)


def _resolve(name, spec, *, pinned):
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
    path = checkout_path(ROOT / "build", name)
    with source_checkout(path, spec) as (checkout, fresh):
        if fresh or not _commit_available(checkout, revision, pinned=pinned):
            # First fetch is shallow. Preserve full development clones on updates.
            shallow = fresh or (pinned and subprocess.check_output(
                ["git", "rev-parse", "--is-shallow-repository"], cwd=checkout,
            ).strip() == b"true")
            fetch_revision(checkout, revision, shallow=shallow, pinned=pinned)
        # Only the presence of a tracked change matters; filenames are not text.
        if pinned and not fresh and subprocess.check_output(
            ["git", "status", "--porcelain", "-z", "--no-renames", "--untracked-files=no"], cwd=checkout,
        ):
            raise SystemExit(f"Tracked changes in pinned source checkout: {checkout}")
        subprocess.run(["git", "checkout", "--detach", revision], cwd=checkout, check=True,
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
    # Unmerged index stages are adjacent names for the same worktree file.
    names = (match[0] for match in re.finditer(rb"[^\0]+", tracked))
    paths = (Path(os.fsdecode(name)) for name, _ in groupby(names))
    copies = ((repository / path, target / path.relative_to(source)) for path in paths)
    for directory, entries in groupby(copies, key=lambda pair: pair[1].parent):
        directory.mkdir(parents=True, exist_ok=True)
        for source_file, destination in entries:
            shutil.copy2(source_file, destination)

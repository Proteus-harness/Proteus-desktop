"""Publish individual files and locked package directories."""
from contextlib import contextmanager
from pathlib import Path
import shutil
import stat
import tempfile


@contextmanager
def staged_file(destination, *, prefix=None, name=None, directory=None):
    """Stage beside the destination by default; replace only after writing finishes."""
    with tempfile.TemporaryDirectory(dir=destination.parent if directory is None else directory, prefix=prefix) as work:
        staged = Path(work) / (name or destination.name)
        yield staged
        staged.replace(destination)


@contextmanager
def update_lock(destination):
    """Serialize cooperating updates of a published directory, including its base read."""
    import fcntl
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Keep this inode after close: unlinking would split existing waiters from
    # new entrants. The sibling stays stable while the package is renamed.
    path = destination.parent / f".{destination.name}.update.lock"
    with path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        # Do not build or stage an update that is already unable to publish.
        _publish_state(destination)
        yield


def _publish_state(destination):
    previous = destination.with_name(destination.name + ".previous")
    # The rollback name is occupied even if its link target is unavailable.
    try:
        previous.lstat()
    except FileNotFoundError:
        pass
    else:
        raise SystemExit(f"Unresolved previous package at {previous}; inspect it before retrying")
    # Only a directory can be moved aside and retired by rmtree after commit.
    try:
        mode = destination.lstat().st_mode
    except FileNotFoundError:
        return previous, False
    if not stat.S_ISDIR(mode):
        raise SystemExit(f"Expected package directory at {destination}; inspect it before retrying")
    return previous, True


def publish(stage, destination):
    """Rollback on a failed final rename; the old package survives all build failures."""
    previous, had_previous = _publish_state(destination)
    if had_previous:
        destination.rename(previous)
    try:
        stage.rename(destination)
    except BaseException:
        if had_previous:
            previous.rename(destination)
        raise
    if had_previous:
        shutil.rmtree(previous)

"""Publish individual files and locked package directories."""
from contextlib import contextmanager
import errno
import json
import os
from pathlib import Path
import shutil
import stat
import sys
import tempfile


@contextmanager
def staged_file(destination, *, prefix=None, name=None, directory=None):
    """Stage beside the destination by default; replace only after writing finishes."""
    with tempfile.TemporaryDirectory(dir=destination.parent if directory is None else directory, prefix=prefix) as work:
        staged = Path(work) / (name or destination.name)
        yield staged
        staged.replace(destination)


def publish_report(path, report):
    """Readers of the regular report path see either complete receipt, never half of one."""
    data = json.dumps(report, indent=2) + "\n"
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        info = path.stat()
    except FileNotFoundError:
        info = None
    # Explicit pipes, device outputs, hard-linked files and write errors retain
    # the normal write semantics of --report instead of replacing their inode.
    if info and (not stat.S_ISREG(info.st_mode) or info.st_nlink > 1 or not os.access(path, os.W_OK)):
        path.write_text(data)
        return
    path = path.resolve()  # publish to the target, without replacing a caller's symlink
    with staged_file(path, name="report.json") as staged:
        staged.write_text(data)
        if info:
            staged.chmod(info.st_mode & 0o777)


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
        installed = destination.lstat()
    except FileNotFoundError:
        return previous, None
    if not stat.S_ISDIR(installed.st_mode):
        raise SystemExit(f"Expected package directory at {destination}; inspect it before retrying")
    return previous, installed


def _exchange(stage, destination):
    """Linux directory exchange, as in src/declarative/generation.rs."""
    if sys.platform != "linux":
        return False
    try:
        import ctypes
        rename = ctypes.CDLL(None, use_errno=True).renameat2
    except (ImportError, AttributeError):
        return False
    rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
    rename.restype = ctypes.c_int
    at_fdcwd, rename_exchange = -100, 2
    if rename(at_fdcwd, os.fsencode(stage), at_fdcwd, os.fsencode(destination), rename_exchange) == 0:
        return True
    code = ctypes.get_errno()
    if code in (errno.ENOSYS, errno.EOPNOTSUPP, errno.EINVAL):
        return False
    raise OSError(code, os.strerror(code), stage, None, destination)


def _recover(destination, previous, installed, staged, failure):
    # A handled interruption can arrive either side of a successful rename.
    try:
        current = destination.lstat()
    except FileNotFoundError:
        if os.path.samestat(previous.lstat(), installed):
            previous.rename(destination)
        else:
            failure.add_note(f"Unexpected backup at {previous}; check {destination}")
    else:
        if os.path.samestat(current, staged):
            failure.add_note(f"New package is already live at {destination}; check for {previous}")
        elif not os.path.samestat(current, installed):
            failure.add_note(f"Unexpected package at {destination}; check for {previous}")


def publish(stage, destination):
    """Keep the public name present across replacements where exchange is supported."""
    previous, installed = _publish_state(destination)
    staged = stage.lstat()
    if not stat.S_ISDIR(staged.st_mode) or (installed and os.path.samestat(staged, installed)):
        raise SystemExit(f"Expected a separate staging directory at {stage}")
    if installed is None:
        stage.rename(destination)
        return
    try:
        if _exchange(stage, destination):
            stage.rename(previous)  # Retire the old tree under the usual recovery name.
        else:
            destination.rename(previous)
            stage.rename(destination)
    except BaseException as failure:
        try:
            _recover(destination, previous, installed, staged, failure)
        except OSError as error:
            failure.add_note(f"Cannot restore {destination} from {previous}: {error}")
        raise
    # No rollback once retirement starts: the old tree may be incomplete.
    try:
        if not os.path.samestat(previous.lstat(), installed):
            raise OSError(f"Refusing to remove an unexpected package at {previous}")
        shutil.rmtree(previous)
    except BaseException as failure:
        failure.add_note(f"New package is already live at {destination}; check for {previous}")
        raise

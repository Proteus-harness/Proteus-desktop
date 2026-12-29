"""Publish individual files and locked package directories."""
from contextlib import ExitStack, contextmanager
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


# Only the publisher marks retired trees. A matching name alone (including a
# reused inode), a copied marker or a link must never authorize traversal.
_RETIRED = b"user.proteus.retired.v1"


def _retired_name(destination, info):
    return f".{destination.name}.retired-{info.st_dev:x}-{info.st_ino:x}"


def _require_tree(path, expected):
    if not os.path.samestat(path.lstat(), expected):
        raise OSError(f"Refusing to remove an unexpected package at {path}")


def _guard_programs(path, info, locks, parent=None):
    # Do not even open linked directories. Pin each directory before inspecting
    # children and refuse to cross onto another filesystem.
    directory = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
    try:
        if not os.path.samestat(info, os.fstat(directory)):
            raise OSError("Directory changed during retirement")
        with os.scandir(directory) as entries:
            for entry in entries:
                item = entry.stat(follow_symlinks=False)
                if item.st_dev != info.st_dev:
                    raise OSError("Mount inside package")
                if stat.S_ISDIR(item.st_mode):
                    _guard_programs(entry.name, item, locks, directory)
                elif stat.S_ISREG(item.st_mode) and item.st_mode & 0o111:
                    if item.st_nlink != 1:
                        raise OSError("Shared executable inode")
                    # No writes or truncation. Keep the descriptors until unlink
                    # so another exec cannot race a negative check.
                    fd = os.open(entry.name, os.O_WRONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
                    locks.callback(os.close, fd)
                    if not os.path.samestat(item, os.fstat(fd)):
                        raise OSError("Executable changed during retirement")
    finally:
        os.close(directory)


def _remove_idle(path, installed):
    """Linux denies write opens on executing inodes, even across PID namespaces."""
    with ExitStack() as locks:
        try:
            _guard_programs(path, installed, locks)
        except OSError as error:
            if error.errno != errno.ETXTBSY:
                print(f"Keeping {path}: cannot check running programs: {error}", file=sys.stderr)
            return False
        _require_tree(path, installed)
        shutil.rmtree(path)
        return True


def _collect_retired(destination):
    prefix = f".{destination.name}.retired-"
    for name in os.listdir(destination.parent):
        if not name.startswith(prefix):
            continue
        path = destination.parent / name
        info = path.lstat()
        if not stat.S_ISDIR(info.st_mode) or name != _retired_name(destination, info):
            continue
        try:
            marker = os.getxattr(path, _RETIRED, follow_symlinks=False)
        except OSError as error:
            if error.errno in (errno.ENODATA, errno.ENOTSUP):
                continue
            raise
        if marker == os.fsencode(name):
            _remove_idle(path, info)


def _recover(destination, previous, installed, stage, staged, failure):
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
        elif os.path.lexists(previous) and os.path.samestat(previous.lstat(), staged):
            previous.rename(stage)


def publish(stage, destination):
    """Keep the public name present across replacements where exchange is supported."""
    previous, installed = _publish_state(destination)
    staged = stage.lstat()
    if not stat.S_ISDIR(staged.st_mode) or (installed and os.path.samestat(staged, installed)):
        raise SystemExit(f"Expected a separate staging directory at {stage}")
    if sys.platform == "linux":
        _collect_retired(destination)
    if installed is None:
        stage.rename(destination)
        return
    try:
        # portable.py auto-removes stage even on KeyboardInterrupt. Exchange
        # from outside that temporary directory so it can never reap a live bin.
        portable = sys.platform == "linux" and os.path.lexists(destination / "bin")
        if portable:
            stage.rename(previous)
        if _exchange(previous if portable else stage, destination):
            if not portable:
                stage.rename(previous)
        else:
            if portable:
                previous.rename(stage)
            destination.rename(previous)
            stage.rename(destination)
    except BaseException as failure:
        try:
            _recover(destination, previous, installed, stage, staged, failure)
        except OSError as error:
            failure.add_note(f"Cannot restore {destination} from {previous}: {error}")
        raise
    # No rollback once retirement starts: the old tree may be incomplete.
    try:
        _require_tree(previous, installed)
        if sys.platform != "linux":
            shutil.rmtree(previous)
        elif not _remove_idle(previous, installed):
            retained = destination.parent / _retired_name(destination, installed)
            if os.path.lexists(retained):
                raise OSError(f"Refusing to replace {retained}")
            _require_tree(previous, installed)
            os.setxattr(previous, _RETIRED, os.fsencode(retained.name),
                        flags=os.XATTR_CREATE, follow_symlinks=False)
            previous.rename(retained)
    except BaseException as failure:
        failure.add_note(f"New package is already live at {destination}; check for {previous}")
        raise

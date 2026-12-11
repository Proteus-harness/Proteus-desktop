"""Deterministic tar headers for a fixed bundle or release payload."""
from contextlib import contextmanager
import gzip
import os
import tarfile


def linux_archive_stem(bundle, version):
    """Shared name of a Portable build and its Linux debug companion."""
    return f"{bundle}-{version}-linux-{os.uname().machine}"


def normalize_member(member):
    member.mtime = member.uid = member.gid = 0
    member.uname = member.gname = ""
    return member


@contextmanager
def open_archive(path):
    with (path.open("wb") as raw,
          gzip.GzipFile(filename="", fileobj=raw, mode="wb", compresslevel=8, mtime=0) as compressed,
          tarfile.open(fileobj=compressed, mode="w") as archive):
        yield archive

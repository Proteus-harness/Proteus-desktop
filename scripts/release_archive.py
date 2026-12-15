"""Write-only tar archives and deterministic release headers."""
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


class UnindexedTarWriter(tarfile.TarFile):
    def addfile(self, tarinfo, fileobj=None):
        super().addfile(tarinfo, fileobj)
        # Keep inode identities for hard links, not the previous headers.
        self.members.clear()


@contextmanager
def open_archive(path):
    with (path.open("wb") as raw,
          gzip.GzipFile(filename="", fileobj=raw, mode="wb", compresslevel=8, mtime=0) as compressed,
          UnindexedTarWriter.open(fileobj=compressed, mode="w") as archive):
        yield archive

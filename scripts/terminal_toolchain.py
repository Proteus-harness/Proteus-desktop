#!/usr/bin/env python3
"""Prepare the pinned, build-only Ghostty toolchain without touching system tools.

The public entry point ``prepare(root, environ)`` returns the environment for
Cargo (including absolute ZIG). Runtime portable archives do not include these
files. Existing Cargo/Zig caches are retained.
"""
from __future__ import annotations

import argparse
from functools import partial
import hashlib
import fcntl
import json
import os
import platform
import re
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import tarfile

from package_publication import publish_report, staged_file
from package_record import file_sha256

if __package__:
    from .release_archive import UnindexedTarWriter
else:
    from release_archive import UnindexedTarWriter

ZIG_VERSION = "0.17.0"
ZIG_DISTRIBUTION = f"zig-x86_64-linux-{ZIG_VERSION}"
ZIG_ARCHIVE = f"{ZIG_DISTRIBUTION}.tar.xz"
ZIG_URL = f"https://ziglang.org/download/{ZIG_VERSION}/{ZIG_ARCHIVE}"
ZIG_SHA256 = "1cbe9df9f27e6b78d14ccbca43b6703a404ef79ef1c463de901d7f088d4e2026"
# Exact upstream revisions and Zig package content hashes from Ghostty 83fb956.
# Primary project archives avoid the deps.files.ghostty.org mirror, which may
# reject requests from some build environments. Hashes remain unchanged.
PACKAGES = [
    ("uucode", "https://codeload.github.com/jacobsandlund/uucode/tar.gz/ea62149739404a73c202b48a33bf6dd2af4bd9b0",
     "uucode-0.2.0-ZZjBPoGFVgCiflJNFc6Io8xzC67B6PA5bUkk4LT0kCxg"),
    ("translate-c", "https://codeberg.org/ziglang/translate-c/archive/02ff0c523fb92a38939b04d0145c4a9602a74d56.tar.gz",
     "translate_c-2.0.0-Q_BUWltOBwBYABF84EUL208pIFeUIwbBs29FmVBaafN5"),
    ("aro", "https://codeberg.org/ziglang/arocc/archive/d0c8c4d9c55daa7ef6e40cf0f630a5b5e900989b.tar.gz",
     "aro-0.0.0-JSD1QtuBNwCASyBtNF3pqTl_W3oAJQGEVyFAtrBSE_Pa"),
    ('highway', 'https://codeload.github.com/google/highway/tar.gz/66486a10623fa0d72fe91260f96c892e41aceb06',
     'N-V-__8AAGmZhABbsPJLfbqrh6JTHsXhY6qCaLAQyx25e0XE'),
    ('wuffs', 'https://codeload.github.com/google/wuffs-mirror-release-c/tar.gz/7411f488fe2e2c205c3d3b3d28638b7356522930',
     'N-V-__8AAP5JWgCGP_AD0teWpa4krRvE9VPZzvviGdbmN4jI'),
    ('zlib', 'https://codeload.github.com/madler/zlib/tar.gz/refs/tags/v1.3.1',
     'N-V-__8AAB0eQwD-0MdOEBmz7intriBReIsIDNlukNVoNu6o'),
    ('pixels', 'https://codeload.github.com/make-github-pseudonymous-again/pixels/tar.gz/d843c2714d32e15b48b8d7eeb480295af537f877',
     'N-V-__8AADYiAAB_80AWnH1AxXC0tql9thT-R-DYO1gBqTLc'),
]


def download(url: str, destination: Path, sha256: str | None = None, *, offline: bool = False) -> str:
    if destination.exists():
        digest = file_sha256(destination)
        if not sha256 or digest == sha256:
            return digest
        if offline:
            raise RuntimeError(f"{destination}: SHA256 mismatch: {digest}")
    elif offline:
        raise RuntimeError(f"Offline Ghostty toolchain cache is missing {destination}; prepare it once online")
    destination.parent.mkdir(parents=True, exist_ok=True)
    import urllib.request

    # Keep the old cache entry until the entire replacement is verified.
    with staged_file(destination, prefix=".zig-download.") as temporary:
        with urllib.request.urlopen(url, timeout=60) as response, temporary.open("wb") as output:
            shutil.copyfileobj(response, output)
        if sha256 and (digest := file_sha256(temporary)) != sha256:
            raise RuntimeError(f"{url}: SHA256 mismatch: {digest}")
    digest = file_sha256(destination)
    if sha256 and digest != sha256:
        raise RuntimeError(f"{destination}: SHA256 mismatch: {digest}")
    return digest


def flatten_archive(source: Path, destination: Path) -> None:
    """Strip the archive's one enclosing directory, preserving package content.

    Zig 0.17's local-tar fetch otherwise writes two enclosing directories into
    its cache. The first fetch prints the right content hash but later builds
    fail the same hash on the malformed cached package. A flat input archive
    yields the ordinary one-directory Zig cache layout.
    """
    if destination.exists():
        return
    prefix = None
    # This is local input to zig fetch, not the shipped release archive.
    with (staged_file(destination, prefix=".zig-normalize.") as temporary,
          tarfile.open(source) as archive,
          UnindexedTarWriter.open(temporary, "w:gz", compresslevel=6) as output):
        while (member := archive.next()) is not None:
            # Read files by TarInfo and copy links as headers, without lookups.
            archive.members.clear()
            if member.type in (tarfile.XHDTYPE, tarfile.XGLTYPE):
                continue
            parts = PurePosixPath(member.name).parts
            if not parts or ".." in parts or member.name.startswith("/"):
                raise RuntimeError(f"unsafe source archive entry: {member.name}")
            prefix = prefix or parts[0]
            if parts[0] != prefix:
                raise RuntimeError(f"source archive has multiple roots: {source}")
            if len(parts) == 1:
                continue
            contents = archive.extractfile(member) if member.isfile() else None
            member.name = "/".join(parts[1:])
            # tarfile otherwise writes the original PAX path over the new name.
            member.pax_headers.pop("path", None)
            output.addfile(member, contents)


_ZIG_METADATA_TIMEOUT = 15


def _zig_stdout(zig: str, environ: dict[str, str], *args: str) -> str:
    # These local queries must not hold the shared prepare lock indefinitely.
    # Fetch processes consume packages and have no metadata-query deadline.
    timeout = _ZIG_METADATA_TIMEOUT if args in (("version",), ("env",)) else None
    try:
        return subprocess.run([zig, *args], env=environ, check=True,
                              capture_output=True, encoding="utf-8", timeout=timeout).stdout
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(f"Zig {args[0]} timed out after {timeout}s: {zig}") from error


def fingerprint(path: Path) -> list[int]:
    status = path.stat()
    # Cache restores may preserve both byte length and mtime. Detect replacement
    # inodes and in-place metadata changes without reading every package on a hit.
    return [status.st_size, status.st_mtime_ns, status.st_ino, status.st_ctime_ns]


def receipt_valid(receipt: object, specification: dict) -> bool:
    if not isinstance(receipt, dict) or receipt.get("specification") != specification:
        return False
    files = receipt.get("files")
    if not isinstance(files, dict) or not files:
        return False
    try:
        return all(fingerprint(Path(path)) == status for path, status in files.items())
    except (OSError, TypeError, ValueError):
        return False


def _prepare_locked(tools: Path, environ: dict[str, str] | None) -> dict[str, str]:
    environment = dict(os.environ if environ is None else environ)
    offline = environment.get("CARGO_NET_OFFLINE", "").lower() in ("1", "true", "yes", "on")
    fetch = partial(download, offline=True) if offline else download
    explicit = environment.get("ZIG")
    zig = explicit or shutil.which("zig", path=environment.get("PATH"))
    verified = None
    if zig:
        if _zig_stdout(zig, environment, "version").strip() == ZIG_VERSION:
            verified = zig
        elif explicit:
            raise RuntimeError(f"ZIG must be version {ZIG_VERSION}: {explicit}")
        else:
            zig = None
    if not zig:
        if platform.system() != "Linux" or platform.machine() not in ("x86_64", "AMD64"):
            raise RuntimeError(f"Install Zig {ZIG_VERSION} and set ZIG for this platform")
        archive = tools / ZIG_ARCHIVE
        fetch(ZIG_URL, archive, ZIG_SHA256)
        binary = tools / ZIG_DISTRIBUTION / "zig"
        # The binary path already exists while tar is still writing its bytes.
        # Only a completed extraction may be reused on the next build.
        extracting = tools / (binary.parent.name + ".extracting")
        if not binary.is_file() or extracting.exists():
            extracting.touch()
            with tarfile.open(archive) as source:
                source.extractall(tools, filter="data")
            extracting.unlink()
        zig = str(binary)
    zig = str(Path(shutil.which(zig, path=environment.get("PATH")) or zig).resolve())
    # A different absolute invocation can resolve an alias or symlink. It,
    # and any downloaded fallback, still need their own version check.
    if zig != verified and _zig_stdout(zig, environment, "version").strip() != ZIG_VERSION:
        raise RuntimeError(f"Expected Zig {ZIG_VERSION}: {zig}")
    environment["ZIG"] = zig
    report = tools / "ghostty-toolchain.json"
    cache_context = {
        key: environment.get(key)
        for key in ("ZIG_GLOBAL_CACHE_DIR", "ZIG_LOCAL_PKG_DIR", "XDG_CACHE_HOME", "HOME")
    }
    # A relative override can name another cache after a directory change.
    if any(value is not None and not Path(value).is_absolute() for value in cache_context.values()):
        cache_context["cwd"] = str(Path.cwd())
    specification = {"zig": zig, "version": ZIG_VERSION,
                     "packages": [list(package) for package in PACKAGES],
                     "cache_context": cache_context, "input_layout": "transient-flat-v1"}
    try:
        if receipt_valid(json.loads(report.read_text()), specification):
            return environment
    except (OSError, ValueError, TypeError):
        pass
    zig_env = _zig_stdout(zig, environment, "env")
    cache_match = re.search(r'\.global_cache_dir\s*=\s*("(?:[^"\\]|\\.)*")', zig_env)
    if not cache_match:
        raise RuntimeError("Zig did not report its global cache directory")
    # Zig can print a relative name for an absolute cache below the current
    # directory. Keep receipt paths independent of the next invocation's cwd.
    cache = Path(json.loads(cache_match.group(1))).absolute() / "p"
    files = {zig: fingerprint(Path(zig))}
    packages = []
    for name, url, expected in PACKAGES:
        # The readable name survives dependency upgrades; neither the original
        # nor the flattened archive may be reused across a different source pin.
        pin = hashlib.sha256(json.dumps([url, expected]).encode()).hexdigest()
        archive = tools / "ghostty-deps" / pin / f"{name}.tar.gz"
        digest = fetch(url, archive)
        flat = archive.with_name(f"{name}-flat.tar.gz")
        # The flattened file is only a transport to Zig. In particular, an
        # older derived archive can't attest to the raw bytes just hashed.
        flat.unlink(missing_ok=True)
        try:
            flatten_archive(archive, flat)
            actual = _zig_stdout(zig, environment, "fetch", str(flat)).strip()
            if actual != expected:
                raise RuntimeError(f"{name}: expected Zig hash {expected}, got {actual}")
        finally:
            flat.unlink(missing_ok=True)
        packages.append({"name": name, "url": url, "sha256": digest, "zig_hash": actual})
        for path in (archive, cache / (expected + ".tar.gz")):
            files[str(path)] = fingerprint(path)

    publish_report(report, {
        "zig": zig, "version": ZIG_VERSION,
        "official_zig_sha256": ZIG_SHA256, "packages": packages,
        "specification": specification, "files": files,
    })
    return environment


def prepare(root: Path | None = None, environ: dict[str, str] | None = None) -> dict[str, str]:
    root = (root or Path(__file__).resolve().parents[1]).resolve()
    tools = root / "build/tools"
    tools.mkdir(parents=True, exist_ok=True)
    # run/test/portable may prepare before Cargo acquires its artifact lock.
    # Serialize the shared download, normalization and receipt paths.
    with (tools / ".ghostty-setup.lock").open("a+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        return _prepare_locked(tools, environ)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path)
    args = parser.parse_args()
    environment = prepare(args.root)
    print(json.dumps({"ZIG": environment["ZIG"]}))


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Prepare the pinned, build-only Ghostty toolchain without touching system tools.

The public entry point ``prepare(root, environ)`` returns the environment for
Cargo (including absolute ZIG). Runtime portable archives do not include these
files. Existing Cargo/Zig caches are retained.
"""
from __future__ import annotations

from contextlib import contextmanager
import argparse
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

ZIG_VERSION = "0.17.0"
ZIG_URL = "https://ziglang.org/download/0.17.0/zig-x86_64-linux-0.17.0.tar.xz"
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


def _archive_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    buffer = memoryview(bytearray(256 * 1024))
    with path.open("rb") as stream:
        while True:
            count = stream.readinto(buffer)
            if not count:
                break
            digest.update(buffer[:count])
    return digest.hexdigest()


@contextmanager
def _staged_archive(destination: Path, suffix: str):
    temporary = destination.with_name(destination.name + suffix)
    try:
        yield temporary
        temporary.replace(destination)
    except BaseException as error:
        try:
            temporary.unlink(missing_ok=True)
        except OSError as cleanup_error:
            error.add_note(f"Could not remove {temporary}: {cleanup_error}")
        raise


def download(url: str, destination: Path, sha256: str | None = None) -> str:
    destination.parent.mkdir(parents=True, exist_ok=True)
    if not destination.exists():
        import urllib.request

        with _staged_archive(destination, ".download") as temporary:
            with urllib.request.urlopen(url, timeout=60) as response, temporary.open("wb") as output:
                shutil.copyfileobj(response, output)
            if sha256 and (digest := _archive_sha256(temporary)) != sha256:
                raise RuntimeError(f"{url}: SHA256 mismatch: {digest}")
    digest = _archive_sha256(destination)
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
    with (_staged_archive(destination, ".partial") as temporary,
          tarfile.open(source) as archive,
          tarfile.open(temporary, "w:gz", compresslevel=6) as output):
        for member in archive:
            if member.type in (tarfile.XHDTYPE, tarfile.XGLTYPE):
                continue
            parts = PurePosixPath(member.name).parts
            if not parts or ".." in parts or member.name.startswith("/"):
                raise RuntimeError(f"unsafe source archive entry: {member.name}")
            if prefix is None:
                prefix = parts[0]
            if parts[0] != prefix:
                raise RuntimeError(f"source archive has multiple roots: {source}")
            if len(parts) == 1:
                continue
            contents = archive.extractfile(member) if member.isfile() else None
            member.name = "/".join(parts[1:])
            output.addfile(member, contents)


def _version(zig: str, environ: dict[str, str]) -> str:
    return subprocess.run([zig, "version"], env=environ, check=True,
                          capture_output=True, text=True).stdout.strip()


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


def _prepare_locked(root: Path | None = None, environ: dict[str, str] | None = None) -> dict[str, str]:
    root = (root or Path(__file__).resolve().parents[1]).resolve()
    environment = dict(os.environ if environ is None else environ)
    tools = root / "build/tools"
    explicit = environment.get("ZIG")
    zig = explicit or shutil.which("zig", path=environment.get("PATH"))
    verified = None
    if zig:
        if _version(zig, environment) == ZIG_VERSION:
            verified = zig
        elif explicit:
            raise RuntimeError(f"ZIG must be version {ZIG_VERSION}: {explicit}")
        else:
            zig = None
    if not zig:
        if platform.system() != "Linux" or platform.machine() not in ("x86_64", "AMD64"):
            raise RuntimeError(f"Install Zig {ZIG_VERSION} and set ZIG for this platform")
        archive = tools / "zig-x86_64-linux-0.17.0.tar.xz"
        download(ZIG_URL, archive, ZIG_SHA256)
        binary = tools / "zig-x86_64-linux-0.17.0/zig"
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
    if zig != verified and _version(zig, environment) != ZIG_VERSION:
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
    zig_env = subprocess.run([zig, "env"], env=environment, check=True, capture_output=True, text=True).stdout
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
        digest = download(url, archive)
        flat = archive.with_name(f"{name}-flat.tar.gz")
        # The flattened file is only a transport to Zig. In particular, an
        # older derived archive can't attest to the raw bytes just hashed.
        flat.unlink(missing_ok=True)
        try:
            flatten_archive(archive, flat)
            fetched = subprocess.run([zig, "fetch", str(flat)], env=environment,
                                     check=True, capture_output=True, text=True)
            actual = fetched.stdout.strip()
            if actual != expected:
                raise RuntimeError(f"{name}: expected Zig hash {expected}, got {actual}")
        finally:
            flat.unlink(missing_ok=True)
        packages.append({"name": name, "url": url, "sha256": digest, "zig_hash": actual})
        for path in (archive, cache / (expected + ".tar.gz")):
            files[str(path)] = fingerprint(path)

    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_text(json.dumps({"zig": zig, "version": ZIG_VERSION,
        "official_zig_sha256": ZIG_SHA256, "packages": packages,
        "specification": specification, "files": files}, indent=2) + "\n")
    return environment


def prepare(root: Path | None = None, environ: dict[str, str] | None = None) -> dict[str, str]:
    root = (root or Path(__file__).resolve().parents[1]).resolve()
    tools = root / "build/tools"
    tools.mkdir(parents=True, exist_ok=True)
    # run/test/portable may prepare before Cargo acquires its artifact lock.
    # Serialize the shared download, normalization and receipt paths.
    with (tools / ".ghostty-setup.lock").open("a+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        return _prepare_locked(root, environ)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path)
    args = parser.parse_args()
    environment = prepare(args.root)
    print(json.dumps({"ZIG": environment["ZIG"]}))


if __name__ == "__main__":
    main()

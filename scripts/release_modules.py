"""Split the smoke-tested portable into standalone native module archives."""
from contextlib import ExitStack
import hashlib
import io
import json
from pathlib import Path
import re
import tarfile

from release_archive import linux_archive_stem, normalize_member, open_archive
from install import bundle_members, cli_member


def package_cli(bundle: Path, output: Path, version: str) -> Path:
    """Keep TUI, Core, modules, profiles and all notices from the verified archive."""
    target = output / (linux_archive_stem("Proteus-cli", version) + ".tar.gz")
    required = {"bin/proteus", "bin/proteus-tui", "share/configs/config.toml",
                "share/install.py", "share/release-sources.json"}
    with tarfile.open(bundle, "r|gz") as source, open_archive(target) as archive:
        for member in bundle_members(source):
            relative = member.name.removeprefix("Proteus/")
            if not cli_member(relative):
                continue
            if member.isfile():
                required.discard(relative)
            archive.addfile(normalize_member(member), source.extractfile(member) if member.isfile() else None)
    if required:
        raise SystemExit(f"Incomplete CLI package: {sorted(required)}")
    return target


def split_release(bundle: Path, output: Path, version: str):
    package_cli(bundle, output, version)
    package_modules(bundle, output, version)


def _inventory(bundle, version):
    # Hook SDKs also live under share/modules but have no native module.json.
    binaries = {}
    with tarfile.open(bundle, "r|gz") as source:
        for member in bundle_members(source):
            match = re.fullmatch(r"Proteus/share/modules/([^/]+)/module.json", member.name)
            if not match:
                continue
            name = match[1]
            if (not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,63}", name) or name in binaries
                    or not member.isfile() or member.size > 128 * 1024):
                raise SystemExit(f"Invalid module manifest: {member.name}")
            spec = json.load(source.extractfile(member))
            if (spec.get("id") != name or spec.get("version") != version
                    or spec.get("command") != [f"bin/proteus-{name}-module"]):
                raise SystemExit(f"Unexpected module identity, version or command: {name}")
            binaries[name] = spec.get("sha256")
    if not binaries:
        raise SystemExit("No native modules in the portable archive")
    return binaries


def package_modules(bundle: Path, output: Path, version: str) -> list[Path]:
    """Write into release.py's private staging directory, before SHA256SUMS."""
    expected = _inventory(bundle, version)
    paths = {
        name: output / (linux_archive_stem(f"Proteus-module-{name}", version) + ".tar.gz")
        for name in sorted(expected)
    }
    workers = {f"Proteus/bin/proteus-{name}-module": name for name in expected}
    seen = set()
    sizes = dict.fromkeys(paths, 0)
    with ExitStack() as stack, tarfile.open(bundle, "r|gz") as source:
        archives = {name: stack.enter_context(open_archive(path)) for name, path in paths.items()}
        for member in bundle_members(source):
            if member.isdir():
                continue
            name = workers.get(member.name)
            if name is None:
                match = re.fullmatch(r"Proteus/share/modules/([^/]+)/(.+)", member.name)
                if not match or match[1] not in archives:
                    continue
                name = match[1]
            sizes[name] += member.size
            if (not member.isfile() or member.name in seen or sizes[name] > 128 * 1024 * 1024
                    or any(part in ("", ".", "..") for part in member.name.split("/"))):
                raise SystemExit(f"Invalid module file: {member.name}")
            seen.add(member.name)
            stream = source.extractfile(member)
            if member.name in workers:
                data = stream.read()
                if not member.mode & 0o111 or hashlib.sha256(data).hexdigest() != expected[name]:
                    raise SystemExit(f"Invalid module executable: {name}")
                stream = io.BytesIO(data)
            archives[name].addfile(normalize_member(member), stream)
    missing = workers.keys() - seen
    if missing:
        raise SystemExit(f"Missing module executables: {sorted(missing)}")
    return list(paths.values())

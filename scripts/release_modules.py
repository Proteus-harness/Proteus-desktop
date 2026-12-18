"""Split a smoke-tested Portable into CLI and standalone native modules."""
from contextlib import ExitStack
import hashlib
import io
import json
from pathlib import Path
import re
import tarfile
import tomllib

from release_archive import linux_archive_stem, normalize_member, open_archive
from install import VERSION, BUNDLE_READ_MODE, CLI_ARCHIVE_REQUIRED, bundle_members, cli_member


# Cargo package versions may carry build metadata. Release tags do not.
PACKAGE_VERSION = rf"{VERSION}(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"


def modules_release_version(root):
    workspace = tomllib.loads((root / "Cargo.toml").read_text()).get("workspace")
    metadata = workspace.get("metadata", {}) if isinstance(workspace, dict) else None
    match metadata:
        case {"proteus": {"release-version": str(value)}}:
            return value
    raise SystemExit("Missing or invalid Modules workspace.metadata.proteus.release-version")


def _record_worker(workers, name, path, data):
    worker = f"Proteus/bin/proteus-{name}-module"
    if data is None or not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,63}", name) or worker in workers:
        raise SystemExit(f"Invalid module manifest: {path}")
    spec = json.loads(data)
    if (spec.get("id") != name
            or spec.get("command") != [worker.removeprefix("Proteus/")]):
        raise SystemExit(f"Unexpected module identity, version or command: {name}")
    workers[worker] = name, spec.get("sha256"), spec.get("version")


def _stage_cli(bundle, target):
    """Collect the worker inventory while streaming the CLI, without a separate scan."""
    required = set(CLI_ARCHIVE_REQUIRED)
    workers = {}
    rejected = None
    with tarfile.open(bundle, BUNDLE_READ_MODE) as source, open_archive(target) as archive:
        for member in bundle_members(source):
            relative = member.name.removeprefix("Proteus/")
            if not cli_member(relative):
                continue
            stream = source.extractfile(member) if member.isfile() else None
            if stream is not None:
                required.discard(relative)
            # Hook SDKs also live under share/modules but have no native module.json.
            match = re.fullmatch(r"Proteus/share/modules/([^/]+)/module.json", member.name)
            if match and rejected is None:
                data = None
                if stream is not None and 0 <= member.size <= 128 * 1024:
                    # Copy bounded manifest bytes verbatim, preserving the installed JSON.
                    data = stream.read(member.size)
                    stream = io.BytesIO(data)
                try:
                    _record_worker(workers, match[1], member.name, data)
                except (SystemExit, ValueError, AttributeError, RecursionError) as error:
                    # CLI completeness still takes precedence over manifest errors.
                    rejected = error.with_traceback(None)
            archive.addfile(normalize_member(member), stream)
    if required:
        raise SystemExit(f"Incomplete CLI package: {sorted(required)}")
    if rejected is not None:
        raise rejected
    if not workers:
        raise SystemExit("No native modules in the portable archive")
    return workers


class _WorkerReader:
    """Hash the same bounded chunks that tarfile copies to private staging."""

    def __init__(self, stream):
        self.stream = stream
        self.digest = hashlib.sha256()

    def read(self, size):
        block = self.stream.read(size)
        self.digest.update(block)
        return block


def _check_inventory(source, version, delivered):
    # Archive names and tags identify the bundle. Its pinned source catalog
    # identifies each worker independently, including unchanged older modules.
    if modules_release_version(source) != version:
        raise SystemExit(f"Modules release version must equal Desktop {version}")
    path = source / "proteus-catalog.json"
    try:
        catalog = json.loads(path.read_bytes())
        entries = catalog["entries"]
        if type(catalog["format"]) is not int or catalog["format"] != 1 or not isinstance(entries, list):
            raise ValueError("expected format 1 with an entries array")
        expected = {item["id"]: item["version"] for item in entries
                    if item["kind"] == "process_module" and isinstance(item["id"], str) and item["id"]
                    and isinstance(item["version"], str) and re.fullmatch(PACKAGE_VERSION, item["version"])}
        if not expected or len(expected) != len(entries):
            raise ValueError("expected distinct versioned process modules")
        for name, actual in delivered.items():
            if name in expected and actual != expected[name]:
                raise ValueError(f"{name}: catalog version {expected[name]}, module.json version {actual!r}")
    except (OSError, KeyError, ValueError, TypeError) as error:
        raise SystemExit(f"Invalid release module catalog {path}: {error}") from error
    if delivered.keys() != expected.keys():
        raise SystemExit(f"Release module inventory differs: "
                         f"missing={sorted(expected.keys() - delivered)}, extra={sorted(delivered.keys() - expected)}")


def split_release(bundle: Path, output: Path, version: str, *, modules_source: Path):
    """Write into release.py's private staging directory, before SHA256SUMS."""
    cli = output / (linux_archive_stem("Proteus-cli", version) + ".tar.gz")
    workers = _stage_cli(bundle, cli)
    versions = {name: declared for name, _, declared in workers.values()}
    _check_inventory(modules_source, version, versions)
    paths = {
        name: output / (linux_archive_stem(f"Proteus-module-{name}", version) + ".tar.gz")
        for name in sorted(versions)
    }
    seen = {name: set() for name in paths}
    sizes = dict.fromkeys(paths, 0)
    # The CLI contains all module files, but no GUI or Desktop extensions.
    with ExitStack() as stack, tarfile.open(cli, BUNDLE_READ_MODE) as source:
        archives = {name: stack.enter_context(open_archive(path)) for name, path in paths.items()}
        for member in bundle_members(source):
            if member.isdir():
                continue
            worker = workers.get(member.name)
            if worker is None:
                match = re.fullmatch(r"Proteus/share/modules/([^/]+)/(.+)", member.name, re.DOTALL)
                if not match or match[1] not in archives:
                    continue
                name = match[1]
            else:
                name = worker[0]
            # Match Desktop Contents::release_module for each standalone tar, not the bundle.
            # A newline can split a PAX path in the native reader; never silently omit it.
            sizes[name] += member.size
            if (member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE)
                    or member.name in seen[name] or len(seen[name]) >= 4096
                    or member.size < 0 or sizes[name] > 128 * 1024 * 1024
                    or any(part in ("", ".", "..", ".git") for part in member.name.split("/"))
                    or re.search(r"[\n\ud800-\udfff]", member.name)):
                raise SystemExit(f"Invalid module file: {member.name!r}")
            seen[name].add(member.name)
            stream = source.extractfile(member)
            if worker is not None:
                stream = _WorkerReader(stream)
            archives[name].addfile(normalize_member(member), stream)
            if worker is not None and (not member.mode & 0o111 or stream.digest.hexdigest() != worker[1]):
                raise SystemExit(f"Invalid module executable: {name}")
    missing = sorted(path for path, (name, _, _) in workers.items() if path not in seen[name])
    if missing:
        raise SystemExit(f"Missing module executables: {missing}")
    return cli, list(paths.values())

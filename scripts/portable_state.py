"""Ready-package validation, provenance and transactional publication; no builds."""
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
import shutil
from pathlib import Path

from runtime_paths import (desktop_compatibility, validate_extension_protocol,
                           verify_feature_requirements, verify_installed_extension_id)
from storage_compatibility import verify_storage

from component_names import SOURCE_NAMES

COMPONENTS = tuple(SOURCE_NAMES)


def read_record(base, *, verify_compatibility=False, desktop_update=None):
    """Validate a package, using the same manifest reads for any compatibility check.

    A replacement Desktop must support the retained extensions. Otherwise the
    base only needs to be complete, so replacing both can repair a mismatch.
    """
    try:
        record = json.loads((base / "share/release-sources.json").read_text())
        required = ("bin/proteus", "bin/proteus-native", "proteus-native",
                    "install-shortcut", "share/system_proxy.py")
        if any(not (base / name).is_file() for name in required):
            raise ValueError("missing runtime or launcher")
        for name in ("bin/proteus", "bin/proteus-native", "proteus-native", "install-shortcut"):
            if not os.access(base / name, os.X_OK):
                raise ValueError(f"not executable: {name}")
        if any(not (base / "share" / name).is_dir()
               for name in ("configs", "modules", "extensions", "licenses", "icons")):
            raise ValueError("missing runtime assets")
        for name in SOURCE_NAMES.values():
            if not isinstance(record["sources"][name]["commit"], str):
                raise ValueError("missing source provenance")
            if not (base / "share/licenses" / name).is_dir():
                raise ValueError(f"missing notices for {name}")
        if not isinstance(record["version"], str):
            raise ValueError("missing version")
        manifests = list((base / "share/extensions").glob("*/extension.json"))
        modules = list((base / "share/modules").glob("*/module.json"))
        if not manifests or not modules or not any((base / "share/configs").rglob("*")):
            raise ValueError("empty runtime assets")
        extension_specs = []
        module_specs = []
        for path in manifests + modules:
            spec = json.loads(path.read_text())
            program = Path(spec["command"][0])
            is_extension = path.name == "extension.json"
            root = path.parent if is_extension else base
            if program.is_absolute() or ".." in program.parts or not (root / program).is_file() or not os.access(root / program, os.X_OK):
                raise ValueError(f"missing executable for {path}")
            if is_extension:
                extension_specs.append((path, spec))
            else:
                module_specs.append((path, spec))
        # Like the compatibility gate, require each protocol to be present
        # and usable in a set. This completeness check does not compare it
        # with the Desktop protocol or reject an older repairable base.
        for _, spec in extension_specs:
            hash(spec["protocol"])
    except (OSError, ValueError, KeyError, TypeError, IndexError) as error:
        raise SystemExit(
            f"No complete ready portable at {base}: {error}. "
            "Use --base PATH with a prebuilt portable, or --full for an explicit bootstrap."
        ) from error

    if desktop_update is not None:
        protocols, requirements = _extension_compatibility(extension_specs)
        desktop = desktop_compatibility(desktop_update)
        if protocols != {desktop["desktop_protocol"]}:
            raise SystemExit("Ready extensions use another protocol; explicitly select "
                             "--components desktop extensions (no components are rebuilt automatically)")
        verify_feature_requirements(requirements, desktop["desktop_features"])
    if verify_compatibility:
        _verify_packaged_extensions(record, extension_specs)
    if verify_compatibility or desktop_update is not None:
        for path, spec in extension_specs:
            verify_installed_extension_id(path, spec.get("id"))
    if verify_compatibility:
        verify_storage(base, module_specs)
    return record


def _extension_specs(directory):
    for path in directory.glob("*/extension.json"):
        yield path, json.loads(path.read_text())


def _extension_compatibility(specs):
    protocols = set()
    requirements = []
    for path, manifest in specs:
        try:
            protocols.add(validate_extension_protocol(manifest["protocol"]))
        except ValueError as error:
            raise SystemExit(f"Extension {path.parent.name}: {error}.") from error
        requirements.append((path, manifest.get("required_features", [])))
    return protocols, requirements


def _required_desktop_protocol(record):
    protocol = record.get("desktop_protocol")
    if protocol is None:
        raise SystemExit("Ready Desktop has no protocol provenance; explicitly rebuild Desktop first")
    return protocol


def _verify_packaged_extensions(record, specs):
    """Validate the final package, without blocking repairs of the input base."""
    expected = _required_desktop_protocol(record)
    protocols, requirements = _extension_compatibility(specs)
    if protocols != {expected}:
        raise SystemExit("Packaged extensions use another protocol than the packaged Desktop; select compatible Desktop and extensions")
    verify_feature_requirements(requirements, record.get("desktop_features"))


def verify_extension_source(extensions, record):
    expected = _required_desktop_protocol(record)
    protocols, requirements = _extension_compatibility(_extension_specs(extensions / "packages"))
    if protocols != {expected}:
        raise SystemExit("Selected extensions use another protocol than the ready Desktop; "
                         "explicitly select --components desktop extensions")
    verify_feature_requirements(requirements, record.get("desktop_features"))


def binary_hashes(stage):
    result = {}
    for binary in sorted((stage / "bin").iterdir()):
        if binary.is_file():
            with binary.open("rb") as stream:
                result[binary.name] = hashlib.file_digest(stream, "sha256").hexdigest()
    # Extension executables live outside bin; record those actual shipped bytes too.
    for path in sorted((stage / "share/extensions").glob("*/extension.json")):
        program = path.parent / json.loads(path.read_text())["command"][0]
        with program.open("rb") as stream:
            result[str(program.relative_to(stage))] = hashlib.file_digest(stream, "sha256").hexdigest()
    return result


OPENCODE_WORKER = Path("share/opencode-runtime/workflow/opencode-runtime/worker.mjs")
OPENCODE_LAUNCHER = Path("bin/proteus-opencode-module")


def read_bundled_module(path):
    spec = json.loads(path.read_text())
    program = Path(spec["command"][0])
    if program.parent != Path("bin"):
        raise SystemExit(f"Unexpected bundled module command: {program}")
    return spec, program


def clear_modules(stage):
    root = stage / "share/modules"
    optional = root / "opencode-runtime"
    runtime_present = (stage / OPENCODE_WORKER).is_file() and (stage / OPENCODE_LAUNCHER).is_file()
    preserved = None
    retired_programs = set()
    for path in root.glob("*/module.json"):
        _, program = read_bundled_module(path)
        if runtime_present and path.parent == optional and program == OPENCODE_LAUNCHER:
            preserved = optional
            continue
        retired_programs.add(program)
    # A retired manifest can share its executable with the retained runtime.
    if preserved is not None:
        retired_programs.discard(OPENCODE_LAUNCHER)
    for program in retired_programs:
        (stage / program).unlink(missing_ok=True)
    for name in ("proteus-hook-worker", "proteus-claude-hooks-inspect"):
        (stage / "bin" / name).unlink(missing_ok=True)
    for item in root.glob("*"):
        if item == preserved:
            continue
        if item.is_dir() and not item.is_symlink():
            shutil.rmtree(item)
        else:
            item.unlink()


@contextmanager
def update_lock(destination):
    """Serialize cooperating updates of one Linux portable, including its base read."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Keep this inode after close: unlinking would split existing waiters from
    # new entrants. The sibling stays stable while the package is renamed.
    path = destination.parent / f".{destination.name}.update.lock"
    with path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        # Do not build or stage an update that is already unable to publish.
        _available_backup_path(destination)
        yield


def _available_backup_path(destination):
    previous = destination.with_name(destination.name + ".previous")
    if previous.exists():
        raise SystemExit(f"Unresolved previous package at {previous}; inspect it before retrying")
    return previous


def publish(stage, destination):
    """Rollback on a failed final rename; the old package survives all build failures."""
    previous = _available_backup_path(destination)
    had_previous = destination.exists()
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

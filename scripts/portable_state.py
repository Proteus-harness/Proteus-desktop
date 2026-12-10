"""Ready-package validation, provenance and transactional publication; no builds."""
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
import shutil
import stat
from pathlib import Path

from runtime_paths import (desktop_compatibility, validate_command, validate_extension_protocol,
                           verify_feature_requirements, verify_installed_extension_id)
from storage_compatibility import verify_storage

from component_names import SOURCE_NAMES, primary_license_files

COMPONENTS = tuple(SOURCE_NAMES)


def _installed_extension_manifests(root, *, require_visible):
    if not require_visible:
        # A replacement may repair an incomplete input base.
        yield from root.glob("*/extension.json")
        return
    for package in root.iterdir():
        if not package.is_dir():
            continue
        if not package.name.startswith("."):
            # Every visible bundled directory reserves its ID in Desktop, even
            # if it has no manifest. Read the expected path, not just glob hits.
            yield package / "extension.json"
        else:
            # Hidden scratch directories are not required packages. Preserve
            # existing completeness checks on any manifests they already carry.
            yield from package.glob("extension.json")


def read_record(base, *, verify_compatibility=False, desktop_update=None, retain_desktop=False):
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
            notices = base / "share/licenses" / name
            # A selected installer can repair its input, not a final staged bundle.
            present = any(primary_license_files(notices)) if verify_compatibility else notices.is_dir()
            if not present:
                raise ValueError(f"missing notices for {name}")
        if not isinstance(record["version"], str):
            raise ValueError("missing version")
        manifests = list(_installed_extension_manifests(
            base / "share/extensions", require_visible=verify_compatibility or desktop_update is not None,
        ))
        modules = list((base / "share/modules").glob("*/module.json"))
        if not manifests or not modules or not any(
                path.is_file() for path in (base / "share/configs").rglob("*")):
            raise ValueError("empty runtime assets")
        extension_specs = []
        module_specs = []
        for path in manifests + modules:
            spec = json.loads(path.read_text())
            is_extension = path.name == "extension.json"
            command = spec["command"]
            if verify_compatibility or (is_extension and desktop_update is not None):
                # A selected replacement may repair a malformed old command.
                validate_command(command, path)
            program = Path(command[0])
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
    if verify_compatibility or retain_desktop:
        # Keep repair possible, but do not build unrelated components when
        # their retained launcher is already missing its migration helper.
        helper = base / "share/settings-migration.py"
        if not helper.is_file() or helper.stat().st_size == 0:
            raise SystemExit("Packaged Desktop requires nonempty share/settings-migration.py; "
                             "include desktop in --components to restore it")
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
    try:
        return validate_extension_protocol(protocol)
    except ValueError as error:
        raise SystemExit(f"Invalid ready Desktop provenance: {error}; explicitly rebuild Desktop first") from error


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


def binary_hashes(stage, module_digests):
    result = {}
    for binary in sorted((stage / "bin").iterdir()):
        if binary.is_file():
            if binary in module_digests:
                result[binary.name] = module_digests[binary]
                continue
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

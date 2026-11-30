"""Ready-package validation, provenance and transactional publication; no builds."""
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
import re
import shutil
from pathlib import Path

COMPONENTS = ("desktop", "core", "modules", "extensions")
SOURCE_NAMES = dict(zip(COMPONENTS, (
    "Proteus-desktop", "Proteus-core", "Proteus-modules", "Proteus-desktop-extensions",
)))


def read_record(base):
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
        for path in manifests + modules:
            spec = json.loads(path.read_text())
            program = Path(spec["command"][0])
            root = path.parent if path.name == "extension.json" else base
            if program.is_absolute() or ".." in program.parts or not (root / program).is_file() or not os.access(root / program, os.X_OK):
                raise ValueError(f"missing executable for {path}")
        extension_protocols(base)
        return record
    except (OSError, ValueError, KeyError, TypeError, IndexError) as error:
        raise SystemExit(
            f"No complete ready portable at {base}: {error}. "
            "Use --base PATH with a prebuilt portable, or --full for an explicit bootstrap."
        ) from error


def extension_protocols(base):
    return {json.loads(path.read_text())["protocol"]
            for path in (base / "share/extensions").glob("*/extension.json")}


def desktop_compatibility(native):
    """Capture protocol and features from the same Desktop source read."""
    source = (native / "src/declarative/protocol.rs").read_text()
    protocol = re.search(r"pub const PROTOCOL: u32 = (\d+);", source)
    if not protocol:
        raise SystemExit("Cannot determine Desktop extension protocol")
    features = re.search(r'pub const FEATURES: &\[&str\] = &\[(.*?)\];', source, re.S)
    return {
        "desktop_protocol": int(protocol[1]),
        "desktop_features": sorted(set(re.findall(r'"([^"\n]+)"', features[1]))) if features else [],
    }


def verify_features(manifests, supported):
    requirements = ((path, json.loads(path.read_text()).get("required_features", []))
                    for path in manifests)
    _verify_feature_requirements(requirements, supported)


def _verify_feature_requirements(requirements, supported):
    if supported is None:
        raise SystemExit("Ready Desktop has no supported-feature provenance; explicitly rebuild Desktop first")
    for path, required in requirements:
        missing = sorted(set(required) - set(supported))
        if missing:
            raise SystemExit(f"Extension {path.parent.name} requires unsupported Desktop features: {', '.join(missing)}; select compatible packages or rebuild Desktop")


def _extension_compatibility(directory):
    protocols = set()
    requirements = []
    for path in directory.glob("*/extension.json"):
        manifest = json.loads(path.read_text())
        protocols.add(manifest["protocol"])
        requirements.append((path, manifest.get("required_features", [])))
    return protocols, requirements


def verify_protocol(base, native, selected, record):
    if "desktop" in selected and "extensions" not in selected:
        protocols, requirements = _extension_compatibility(base / "share/extensions")
        desktop = desktop_compatibility(native)
        if protocols != {desktop["desktop_protocol"]}:
            raise SystemExit("Ready extensions use another protocol; explicitly select "
                             "--components desktop extensions (no components are rebuilt automatically)")
        _verify_feature_requirements(requirements, desktop["desktop_features"])
    # The selected Extensions protocol comes from its own source checkout,
    # not an unrelated, unselected Desktop checkout.


def verify_packaged_extensions(base, record):
    """Validate the final package, without blocking repairs of the input base."""
    expected = record.get("desktop_protocol")
    if expected is None:
        raise SystemExit("Ready Desktop has no protocol provenance; explicitly rebuild Desktop first")
    protocols, requirements = _extension_compatibility(base / "share/extensions")
    if protocols != {expected}:
        raise SystemExit("Packaged extensions use another protocol than the packaged Desktop; select compatible Desktop and extensions")
    _verify_feature_requirements(requirements, record.get("desktop_features"))


def verify_extension_source(base, extensions, record):
    expected = record.get("desktop_protocol")
    if expected is None:
        protocols = extension_protocols(base)
        expected = next(iter(protocols)) if len(protocols) == 1 else None
    protocols, requirements = _extension_compatibility(extensions / "packages")
    if protocols != {expected}:
        raise SystemExit("Selected extensions use another protocol than the ready Desktop; "
                         "explicitly select --components desktop extensions")
    _verify_feature_requirements(requirements, record.get("desktop_features"))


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


def bundled_module_program(path):
    program = Path(json.loads(path.read_text())["command"][0])
    if program.parent != Path("bin"):
        raise SystemExit(f"Unexpected bundled module command: {program}")
    return program


def clear_modules(stage):
    root = stage / "share/modules"
    optional = root / "opencode-runtime"
    runtime_present = (stage / OPENCODE_WORKER).is_file() and (stage / OPENCODE_LAUNCHER).is_file()
    preserved = None
    for path in root.glob("*/module.json"):
        program = bundled_module_program(path)
        if runtime_present and path.parent == optional and program == OPENCODE_LAUNCHER:
            preserved = optional
            continue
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
        yield


def publish(stage, destination):
    """Rollback on a failed final rename; the old package survives all build failures."""
    previous = destination.with_name(destination.name + ".previous")
    if previous.exists():
        raise SystemExit(f"Unresolved previous package at {previous}; inspect it before retrying")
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

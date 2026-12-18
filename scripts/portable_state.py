"""Ready-package validation, provenance and component staging; no builds."""
import json
import os
import shutil
from pathlib import Path

import package_record
from portable_modules import verify_hooks
from runtime_paths import (binary_paths, desktop_compatibility, extension_manifests, validate_command, validate_extension_protocol,
                           verify_feature_requirements, verify_installed_extension_id)
from storage_compatibility import verify_storage
from extension_packages import PACKAGES_SUBDIR

from component_names import (COMPONENTS, DESKTOP_ENTRYPOINTS, HOOK_LAUNCHERS, OPENTUI_NOTICES, SOURCE_NAMES,
                             TUI_AUDIO_LICENSE, TUI_BINARY, primary_license_files)

# Owned Cargo executables; unlike module workers they have no package manifest.
COMPONENT_BINARIES = {"core": ("proteus", TUI_BINARY), "desktop": ("proteus-native",)}
# Only the primary executables are required for legacy bases without a TUI.
READY_EXECUTABLES = (*(f"bin/{outputs[0]}" for outputs in COMPONENT_BINARIES.values()), *DESKTOP_ENTRYPOINTS)


def _launcher_seeds_profiles(path):
    marker = b"--seed-profiles"
    overlap = b""
    with path.open("rb") as stream:
        while chunk := stream.read(64 * 1024):
            block = overlap + chunk
            if marker in block:
                return True
            overlap = block[1 - len(marker):]
    return False


def verify_tui_files(base, record):
    """Permit legacy bundles only when they have no signs of an installed TUI."""
    name = SOURCE_NAMES["tui"]
    client = base / "bin" / TUI_BINARY
    notices = base / "share/licenses" / name
    if (name not in record["sources"] and TUI_BINARY not in record.get("binary_sha256", {})
            and not client.exists() and not client.is_symlink() and not notices.exists()):
        return
    if not isinstance(record["sources"][name]["commit"], str):
        raise ValueError(f"missing source provenance for {name}")
    if client.is_symlink() or not client.is_file() or not os.access(client, os.X_OK):
        raise ValueError(f"missing native executable: bin/{TUI_BINARY}")
    for path in ("LICENSE", TUI_AUDIO_LICENSE, *OPENTUI_NOTICES.values()):
        if not (notices / path).is_file():
            raise ValueError(f"missing notice for {name}: {path}")


def read_record(base, *, verify_compatibility=False, desktop_update=None, retain_desktop=False):
    """Validate a package, using the same manifest reads for any compatibility check.

    A replacement Desktop must support the retained extensions. Otherwise the
    base only needs to be complete, so replacing both can repair a mismatch.
    """
    try:
        record = package_record.read(base)
        if any(not (base / name).is_file() for name in READY_EXECUTABLES):
            raise ValueError("missing runtime or launcher")
        for name in READY_EXECUTABLES:
            if not os.access(base / name, os.X_OK):
                raise ValueError(f"not executable: {name}")
        if any(not (base / "share" / name).is_dir()
               for name in ("configs", "modules", "extensions", "licenses", "icons")):
            raise ValueError("missing runtime assets")
        verify_tui_files(base, record)
        for component in COMPONENTS:
            name = SOURCE_NAMES[component]
            if not isinstance(record["sources"][name]["commit"], str):
                raise ValueError("missing source provenance")
            notices = base / "share/licenses" / name
            # A selected installer can repair its input, not a final staged bundle.
            present = any(primary_license_files(notices)) if verify_compatibility else notices.is_dir()
            if not present:
                raise ValueError(f"missing notices for {name}")
        if not isinstance(record["version"], str):
            raise ValueError("missing version")
        check_extensions = verify_compatibility or desktop_update is not None
        manifests = list(extension_manifests(
            base / "share/extensions", require_visible=check_extensions,
        ))
        modules = list((base / "share/modules").glob("*/module.json"))
        if not manifests or not modules or not any(
                path.is_file() for path in (base / "share/configs").rglob("*")):
            raise ValueError("empty runtime assets")
        extension_fields = ("protocol", "id", "required_features") if check_extensions else ("protocol",)
        extension_specs = []
        module_exports = []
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
                # The command is checked. Keep only later gate inputs, preserving
                # missing fields so all command errors still precede protocol errors.
                spec = {key: spec[key] for key in extension_fields if key in spec}
                extension_specs.append((path, spec))
            elif verify_compatibility:
                exports = spec.get("exports", {})
                # Only a storage export has a probe. Leave malformed exports to
                # the existing final validator, after extension checks.
                if not isinstance(exports, dict) or "session_storage" in exports:
                    module_exports.append((path, command, exports))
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
        _verify_extensions(
            record, extension_specs,
            "Ready extensions use another protocol; explicitly select "
            "--components desktop extensions (no components are rebuilt automatically)",
            desktop_update=desktop_update,
        )
    if verify_compatibility or retain_desktop:
        # A selected Desktop replaces both helpers; a retained one needs them now.
        from install import incomplete_desktop_helper
        if missing := incomplete_desktop_helper(base):
            raise SystemExit(f"Packaged Desktop requires nonempty {missing}; "
                             "include desktop in --components to restore it")
        # Keep old launchers (including 0.2.0) without a bundled installer usable.
        installer = base / "share/install.py"
        if not installer.is_file() or not installer.stat().st_size:
            if _launcher_seeds_profiles(base / "proteus-native"):
                raise SystemExit("Packaged Desktop requires nonempty share/install.py; "
                                 "include desktop in --components to restore it")
    if verify_compatibility:
        _verify_extensions(
            record, extension_specs,
            "Packaged extensions use another protocol than the packaged Desktop; select compatible Desktop and extensions",
        )
    if check_extensions:
        for path, spec in extension_specs:
            verify_installed_extension_id(path, spec.get("id"))
    if verify_compatibility:
        verify_hooks(base)
        verify_storage(base, module_exports)
    return record


def _verify_extensions(record, specs, mismatch, *, desktop_update=None):
    # Retained Desktop provenance must be valid before reading replacement
    # manifests. Rebuilding Desktop can repair it; use the new contract instead.
    if desktop_update is None:
        protocol = record.get("desktop_protocol")
        if protocol is None:
            raise SystemExit("Ready Desktop has no protocol provenance; explicitly rebuild Desktop first")
        try:
            validate_extension_protocol(protocol)
        except ValueError as error:
            raise SystemExit(f"Invalid ready Desktop provenance: {error}; explicitly rebuild Desktop first") from error

    protocols = set()
    requirements = []
    for path, manifest in specs:
        try:
            protocols.add(validate_extension_protocol(manifest["protocol"]))
        except ValueError as error:
            raise SystemExit(f"Extension {path.parent.name}: {error}.") from error
        requirements.append((path, manifest.get("required_features", [])))

    if desktop_update is not None:
        record = desktop_compatibility(desktop_update)
    if protocols != {record["desktop_protocol"]}:
        raise SystemExit(mismatch)
    verify_feature_requirements(requirements, record.get("desktop_features"))


def verify_extension_source(extensions, record):
    manifests = extension_manifests(extensions / PACKAGES_SUBDIR, require_visible=False)
    _verify_extensions(
        record, ((path, json.loads(path.read_text())) for path in manifests),
        "Selected extensions use another protocol than the ready Desktop; explicitly select --components desktop extensions",
    )


def binary_hashes(stage, module_digests):
    stage = stage.resolve()
    result = {}
    for program in binary_paths(stage):
        key = program.name if program.parent == stage / "bin" else str(program.relative_to(stage))
        result[key] = (module_digests[program] if program in module_digests
                       else package_record.file_sha256(program))
    return result


OPENCODE_WORKER = Path("share/opencode-runtime/workflow/opencode-runtime/worker.mjs")
OPENCODE_LAUNCHER = Path("bin/proteus-opencode-module")


def read_bundled_module(path):
    spec = json.loads(path.read_text())
    program = Path(spec["command"][0])
    if program.parent != Path("bin"):
        raise SystemExit(f"Unexpected bundled module command: {program}")
    return spec, program


def module_replacements(stage, manifests):
    """Describe exactly what a Modules-first rebuild will retire."""
    optional = stage / "share/modules/opencode-runtime"
    runtime_present = (stage / OPENCODE_WORKER).is_file() and (stage / OPENCODE_LAUNCHER).is_file()
    preserved = None
    retired_programs = set()
    for path in manifests:
        _, program = read_bundled_module(path)
        if runtime_present and path.parent == optional and program == OPENCODE_LAUNCHER:
            preserved = optional
            continue
        retired_programs.add(program)
    # A retired manifest can share its executable with the retained runtime.
    if preserved is not None:
        retired_programs.discard(OPENCODE_LAUNCHER)
    return preserved, retired_programs


def clear_modules(stage):
    root = stage / "share/modules"
    preserved, retired_programs = module_replacements(stage, root.glob("*/module.json"))
    for program in retired_programs:
        (stage / program).unlink(missing_ok=True)
    for name in HOOK_LAUNCHERS:
        (stage / "bin" / name).unlink(missing_ok=True)
    for item in root.glob("*"):
        if item == preserved:
            continue
        if item.is_dir() and not item.is_symlink():
            shutil.rmtree(item)
        else:
            item.unlink()

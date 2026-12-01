"""Validate existing runtime artifacts without resolving sources or building them."""
import json
import os
import re
from pathlib import Path
import shutil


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


def verify_feature_requirements(requirements, supported):
    if supported is None:
        raise SystemExit("Ready Desktop has no supported-feature provenance; explicitly rebuild Desktop first")
    for path, required in requirements:
        missing = sorted(set(required) - set(supported))
        if missing:
            raise SystemExit(f"Extension {path.parent.name} requires unsupported Desktop features: {', '.join(missing)}; select compatible packages or rebuild Desktop")


def executable(command, *, cwd=None, path=None):
    """Resolve the command exactly where the eventual process will run."""
    candidate = Path(command).expanduser()
    if candidate.is_absolute() or "/" in command or "\\" in command:
        if not candidate.is_absolute():
            candidate = Path(cwd or Path.cwd()) / candidate
        return candidate.resolve() if candidate.is_file() and os.access(candidate, os.X_OK) else None
    found = shutil.which(command, path=path)
    return Path(found).resolve() if found else None


def require_extensions(directory, *, hint, path=None, native=None):
    """Check every declared package command before starting Cargo or a UI."""
    directory = Path(directory)
    if native is not None:
        desktop = desktop_compatibility(native)
        protocol = desktop["desktop_protocol"]
        features = desktop["desktop_features"]
    else:
        protocol = None
    manifests = sorted(directory.glob("*/extension.json"))
    if not manifests:
        raise SystemExit(f"No ready extension packages in {directory}. {hint}")
    if native is not None:
        specs = {}

        def requirements():
            for manifest in manifests:
                spec = json.loads(manifest.read_text())
                specs[manifest] = spec
                yield manifest, spec.get("required_features", [])

        # Check features for all packages before any command or protocol error.
        verify_feature_requirements(requirements(), features)
    else:
        specs = None
    for manifest in manifests:
        try:
            spec = specs[manifest] if specs is not None else json.loads(manifest.read_text())
            command = spec["command"]
            if not isinstance(command, list) or not command or not all(isinstance(arg, str) for arg in command):
                raise ValueError("command must be a nonempty string array")
            if protocol is not None and spec.get("protocol") != protocol:
                raise ValueError(f"protocol differs from Desktop {protocol}; select compatible ready extensions or --build-extensions explicitly")
            if not executable(command[0], cwd=manifest.parent, path=path):
                raise ValueError(f"missing executable {command[0]}")
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise SystemExit(f"Extension {manifest.parent.name}: {error}. {hint}") from error
    return directory


def require_modules(base):
    """Module command paths are relative to the portable runtime root."""
    base = Path(base)
    manifests = sorted((base / "share/modules").glob("*/module.json"))
    hint = "Provide --base PATH with ready module metadata and binaries."
    if not manifests:
        raise SystemExit(f"No ready module metadata in {base / 'share/modules'}. {hint}")
    for manifest in manifests:
        try:
            command = json.loads(manifest.read_text())["command"]
            if not isinstance(command, list) or not command or not all(isinstance(arg, str) for arg in command):
                raise ValueError("command must be a nonempty string array")
            if not executable(command[0], cwd=base):
                raise ValueError(f"missing executable {command[0]}")
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise SystemExit(f"Module {manifest.parent.name}: {error}. {hint}") from error
    return base

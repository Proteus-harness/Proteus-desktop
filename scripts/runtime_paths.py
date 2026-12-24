"""Validate existing runtime artifacts without resolving sources or building them."""
import json
import os
import re
from pathlib import Path
import shutil


# Node floor shared by shipped hook launchers and the portable manifest.
NODE_MINIMUM = "22.18"


def portable_destination(ordinary=Path("build/Proteus"), *, forge):
    """Choose the output bundle; an explicit --base only selects input."""
    return ordinary.with_name("Proteus-Forge") if forge else ordinary


def desktop_compatibility(native):
    """Capture protocol and features from the same Desktop source read."""
    source = (native / "src/declarative/protocol/advertised.rs").read_text(encoding="utf-8")
    protocol = re.search(r"^[ \t]*pub const PROTOCOL: u32 = (\d+);", source, re.M)
    if not protocol:
        raise SystemExit("Cannot determine Desktop extension protocol")
    features = re.search(r'^[ \t]*pub const FEATURES: &\[&str\] = &\[(.*?)\];', source, re.M | re.S)
    supported = set()
    if features:
        named = dict(re.findall(r'^\s*(?:pub )?const (\w+): &str = "([^"\n]+)";', source, re.M))
        entries = re.sub(r'//[^\n]*', '', features[1])
        for entry in filter(None, map(str.strip, entries.split(","))):
            literal = re.fullmatch(r'"([^"\n]+)"', entry)
            if literal:
                supported.add(literal[1])
            elif entry in named:
                supported.add(named[entry])
            else:
                raise SystemExit(f"Cannot determine Desktop extension feature: {entry}")
    return {
        "desktop_protocol": int(protocol[1]),
        "desktop_features": sorted(supported),
    }


def validate_extension_protocol(protocol):
    # JSON floats and booleans can compare equal to Python ints, but Rust expects u32.
    if type(protocol) is not int or not 0 <= protocol < (1 << 32):
        raise ValueError("protocol must be an unsigned 32-bit JSON integer")
    return protocol


def verify_feature_requirements(requirements, supported):
    if supported is None:
        raise SystemExit("Ready Desktop has no supported-feature provenance; explicitly rebuild Desktop first")
    if not isinstance(supported, list) or not all(isinstance(feature, str) for feature in supported):
        raise SystemExit("Ready Desktop provenance: desktop_features must be a string array; explicitly rebuild Desktop first")
    supported = set(supported)
    for path, required in requirements:
        if not isinstance(required, list) or not all(isinstance(feature, str) for feature in required):
            raise SystemExit(f"Extension {path.parent.name}: required_features must be a string array. Reinstall a valid extension package.")
        unique = set(required)
        missing = sorted(unique - supported)
        if missing:
            raise SystemExit(f"Extension {path.parent.name} requires unsupported Desktop features: {', '.join(missing)}; select compatible packages or rebuild Desktop")
        if len(unique) != len(required):
            raise SystemExit(f"Extension {path.parent.name}: required_features must not contain duplicate entries.")

def verify_installed_extension_id(path, declared_id):
    folder = path.parent.name
    if declared_id != folder:
        raise SystemExit(f"Extension {folder}: manifest id {declared_id!r} does not match installed folder {folder!r}.")


def _requires_directory(command):
    # pathlib drops both suffixes, but exec still requires a directory there.
    return os.fspath(command).endswith(("/", "/."))


def validate_command(command, manifest):
    if not isinstance(command, list) or not command or not all(isinstance(arg, str) for arg in command):
        raise ValueError(f"{manifest}: command must be a nonempty string array")
    if any("\0" in arg for arg in command):
        raise ValueError(f"{manifest}: command must not contain NUL")
    if not command[0] or _requires_directory(command[0]):
        raise ValueError(f"missing executable {command[0]}")


def find_executable(command, *, cwd=None, path=None):
    """Check cwd or PATH without resolving the resulting link or alias."""
    if _requires_directory(command):
        return None
    candidate = Path(command).expanduser()
    if candidate.is_absolute() or "/" in command or "\\" in command:
        if not candidate.is_absolute():
            candidate = Path(cwd or Path.cwd()) / candidate
        return candidate if candidate.is_file() and os.access(candidate, os.X_OK) else None
    found = shutil.which(command, path=path)
    return Path(found) if found else None


def _extension_program_available(command, directory, path):
    # Process::spawn runs in the package directory, including during PATH
    # lookup. Keep entries separate: the package location may itself contain ':'.
    if "/" in command:
        candidates = (os.path.join(directory, command),)
    else:
        entries = os.get_exec_path() if path is None else path.split(os.pathsep)
        candidates = (os.path.join(directory, entry, command) for entry in entries)
    return any(os.path.isfile(file) and os.access(file, os.X_OK) for file in candidates)


def extension_manifests(root, *, require_visible):
    """Inventory present manifests; a ready bundle also reserves every visible folder."""
    if not require_visible:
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


def require_extensions(directory, *, hint, path=None, native=None, bundled=False):
    """Check every declared package command before starting Cargo or a UI."""
    directory = Path(directory)
    desktop = desktop_compatibility(native) if native is not None else None
    try:
        manifests = sorted(extension_manifests(directory, require_visible=bundled))
    except (FileNotFoundError, NotADirectoryError):
        manifests = []
    except OSError as error:
        raise SystemExit(f"Cannot inspect extension packages in {directory}: {error}. {hint}") from error
    if not manifests:
        raise SystemExit(f"No ready extension packages in {directory}. {hint}")

    def read_manifests():
        for manifest in manifests:
            try:
                spec = json.loads(manifest.read_text(encoding="utf-8"))
                if not isinstance(spec, dict):
                    raise ValueError("manifest must be a JSON object")
            except (OSError, ValueError) as error:
                raise SystemExit(f"Extension {manifest.parent.name}: {error}. {hint}") from error
            yield manifest, spec

    specs = read_manifests()
    if desktop is not None:
        # Check features for all packages before any command or protocol error.
        # Retain only launcher inputs while later packages are read. Menus,
        # settings and other extension metadata belong to Desktop, not this check.
        fields = ("required_features", "command", "protocol", "id")
        specs = [(manifest, {key: spec[key] for key in fields if key in spec})
                 for manifest, spec in specs]
        requirements = ((manifest, spec.get("required_features", [])) for manifest, spec in specs)
        verify_feature_requirements(requirements, desktop["desktop_features"])
    for manifest, spec in specs:
        try:
            command = spec["command"]
            validate_command(command, manifest)
            if desktop is not None:
                protocol = validate_extension_protocol(spec.get("protocol"))
                if protocol != desktop["desktop_protocol"]:
                    raise ValueError(f"protocol differs from Desktop {desktop['desktop_protocol']}. Select compatible ready extensions or --build-extensions explicitly")
                verify_installed_extension_id(manifest, spec.get("id"))
            if not _extension_program_available(command[0], manifest.parent, path):
                raise ValueError(f"missing executable {command[0]}")
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise SystemExit(f"Extension {manifest.parent.name}: {error}. {hint}") from error
    return directory


def binary_paths(stage, *, include_bin=True):
    """Find the shipped binaries without traversing linked directories."""
    stage = stage.resolve()
    extensions = stage / "share/extensions"
    for directory in (stage / "bin", extensions):
        if directory.resolve() != directory:
            raise SystemExit(f"Unexpected linked binary directory: {directory}")
    if include_bin:
        yield from (path for path in sorted((stage / "bin").iterdir()) if path.is_file())
    for manifest in sorted(extension_manifests(extensions, require_visible=False)):
        if manifest.resolve() != manifest:
            raise SystemExit(f"Unexpected linked extension manifest: {manifest}")
        try:
            command = json.loads(manifest.read_text(encoding="utf-8"))["command"]
            validate_command(command, manifest)
            relative = Path(command[0])
            if not relative.parts or relative.is_absolute() or ".." in relative.parts:
                raise ValueError(f"invalid executable path: {relative}")
            program = manifest.parent / relative
            if program.parent.resolve() != program.parent:
                raise ValueError(f"linked executable directory: {program.parent}")
        except (OSError, TypeError, KeyError, ValueError) as error:
            raise SystemExit(f"Cannot locate extension executable in {manifest}: {error}") from error
        yield program


def require_modules(base, *, path=None):
    """Module command paths are relative to the portable runtime root."""
    base = Path(base)
    manifests = sorted((base / "share/modules").glob("*/module.json"))
    hint = "Provide --base PATH with ready module metadata and binaries."
    if not manifests:
        raise SystemExit(f"No ready module metadata in {base / 'share/modules'}. {hint}")
    for manifest in manifests:
        try:
            command = json.loads(manifest.read_text(encoding="utf-8"))["command"]
            validate_command(command, manifest)
            if find_executable(command[0], cwd=base, path=path) is None:
                raise ValueError(f"missing executable {command[0]}")
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise SystemExit(f"Module {manifest.parent.name}: {error}. {hint}") from error
    return base

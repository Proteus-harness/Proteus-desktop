"""Select build-only terminal tools for the effective Desktop Cargo features."""
import os
from pathlib import Path
import re
import tomllib


def needs_ghostty(root, flags=()):
    """Honor Cargo's feature switches without starting Cargo or downloading tools.

    Only Cargo arguments before ``--`` participate. Following local feature
    aliases keeps the wrapper in sync with the manifest's default engine.
    """
    flags = list(flags)
    flags = flags[:flags.index("--")] if "--" in flags else flags
    selected = [] if "--no-default-features" in flags else ["default"]
    explicit_offset = len(selected)
    all_features = "--all-features" in flags
    for index, flag in enumerate(flags):
        # Cargo accepts flag clusters such as -vvFfoo and -rF foo. Only
        # strip switches with no operand: in -pFoo the F is package data.
        if flag.startswith(("-q", "-r", "-v")):
            tail = flag[1:].lstrip("qrv")
            if tail.startswith("F"):
                flag = "-" + tail
        if flag in ("--features", "-F") and index + 1 < len(flags):
            selected.extend(re.split(r"[\s,]+", flags[index + 1]))
        elif flag.startswith("--features="):
            selected.extend(re.split(r"[\s,]+", flag.partition("=")[2]))
        elif flag.startswith("-F") and len(flag) > 2:
            selected.extend(re.split(r"[\s,]+", flag[2:].removeprefix("=")))
    if not selected and not all_features:
        return False
    manifest = tomllib.loads((Path(root) / "Cargo.toml").read_text())
    features = manifest.get("features", {})
    package = manifest.get("package", {}).get("name", "proteus-native")
    if all_features:
        # Keep the explicit flags ahead of the other roots when popped.
        selected[explicit_offset:explicit_offset] = features
    seen = set()
    while selected:
        feature = selected.pop()
        if feature in ("ghostty-vt", "proteus-terminal/ghostty-vt"):
            return True
        # Cargo accepts both foo and this-package/foo for the same local feature.
        feature = feature.removeprefix(package + "/")
        if feature not in seen:
            seen.add(feature)
            selected.extend(features.get(feature, ()))
    return False


def prepare_desktop(root, flags=(), environ=None):
    """Return an independent Cargo environment; prepare Zig only when needed."""
    environment = dict(os.environ if environ is None else environ)
    if needs_ghostty(root, flags):
        from terminal_toolchain import prepare
        return prepare(Path(root), environment)
    return environment

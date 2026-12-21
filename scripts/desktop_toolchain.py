"""Select build-only terminal tools for the effective Desktop Cargo features."""
import os
from pathlib import Path
import re
import tomllib


def cargo_option(arg):
    """Split a Cargo switch; None means no attached operand, unlike `-p=`."""
    # Only plain -j takes attached jobs here; do not widen the runner's flag clusters.
    if arg.startswith("-j"):
        return "--jobs", arg[2:].removeprefix("=") if len(arg) > 2 else None
    # Only strip flags without operands: -vvFfoo selects a feature, -pFoo a package.
    if arg.startswith("-"):
        cluster = arg[1:].lstrip("qrv")
        if cluster.startswith(("p", "F")):
            option = "--package" if cluster[0] == "p" else "--features"
            return option, cluster[1:].removeprefix("=") if len(cluster) > 1 else None
    option, separator, value = arg.partition("=")
    return option, value if separator else None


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
        option, value = cargo_option(flag)
        if option == "--features":
            if value is None and index + 1 < len(flags):
                value = flags[index + 1]
            if value is not None:
                selected.extend(re.split(r"[\s,]+", value))
    if not selected and not all_features:
        return False
    with (Path(root) / "Cargo.toml").open("rb") as manifest_file:
        manifest = tomllib.load(manifest_file)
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
    flags = list(flags)
    if needs_ghostty(root, flags):
        cargo_flags = flags[:flags.index("--")] if "--" in flags else flags
        if "--offline" in cargo_flags or "--frozen" in cargo_flags:
            environment["CARGO_NET_OFFLINE"] = "true"
        from terminal_toolchain import prepare
        return prepare(Path(root), environment)
    return environment

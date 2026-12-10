"""Component names used by Portable provenance, license paths and release sources."""

SOURCE_NAMES = {
    "desktop": "Proteus-desktop",
    "core": "Proteus-core",
    "modules": "Proteus-modules",
    "extensions": "Proteus-desktop-extensions",
}


def primary_license_files(directory):
    """Root license names copied into each component's Portable notice directory."""
    return (name for name in ("LICENSE", "LICENSE-GPL", "LICENSE-APACHE")
            if (directory / name).is_file())

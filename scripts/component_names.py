"""Shared names for Portable sources, notices and standalone module launchers."""

SOURCE_NAMES = {
    "desktop": "Proteus-desktop",
    "core": "Proteus-core",
    "modules": "Proteus-modules",
    "extensions": "Proteus-desktop-extensions",
    "tui": "Proteus-tui",
}

# Selectable Portable units: the terminal ships with Core, not as a fifth choice.
COMPONENTS = tuple(name for name in SOURCE_NAMES if name != "tui")

# repositories.json uses the historical key "harness" for the Core component.
PINNED_COMPONENTS = {"harness": "core", "modules": "modules", "extensions": "extensions", "tui": "tui"}

# Core and its terminal frontend form one installable unit, from two independent pins.
TUI_BINARY = "proteus-tui"
TUI_AUDIO_LICENSE = "packages/cli-rs/assets/audio/LICENSE"
OPENTUI_NOTICE_NAMES = (
    "AUTHORS-LIBWEBP", "FFMPEG-SOURCE.md", "LICENSE", "LICENSE-FFMPEG", "LICENSE-GDTOA",
    "LICENSE-GHOSTTY", "LICENSE-LCMS2", "LICENSE-LIBWEBP", "LICENSE-LLVM", "LICENSE-MINGW-W64",
    "LICENSE-STB", "LICENSE-WUFFS", "LICENSE-YOGA", "LICENSE-ZIG", "LICENSE-ZLIB", "PATENTS-LIBWEBP",
)
# Relative to OPENTUI_LIB_DIR on input and the TUI notice directory on output.
OPENTUI_NOTICES = {f"licenses/{name}": f"opentui/{name}" for name in OPENTUI_NOTICE_NAMES}


def primary_license_files(directory):
    """Root license names copied into each component's Portable notice directory."""
    return (name for name in ("LICENSE", "LICENSE-GPL", "LICENSE-APACHE")
            if (directory / name).is_file())


# Executable scripts installed at the root of the Desktop portable.
DESKTOP_ENTRYPOINTS = ("proteus-native", "install-shortcut")


# These launchers ship outside module.json; installation and cleanup share this inventory.
HOOK_LAUNCHERS = {
    "proteus-hook-worker": "share/modules/hook-process/worker.mjs",
    "proteus-claude-hooks-inspect": "share/modules/claude-command-hooks/inspect.mjs",
}

# The packaged hook worker test imports this shared helper relative to share/.
HOOK_WIRE_FIXTURE = "tests/fixtures/worker-wire.mjs"

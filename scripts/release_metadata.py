"""Source identity and notices shared by local portable and release packaging."""
import os
import platform
import re
import shutil
import subprocess
import tomllib

import package_record
from component_names import SOURCE_NAMES, TUI_AUDIO_LICENSE, primary_license_files


_NUMBER = r"(?:0|[1-9][0-9]*)"
_IDENTIFIER = r"(?:0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*)"
VERSION_PATTERN = rf"{_NUMBER}\.{_NUMBER}\.{_NUMBER}(?:-{_IDENTIFIER}(?:\.{_IDENTIFIER})*)?"


def command(args, cwd):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def package_version(path):
    return tomllib.loads(path.read_text())["package"]["version"]


def version(desktop):
    value = package_version(desktop / "Cargo.toml")
    if not re.fullmatch(VERSION_PATTERN, value):
        raise SystemExit(f"Invalid portable version: {value}")
    return value


def worktree_status(root):
    """Read the current commit and worktree state together; unborn HEAD has no commit."""
    # We need dirty/clean, not rename relationships or similarity scores.
    status = subprocess.check_output(
        ["git", "status", "--porcelain=v2", "--branch", "--no-ahead-behind", "--no-renames",
         "--untracked-files=normal", "-z"], cwd=root,
    )
    revision = None
    prefix = b"# branch.oid "
    offset = 0
    # Only the initial headers can report HEAD. In particular, a renamed
    # filename can itself look like a header after the first status record.
    while status.startswith(b"# ", offset):
        end = status.index(b"\0", offset)
        if status.startswith(prefix, offset):
            revision = status[offset + len(prefix):end].decode("ascii")
        offset = end + 1
    return (None if revision == "(initial)" else revision), offset < len(status)


def source_record(name, root):
    revision, dirty = worktree_status(root)
    if revision is None:
        # Keep the original error when there is no committed HEAD.
        revision = command(["git", "rev-parse", "HEAD"], root)
    return {
        "repository": f"https://github.com/Proteus-harness/{name}.git",
        "commit": revision,
        "dirty": dirty,
    }


def _compiler_environment(root, forge):
    record = {tool: command([tool, "--version"], root) for tool in ("rustc", "cargo")}
    if forge:
        record["forge"] = forge
    return record


def forge_build_environment(root):
    forge = os.environ.get("PROTEUS_FORGE_VERSION")
    return _compiler_environment(root, forge) if forge else {}


def manifest(roots):
    from runtime_paths import NODE_MINIMUM, desktop_compatibility
    desktop = roots["desktop"]
    sources = {name: source_record(name, roots[component])
               for component, name in SOURCE_NAMES.items()}
    return {
        "schema_version": 1,
        "version": version(desktop),
        "platform": {"os": platform.system(), "architecture": platform.machine(),
                     "libc": list(platform.libc_ver())},
        "build_environment": {
            **_compiler_environment(desktop, os.environ.get("PROTEUS_FORGE_VERSION")),
            "node": command(["node", "--version"], desktop),
            "python": platform.python_version(),
        },
        "sources": sources,
        **desktop_compatibility(desktop),
        "runtime_requirements": {
            "node": f">={NODE_MINIMUM}", "python": ">=3.11", "git": "system",
            "ripgrep": "system", "bubblewrap": "Linux restricted profiles only",
            "desktop": "Linux graphical session and GPUI shared libraries",
        },
    }


# Source-relative notice paths are also their paths inside the component's
# packaged license directory. Keep the inventory independent of copy policy.
EXTRA_NOTICES = {
    SOURCE_NAMES["tui"]: (TUI_AUDIO_LICENSE,),
    "Proteus-modules": (
        "tool/codex-patch/LICENSE",
        "tool/codex-patch/NOTICE",
        "hook/codex-context-preparation/src/upstream/LICENSE",
        "hook/codex-context-preparation/src/upstream/NOTICE",
    ),
    "Proteus-desktop": (
        "vendor/gpui-fast-linux/LICENSE.upstream",
        "vendor/gpui-fast-linux/README.proteus.md",
        "vendor/gpui-fast-wgpu/LICENSE.upstream",
        "vendor/gpui-fast-wgpu/README.proteus.md",
        "vendor/gpui-component/LICENSE.upstream",
        "vendor/gpui-component/README.proteus.md",
        "vendor/gpui-kit/LICENSE-APACHE",
        "vendor/gpui-kit/NOTICE",
        "vendor/ghostty-vt/LICENSE",
        "vendor/ghostty-vt/LICENSE-APACHE",
        "vendor/ghostty-vt/LICENSE-GHOSTTY",
        "vendor/ghostty-vt/PROTEUS.md",
        "vendor/ghostty-vt-sys/LICENSE",
        "vendor/ghostty-vt-sys/LICENSE-APACHE",
        "vendor/ghostty-vt-sys/LICENSE-GHOSTTY",
        "vendor/ghostty-vt-sys/PROTEUS.md",
        "vendor/ghostty-vt-sys/GHOSTTY.lock",
        "vendor/ghostty-vt-sys/THIRD_PARTY_NOTICES",
        "assets/fonts/noto-color-emoji/OFL.txt",
        "assets/fonts/noto-color-emoji/UPSTREAM.md",
        "src/ui/theme/palettes/LICENSE-APACHE.upstream",
        "src/ui/theme/palettes/SOURCES.json",
    ),
}


def install_component_notices(portable, name, root):
    destination = portable / "share/licenses" / name
    shutil.rmtree(destination, ignore_errors=True)
    destination.mkdir(parents=True)
    primary = list(primary_license_files(root))
    if not primary:
        raise SystemExit(f"{root} has no license file")
    for relative in (*primary, *EXTRA_NOTICES.get(name, ())):
        target = destination / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(root / relative, target)


TUI_NOTICE = (
        "The native terminal frontend is derived from OpenCode (MIT). Its license,\n"
        "audio credits and OpenTUI dependency notices are under Proteus-tui/.\n"
)


NOTICE_README = (
        "Proteus-core and Proteus-modules are MIT licensed. Proteus-desktop and the\n"
        "bundled extensions are GPL-3.0-or-later (they include code derived from Zed);\n"
        "the extension SDK and client-common crates are Apache-2.0. Each crate declares\n"
        "its license in Cargo.toml.\n"
        "Local notices take precedence.\n"
        "The Codex-derived code includes Apache-2.0 LICENSE and NOTICE files below.\n"
        "Patched Apache-2.0 vendored crates keep upstream licenses and source\n"
        "provenance below Proteus-desktop/vendor/.\n"
        "Ghostty VT is MIT licensed; its Rust bindings use Apache-2.0. Their\n"
        "copyright notices and pinned source provenance are included there.\n"
        "Bundled GPUI Kit palettes retain their upstream license and pinned\n"
        "source list below Proteus-desktop/src/ui/theme/palettes/.\n"
        "The release sources archive contains the exact Proteus source snapshots.\n"
        + TUI_NOTICE
    )


def write_manifest(portable, roots):
    record = manifest(roots)
    package_record.path(portable).parent.mkdir(parents=True, exist_ok=True)
    package_record.write(portable, record)
    return record

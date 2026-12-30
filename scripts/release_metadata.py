"""Source identity and notices shared by local portable and release packaging."""
import os
import platform
import re
import shutil
import subprocess
import tomllib

import package_record
from component_names import SOURCE_NAMES, TUI_AUDIO_LICENSE, primary_license_files


def command(args, cwd):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def package_version(path):
    return tomllib.loads(path.read_text())["package"]["version"]


def version(desktop):
    value = package_version(desktop / "Cargo.toml")
    # The offline installer ships alone. Reuse its grammar without parsing numeric fields.
    from install import VERSION
    if not re.fullmatch(VERSION, value):
        raise SystemExit(f"Invalid portable version: {value}")
    return value


def worktree_status(root):
    """Read the current commit and worktree state together; unborn HEAD has no commit."""
    # We need dirty/clean, not rename relationships or similarity scores.
    args = ["git", "status", "--porcelain=v2", "--branch", "--no-ahead-behind",
            "--no-renames", "--untracked-files=normal"]
    revision = None
    prefix = b"# branch.oid "
    with subprocess.Popen(args, cwd=root, stdout=subprocess.PIPE) as git:
        # Without -z, porcelain quotes names containing LF. Only branch
        # headers can start with "# "; filenames stay inside status records.
        for line in git.stdout:
            if line.startswith(prefix):
                revision = line[len(prefix):].rstrip(b"\r\n").decode("ascii")
            elif not line.startswith(b"# "):
                dirty = True
                break
        else:
            dirty = False
        # Keep checking Git's exit status, but do not retain the remaining rows.
        while git.stdout.read(65536):
            pass
        if status := git.wait():
            raise subprocess.CalledProcessError(status, args)
    return (None if revision == "(initial)" else revision), dirty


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


def compiler_environment(root, *, partial):
    """Full builds always record their compilers; partial overrides are Forge-only."""
    forge = os.environ.get("PROTEUS_FORGE_VERSION")
    if partial and not forge:
        return {}
    record = {tool: command([tool, "--version"], root) for tool in ("rustc", "cargo")}
    if forge:
        record["forge"] = forge
    return record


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
            **compiler_environment(desktop, partial=False),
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
        "LICENSE-JEMALLOC",
        "vendor/proteus-ui/LICENSE-LUCIDE",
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
        "Desktop builds with jemalloc include notices for the allocator and\n"
        "its Rust bindings in Proteus-desktop/LICENSE-JEMALLOC.\n"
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

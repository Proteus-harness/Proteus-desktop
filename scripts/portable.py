#!/usr/bin/env python3
"""Update selected portable components; default builds Desktop only.

Unselected components are copied intact from --base (defaults to the output bundle).
An explicit --full bootstraps all components. --plan never builds or clones.
"""
import argparse
from contextlib import nullcontext
import copy
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile

from sources import copy_tracked, resolve
from limits import limit
from cargo_binary import build_binary
from desktop_toolchain import prepare_desktop
from portable_modules import assemble as assemble_modules, require_node
from portable_state import (COMPONENTS, SOURCE_NAMES, OPENCODE_LAUNCHER, OPENCODE_WORKER,
                            binary_hashes, clear_modules,
                            publish, read_bundled_module, read_record, update_lock,
                            verify_extension_source)
from runtime_paths import desktop_compatibility, portable_destination
from release_archive import normalize_member, open_archive
from release_metadata import (forge_build_environment, install_component_notices,
                              source_record, version, write_manifest)
from release_symbols import binary_paths, split_symbols

NATIVE = Path(__file__).resolve().parent.parent
BUILD = NATIVE / "build"
PORTABLE = BUILD / "Proteus"
ASSETS = Path(__file__).resolve().parent / "portable"


def run(command, cwd, *, env=None):
    print("+", " ".join(command), flush=True)
    subprocess.run(command, cwd=cwd, check=True, env=env)


def install_file(source, target, executable=False):
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, target)
    if executable:
        target.chmod(target.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def remove_packaged_tree(path):
    # These components replace whole directories, not individual files.
    # Do not overlay fresh input on a partially removed old tree.
    if path.exists() or path.is_symlink():
        shutil.rmtree(path)


def install_desktop(stage, flags):
    environment = prepare_desktop(NATIVE, flags)
    if "--release" in flags:
        environment["CARGO_PROFILE_RELEASE_STRIP"] = "none"
    client = build_binary(NATIVE, "proteus-native", "proteus-native", flags,
                          NATIVE / "Cargo.toml", environ=environment)
    install_file(client, stage / "bin/proteus-native", True)
    remove_packaged_tree(stage / "share/icons")
    install_file(NATIVE / "assets/icon.png", stage / "share/icons/proteus-native.png")
    install_file(NATIVE / "assets/proteus-logo.svg", stage / "share/icons/proteus-native.svg")
    for name in ("proteus-native", "install-shortcut"):
        install_file(ASSETS / name, stage / name, True)
    install_file(ASSETS / "system_proxy.py", stage / "share/system_proxy.py")
    (stage / "share/codex_executable.py").unlink(missing_ok=True)
    install_file(NATIVE / "scripts/settings-migration.py", stage / "share/settings-migration.py")


def install_core(stage, core, flags):
    environment = os.environ.copy()
    if environment.get("PROTEUS_FORGE_BINARY") and (target := environment.get("CARGO_TARGET_DIR")):
        # Keep Core's Cargo artifacts separate from the existing Desktop target.
        environment["CARGO_TARGET_DIR"] = str(Path(target) / "core")
    if "--release" in flags:
        environment["CARGO_PROFILE_RELEASE_STRIP"] = "none"
    agent = build_binary(core, "proteus-core", "proteus", flags,
                         core / "crates/proteus-core/Cargo.toml", environ=environment)
    install_file(agent, stage / "bin/proteus", True)
    remove_packaged_tree(stage / "share/configs")
    copy_tracked(core, "configs", stage / "share/configs", required=False)


def split_packaged_symbols(stage, selected, debug_root):
    """Update only rebuilt programs and record their final shipped digests."""
    root = stage.resolve()
    programs = set()
    for component, binary in (("desktop", "proteus-native"), ("core", "proteus")):
        if component in selected:
            programs.add(stage / "bin" / binary)
    module_programs = {}
    if "modules" in selected:
        for manifest in (stage / "share/modules").glob("*/module.json"):
            spec, relative = read_bundled_module(manifest)
            if relative != OPENCODE_LAUNCHER and manifest.resolve().is_relative_to(root):
                binary = stage / relative
                module_programs[manifest] = (spec, binary)
                programs.add(binary)
    if "extensions" in selected:
        extensions = stage / "share/extensions"
        programs.update(path for path in binary_paths(stage, include_bin=False)
                        if path.is_relative_to(extensions))
    # A ready base may contain symlinks. Only stage-local files may be processed.
    replaced = split_symbols(
        (path for path in sorted(programs) if path.resolve().is_relative_to(root)), debug_root,
    )
    # Only the private stage's ELF files changed; reuse its parsed inventory.
    digests = {}
    for manifest, (spec, binary) in module_programs.items():
        if binary in replaced:
            if binary not in digests:
                with binary.open("rb") as contents:
                    digests[binary] = hashlib.file_digest(contents, "sha256").hexdigest()
            spec["sha256"] = digests[binary]
            manifest.write_text(json.dumps(spec, indent=2, ensure_ascii=False) + "\n")
    return digests


def assemble(stage, selected, roots, profile, base_record=None):
    flags = [] if profile == "debug" else ["--release"]
    release_env = {**os.environ, "CARGO_PROFILE_RELEASE_STRIP": "none"}
    for component in selected:
        if component == "desktop":
            install_desktop(stage, flags)
        elif component == "core":
            install_core(stage, roots["core"], flags)
        elif component == "modules":
            clear_modules(stage)
            modules = roots["modules"]
            run([sys.executable, str(modules / "package.py"), "--profile",
                 "dev" if profile == "debug" else "release", "--bundle", str(stage)], modules,
                env=release_env if flags else None)
            # Hook SDK is copied as source; selecting modules never compiles Core.
            print("Modules: staging hook SDK", flush=True)
            assemble_modules(roots["core"], modules, stage)
        elif component == "extensions":
            remove_packaged_tree(stage / "share/extensions")
            extensions = roots["extensions"]
            run([sys.executable, str(extensions / "package.py"), "--bundle",
                 str(stage / "share/extensions")], extensions, env=release_env if flags else None)
        install_component_notices(stage, SOURCE_NAMES[component], roots[component])
    module_digests = (split_packaged_symbols(stage, selected, BUILD / "debug")
                      if profile == "release" else {})
    if base_record is None:
        # Official full release metadata keeps exactly the release.py manifest schema.
        write_manifest(stage, NATIVE, roots["core"], roots["modules"], roots["extensions"])
        from release_metadata import NOTICE_README
        (stage / "share/licenses/README.txt").write_text(NOTICE_README)
    else:
        record = copy.deepcopy(base_record)
        record["build_mode"] = "partial"
        record["build_components"] = list(selected)
        # No staged binary changes between symbol splitting and this inventory.
        record["binary_sha256"] = binary_hashes(stage, module_digests)
        # Whole-group replacement supersedes earlier single-package updates.
        # Reused groups keep their exact shipped source and hash provenance.
        for key in ("package_source_overrides", "build_package_updates"):
            if key in record:
                for component in ("modules", "extensions"):
                    if component in selected:
                        record[key].pop(component, None)
                if not record[key]:
                    del record[key]
        environment_overrides = record.get("component_build_environment", {})
        forge = forge_build_environment(NATIVE)
        for component in selected:
            if forge:
                environment_overrides[component] = forge
            else:
                environment_overrides.pop(component, None)
        if environment_overrides:
            record["component_build_environment"] = environment_overrides
        else:
            record.pop("component_build_environment", None)
        core = SOURCE_NAMES["core"]
        # A full bundle takes its hook SDK from the same checkout as its Core.
        # Preserve that source before a partial update can replace Core alone.
        if "modules" not in selected and "build_mode" not in base_record:
            record.setdefault("module_sdk_source", record["sources"][core])
        for component in selected:
            record["sources"][SOURCE_NAMES[component]] = source_record(
                SOURCE_NAMES[component], roots[component])
        if "modules" in selected:
            # Only reuse Core's record if this update built it from the same checkout.
            record["module_sdk_source"] = (record["sources"][core] if "core" in selected
                                           else source_record(core, roots["core"]))
        if "desktop" in selected:
            record["version"] = version(NATIVE)
            record.update(desktop_compatibility(NATIVE))
        (stage / "share/release-sources.json").write_text(json.dumps(record, indent=2) + "\n")


def archive(portable=None, *, packaged_version=None):
    portable = portable or PORTABLE
    if packaged_version is None:
        packaged_version = json.loads((portable / "share/release-sources.json").read_text())["version"]
    path = BUILD / f"{portable.name}-{packaged_version}-linux-{os.uname().machine}.tar.gz"
    # Build on the same filesystem, then replace only after gzip close succeeds.
    # Ordinary file creation retains the process umask, unlike mkstemp's 0600.
    mode = stat.S_IMODE(path.stat().st_mode) if path.exists() else None
    with tempfile.TemporaryDirectory(prefix=f".{path.name}.", dir=BUILD) as temporary:
        staged = Path(temporary) / path.name
        with open_archive(staged) as tar:
            tar.add(portable, arcname="Proteus", filter=normalize_member)
        if mode is not None:
            staged.chmod(mode)
        os.replace(staged, path)
    return path


def parser():
    result = argparse.ArgumentParser(description=__doc__)
    scope = result.add_mutually_exclusive_group()
    scope.add_argument("--components", nargs="+", choices=COMPONENTS,
                       help="components to build (default: desktop)")
    scope.add_argument("--full", action="store_true", help="explicitly build all four components")
    scope.add_argument("--reuse-binaries", action="store_true",
                       help="copy a complete ready --base intact; no builds or source resolution")
    result.add_argument("--base", type=Path, default=None,
                        help="ready portable (default: build/Proteus-Forge under Forge, otherwise build/Proteus)")
    result.add_argument("--pinned", action="store_true",
                        help="use the recorded Core, Modules and Extensions revisions; Desktop uses this checkout")
    result.add_argument("--forge", action="store_true",
                        help="use build/Proteus-Forge (run through Core's scripts/with-forge)")
    result.add_argument("--debug", action="store_true", help="use debug instead of ordinary release builds")
    result.add_argument("--no-archive", action="store_true", help="skip tar.gz")
    result.add_argument("--plan", action="store_true", help="print selected build/reuse scope only")
    return result


def main(argv=None):
    arguments = parser()
    args = arguments.parse_args(argv)
    if args.reuse_binaries and args.debug:
        arguments.error("--debug cannot be combined with --reuse-binaries (ready binaries stay unchanged)")
    if args.components and len(set(args.components)) != len(args.components):
        arguments.error("--components must be distinct")
    selected = tuple(COMPONENTS if args.full else args.components or ("desktop",))
    if args.reuse_binaries:
        selected = ()
    if args.pinned and not args.full:
        arguments.error("--pinned requires --full to build Core, Modules and Extensions from their pins")
    forge_active = bool(os.environ.get("PROTEUS_FORGE_BINARY"))
    if args.forge and selected and not args.plan and not forge_active:
        arguments.error("--forge builds must run through Core's scripts/with-forge")
    args.forge = args.forge or forge_active
    portable = portable_destination(PORTABLE, forge=args.forge)
    with nullcontext() if args.plan else update_lock(portable):
        _update(args, selected, portable)


def _ordinary_directory(directory):
    try:
        mode = directory.lstat().st_mode
    except OSError:
        return False
    ordinary = stat.S_IRWXU
    special = stat.S_ISUID | stat.S_ISGID | stat.S_ISVTX
    return stat.S_ISDIR(mode) and mode & (ordinary | special) == ordinary


def _ignore_replaced_binary(base, name):
    bin_dir = base / "bin"
    binary = bin_dir / name
    if not _ordinary_directory(bin_dir):
        return None
    try:
        mode = binary.lstat().st_mode
        # copy2 retains destination-only xattrs on an overwrite. Keep the old
        # staging path for unusual files, attributes and inherited directory ACLs.
        special = stat.S_ISUID | stat.S_ISGID | stat.S_ISVTX
        if (not stat.S_ISREG(mode) or mode & (stat.S_IRWXU | special) != stat.S_IRWXU
                or not os.access(binary, os.R_OK)
                or any(os.listxattr(path, follow_symlinks=False) for path in (bin_dir, binary))):
            return None
    except OSError:
        return None

    def ignore(directory, _names):
        return (name,) if Path(directory) == bin_dir else ()

    return ignore


def _ignore_replaced_extensions(base):
    share = base / "share"
    if not all(map(_ordinary_directory, (share, share / "extensions"))):
        return None

    def ignore(directory, _names):
        return ("extensions",) if Path(directory) == share else ()

    return ignore


def _ignore_replaced_module_workers(base):
    bin_dir = base / "bin"
    modules = base / "share/modules"
    if not all(map(_ordinary_directory, (bin_dir, modules.parent, modules))):
        return None

    # Preserve the existing stage-relative OpenCode presence check. If either
    # path crosses a link, its target might be a worker we're about to omit.
    discarded = set()
    try:
        for relative in (OPENCODE_LAUNCHER, OPENCODE_WORKER):
            if any((base / path).is_symlink() for path in (relative, *relative.parents)):
                return None
        for manifest in modules.glob("*/module.json"):
            if not _ordinary_directory(manifest.parent) or not stat.S_ISREG(manifest.lstat().st_mode):
                return None
            _, program = read_bundled_module(manifest)
            worker = base / program
            if (program != OPENCODE_LAUNCHER and stat.S_ISREG(worker.lstat().st_mode)
                    and os.access(worker, os.R_OK)):
                discarded.add(program.name)
    except (OSError, ValueError, KeyError, TypeError, IndexError, SystemExit):
        # The ordinary staging path owns the original diagnostics and cleanup.
        return None

    def ignore(directory, names):
        return discarded.intersection(names) if Path(directory) == bin_dir else ()

    return ignore


def _update(args, selected, portable):
    base_input = args.base or portable
    base = base_input.resolve()
    print(f"Base: {base}")
    pinned = getattr(args, "pinned", False)
    if pinned:
        print("Sources: pinned Core, Modules and Extensions; Desktop uses this checkout")
    if args.forge:
        print(f"Forge portable: {portable}")
    for component in COMPONENTS:
        print(f"{component}: {'build' if component in selected else 'reuse ready base'}")
    if args.plan:
        return
    complete = set(selected) == set(COMPONENTS)
    desktop_update = NATIVE if "desktop" in selected and "extensions" not in selected else None
    record = None if complete else read_record(
        base, desktop_update=desktop_update, retain_desktop="desktop" not in selected,
    )
    # Keep base diagnostics before the limiter, but resolve sources only
    # after it returns: a local limit may re-exec this whole invocation.
    if selected:
        limit()
    # The packaged hook SDK requires Node. Check before resolving sources,
    # copying any ready base or building any selected component.
    if "modules" in selected:
        require_node()
    roots = {"desktop": NATIVE}
    resolve_source = lambda source: resolve(source, pinned=True) if pinned else resolve(source)
    # Resolve only chosen sources; modules also need read-only hook SDK sources.
    if "core" in selected or "modules" in selected:
        roots["core"] = resolve_source("harness")
    if "modules" in selected:
        roots["modules"] = resolve_source("modules")
    if "extensions" in selected:
        roots["extensions"] = resolve_source("extensions")
    if "extensions" in selected and "desktop" not in selected:
        verify_extension_source(roots["extensions"], record)
    BUILD.mkdir(parents=True, exist_ok=True)
    stage = Path(tempfile.mkdtemp(prefix=f"{portable.name}.next-", dir=BUILD))
    try:
        if not complete:
            ignore = None
            if base_input.absolute() == base:
                binaries = {"desktop": "proteus-native", "core": "proteus"}
                if base == portable and selected and selected[0] in binaries:
                    first = _ignore_replaced_binary(base, binaries[selected[0]])
                    ignore = first
                    # These installers replace their own staged binary from
                    # source before a later package can read the stage.
                    if first is not None and len(selected) > 1 and selected[1] in binaries:
                        second = _ignore_replaced_binary(base, binaries[selected[1]])
                        if second is not None:
                            def ignore(directory, entries):
                                return (*first(directory, entries), *second(directory, entries))
                elif selected[:1] == ("extensions",):
                    # The first installer replaces the complete tree before any
                    # later selected component can consume it.
                    ignore = _ignore_replaced_extensions(base)
                elif selected == ("modules",) and base == portable:
                    # Worker names depend on manifests; only plan from the
                    # installed base covered by this update's lock.
                    ignore = _ignore_replaced_module_workers(base)
            shutil.copytree(base, stage, dirs_exist_ok=True, symlinks=True, ignore=ignore)
        if selected:
            assemble(stage, selected, roots, "debug" if args.debug else "release", record)
        # Reject incomplete selected packaging before replacing a working installation.
        packaged = read_record(stage, verify_compatibility=True)
        if pinned:
            pins = json.loads((NATIVE / "repositories.json").read_text())
            for component, key in (("core", "harness"), ("modules", "modules"), ("extensions", "extensions")):
                recorded = packaged["sources"][SOURCE_NAMES[component]]
                if recorded["commit"] != pins[key]["rev"] or recorded["dirty"]:
                    raise SystemExit(f"Staged {component} does not match pinned revision {pins[key]['rev']}")
        publish(stage, portable)
    finally:
        if stage.exists():
            shutil.rmtree(stage)
    print(f"Portable: {portable}")
    if not args.no_archive:
        # Publication renamed the validated stage under this update's lock.
        print(f"Archive:  {archive(portable, packaged_version=packaged['version'])}")


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode)

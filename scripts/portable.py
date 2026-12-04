#!/usr/bin/env python3
"""Update selected portable components; default builds Desktop only.

Unselected components are copied intact from --base (default build/Proteus).
An explicit --full bootstraps all components. --plan never builds or clones.
"""
import argparse
from contextlib import nullcontext
import copy
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile

from sources import copy_tracked, resolve
from limits import limit
from cargo_binary import build_binary
from desktop_toolchain import prepare_desktop
from portable_modules import assemble as assemble_modules
from portable_state import (COMPONENTS, SOURCE_NAMES, OPENCODE_LAUNCHER, OPENCODE_WORKER,
                            binary_hashes, bundled_module_program, clear_modules,
                            publish, read_record, update_lock, verify_extension_source)
from runtime_paths import desktop_compatibility
from release_metadata import install_component_notices, source_record, version, write_manifest

NATIVE = Path(__file__).resolve().parent.parent
BUILD = NATIVE / "build"
PORTABLE = BUILD / "Proteus"
ASSETS = Path(__file__).resolve().parent / "portable"


def run(command, cwd):
    print("+", " ".join(command), flush=True)
    subprocess.run(command, cwd=cwd, check=True)


def install_file(source, target, executable=False):
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, target)
    if executable:
        target.chmod(target.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def install_desktop(stage, flags):
    environment = prepare_desktop(NATIVE, flags)
    client = build_binary(NATIVE, "proteus-native", "proteus-native", flags,
                          NATIVE / "Cargo.toml", environ=environment)
    install_file(client, stage / "bin/proteus-native", True)
    shutil.rmtree(stage / "share/icons", ignore_errors=True)
    install_file(NATIVE / "assets/icon.png", stage / "share/icons/proteus-native.png")
    install_file(NATIVE / "assets/proteus-logo.svg", stage / "share/icons/proteus-native.svg")
    for name in ("proteus-native", "install-shortcut"):
        install_file(ASSETS / name, stage / name, True)
    install_file(ASSETS / "system_proxy.py", stage / "share/system_proxy.py")
    (stage / "share/codex_executable.py").unlink(missing_ok=True)
    install_file(NATIVE / "scripts/settings-migration.py", stage / "share/settings-migration.py")


def install_core(stage, core, flags):
    agent = build_binary(core, "proteus-core", "proteus", flags,
                         core / "crates/proteus-core/Cargo.toml")
    install_file(agent, stage / "bin/proteus", True)
    shutil.rmtree(stage / "share/configs", ignore_errors=True)
    copy_tracked(core, "configs", stage / "share/configs", required=False)


def assemble(stage, selected, roots, profile, base_record=None):
    flags = [] if profile == "debug" else ["--release"]
    for component in selected:
        if component == "desktop":
            install_desktop(stage, flags)
        elif component == "core":
            install_core(stage, roots["core"], flags)
        elif component == "modules":
            clear_modules(stage)
            modules = roots["modules"]
            run([sys.executable, str(modules / "package.py"), "--profile",
                 "dev" if profile == "debug" else "release", "--bundle", str(stage)], modules)
            # Hook SDK is copied as source; selecting modules never compiles Core.
            assemble_modules(roots["core"], modules, stage)
        elif component == "extensions":
            shutil.rmtree(stage / "share/extensions", ignore_errors=True)
            extensions = roots["extensions"]
            run([sys.executable, str(extensions / "package.py"), "--bundle",
                 str(stage / "share/extensions")], extensions)
        install_component_notices(stage, SOURCE_NAMES[component], roots[component])
    if base_record is None:
        # Official full release metadata keeps exactly the release.py manifest schema.
        write_manifest(stage, NATIVE, roots["core"], roots["modules"], roots["extensions"])
        from release_metadata import NOTICE_README
        (stage / "share/licenses/README.txt").write_text(NOTICE_README)
    else:
        record = copy.deepcopy(base_record)
        record["build_mode"] = "partial"
        record["build_components"] = list(selected)
        record["binary_sha256"] = binary_hashes(stage)
        # Whole-group replacement supersedes earlier single-package updates.
        # Reused groups keep their exact shipped source and hash provenance.
        for key in ("package_source_overrides", "build_package_updates"):
            if key in record:
                for component in ("modules", "extensions"):
                    if component in selected:
                        record[key].pop(component, None)
                if not record[key]:
                    del record[key]
        for component in selected:
            record["sources"][SOURCE_NAMES[component]] = source_record(
                SOURCE_NAMES[component], roots[component])
        if "modules" in selected:
            core = SOURCE_NAMES["core"]
            # Only reuse Core's record if this update built it from the same checkout.
            record["module_sdk_source"] = (record["sources"][core] if "core" in selected
                                           else source_record(core, roots["core"]))
        if "desktop" in selected:
            record["version"] = version(NATIVE)
            record.update(desktop_compatibility(NATIVE))
        (stage / "share/release-sources.json").write_text(json.dumps(record, indent=2) + "\n")


def archive():
    packaged = json.loads((PORTABLE / "share/release-sources.json").read_text())["version"]
    path = BUILD / f"Proteus-{packaged}-linux-{os.uname().machine}.tar.gz"
    # Build on the same filesystem, then replace only after gzip close succeeds.
    # Ordinary file creation retains the process umask, unlike mkstemp's 0600.
    mode = stat.S_IMODE(path.stat().st_mode) if path.exists() else None
    with tempfile.TemporaryDirectory(prefix=f".{path.name}.", dir=BUILD) as temporary:
        staged = Path(temporary) / path.name
        with tarfile.open(staged, "w:gz", compresslevel=8) as tar:
            tar.add(PORTABLE, arcname="Proteus")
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
    result.add_argument("--base", type=Path, default=None, help="ready portable (default: build/Proteus)")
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
    with nullcontext() if args.plan else update_lock(PORTABLE):
        _update(args, selected)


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
            program = bundled_module_program(manifest)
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


def _update(args, selected):
    base_input = args.base or PORTABLE
    base = base_input.resolve()
    print(f"Base: {base}")
    for component in COMPONENTS:
        print(f"{component}: {'build' if component in selected else 'reuse ready base'}")
    if args.plan:
        return
    complete = set(selected) == set(COMPONENTS)
    desktop_update = NATIVE if "desktop" in selected and "extensions" not in selected else None
    record = None if complete else read_record(base, desktop_update=desktop_update)
    # Keep base diagnostics before the limiter, but resolve sources only
    # after it returns: a local limit may re-exec this whole invocation.
    if selected:
        limit()
    roots = {"desktop": NATIVE}
    # Resolve only chosen sources; modules also need read-only hook SDK sources.
    if "core" in selected or "modules" in selected:
        roots["core"] = resolve("harness")
    if "modules" in selected:
        roots["modules"] = resolve("modules")
    if "extensions" in selected:
        roots["extensions"] = resolve("extensions")
    if "extensions" in selected and "desktop" not in selected:
        verify_extension_source(roots["extensions"], record)
    BUILD.mkdir(parents=True, exist_ok=True)
    stage = Path(tempfile.mkdtemp(prefix="Proteus.next-", dir=BUILD))
    try:
        if not complete:
            ignore = None
            if base_input.absolute() == base:
                if base == PORTABLE and selected in (
                    ("desktop",), ("core",), ("desktop", "core"), ("core", "desktop"),
                ):
                    names = {"desktop": "proteus-native", "core": "proteus"}
                    first = _ignore_replaced_binary(base, names[selected[0]])
                    ignore = first
                    # Both installers consume only their original build inputs
                    # and replace their own staged binary before final checks.
                    # Retain the existing copy behavior for unusual layouts.
                    if first is not None and len(selected) == 2:
                        second = _ignore_replaced_binary(base, names[selected[1]])
                        if second is not None:
                            def ignore(directory, entries):
                                return (*first(directory, entries), *second(directory, entries))
                elif selected[:1] == ("extensions",):
                    # The first installer replaces the complete tree before any
                    # later selected component can consume it.
                    ignore = _ignore_replaced_extensions(base)
                elif selected == ("modules",) and base == PORTABLE:
                    # Worker names depend on manifests; only plan from the
                    # installed base covered by this update's lock.
                    ignore = _ignore_replaced_module_workers(base)
                elif base == PORTABLE and selected == ("core", "modules"):
                    ignore = _ignore_replaced_binary(base, "proteus")
                elif base == PORTABLE and selected == ("desktop", "extensions"):
                    ignore = _ignore_replaced_binary(base, "proteus-native")
            shutil.copytree(base, stage, dirs_exist_ok=True, symlinks=True, ignore=ignore)
        if selected:
            assemble(stage, selected, roots, "debug" if args.debug else "release", record)
        # Reject incomplete selected packaging before replacing a working installation.
        read_record(stage, verify_compatibility=True)
        publish(stage, PORTABLE)
    finally:
        if stage.exists():
            shutil.rmtree(stage)
    print(f"Portable: {PORTABLE}")
    if not args.no_archive:
        print(f"Archive:  {archive()}")


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode)

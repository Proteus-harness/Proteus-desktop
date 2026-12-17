#!/usr/bin/env python3
"""Pinned-source Linux release preparation; publication belongs to the tag workflow."""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

import package_record
from cargo_binary import build_binary
from component_names import PINNED_COMPONENTS, SOURCE_NAMES
from package_publication import publish, staged_file, update_lock
from portable_tui import prepare_tui
from release_archive import linux_archive_stem, normalize_member, open_archive
from release_metadata import command, manifest, package_version, version, worktree_status
from release_modules import modules_release_version, split_release
from sources import run_logged as run
from release_symbols import release_symbol_files
from sources import ROOT, checkout_path, fetch_revision, release_source_path, require_source_pin, source_checkout

BUILD = ROOT / "build"
SPECS = json.loads((ROOT / "repositories.json").read_text())


def paths():
    roots = {}
    for name, spec in SPECS.items():
        key = spec["env"]
        value = os.environ.get(key, checkout_path(BUILD, name))
        roots[name] = release_source_path(value, key).expanduser().resolve()
    return roots


def prepare():
    """Ignore siblings and ambient source overrides; CI always builds committed pins."""
    plan = [(name, spec, require_source_pin(name, spec), checkout_path(BUILD, name))
            for name, spec in SPECS.items()]
    # A cached checkout with local edits cannot pass check_sources. Stop
    # before fetching or moving any component (including earlier clean ones).
    for name, _, _, destination in plan:
        if destination.exists() and worktree_status(destination)[1]:
            raise SystemExit(f"Release source checkout is dirty: {name}")
    lines = []
    for name, spec, revision, destination in plan:
        with source_checkout(destination, spec, run=run) as (checkout, _):
            if command(["git", "remote", "get-url", "origin"], checkout) != spec["url"]:
                raise SystemExit(f"Unexpected source origin: {name}")
            fetch_revision(checkout, revision, shallow=True, pinned=True, run=run)
            run(["git", "checkout", "--detach", revision], checkout)
        lines.append(f"{spec['env']}={destination}")
    if os.environ.get("GITHUB_ENV"):
        with open(os.environ["GITHUB_ENV"], "a") as output:
            output.write("\n".join(lines) + "\n")
    else:
        print("Set these exact source paths for subsequent commands:")
        print("\n".join(lines))


def check_sources(tag=None, *, checked_heads=None):
    source = paths()
    for name, path in {"desktop": ROOT, **source}.items():
        revision, dirty = worktree_status(path)
        if dirty:
            raise SystemExit(f"Release source checkout is dirty: {name}")
        if name != "desktop":
            spec = SPECS[name]
            expected = require_source_pin(name, spec)
            checked_out = revision or command(["git", "rev-parse", "HEAD"], path)
            if checked_out != expected:
                raise SystemExit(
                    f"Release source does not match repositories.json: {name}; "
                    f"expected {expected}, found {checked_out}"
                )
            if not (path / spec["marker"]).is_file():
                raise SystemExit(f"Missing source marker: {name}")
        if checked_heads is not None:
            head = revision or command(["git", "rev-parse", "HEAD"], path)
            previous = checked_heads.setdefault(name, head)
            if previous != head:
                raise SystemExit(f"Release source changed during gates: {name}; "
                                 f"started at {previous}, finished at {head}")
    release_version = version(ROOT)
    if package_version(source["harness"] / "crates/proteus-core/Cargo.toml") != release_version:
        raise SystemExit(f"Core package version must equal Desktop {release_version}")
    if modules_release_version(source["modules"]) != release_version:
        raise SystemExit(f"Modules release version must equal Desktop {release_version}")
    if tag and tag != "v" + release_version:
        raise SystemExit(f"Release tag must be v{release_version}; received {tag!r}")
    if os.environ.get("GITHUB_REF_TYPE") == "tag" and not tag:
        raise SystemExit("A tag build must explicitly validate its release tag")
    return source, release_version


def sdk_gate(core):
    # Keep the starter an independent Cargo workspace with its own Git pin/lock,
    # while reusing this runner's compiled dependencies rather than another target.
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str((core / env.get("CARGO_TARGET_DIR", "target")).resolve())
    starter_manifest = "examples/modules/rust-tool/Cargo.toml"
    starter = build_binary(
        core, "proteus-rust-tool-example", "proteus-rust-tool-example",
        ["--manifest-path", starter_manifest], core / starter_manifest, environ=env,
    )
    conformance = build_binary(
        core, "proteus-module-sdk", "proteus-component-conformance",
        ["--features", "conformance-cli"], core / "crates/proteus-module-sdk/Cargo.toml",
        environ=env,
    )
    run([sys.executable, "examples/modules/rust-tool/smoke.py",
         "--conformance", conformance, "--module", starter], core, env=env)


def gates(section="all"):
    # The clean checkout after tests must be the same revision tested at entry.
    checked_heads = {}
    source, _ = check_sources(os.environ.get("PROTEUS_RELEASE_TAG"), checked_heads=checked_heads)
    if section in ("all", "desktop"):
        # Exercise all packaging, migration and license script fixtures before
        # compiling the selected workspaces. Relocated smoke remains separate.
        run([sys.executable, "-m", "unittest", "discover", "-s", "scripts", "-p", "test_*.py"], ROOT)
    for name, path in (("core", source["harness"]), ("modules", source["modules"]), ("desktop", ROOT)):
        if section in ("all", name):
            run(["cargo", "fmt", "--all", "--", "--check"], path)
            if name == "modules":
                run([sys.executable, "scripts/test.py", "full"], path)
                continue
            # Dev wrappers otherwise prefer sibling checkouts. Only the checked
            # delivery sources may supply fixtures to the release gates.
            dependency, mode = (("modules", "full") if name == "core" else ("extensions", "--build-extensions"))
            env = {**os.environ, SPECS[dependency]["env"]: str(source[dependency])}
            if name == "core":
                for key in ("PROTEUS_TEST_MODULE_BINARIES", "PROTEUS_TEST_REFERENCE_MODULE",
                            "PROTEUS_TEST_SESSION_STORAGE_MODULE"):
                    env.pop(key, None)
            run([sys.executable, "scripts/test.py", mode], path, env=env)
            if name == "core":
                sdk_gate(path)
                tui_gate(source["tui"])
    if section in ("all", "extensions"):
        run([sys.executable, ROOT / "scripts/check_licenses.py", source["extensions"]])
        run(["cargo", "fmt", "--all", "--", "--check"], source["extensions"])
        run(["cargo", "test", "--locked", "--workspace"], source["extensions"])
        run([sys.executable, "-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py"], source["extensions"])
    check_sources(os.environ.get("PROTEUS_RELEASE_TAG"), checked_heads=checked_heads)


def tui_gate(source):
    """Check the exact Rust frontend shipped alongside this Core, without JS plugins."""
    workspace, env = prepare_tui(ROOT, source, BUILD)
    run(["cargo", "test", "--locked", "-p", "proteus-tui", "-p", "opencode-ui",
         "-p", "opencode-tui", "--lib", "--bins"], workspace, env=env)


def _copy_source(source, output, name, skeleton):
    """Stream payloads; preserve the path types used to validate later links."""
    for member in source:
        source.members.clear()  # Git emits no hard links; bodies are read only once.
        checked = tarfile.data_filter(member, skeleton)
        if checked.name != name and not checked.name.startswith(name + "/"):
            raise tarfile.FilterError(f"Unexpected Git archive path: {checked.name}")
        if checked.isfile():
            # A later link through file/child must still fail as it does on extraction.
            (skeleton / checked.name).touch(exist_ok=False)
        elif checked.isdir() or checked.issym():
            source.extract(member, skeleton, filter="data")
            checked.mode = 0o755 if checked.isdir() else 0o777
        else:
            raise tarfile.FilterError(f"Unexpected Git archive entry: {checked.name}")
        # Regenerate PAX path/link headers under the new prefix. Do not inherit
        # Git's global commit comment, timestamps or extended header overrides.
        checked.pax_headers = {}
        checked.name = f"sources/{checked.name}"
        output.addfile(normalize_member(checked), source.extractfile(member) if checked.isfile() else None)


def _export_source(path, name, revision, output):
    args = ["git", "-c", "tar.umask=0022", "archive", "--format=tar",
            f"--prefix={name}/", revision]
    print("+", " ".join(args), flush=True)
    with subprocess.Popen(args, cwd=path, stdout=subprocess.PIPE) as snapshot:
        read_error = None
        try:
            with (tempfile.TemporaryDirectory(prefix="proteus-release-index-") as directory,
                  tarfile.open(fileobj=snapshot.stdout, mode="r|") as source):
                _copy_source(source, output, name, Path(directory))
        except tarfile.ReadError as error:
            # A failing git process may have emitted an empty or partial tar.
            read_error = error
        # Git may still be writing padding after tarfile sees the end marker.
        while snapshot.stdout.read(64 * 1024):
            pass
        if snapshot.wait():
            raise subprocess.CalledProcessError(snapshot.returncode, args)
        if read_error is not None:
            raise read_error


def component_roots(source):
    """Translate release pin keys once at the boundary to the packager."""
    return {"desktop": ROOT, **{PINNED_COMPONENTS[key]: path for key, path in source.items()}}


def source_archive(roots, destination, records):
    """Stream committed files in stable component order and Git tree order."""
    with staged_file(destination, prefix=".source-archive.") as staged, open_archive(staged) as archive:
        header = tarfile.TarInfo("sources")
        header.type, header.mode = tarfile.DIRTYPE, 0o755
        archive.addfile(header)
        for name, path in sorted((SOURCE_NAMES[component], root) for component, root in roots.items()):
            _export_source(path, name, records[name]["commit"], archive)


def symbol_archive(debug_root, destination, symbols):
    with open_archive(destination) as archive:
        for path in symbols:
            archive.add(path, arcname=path.relative_to(debug_root).as_posix(), filter=normalize_member)


def assets():
    tag = os.environ.get("PROTEUS_RELEASE_TAG")
    checked_heads = {}
    source, _ = check_sources(tag, checked_heads=checked_heads)
    roots = component_roots(source)
    portable = BUILD / "Proteus"
    expected = manifest(roots)
    provenance_bytes = package_record.path(portable).read_bytes()
    embedded = json.loads(provenance_bytes.decode("utf-8"))
    if embedded != expected or any(record["dirty"] for record in embedded["sources"].values()):
        raise SystemExit("Portable provenance does not match the clean pinned release sources")
    # The manifest performs its own status reads. Match them to the heads
    # that passed the entry checks, not merely to the staged JSON bytes.
    for key, head in checked_heads.items():
        name = SOURCE_NAMES[PINNED_COMPONENTS.get(key, key)]
        if embedded["sources"][name]["commit"] != head:
            raise SystemExit(f"Portable provenance changed since release validation: {name}")
    release_version = embedded["version"]
    bundle = linux_archive_stem(portable.name, release_version)
    binary_archive = BUILD / f"{bundle}.tar.gz"
    if not binary_archive.is_file():
        raise SystemExit("Build the release portable with scripts/portable.py --full first")
    smoke = BUILD / package_record.SMOKE_REPORT
    if not smoke.is_file():
        raise SystemExit("Run scripts/smoke_portable.py before packaging release assets")
    smoke_bytes = smoke.read_bytes()
    smoke_record = json.loads(smoke_bytes.decode("utf-8"))
    if smoke_record.get("source_manifest") != embedded or smoke_record.get("status") != "passed":
        raise SystemExit("Portable smoke evidence does not match this release")
    expected_digest = smoke_record.get("archive_sha256")
    summary_digest = smoke_record.get("license_summary_sha256")
    for artifact, digest in (("archive", expected_digest), ("license summary", summary_digest)):
        if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise SystemExit(f"Portable smoke evidence has no valid {artifact} SHA-256; rerun release smoke")
    summary_bytes, actual_digest = package_record.read_license_summary(portable)
    if actual_digest != summary_digest:
        raise SystemExit("License summary differs from the successfully relocated archive")
    debug_root = (BUILD / "debug").resolve()
    symbols = release_symbol_files(smoke_record.get("elf_build_ids"), debug_root)
    distribution = BUILD / "release"
    with update_lock(distribution), tempfile.TemporaryDirectory(dir=BUILD, prefix=".release.") as temporary:
        stage = Path(temporary) / "release"
        stage.mkdir()
        staged_archive = stage / binary_archive.name
        shutil.copy2(binary_archive, staged_archive)
        archive_digest = package_record.file_sha256(staged_archive)
        if expected_digest != archive_digest:
            raise SystemExit("Release archive differs from the successfully relocated archive")
        split_release(staged_archive, stage, release_version, modules_source=roots["modules"])
        shutil.copyfile(Path(__file__).with_name("install.py"), stage / "install.py")
        # Export the committed sources only for a portable that passed smoke.
        source_archive(roots, stage / f"{portable.name}-{release_version}-sources.tar.gz", embedded["sources"])
        symbol_archive(debug_root, stage / f"{bundle}-debug.tar.gz", symbols)
        (stage / "release-sources.json").write_bytes(provenance_bytes)
        (stage / "LICENSES.txt").write_bytes(summary_bytes)
        (stage / "release-smoke.json").write_bytes(smoke_bytes)
        checksums = []
        for path in sorted(stage.iterdir()):
            # The staged binary archive was already checked against smoke.
            digest = archive_digest if path == staged_archive else package_record.file_sha256(path)
            checksums.append(f"{digest}  {path.name}")
        (stage / "SHA256SUMS").write_text("\n".join(checksums) + "\n")
        # Exports and hashing can take time. Do not replace a known good release
        # after a source changed since the verified snapshot.
        check_sources(tag, checked_heads=checked_heads)
        publish(stage, distribution)
    print(f"Release assets: {distribution}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "check", "gates", "smoke", "assets"))
    parser.add_argument("--tag", help="check only: must match the Desktop manifest version exactly")
    parser.add_argument("--section", choices=("all", "core", "modules", "extensions", "desktop"),
                        help="gates only: run the selected section (default: all)")
    args = parser.parse_args()
    if args.tag is not None and args.command != "check":
        parser.error("--tag is only valid with check; gates, smoke and assets read PROTEUS_RELEASE_TAG")
    if args.section is not None and args.command != "gates":
        parser.error("--section is only valid with gates")
    if args.command == "prepare":
        prepare()
    elif args.command == "check":
        check_sources(args.tag)
    elif args.command == "gates":
        gates(args.section or "all")
    elif args.command == "smoke":
        source, release_version = check_sources(os.environ.get("PROTEUS_RELEASE_TAG"))
        archive = BUILD / f"{linux_archive_stem('Proteus', release_version)}.tar.gz"
        run([sys.executable, ROOT / "scripts/smoke_portable.py", archive,
             "--extensions-source", source["extensions"]])
    elif args.command == "assets":
        assets()


if __name__ == "__main__":
    main()

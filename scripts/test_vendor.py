#!/usr/bin/env python3
"""Test excluded vendor crates against their actual sources and local patches.

Examples:
  python3 scripts/test_vendor.py ghostty-vt --full
  python3 scripts/test_vendor.py gpui-base --filter audit
  python3 scripts/test_vendor.py gpui-fast --filter fast::tests::layers_lists
  python3 scripts/test_vendor.py gpui-fast-wgpu --filter translucent_underline

A full run returns the real test status, including known baseline failures;
this runner never converts a failing vendor suite into a successful gate.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parent.parent
FEATURES = {
    "ghostty-vt": [],
    "gpui-base": ["gpui-fast", "test-support"],
    # 1.1's fold-range tests parse SQL and Rust as well as the default JSON.
    "gpui-component": ["gpui-fast", "test-support", "tree-sitter-rust", "tree-sitter-sql"],
    "gpui-fast": ["test-support"],
    "gpui-fast-linux": ["test-support"],
    "gpui-fast-wgpu": ["test-support"],
}


def source_links(source, destination):
    """Keep manifest-relative inputs attached to their original source files.

    Build scripts resolve relative watches against CARGO_MANIFEST_DIR, even
    when their own path is absolute. Stable links keep those watches valid and
    also expose package data such as locales, fixtures and GHOSTTY.lock.
    """
    entries = {entry.name: entry for entry in source.iterdir()
               if entry.name not in {"Cargo.toml", "Cargo.lock", "target", ".git"}}
    for entry in destination.iterdir():
        if entry.name not in entries and entry.is_symlink():
            entry.unlink()
    for name, entry in entries.items():
        link = destination / name
        target = entry.absolute()
        if link.is_symlink():
            if link.readlink() == target:
                continue
            link.unlink()
        elif link.exists():
            raise ValueError(f"Refusing to replace a non-link in vendor projection: {link}")
        link.symlink_to(target, target_is_directory=entry.is_dir())
    return entries.keys()


def development_profiles(original, local_profiles, profiles):
    """Share the host's dev/test settings without importing release overrides."""
    if isinstance(local_profiles, dict) and local_profiles.keys() & {"dev", "test"}:
        # Published manifests with existing overrides use ordinary table headings.
        lines, skip = [], False
        for line in original.splitlines(keepends=True):
            if re.match(r"\s*\[", line):
                skip = bool(re.match(r"\s*\[profile\.(?:dev|test)(?:\.|\])", line))
            if not skip:
                lines.append(line)
    else:
        # No profile section to replace. A heading inside a string is package data.
        lines = [original]

    def table(path, values):
        heading = ".".join(json.dumps(part) for part in path)
        result = [f"\n[{heading}]\n"]
        entries = sorted(values.items())
        for key, value in entries:
            if not isinstance(value, dict):
                result.append(f"{json.dumps(key)} = {json.dumps(value)}\n")
        for key, value in entries:
            if isinstance(value, dict):
                result.extend(table((*path, key), value))
        return result

    for name in ("dev", "test"):
        if name in profiles:
            lines.extend(table(("profile", name), profiles[name]))
    return "".join(lines)


def host_inputs(root):
    """Read the profile/patch policy and the lock seed for these projections."""
    config = tomllib.loads((root / "Cargo.toml").read_text())
    seed = (root / "Cargo.lock").read_bytes()
    return config, seed, hashlib.sha256(seed).digest()


def toml_string(value):
    # TOML accepts Unicode scalars, not JSON's UTF-16 surrogate pairs.
    # DEL is legal in JSON strings but must stay escaped in TOML.
    return json.dumps(os.fspath(value), ensure_ascii=False).replace("\x7f", r"\u007f")


def manifest(package, root=ROOT, *, host=None):
    """Project the manifest and source links; compile the unmodified checkout."""
    source = root / "vendor" / package
    destination = root / "build/verification/vendor" / package
    destination.mkdir(parents=True, exist_ok=True)
    linked = source_links(source, destination)
    original = (source / "Cargo.toml").read_text()
    metadata = tomllib.loads(original)
    # Targets inside a projected source entry already resolve to the original
    # checkout. Leave the TOML alone, including examples mentioning the path.
    build = metadata["package"].get("build")
    for key, value in (("path", metadata.get("lib", {}).get("path")),
                       ("build", build if isinstance(build, str) else None)):
        if value is None:
            continue
        parts = Path(value).parts
        if parts and parts[0] in linked and ".." not in parts:
            continue
        # A target outside those links still needs its original source base.
        original = original.replace(f"{key} = " + json.dumps(value),
                                    f"{key} = " + toml_string(source / value), 1)
    config, seed, digest = host_inputs(root) if host is None else host
    original = development_profiles(original, metadata.get("profile", {}), config.get("profile", {}))
    patches = config["patch"]["crates-io"]
    original += "\n[workspace]\n\n[patch.crates-io]\n"
    own_source = source.resolve()
    for name, value in sorted(patches.items()):
        directory = root / value["path"]
        if directory.resolve() == own_source:
            continue
        # Cargo keys may alias a package (including a second version of this
        # crate). Preserve its identity; only the selected source is omitted.
        identity = "".join(f"{field} = {toml_string(value[field])}, "
                           for field in ("package", "version") if field in value)
        key = name if re.fullmatch(r'[A-Za-z0-9_-]+', name) else toml_string(name)
        original += f'{key} = {{ {identity}path = {toml_string(directory)} }}\n'
    path = destination / "Cargo.toml"
    if not path.exists() or path.read_text() != original:
        path.write_text(original)
    lock = destination / "Cargo.lock"
    # Cargo extends the seed with dev dependencies. Preserve that private graph
    # only while the production lock it was derived from is unchanged.
    stamp = destination.with_name(f".{package}-lock-seed")
    if not lock.exists() or not stamp.exists() or stamp.read_bytes() != digest:
        stamp.unlink(missing_ok=True)
        lock.write_bytes(seed)
        stamp.write_bytes(digest)
    return path


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("packages", nargs="+", choices=FEATURES)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--full", action="store_true", help="run all tests; baseline failures remain failures")
    mode.add_argument("--filter", help="run libtest cases matching this substring")
    parser.add_argument("--no-run", action="store_true", help="compile test targets without executing")
    parser.add_argument("--test-threads", type=int, help="libtest threads (default 1 for GPU, 4 otherwise)")
    parser.add_argument("--prepare-only", action="store_true", help="write manifests without invoking Cargo")
    args = parser.parse_args(argv)
    if args.filter == "":
        parser.error("--filter requires a nonempty substring; use --full to run all tests")
    if args.test_threads is not None and args.test_threads < 1:
        parser.error("--test-threads must be positive")
    status = 0
    packages = dict.fromkeys(args.packages)
    # One snapshot for projection-only batches. Real builds can take time,
    # so keep reading live settings before each subsequent Cargo invocation.
    host = host_inputs(ROOT) if args.prepare_only and len(packages) > 1 else None
    for package in packages:
        path = manifest(package, host=host)
        command = ["cargo", "test", "--manifest-path", str(path),
                   "--target-dir", str(ROOT / "target"), "--lib"]
        if FEATURES[package]:
            command += ["--features", ",".join(FEATURES[package])]
        if args.no_run:
            command.append("--no-run")
        else:
            command += ["--", f"--test-threads={args.test_threads or (1 if package == 'gpui-fast-wgpu' else 4)}"]
            if args.filter is not None:
                # End libtest option parsing too: the filter is a substring.
                command += ["--", args.filter]
        print(json.dumps({"package": package, "manifest": str(path), "command": command}), flush=True)
        if args.prepare_only:
            continue
        env = dict(os.environ)
        env.setdefault("CARGO_BUILD_JOBS", "2")
        if package == "ghostty-vt":
            # This standalone package needs Zig regardless of Desktop's default engine.
            from terminal_toolchain import prepare
            env = prepare(ROOT, env)
        if package == "gpui-base" and args.full:
            print("Base audit baseline had 26 existing shared failures; a full run is not a green release gate.", file=sys.stderr)
        result = subprocess.run(command, cwd=ROOT, env=env)
        if result.returncode:
            status = result.returncode
    return status


if __name__ == "__main__":
    raise SystemExit(main())

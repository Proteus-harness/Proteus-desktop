#!/usr/bin/env python3
"""Checks per-crate licenses, as Zed's script/check-licenses does.

Each crate below the repository root declares `license` in Cargo.toml and keeps
a symlink LICENSE-GPL or LICENSE-APACHE to the root file of the same name. An
Apache-2.0 crate must not carry code adapted from GPL crates of Zed.
Vendored crates with a literal MIT license keep their upstream LICENSE text.
"""
from itertools import chain
import os
import re
import sys
import tomllib
from pathlib import Path

LICENSES = {"GPL-3.0-or-later": "LICENSE-GPL", "Apache-2.0": "LICENSE-APACHE"}
# Retain native globbing for Windows case folding and pre-Path.walk error policy.
_PRUNED_WALK = os.name == "posix" and hasattr(Path, "walk")
# Zed crates published under Apache-2.0 (`license` in their Cargo.toml).
ZED_APACHE = re.compile(r"crates/(gpui\w*|collections|refineable|sum_tree|util|util_macros|scheduler"
                        r"|http_client|path|watch|zlog|ztracing\w*|extension_api)/")
ADAPTED = re.compile(r"Адаптировано из Zed:(.*)")
MIT_CLAUSES = (
    'Permission is hereby granted, free of charge, to any person obtaining a copy '
    'of this software and associated documentation files (the "Software"), to deal '
    'in the Software without restriction, including without limitation the rights '
    'to use, copy, modify, merge, publish, distribute, sublicense, and/or sell '
    'copies of the Software, and to permit persons to whom the Software is '
    'furnished to do so, subject to the following conditions:',
    'The above copyright notice and this permission notice shall be included in all '
    'copies or substantial portions of the Software.',
    'THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR '
    'IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, '
    'FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.',
)


def check_vendor_mit(crate):
    notice = crate / "LICENSE"
    if not notice.is_file() or notice.is_symlink():
        return f"{notice}: vendored MIT crates must keep the upstream license text itself"
    text = notice.read_text()
    normalized = " ".join(text.split()).casefold()
    if (not re.search(r"(?im)^\s*copyright\s+(?:\(c\)\s*)?\S[^\r\n]*", text)
            or not all(clause.casefold() in normalized for clause in MIT_CLAUSES)):
        return f"{notice}: must contain the upstream MIT copyright and license notice"
    return None


def license_of(manifest, package, workspace):
    value = package.get("license")
    if isinstance(value, dict) and value.get("workspace"):
        value = workspace.get("license")
    if "license-file" in package:
        return None, f"{manifest}: use `license`, not `license-file`"
    return value, None


def walk_sources(root, excluded):
    if root.is_dir():
        # Python 3.12's recursive glob uses Path.walk as well. In particular
        # it propagates iteration failures that os.walk can suppress.
        for directory, subdirs, files in root.walk():
            subdirs[:] = [name for name in subdirs if name not in excluded]
            yield directory, subdirs, files


def filtered_glob(root, pattern, excluded):
    return (path for path in root.glob(pattern) if excluded.isdisjoint(path.relative_to(root).parts))


def package_manifests(root):
    # Git administrative data is not part of the source checkout.
    excluded = {"build", "target", ".git"}
    if not _PRUNED_WALK:
        yield from filtered_glob(root, "**/Cargo.toml", excluded)
        return
    for directory, _, _ in walk_sources(root, excluded):
        # Keep native literal matching (including on case-insensitive mounts).
        yield from directory.glob("Cargo.toml")


def apache_sources(crate):
    # An Apache crate still checks source under build, but not under target.
    excluded = {"target", ".git"}
    if not _PRUNED_WALK:
        yield from filtered_glob(crate, "**/*.rs", excluded)
        return
    for directory, subdirs, files in walk_sources(crate, excluded):
        for name in chain(subdirs, files):
            if name.endswith(".rs"):
                yield directory / name


def check(root):
    root = Path(root).resolve()
    errors = []
    root_manifest = root / "Cargo.toml"
    root_cargo = tomllib.loads(root_manifest.read_text())
    workspace = root_cargo.get("workspace", {}).get("package", {})
    for name in LICENSES.values():
        if not (root / name).is_file() or (root / name).is_symlink():
            errors.append(f"{root / name}: the root keeps the license text itself")
    for manifest in sorted(package_manifests(root)):
        crate = manifest.parent
        crate_parts = crate.relative_to(root).parts
        cargo = root_cargo if manifest == root_manifest else tomllib.loads(manifest.read_text())
        package = cargo.get("package")
        if package is None:
            continue
        value, error = license_of(manifest, package, workspace)
        if error:
            errors.append(error)
            continue
        if (value == "MIT" and "vendor" in crate_parts
                and package.get("license") == "MIT"):
            error = check_vendor_mit(crate)
            if error:
                errors.append(error)
            continue
        if not isinstance(value, str) or value not in LICENSES:
            errors.append(f"{manifest}: license must be one of {', '.join(LICENSES)}, not {value!r}")
            continue
        if crate != root:
            link = crate / LICENSES[value]
            expected = Path(*[".."] * len(crate_parts), LICENSES[value])
            if not link.is_symlink() or Path(link.readlink()) != expected:
                errors.append(f"{link}: must be a symlink to {expected}")
            for other in LICENSES.values():
                if other != LICENSES[value] and (crate / other).exists():
                    errors.append(f"{crate / other}: contradicts license {value}")
        if value == "Apache-2.0":
            for source in sorted(apache_sources(crate)):
                for origin in ADAPTED.findall(source.read_text()):
                    sources = [part.strip() for part in origin.split(",")]
                    if not all(ZED_APACHE.match(part) for part in sources):
                        errors.append(f"{source}: GPL code of Zed ({origin.strip()}) in an Apache-2.0 crate")
    return errors


if __name__ == "__main__":
    problems = check(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parents[1])
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        raise SystemExit(1)
    print("licenses ok")

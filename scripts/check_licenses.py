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
    'IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, '
    'DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, '
    'ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER '
    'DEALINGS IN THE SOFTWARE.',
)


def check_vendor_mit(crate):
    notice = crate / "LICENSE"
    if not notice.is_file() or notice.is_symlink():
        return f"{notice}: vendored MIT crates must keep the upstream license text itself"
    text = notice.read_text(encoding="utf-8")
    normalized = " ".join(text.split()).casefold()
    if (not re.search(r"(?im)^\s*copyright\s+(?:\(c\)\s*)?\S[^\r\n]*", text)
            or not all(clause.casefold() in normalized for clause in MIT_CLAUSES)):
        return f"{notice}: must contain the upstream MIT copyright and license notice"
    return None


def walk_source_names(root, excluded):
    # An incomplete checkout must never produce "licenses ok". Both glob
    # and walk's default callback can silently skip unreadable directories.
    def failed(error):
        raise error

    for directory, subdirs, files in os.walk(root, onerror=failed):
        subdirs[:] = [name for name in subdirs if name not in excluded]
        yield Path(directory), chain(subdirs, files)


def package_manifests(root):
    # Git administrative data is not part of the source checkout.
    for directory, names in walk_source_names(root, {"build", "target", ".git"}):
        # walk already saw the names. Only a possible manifest needs pathlib's
        # native literal matching, including on case-insensitive mounts.
        if any(name.casefold() == "cargo.toml" for name in names):
            yield from directory.glob("Cargo.toml")


def apache_sources(crate):
    # An Apache crate still checks source under build, but not under target.
    for directory, names in walk_source_names(crate, {"target", ".git"}):
        yield from (directory / name for name in names if os.path.normcase(name).endswith(".rs"))


def check(root):
    root = Path(root).resolve()
    errors = []
    root_manifest = root / "Cargo.toml"
    root_cargo = tomllib.loads(root_manifest.read_text(encoding="utf-8"))
    workspace = root_cargo.get("workspace", {}).get("package", {})
    for name in LICENSES.values():
        if not (root / name).is_file() or (root / name).is_symlink():
            errors.append(f"{root / name}: the root keeps the license text itself")
    for manifest in sorted(package_manifests(root)):
        crate = manifest.parent
        crate_parts = crate.relative_to(root).parts
        cargo = root_cargo if manifest == root_manifest else tomllib.loads(manifest.read_text(encoding="utf-8"))
        package = cargo.get("package")
        if package is None:
            continue
        declared = package.get("license")
        inherited = isinstance(declared, dict) and declared.get("workspace") is True
        value = workspace.get("license") if inherited else declared
        if "license-file" in package:
            errors.append(f"{manifest}: use `license`, not `license-file`")
            continue
        # The vendor exception requires literal MIT, never an inherited value.
        if declared == "MIT" and "vendor" in crate_parts:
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
                if other == LICENSES[value]:
                    continue
                notice = crate / other
                try:
                    notice.lstat()  # The name itself conflicts, even if its target is absent.
                except FileNotFoundError:
                    continue
                errors.append(f"{notice}: contradicts license {value}")
        if value == "Apache-2.0":
            for source in sorted(apache_sources(crate)):
                # Adaptation markers are line-local. Don't retain the whole
                # source file and a separate list of its matches.
                with source.open(encoding="utf-8") as lines:
                    for line in lines:
                        for match in ADAPTED.finditer(line):
                            origin = match[1]
                            sources = [part.strip() for part in origin.split(",")]
                            if not all(ZED_APACHE.match(part) for part in sources):
                                errors.append(f"{source}: GPL code of Zed ({origin.strip()}) in an Apache-2.0 crate")
    return errors


if __name__ == "__main__":
    try:
        problems = check(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parents[1])
    except OSError as error:
        raise SystemExit(f"Cannot check licenses: {error}") from error
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        raise SystemExit(1)
    print("licenses ok")

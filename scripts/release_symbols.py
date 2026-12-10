"""Split Linux ELF symbols from staged portable executables."""

import filecmp
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile


def binary_paths(stage, *, include_bin=True):
    """Find the shipped binaries without traversing linked directories."""
    stage = stage.resolve()
    for directory in (stage / "bin", stage / "share/extensions"):
        if directory.resolve() != directory:
            raise SystemExit(f"Unexpected linked binary directory: {directory}")
    if include_bin:
        yield from (path for path in sorted((stage / "bin").glob("*")) if path.is_file())
    for manifest in sorted((stage / "share/extensions").glob("*/extension.json")):
        if manifest.resolve() != manifest:
            raise SystemExit(f"Unexpected linked extension manifest: {manifest}")
        try:
            command = json.loads(manifest.read_text())["command"]
            if not isinstance(command, list) or not command:
                raise ValueError("missing executable")
            relative = Path(command[0])
            if not relative.parts or relative.is_absolute() or ".." in relative.parts:
                raise ValueError(f"invalid executable path: {relative}")
            program = manifest.parent / relative
            if program.parent.resolve() != program.parent:
                raise ValueError(f"linked executable directory: {program.parent}")
        except (OSError, TypeError, KeyError, ValueError) as error:
            raise SystemExit(f"Cannot locate extension executable in {manifest}: {error}") from error
        yield program


def is_elf(path):
    if path.is_symlink() or not path.is_file():
        return False
    with path.open("rb") as stream:
        return stream.read(4) == b"\x7fELF"


def _binutils(*args):
    try:
        return subprocess.check_output(
            args, text=True, stderr=subprocess.PIPE, env={**os.environ, "LC_ALL": "C"},
        )
    except FileNotFoundError as error:
        raise SystemExit(f"Install GNU binutils for Linux release packaging: missing {args[0]}") from error
    except subprocess.CalledProcessError as error:
        raise SystemExit(f"{error}: {error.stderr.strip()}") from error


def _reported_build_id(output, path):
    matches = re.findall(r"\bBuild ID: ([a-fA-F0-9]+)[ \t]*$", output, re.M)
    if len(matches) != 1 or len(matches[0]) < 4 or len(matches[0]) % 2:
        raise SystemExit(f"No unique GNU build ID in {path}; rebuild with a linker build ID")
    return matches[0].lower()


_SYMBOL_SECTIONS = frozenset((".symtab", ".debug_info", ".zdebug_info"))


def _elf_metadata(path):
    # GNU readelf -W puts each numbered section header on one line.
    # A section name starts after the index, not anywhere in a note.
    output = _binutils("readelf", "-nSW", path)
    headers, _, notes = output.partition("\nDisplaying notes found ")
    identifier = _reported_build_id(notes, path)
    sections = set(re.findall(r"^[ \t]*\[[ \t]*[0-9]+\][ \t]+(\.\S+)[ \t]", headers, re.M))
    return identifier, sections


def build_id(path, *, require_symbols=False):
    if not require_symbols:
        return _reported_build_id(_binutils("readelf", "-nW", path), path)
    identifier, sections = _elf_metadata(path)
    if sections.isdisjoint(_SYMBOL_SECTIONS):
        raise SystemExit(f"Separate debug file has no symbols: {path}; regenerate it from the unstripped binary")
    return identifier


def debug_file(debug_root, identifier):
    return debug_root / ".build-id" / identifier[:2] / f"{identifier[2:]}.debug"


def split_symbols(programs, debug_root):
    """Save each ELF's symbols before replacing the staged executable."""
    replaced = set()
    for program in programs:
        if not is_elf(program):
            continue
        identifier, sections = _elf_metadata(program)
        debug = debug_file(debug_root, identifier)
        if ".gnu_debuglink" in sections:
            if not is_elf(debug) or build_id(debug, require_symbols=True) != identifier:
                raise SystemExit(f"Missing or mismatched separate symbols for {program}: {debug}")
            continue
        if sections.isdisjoint(_SYMBOL_SECTIONS):
            raise SystemExit(f"{program} has no symbols to extract; rebuild with Cargo strip = \"none\"")

        mode = stat.S_IMODE(program.stat().st_mode)
        debug.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=debug.parent) as debug_work, \
             tempfile.TemporaryDirectory(dir=program.parent) as binary_work:
            companion = Path(debug_work) / debug.name
            stripped = Path(binary_work) / program.name
            _binutils("objcopy", "--only-keep-debug", program, companion)
            _binutils("objcopy", "--strip-all", f"--add-gnu-debuglink={companion}", program, stripped)
            if build_id(companion, require_symbols=True) != identifier or build_id(stripped) != identifier:
                raise SystemExit(f"GNU build ID changed while separating symbols for {program}")
            companion.chmod(mode & 0o666)
            stripped.chmod(mode)
            try:
                os.link(companion, debug)
            except FileExistsError:
                if debug.is_symlink() or not filecmp.cmp(companion, debug, shallow=False):
                    raise SystemExit(f"Conflicting symbols for GNU build ID {identifier}: {debug}")
            os.replace(stripped, program)
        replaced.add(program)
    return replaced

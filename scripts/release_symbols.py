"""Split Linux ELF symbols from staged portable executables."""

import filecmp
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile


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


# Only two section properties can change a packaging decision. Unknown section
# names are not metadata we need to copy out of readelf's output.
_SECTION_FACT = re.compile(
    r"^[ \t]*\[[ \t]*[0-9]+\][ \t]+(?:(?P<symbols>\.symtab|\.z?debug_info)|(?P<debuglink>\.gnu_debuglink))[ \t]",
    re.M,
)


def _elf_metadata(path):
    # GNU readelf -W puts each numbered section header on one line.
    # A section name starts after the index, not anywhere in a note.
    output = _binutils("readelf", "-nSW", path)
    headers, _, notes = output.partition("\nDisplaying notes found ")
    identifier = _reported_build_id(notes, path)
    return identifier, {match.lastgroup for match in _SECTION_FACT.finditer(headers)}


def build_id(path, *, require_symbols=False):
    if not require_symbols:
        return _reported_build_id(_binutils("readelf", "-nW", path), path)
    identifier, facts = _elf_metadata(path)
    if "symbols" not in facts:
        raise SystemExit(f"Separate debug file has no symbols: {path}; regenerate it from the unstripped binary")
    return identifier


def debug_file(debug_root, identifier):
    return debug_root / ".build-id" / identifier[:2] / f"{identifier[2:]}.debug"


def _matches_symbols(path, identifier):
    return is_elf(path) and build_id(path, require_symbols=True) == identifier


def release_symbol_files(inventory, debug_root):
    if not isinstance(inventory, dict) or not inventory or any(
        not isinstance(identifier, str) or not re.fullmatch(r"(?:[0-9a-f]{2}){2,}", identifier)
        for identifier in inventory.values()
    ):
        raise SystemExit("Portable smoke evidence has no valid ELF build IDs; rerun release smoke")
    files = []
    for identifier in sorted(set(inventory.values())):
        path = debug_file(debug_root, identifier)
        if path.resolve() != path or not _matches_symbols(path, identifier):
            raise SystemExit(f"Missing or mismatched symbols for ELF build ID {identifier}: {path}")
        files.append(path)
    return files


def split_symbols(programs, debug_root):
    """Save each ELF's symbols before replacing the staged executable."""
    replaced = set()
    for program in programs:
        if not is_elf(program):
            continue
        identifier, facts = _elf_metadata(program)
        debug = debug_file(debug_root, identifier)
        if "debuglink" in facts:
            if not _matches_symbols(debug, identifier):
                raise SystemExit(f"Missing or mismatched separate symbols for {program}: {debug}")
            continue
        if "symbols" not in facts:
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

"""Check split symbols against real Linux executables."""

import json
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import release_symbols

from runtime_paths import binary_paths
from release_symbols import build_id, debug_file, split_symbols


class ELFMetadataTests(unittest.TestCase):
    def test_note_and_section_rows_have_independent_shapes(self):
        original = Path("fixture-elf")
        output = (
            "Section Headers:\n"
            "  [ 1] .debug_info.dwo PROGBITS more columns\n"
            "  [12] .zdebug_info PROGBITS more columns\n"
            "Other header data Build ID: c3d4\n"
            "Displaying notes found in: .note.gnu.build-id\n"
            "  Owner                 Data size Description\n"
            "  GNU                   0x00000014 NT_GNU_BUILD_ID (unique build ID bitstring)\t"
            "    Build ID: A1B2\n"
            "  [13] .gnu_debuglink not a section\n"
        )
        with patch.object(release_symbols, "_binutils", return_value=output) as readelf:
            self.assertEqual(release_symbols._elf_metadata(original),
                             ("a1b2", {"symbols"}))
            readelf.assert_called_once_with("readelf", "-nSW", original)

    def test_only_exact_numbered_sections_decide_packaging(self):
        notes = "\nDisplaying notes found in: .note.gnu.build-id\n    Build ID: A1B2\n"
        for name, expected in (
            (".symtab", {"symbols"}), (".debug_info", {"symbols"}), (".zdebug_info", {"symbols"}),
            (".gnu_debuglink", {"debuglink"}), (".debug_info.dwo", set()), (".dynsym", set()),
            (".gnu_debuglink.save", set()), (".symtab_shndx", set()), (".zdebug_info.old", set()),
        ):
            with self.subTest(section=name):
                output = f"  [13] {name} PROGBITS more columns\n" + notes
                with patch.object(release_symbols, "_binutils", return_value=output):
                    self.assertEqual(release_symbols._elf_metadata(Path("fixture")), ("a1b2", expected))

    def test_combined_output_still_rejects_missing_or_ambiguous_id(self):
        for identifiers in ("", "  Build ID: abcde\n", "  Build ID: a1b2\n  Build ID: c3d4\n"):
            with self.subTest(identifiers=identifiers):
                output = ("  [ 3] .symtab SYMTAB more columns\n"
                          "Displaying notes found in: .note.gnu.build-id\n" + identifiers)
                with patch.object(release_symbols, "_binutils", return_value=output):
                    with self.assertRaisesRegex(SystemExit, "No unique GNU build ID"):
                        release_symbols._elf_metadata(Path("fixture-elf"))


@unittest.skipUnless(
    all(shutil.which(tool) for tool in ("cc", "nm", "objcopy", "readelf")),
    "requires a C compiler and GNU binutils",
)
class ReleaseSymbolsTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="proteus symbols ")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.portable = self.root / "Proteus"
        (self.portable / "bin").mkdir(parents=True)
        self.debug_root = self.root / "symbols"
        self.source = self.root / "fixture.c"
        self.source.write_text(
            "static int internal_function(void) { return 17; }\n"
            "int main(void) { return internal_function() - 17; }\n"
        )

    def compile(self, path, identifier="sha1"):
        subprocess.run(
            ["cc", "-g", f"-Wl,--build-id={identifier}", self.source, "-o", path],
            check=True, capture_output=True,
        )

    def test_separate_symbols_resolve_functions_and_keep_the_executable(self):
        original = self.root / "original"
        self.compile(original)
        original_bytes = original.read_bytes()
        executable = self.portable / "bin/proteus"
        shutil.copy2(original, executable)
        executable.chmod(0o750)
        extension_dir = self.portable / "share/extensions/test-extension"
        extension = extension_dir / "bin/actual-name"
        extension.parent.mkdir(parents=True)
        shutil.copy2(original, extension)
        (extension_dir / "extension.json").write_text(json.dumps({"command": ["bin/actual-name", "--flag"]}))
        shell = self.portable / "bin/shell"
        shell.write_text("#!/bin/sh\nexit 0\n")
        symlink = self.portable / "bin/symlink"
        symlink.symlink_to(original)

        self.assertEqual(
            split_symbols(binary_paths(self.portable), self.debug_root),
            {executable, extension},
        )
        identifier = build_id(original)
        symbols = debug_file(self.debug_root, identifier)
        self.assertEqual(build_id(executable), identifier)
        self.assertEqual(build_id(symbols), identifier)
        self.assertLess(executable.stat().st_size, original.stat().st_size)
        self.assertEqual(stat.S_IMODE(executable.stat().st_mode), 0o750)
        subprocess.run([executable], check=True)
        subprocess.run([extension], check=True)
        self.assertIn(
            b"internal_function", subprocess.check_output(["nm", symbols], stderr=subprocess.DEVNULL),
        )
        self.assertNotIn(
            b"internal_function", subprocess.check_output(["nm", executable], stderr=subprocess.DEVNULL),
        )
        self.assertIn(
            symbols.name.encode(), subprocess.check_output(["readelf", "-p", ".gnu_debuglink", executable]),
        )
        self.assertEqual(original.read_bytes(), original_bytes)
        self.assertEqual(shell.read_text(), "#!/bin/sh\nexit 0\n")
        self.assertTrue(symlink.is_symlink())
        original_symbols = symbols.read_bytes()
        original_stripped = executable.read_bytes()
        self.assertEqual(split_symbols(binary_paths(self.portable), self.debug_root), set())
        self.assertEqual(symbols.read_bytes(), original_symbols)
        self.assertEqual(executable.read_bytes(), original_stripped)
        subprocess.run(["objcopy", "--strip-all", symbols], check=True, capture_output=True)
        self.assertEqual(build_id(symbols), identifier)
        empty_symbols = symbols.read_bytes()
        with self.assertRaisesRegex(SystemExit, "Separate debug file has no symbols"):
            split_symbols([executable], self.debug_root)
        self.assertEqual(symbols.read_bytes(), empty_symbols)
        self.assertEqual(executable.read_bytes(), original_stripped)
        symbols.unlink()
        with self.assertRaisesRegex(SystemExit, "Missing or mismatched separate symbols"):
            split_symbols([executable], self.debug_root)
        self.assertEqual(executable.read_bytes(), original_stripped)

    def test_missing_build_id_leaves_the_executable_untouched(self):
        executable = self.portable / "bin/proteus"
        self.compile(executable, identifier="none")
        original = executable.read_bytes()
        with self.assertRaisesRegex(SystemExit, "No unique GNU build ID"):
            split_symbols([executable], self.debug_root)
        self.assertEqual(executable.read_bytes(), original)
        self.assertFalse(self.debug_root.exists())

    def test_already_stripped_without_companion_requests_a_rebuild(self):
        executable = self.portable / "bin/proteus"
        self.compile(executable)
        subprocess.run(["objcopy", "--strip-all", executable], check=True)
        original = executable.read_bytes()
        with self.assertRaisesRegex(SystemExit, "has no symbols to extract"):
            split_symbols([executable], self.debug_root)
        self.assertEqual(executable.read_bytes(), original)
        self.assertFalse(self.debug_root.exists())

    def test_conflicting_symbols_leave_the_executable_and_companion_untouched(self):
        executable = self.portable / "bin/proteus"
        self.compile(executable)
        original = executable.read_bytes()
        companion = debug_file(self.debug_root, build_id(executable))
        companion.parent.mkdir(parents=True)
        companion.write_bytes(b"existing")
        with self.assertRaisesRegex(SystemExit, "Conflicting symbols"):
            split_symbols([executable], self.debug_root)
        self.assertEqual(executable.read_bytes(), original)
        self.assertEqual(companion.read_bytes(), b"existing")

    def test_extension_executable_cannot_escape_its_package(self):
        extension_dir = self.portable / "share/extensions/test-extension"
        extension_dir.mkdir(parents=True)
        manifest = extension_dir / "extension.json"
        for path in ("/tmp/external", "../other/bin/other"):
            with self.subTest(path=path):
                manifest.write_text(json.dumps({"command": [path]}))
                with self.assertRaisesRegex(SystemExit, "invalid executable path"):
                    list(binary_paths(self.portable))
        path = extension_dir / "external"
        path.symlink_to(self.root)
        manifest.write_text(json.dumps({"command": ["external/other"]}))
        with self.assertRaisesRegex(SystemExit, "linked executable directory"):
            list(binary_paths(self.portable))


if __name__ == "__main__":
    unittest.main()

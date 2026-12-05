"""Check split symbols against real Linux executables."""

import json
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import unittest

from release_symbols import binary_paths, build_id, debug_file, split_symbols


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

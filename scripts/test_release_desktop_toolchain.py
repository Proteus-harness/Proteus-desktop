"""Feature selection and environment plumbing without downloads or Cargo."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

import cargo_binary
import desktop_toolchain
import portable


class DesktopToolchainTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="desktop toolchain ")))
        (self.root / "Cargo.toml").write_text('''
[package]
name = "proteus-native"
[features]
default = ["terminal"]
terminal = ["ghostty-vt"]
ghostty-vt = ["proteus-terminal/ghostty-vt"]
other = []
''')

    def test_effective_features_follow_defaults_aliases_and_cargo_boundary(self):
        for flags in ([], ["--features", "other"], ["--all-features"],
                      ["--no-default-features", "--all-features"],
                      ["--no-default-features", "--features=ghostty-vt"],
                      ["--no-default-features", "--features", "other,terminal"],
                      ["--no-default-features", "-Fghostty-vt"],
                      ["--no-default-features", "-F=ghostty-vt"],
                      ["--no-default-features", "-F=proteus-native/ghostty-vt,other"],
                      ["--no-default-features", "-F", "proteus-native/ghostty-vt"],
                      ["--no-default-features", "--features", "proteus-terminal/ghostty-vt"],
                      ["--", "--no-default-features"]):
            with self.subTest(flags=flags):
                self.assertTrue(desktop_toolchain.needs_ghostty(self.root, flags))
        for flags in (["--no-default-features"],
                      ["--no-default-features", "--features=other"],
                      ["--no-default-features", "-F=other"],
                      ["--no-default-features", "-F==ghostty-vt"],
                      ["--no-default-features", "--", "-F=ghostty-vt"],
                      ["--no-default-features", "--", "--features=ghostty-vt"]):
            with self.subTest(flags=flags):
                self.assertFalse(desktop_toolchain.needs_ghostty(self.root, flags))

    def test_clustered_feature_switches_match_cargo_without_consuming_foreign_values(self):
        for flags in (["-vvFghostty-vt"], ["-qF=ghostty-vt"], ["-rF", "terminal"],
                      ["-vF", "proteus-native/ghostty-vt"], ["-qFother,terminal"]):
            with self.subTest(flags=flags):
                self.assertTrue(desktop_toolchain.needs_ghostty(self.root, ["--no-default-features", *flags]))
        for flags in (["-qFother"], ["-pFoo"], ["-vpFghostty-vt"],
                      ["-vvF=", "terminal"], ["--features=", "terminal"], ["--", "-rFghostty-vt"]):
            with self.subTest(flags=flags):
                self.assertFalse(desktop_toolchain.needs_ghostty(self.root, ["--no-default-features", *flags]))

    def test_no_feature_roots_never_reads_manifest_for_toolchain_selection(self):
        for flags in (
            ["--no-default-features"], ["--no-default-features", "-vvF"],
            ["--no-default-features", "--features"],
            ["--release", "--no-default-features", "--", "--all-features", "-Fghostty-vt"],
        ):
            with self.subTest(flags=flags), patch.object(
                    Path, "read_text", side_effect=AssertionError("unexpected Cargo.toml read")):
                self.assertFalse(desktop_toolchain.needs_ghostty(self.root, flags))

    def test_disabled_engine_never_prepares_or_changes_supplied_environment(self):
        original = {"ZIG": "/custom/zig", "CARGO_TARGET_DIR": "/cache with spaces"}
        with patch("terminal_toolchain.prepare") as prepare:
            result = desktop_toolchain.prepare_desktop(self.root, ["--no-default-features"], original)
        prepare.assert_not_called()
        self.assertEqual(result, original)
        self.assertIsNot(result, original)

    def test_enabled_engine_preserves_custom_zig_and_inherited_build_configuration(self):
        original = {"ZIG": "/custom/zig", "CARGO_TARGET_DIR": "/cache with spaces"}
        with patch("terminal_toolchain.prepare", side_effect=lambda root, env: dict(env)) as prepare:
            result = desktop_toolchain.prepare_desktop(self.root, environ=original)
        prepare.assert_called_once_with(self.root, original)
        self.assertEqual(result, original)
        self.assertIsNot(prepare.call_args.args[1], original)

    def test_manifest_without_ghostty_default_never_downloads_for_default_build(self):
        (self.root / "Cargo.toml").write_text('[features]\nghostty-vt = []\n')
        with patch("terminal_toolchain.prepare") as prepare:
            desktop_toolchain.prepare_desktop(self.root)
        prepare.assert_not_called()

    def test_core_install_does_not_prepare_desktop_toolchain(self):
        output = self.root / "proteus"
        with patch.object(portable, "build_binary", return_value=output) as build, \
             patch.object(portable, "prepare_desktop") as prepare, \
             patch.object(portable, "install_file"), \
             patch.object(portable.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, b"")):
            portable.install_core(self.root / "stage", self.root / "core", ["--release"],
                                  {"CARGO_PROFILE_RELEASE_STRIP": "none"})
        prepare.assert_not_called()
        self.assertEqual(build.call_args.kwargs["environ"]["CARGO_PROFILE_RELEASE_STRIP"], "none")

    def test_cargo_receives_prepared_environment_without_mutating_parent(self):
        output = self.root / "native"
        output.write_bytes(b"synthetic binary")
        stdout = "\n".join(map(json.dumps, [
            {"reason": "compiler-artifact", "manifest_path": str(self.root / "Cargo.toml"),
             "target": {"name": "proteus-native", "kind": ["bin"]}, "profile": {"test": False},
             "executable": str(output)},
            {"reason": "build-finished", "success": True},
        ]))
        environment = {"ZIG": "/custom/zig", "CARGO_TARGET_DIR": "/cache with spaces"}
        previous = dict(os.environ)
        child = MagicMock()
        child.__enter__.return_value = child
        child.stdout = io.StringIO(stdout)
        child.wait.return_value = 0
        with patch.object(cargo_binary.subprocess, "Popen", return_value=child) as run, \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(cargo_binary.build_binary(self.root, "proteus-native", "proteus-native",
                             [], self.root / "Cargo.toml", environ=environment), output)
        self.assertEqual(run.call_args.kwargs["env"], environment)
        self.assertEqual(dict(os.environ), previous)


if __name__ == "__main__":
    unittest.main()

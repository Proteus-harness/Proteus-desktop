"""Проверки лицензий на локальных синтетических крейтах, без Cargo."""
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "check_licenses", Path(__file__).with_name("check_licenses.py"),
)
check_licenses = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_licenses)


MIT_LICENSE = '''MIT License

Copyright (c) 2026 Example contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
'''


class CheckLicensesTests(unittest.TestCase):
    def setUp(self):
        fixtures = Path(__file__).resolve().parents[1] / "build"
        fixtures.mkdir(exist_ok=True)
        temporary = tempfile.TemporaryDirectory(
            prefix="license-tests-", dir=fixtures,
        )
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        (self.root / "Cargo.toml").write_text("[workspace]\n")
        for name in check_licenses.LICENSES.values():
            (self.root / name).write_text("Synthetic root license\n")

    def crate(self, path, license="MIT"):
        crate = self.root / path
        crate.mkdir(parents=True)
        (crate / "Cargo.toml").write_text(
            f'[package]\nname = "fixture"\nversion = "0.1.0"\nlicense = "{license}"\n',
        )
        return crate

    def link_license(self, crate, license):
        name = check_licenses.LICENSES[license]
        (crate / name).symlink_to(
            Path(*[".."] * len(crate.relative_to(self.root).parts), name),
        )

    def test_mit_vendor_with_upstream_notice(self):
        crate = self.crate("experiments/example/vendor/third-party")
        (crate / "LICENSE").write_text(MIT_LICENSE)
        self.assertEqual(check_licenses.check(self.root), [])

    def test_mit_vendor_requires_complete_notice(self):
        crate = self.crate("vendor/third-party")
        invalid_notices = (
            None, "", "MIT License\nCopyright (c) 2026 Example\n",
            MIT_LICENSE.split(" IN NO EVENT SHALL", 1)[0],
            MIT_LICENSE.replace("ACTION OF CONTRACT, TORT OR OTHERWISE", "ACTION"),
            MIT_LICENSE.replace("Copyright (c) 2026 Example contributors", ""),
            MIT_LICENSE.replace(
                "to use, copy, modify, merge, publish, distribute, sublicense, and/or sell", "",
            ),
        )
        for text in invalid_notices:
            with self.subTest(text=text):
                if text is not None:
                    (crate / "LICENSE").write_text(text)
                errors = check_licenses.check(self.root)
                self.assertEqual(len(errors), 1, errors)
                self.assertIn(str(crate / "LICENSE"), errors[0])

    def test_mit_vendor_rejects_symlink_notice(self):
        crate = self.crate("vendor/third-party")
        (self.root / "upstream-license").write_text(MIT_LICENSE)
        (crate / "LICENSE").symlink_to(self.root / "upstream-license")
        self.assertIn("text itself", check_licenses.check(self.root)[0])

    def test_mit_app_crate_is_rejected(self):
        crate = self.crate("crates/vendor-adapter")
        (crate / "LICENSE").write_text(MIT_LICENSE)
        self.assertIn("license must be one of", check_licenses.check(self.root)[0])

    def test_vendor_is_not_skipped_and_requires_literal_mit(self):
        crate = self.crate("vendor/third-party", "MIT OR Apache-2.0")
        (crate / "LICENSE").write_text(MIT_LICENSE)
        self.assertIn("license must be one of", check_licenses.check(self.root)[0])
        (self.root / "Cargo.toml").write_text('[workspace.package]\nlicense = "MIT"\n')
        (crate / "Cargo.toml").write_text(
            '[package]\nname = "fixture"\nversion = "0.1.0"\nlicense.workspace = true\n',
        )
        self.assertIn("license must be one of", check_licenses.check(self.root)[0])

    def test_non_string_license_keeps_reporting_later_manifests(self):
        first = self.crate("crates/a-first") / "Cargo.toml"
        later = self.crate("crates/z-later", "unknown") / "Cargo.toml"
        template = first.read_text()
        for value in ('["Apache-2.0"]', '{ workspace = false }'):
            with self.subTest(value=value):
                first.write_text(template.replace('license = "MIT"', f'license = {value}'))
                errors = check_licenses.check(self.root)
                self.assertEqual([error.split(": license must be one of", 1)[0] for error in errors],
                                 [str(first), str(later)])

    def test_license_inheritance_requires_literal_true(self):
        workspace_license = "Apache-2.0"
        (self.root / "Cargo.toml").write_text(f'[workspace.package]\nlicense = "{workspace_license}"\n')
        crate = self.crate("crates/fixture")
        self.link_license(crate, workspace_license)
        manifest = crate / "Cargo.toml"
        template = manifest.read_text()
        for flag in ('true', '"true"', '1', '["yes"]', 'false'):
            with self.subTest(flag=flag):
                manifest.write_text(template.replace('license = "MIT"', f'license.workspace = {flag}'))
                errors = check_licenses.check(self.root)
                if flag == 'true':
                    self.assertEqual(errors, [])
                else:
                    self.assertEqual(len(errors), 1, errors)
                    self.assertIn(f"{manifest}: license must be one of", errors[0])

    def test_conflicting_license_name_does_not_depend_on_its_link_target(self):
        crate = self.crate("crates/fixture", "Apache-2.0")
        self.link_license(crate, "Apache-2.0")
        other = crate / "LICENSE-GPL"
        other.symlink_to("missing")
        self.assertEqual(check_licenses.check(self.root), [f"{other}: contradicts license Apache-2.0"])

    def test_gpl_and_apache_links_still_required_including_vendor(self):
        for path, license in (("crates/app", "GPL-3.0-or-later"),
                              ("vendor/apache-library", "Apache-2.0")):
            crate = self.crate(path, license)
            name = check_licenses.LICENSES[license]
            self.link_license(crate, license)
            self.assertEqual(check_licenses.check(self.root), [])
            (crate / name).unlink()
            (crate / name).write_text("Copied license, not a symlink\n")
            self.assertIn("must be a symlink", check_licenses.check(self.root)[0])
            (crate / name).unlink()
            self.link_license(crate, license)

    def test_apache_crate_rejects_gpl_zed_source(self):
        crate = self.crate("vendor/apache-library", "Apache-2.0")
        self.link_license(crate, "Apache-2.0")
        source = crate / "lib.rs"
        source.write_text("// Адаптировано из Zed: crates/gpui/src/lib.rs\n")
        self.assertEqual(check_licenses.check(self.root), [])
        source.write_text("// Адаптировано из Zed: crates/editor/src/lib.rs\n")
        self.assertIn("GPL code of Zed", check_licenses.check(self.root)[0])

    def test_generated_tree_exclusions_keep_source_scope_and_path_order(self):
        crate = self.crate("crates/library", "Apache-2.0")
        self.link_license(crate, "Apache-2.0")
        gpl_source = "// Адаптировано из Zed: crates/editor/src/lib.rs\n"
        for name in ("build", "target", ".hidden"):
            folder = crate / name
            folder.mkdir()
            (folder / "lib.rs").write_text(gpl_source)
        # These manifests must stay excluded independently of the source walk.
        for folder in (crate / "build", crate / "target"):
            (folder / "Cargo.toml").write_text("not TOML")
        (crate / "linked-target").symlink_to(crate / "target", target_is_directory=True)
        (crate / "alias.rs").symlink_to(crate / "build/lib.rs")

        expected = [crate / name for name in (".hidden/lib.rs", "alias.rs", "build/lib.rs")]
        errors = check_licenses.check(self.root)
        self.assertEqual([error.split(": GPL", 1)[0] for error in errors], list(map(str, expected)))

    def test_git_admin_paths_are_not_license_sources(self):
        crate = self.crate("crates/library", "Apache-2.0")
        self.link_license(crate, "Apache-2.0")
        gpl = "// Адаптировано из Zed: crates/editor/src/lib.rs\n"
        for directory in (self.root / ".git/hooks", crate / ".git/hooks"):
            directory.mkdir(parents=True)
            (directory / "Cargo.toml").write_text("not TOML")
            (directory / "generated.rs").write_text(gpl)
        dot_source = crate / ".git-not-metadata"
        dot_source.mkdir()
        (dot_source / "source.rs").write_text(gpl)
        alias = crate / "aliased.rs"
        # A file in the source tree is still checked through an individual
        # symlink, even though the scanner does not walk through .git itself.
        alias.symlink_to(".git/hooks/generated.rs")
        actual_package = self.crate(".hidden/untracked-package", "unknown") / "Cargo.toml"

        errors = check_licenses.check(self.root)
        self.assertEqual(len(errors), 3, errors)
        self.assertIn(f"{actual_package}: license must be one of", errors[0])
        self.assertIn(f"{dot_source / 'source.rs'}: GPL", errors[1])
        self.assertIn(f"{alias}: GPL", errors[2])

    @unittest.skipUnless(os.name == "posix", "fixture uses POSIX directory modes")
    def test_cli_refuses_incomplete_scan_but_ignores_excluded_build_artifacts(self):
        crate = self.crate("crates/lib", "Apache-2.0")
        self.link_license(crate, "Apache-2.0")
        # A package under build is excluded, but Rust sources under an
        # Apache crate's build directory are within the separate source scan.
        ignored = self.root / "target"
        unreadable = self.root / "more-crates"
        apache_build = crate / "build"
        for directory in (ignored, unreadable, apache_build):
            directory.mkdir()

        def run():
            return subprocess.run([sys.executable, check_licenses.__file__, self.root],
                                  text=True, capture_output=True, timeout=10)

        for directory in (ignored, unreadable, apache_build):
            directory.chmod(0)
            try:
                if os.access(directory, os.R_OK):
                    self.skipTest("test user can read mode-000 directories")
                result = run()
                if directory == ignored:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), "licenses ok")
                else:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(str(directory), result.stderr)
                    self.assertNotIn("licenses ok", result.stdout)
            finally:
                directory.chmod(0o700)

    def test_scanner_does_not_open_git_admin_directories(self):
        for index in range(256):
            (self.root / f".git/objects/{index:02x}").mkdir(parents=True)
        scanned = []
        scandir = os.scandir

        def observe(path):
            if ".git" in Path(path).relative_to(self.root).parts:
                scanned.append(path)
            return scandir(path)

        with patch.object(os, "scandir", observe):
            self.assertEqual(check_licenses.check(self.root), [])
        self.assertEqual(scanned, [])

    def test_manifest_lookup_reuses_walk_for_directories_without_candidates(self):
        empty = self.root / "only-sources/deep"
        empty.mkdir(parents=True)
        (empty / "lib.rs").touch()
        alias = self.root / "variant"
        alias.mkdir()
        (alias / "cargo.TOML").write_text("[workspace]\n")
        linked = self.root / "linked"
        linked.mkdir()
        (linked / "Cargo.toml").symlink_to(self.root / "Cargo.toml")
        expected = sorted(path for directory in (self.root, alias, linked)
                          for path in directory.glob("Cargo.toml"))
        literal = Path.glob
        looked_up = []
        def observe(directory, pattern):
            looked_up.append(directory)
            return literal(directory, pattern)
        with patch.object(Path, "glob", observe):
            self.assertEqual(sorted(check_licenses.package_manifests(self.root)), expected)
        self.assertCountEqual(looked_up, (self.root, alias, linked))

    def test_workspace_root_manifest_is_read_once(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text(
            '[workspace.package]\nlicense = "Apache-2.0"\n'
            '[package]\nname = "fixture"\nversion = "0.1.0"\nlicense.workspace = true\n'
        )
        read = Path.read_text
        calls = []

        def read_text(path, *args, **kwargs):
            if path == manifest:
                calls.append(path)
            return read(path, *args, **kwargs)

        with patch.object(Path, "read_text", read_text):
            self.assertEqual(check_licenses.check(self.root), [])
        self.assertEqual(calls, [manifest])


if __name__ == "__main__":
    unittest.main()

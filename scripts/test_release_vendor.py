"""Vendor test harnesses compile the exact checkout without editing manifests."""
import contextlib
from functools import partial
import io
import json
import os
import subprocess
import tempfile
from pathlib import Path
import tomllib
import unittest

from unittest.mock import patch

from test_vendor import main, manifest


class VendorHarnessTests(unittest.TestCase):
    def temporary(self):
        directory = Path(__file__).resolve().parent.parent / "build/verification/vendor-runner-tests"
        directory.mkdir(parents=True, exist_ok=True)
        temporary = tempfile.TemporaryDirectory(prefix="projection ", dir=directory)
        self.addCleanup(temporary.cleanup)
        return Path(temporary.name)

    def test_nonstandard_lib_path_and_private_lock_are_preserved(self):
        root = self.temporary()
        source = root / "vendor/gpui-fast-wgpu"
        source.mkdir(parents=True)
        original = '[package]\nname="gpui-fast-wgpu"\nversion="0.1.12"\nbuild=false\n[lib]\npath = "src/gpui_wgpu.rs"\n'
        (source / "Cargo.toml").write_text(original)
        (root / "Cargo.toml").write_text('[patch.crates-io]\ngpui-fast-wgpu = { path = "vendor/gpui-fast-wgpu" }\ngpui-base = { path = "vendor/gpui-base" }\n')
        (root / "Cargo.lock").write_text("synthetic production lock")
        target = manifest("gpui-fast-wgpu", root)
        parsed = tomllib.loads(target.read_text())
        self.assertEqual(parsed["lib"]["path"], str(source / "src/gpui_wgpu.rs"))
        self.assertFalse(parsed["package"]["build"])
        self.assertIn("workspace", parsed)
        self.assertEqual(parsed["patch"]["crates-io"]["gpui-base"]["path"], str(root / "vendor/gpui-base"))
        self.assertEqual((source / "Cargo.toml").read_text(), original)
        private_lock = target.with_name("Cargo.lock")
        self.assertEqual(private_lock.read_text(), "synthetic production lock")
        private_lock.write_text("resolved dev dependency graph")
        manifest("gpui-fast-wgpu", root)
        self.assertEqual(private_lock.read_text(), "resolved dev dependency graph")

        # Editing the production pin must replace a valid but stale private graph,
        # even after restoring its size and mtime (for example on a checkout).
        seed = root / "Cargo.lock"
        original_mtime = seed.stat().st_mtime_ns
        seed.write_text("synthetic production LOCK")
        os.utime(seed, ns=(original_mtime, original_mtime))
        manifest("gpui-fast-wgpu", root)
        self.assertEqual(private_lock.read_bytes(), seed.read_bytes())
        private_lock.write_text("new resolved dev graph")
        manifest("gpui-fast-wgpu", root)
        self.assertEqual(private_lock.read_text(), "new resolved dev graph")

    def test_local_patch_uses_its_cargo_package_not_its_table_key(self):
        root = self.temporary()
        source = root / "vendor/gpui-fast-wgpu"
        source.mkdir(parents=True)
        (source / "Cargo.toml").write_text('[package]\nname="gpui-fast-wgpu"\nversion="2.0.0"\n')
        (root / "Cargo.toml").write_text(
            '[patch.crates-io]\n'
            'self_alias = { package="gpui-fast-wgpu", path="vendor/gpui-fast-wgpu" }\n'
            'gpui-fast-wgpu = { path="legacy" }\n'
            'sibling = { package="helper", version="=1.2.3", path="vendor/helper" }\n'
        )
        (root / "Cargo.lock").write_text("fixture lock")
        patches = tomllib.loads(manifest("gpui-fast-wgpu", root).read_text())["patch"]["crates-io"]
        self.assertEqual(patches, {
            "gpui-fast-wgpu": {"path": str(root / "legacy")},
            "sibling": {"package": "helper", "version": "=1.2.3", "path": str(root / "vendor/helper")},
        })

    def test_projected_cargo_paths_round_trip_non_bmp_checkout_name(self):
        root = self.temporary() / "Проверка 🦀"
        source = root / "vendor/gpui-fast-wgpu"
        source.mkdir(parents=True)
        (source / "Cargo.toml").write_text(
            '[package]\nname = "gpui-fast-wgpu"\nversion = "0.1.0"\nbuild = "build.rs"\n'
            '[lib]\npath = "src/lib.rs"\n'
        )
        (root / "Cargo.toml").write_text('[patch.crates-io]\ngpui-base = { path = "vendor/gpui-base" }\n')
        (root / "Cargo.lock").write_text("synthetic lock")
        parsed = tomllib.loads(manifest("gpui-fast-wgpu", root).read_text())
        self.assertEqual(parsed["lib"]["path"], str(source / "src/lib.rs"))
        self.assertEqual(parsed["package"]["build"], str(source / "build.rs"))
        self.assertEqual(parsed["patch"]["crates-io"]["gpui-base"]["path"], str(root / "vendor/gpui-base"))

    def test_projected_manifest_preserves_profile_examples_in_descriptions(self):
        root = self.temporary()
        source = root / "vendor/gpui-fast-wgpu"
        source.mkdir(parents=True)
        description = "Example settings:\n[profile.test]\ndebug = true\n[not a table]"
        (source / "Cargo.toml").write_text(
            '[package]\nname = "gpui-fast-wgpu"\nversion = "0.1.0"\n'
            + 'description = """' + description + '"""\n'
            + '[profile.release]\nlto = true\n'
        )
        (root / "Cargo.toml").write_text('[patch.crates-io]\n[profile.test]\ndebug = false\n')
        (root / "Cargo.lock").write_text("version = 4\n")
        projected = tomllib.loads(manifest("gpui-fast-wgpu", root).read_text())
        self.assertEqual(projected["package"]["description"], description)
        self.assertEqual(projected["profile"], {"test": {"debug": False}, "release": {"lto": True}})

    def test_source_inputs_and_host_development_profiles_remain_stable(self):
        root = self.temporary()
        source = root / "vendor/gpui-component"
        (source / "src").mkdir(parents=True)
        original = '''[package]
name = "gpui-component"
version = "0.0.0"
description = """Cargo inputs:
path = "src/lib.rs"
build = "build.rs"
"""
build = "build.rs"
[lib]
path = "src/lib.rs"
[profile.dev]
debug = true
[profile.release]
lto = false
'''
        (source / "Cargo.toml").write_text(original)
        for name in ("build.rs", "GHOSTTY.lock", "src/lib.rs"):
            (source / name).write_text("synthetic source input")
        (root / "Cargo.toml").write_text('''[patch.crates-io]
gpui-component = { path = "vendor/gpui-component" }
[profile.dev]
debug = "line-tables-only"
[profile.dev.package."*"]
opt-level = 2
[profile.test]
debug = 1
[profile.release]
lto = "thin"
''')
        (root / "Cargo.lock").write_text("synthetic lock")
        target = manifest("gpui-component", root)
        parsed = tomllib.loads(target.read_text())
        self.assertEqual(parsed["package"]["description"], tomllib.loads(original)["package"]["description"])
        host = tomllib.loads((root / "Cargo.toml").read_text())
        for name in ("dev", "test"):
            self.assertEqual(parsed["profile"][name], host["profile"][name])
        self.assertEqual(parsed["profile"]["release"], {"lto": False})
        self.assertEqual((source / "Cargo.toml").read_text(), original)
        links = {name: target.with_name(name) for name in ("build.rs", "GHOSTTY.lock", "src")}
        for name, link in links.items():
            self.assertTrue(link.is_symlink())
            self.assertEqual(link.resolve(), (source / name).resolve())
        timestamps = {name: link.lstat().st_mtime_ns for name, link in links.items()}
        manifest_time = target.stat().st_mtime_ns
        manifest("gpui-component", root)
        self.assertEqual(target.stat().st_mtime_ns, manifest_time)
        self.assertEqual({name: link.lstat().st_mtime_ns for name, link in links.items()}, timestamps)
        (source / "GHOSTTY.lock").unlink()
        manifest("gpui-component", root)
        self.assertFalse(links["GHOSTTY.lock"].is_symlink())

    def test_implicit_library_keeps_default_source_and_unrelated_path(self):
        root = self.temporary()
        source = root / "vendor/gpui-fast-wgpu"
        (source / "src").mkdir(parents=True)
        (source / "src/lib.rs").touch()
        (root / "Cargo.toml").write_text("[patch.crates-io]\n")
        (root / "Cargo.lock").write_text("version = 4\n")
        for library in ("", '[lib]\nname = "custom_lib"\n'):
            with self.subTest(library=library):
                original = ('[package]\nname = "gpui-fast-wgpu"\nversion = "0.1.0"\n'
                            '[package.metadata.demo]\npath = "src/lib.rs"\n' + library)
                (source / "Cargo.toml").write_text(original)
                target = manifest("gpui-fast-wgpu", root)
                parsed = tomllib.loads(target.read_text())
                self.assertEqual(parsed["package"]["metadata"]["demo"]["path"], "src/lib.rs")
                self.assertEqual(parsed.get("lib"), tomllib.loads(original).get("lib"))
                self.assertTrue((target.parent / "src/lib.rs").samefile(source / "src/lib.rs"))

    def test_reordering_host_tables_keeps_the_private_manifest_untouched(self):
        root = self.temporary()
        source = root / "vendor/gpui-fast-wgpu"
        source.mkdir(parents=True)
        (source / "Cargo.toml").write_text('''[package]
name = "gpui-fast-wgpu"
version = "0.1.12"
[lib]
path = "src/lib.rs"
''')
        (root / "Cargo.lock").write_text("synthetic host lock")
        host = root / "Cargo.toml"
        config = {
            'profile.dev': ['debug = 1', 'opt-level = 2'],
            'profile.dev.package."*"': ['debug = false', 'codegen-units = 4'],
            'patch.crates-io': ['gpui-component = { path = "vendor/gpui-component" }',
                                'gpui-base = { path = "vendor/gpui-base" }'],
        }

        def write_host(reverse=False):
            host.write_text("".join(f"[{key}]\n" + "\n".join(
                values[::-1] if reverse else values) + "\n" for key, values in config.items()))

        write_host()
        target = manifest("gpui-fast-wgpu", root)
        original = target.read_bytes()
        stamp = 1_700_000_000_000_000_000
        os.utime(target, ns=(stamp, stamp))
        write_host(reverse=True)
        manifest("gpui-fast-wgpu", root)
        self.assertEqual(target.read_bytes(), original)
        self.assertEqual(target.stat().st_mtime_ns, stamp)

        host.write_text(host.read_text().replace("opt-level = 2", "opt-level = 3"))
        manifest("gpui-fast-wgpu", root)
        self.assertEqual(tomllib.loads(target.read_text())["profile"]["dev"]["opt-level"], 3)

    def test_batch_projection_reads_host_once_and_next_invocation_refreshes_it(self):
        root = self.temporary()
        packages = ("gpui-component", "gpui-fast-wgpu")
        for name in packages:
            source = root / "vendor" / name
            source.mkdir(parents=True)
            (source / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion = "0.0.0"\n[lib]\npath = "src/lib.rs"\n'
            )
        seed = root / "Cargo.lock"
        seed.write_text("fixture lock")
        host = root / "Cargo.toml"
        reads, seed_reads = [], []
        real_read_bytes = Path.read_bytes

        def read_bytes(path):
            if path == seed:
                seed_reads.append(path)
            return real_read_bytes(path)

        real_read_text = Path.read_text

        def read_text(path, *args, **kwargs):
            if path == host:
                reads.append(path)
            return real_read_text(path, *args, **kwargs)

        def write_host(level):
            host.write_text(f'[profile.dev]\nopt-level = {level}\n[patch.crates-io]\n'
                            'gpui-base = { path = "vendor/gpui-base" }\n')

        with (
            patch("test_vendor.ROOT", root),
            patch("test_vendor.manifest", new=partial(manifest, root=root)),
            patch.object(Path, "read_text", read_text),
            patch.object(Path, "read_bytes", read_bytes),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            with patch("test_vendor.subprocess.run", side_effect=AssertionError("unexpected Cargo")):
                for index, level in enumerate((1, 3), start=1):
                    write_host(level)
                    seed.write_text(f"seed {level}")
                    self.assertEqual(main([*packages, "--full", "--prepare-only"]), 0)
                    self.assertEqual((len(reads), len(seed_reads)), (index, index))
                    for name in packages:
                        projected = root / "build/verification/vendor" / name / "Cargo.toml"
                        self.assertEqual(tomllib.loads(projected.read_text())["profile"]["dev"]["opt-level"], level)
                        self.assertEqual(projected.with_name("Cargo.lock").read_text(), f"seed {level}")

            # With real Cargo requested, a settings edit during the first
            # invocation must still be visible in the next package.
            selected_levels, selected_seeds = [], []

            def fake_cargo(command, **kwargs):
                projected = Path(command[command.index("--manifest-path") + 1])
                selected_levels.append(tomllib.loads(projected.read_text())["profile"]["dev"]["opt-level"])
                selected_seeds.append(projected.with_name("Cargo.lock").read_text())
                write_host(5)
                seed.write_text("new live seed")
                return subprocess.CompletedProcess(command, 0)

            with patch("test_vendor.subprocess.run", side_effect=fake_cargo):
                self.assertEqual(main([*packages, "--full"]), 0)
            self.assertEqual(selected_levels, [3, 5])
            self.assertEqual(selected_seeds, ["seed 3", "new live seed"])
            self.assertEqual((len(reads), len(seed_reads)), (4, 4))

    def test_ghostty_package_selects_its_own_toolchain(self):
        root = self.temporary()
        # Deliberately no terminal feature or default in the host manifest.
        (root / "Cargo.toml").write_text('[features]\nother = []\n')
        supplied = {"ZIG": "/prepared/zig"}
        with (patch("test_vendor.ROOT", root),
              patch("test_vendor.manifest", return_value=root / "projected.toml"),
              patch("terminal_toolchain.prepare", return_value=supplied) as prepare,
              patch("test_vendor.subprocess.run", return_value=subprocess.CompletedProcess([], 0)) as cargo,
              contextlib.redirect_stdout(io.StringIO())):
            self.assertEqual(main(["ghostty-vt", "--full", "--prepare-only"]), 0)
            prepare.assert_not_called()
            cargo.assert_not_called()
            self.assertEqual(main(["ghostty-vt", "--full"]), 0)
            self.assertEqual(prepare.call_count, 1)
            self.assertEqual(prepare.call_args.args[0], root)
            self.assertIs(cargo.call_args.kwargs["env"], supplied)

    def test_offline_cargo_reuses_warm_build_and_observes_original_inputs(self):
        root = self.temporary()
        source = root / "vendor/gpui-component"
        (source / "src").mkdir(parents=True)
        (source / "Cargo.toml").write_text('''[package]
name = "gpui-component"
version = "0.0.0"
edition = "2024"
build = "build.rs"
[lib]
path = "src/lib.rs"
''')
        (source / "src/lib.rs").write_text('''#[test]
fn build_script_read_the_manifest_input() {
    assert_eq!(env!("FIXTURE_VALUE"), std::env::var("EXPECTED").unwrap());
}
''')
        build = source / "build.rs"
        build.write_text('''fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=input.txt");
    let input = std::fs::read_to_string(
        std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("input.txt")
    ).unwrap();
    println!("cargo:rustc-env=FIXTURE_VALUE={}", input.trim());
}
''')
        data = source / "input.txt"
        data.write_text("first")
        (root / "Cargo.toml").write_text('''[patch.crates-io]
gpui-component = { path = "vendor/gpui-component" }
[profile.dev]
debug = "line-tables-only"
[profile.dev.package."*"]
opt-level = 2
''')
        (root / "Cargo.lock").write_text("version = 4\n")

        def run(expected):
            target = manifest("gpui-component", root)
            result = subprocess.run(
                ["cargo", "test", "--offline", "--manifest-path", str(target),
                 "--target-dir", str(root / "cargo-target"), "--lib", "--message-format=json"],
                cwd=root, env=dict(os.environ, EXPECTED=expected),
                text=True, capture_output=True, timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            messages = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
            artifacts = [message for message in messages if message.get("reason") == "compiler-artifact"
                         and message["target"]["kind"] == ["lib"]]
            self.assertEqual(len(artifacts), 1, result.stdout)
            self.assertEqual(artifacts[0]["profile"]["opt_level"], "0")
            return artifacts[0]["fresh"]

        self.assertFalse(run("first"))
        self.assertTrue(run("first"))
        data.write_text("second")
        self.assertFalse(run("second"))
        self.assertTrue(run("second"))
        build.write_text(build.read_text().replace("input.trim()", 'format!("{}-script", input.trim())'))
        self.assertFalse(run("second-script"))


class VendorRunnerScopeTests(unittest.TestCase):
    def test_filter_is_forwarded_as_a_literal_libtest_operand(self):
        for literal in ("audit", "--no-run", "--"):
            with self.subTest(literal=literal), \
                 patch("test_vendor.manifest", return_value=Path("/inert/Cargo.toml")), \
                 patch("test_vendor.subprocess.run", return_value=subprocess.CompletedProcess([], 0)) as run, \
                 contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main(["gpui-fast-wgpu", f"--filter={literal}"]), 0)
                self.assertEqual(run.call_args.args[0][-4:], ["--", "--test-threads=1", "--", literal])

    def test_empty_filter_never_prepares_an_unfiltered_run(self):
        with patch("test_vendor.manifest") as project, contextlib.redirect_stderr(io.StringIO()) as stderr:
            with self.assertRaises(SystemExit) as error:
                main(["gpui-fast-wgpu", "--filter=", "--prepare-only"])
        self.assertEqual(error.exception.code, 2)
        self.assertIn("use --full", stderr.getvalue())
        project.assert_not_called()

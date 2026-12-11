"""Pure Python runner controls: subprocesses and source resolvers are all fakes."""
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest.mock import DEFAULT, Mock, patch

from _fixture_source import fixture_code
from runtime_paths import require_extensions


RUNNER_PATH = Path(__file__).with_name("test.py")
ROOT = Path("/synthetic/desktop")
EXTENSIONS = Path("/synthetic/extensions")


def load_runner():
    sources = types.ModuleType("sources")
    sources.ROOT = ROOT
    sources.resolve = Mock(return_value=EXTENSIONS)
    limits = types.ModuleType("limits")
    limits.limit = Mock()
    licenses = types.ModuleType("check_licenses")
    licenses.check = Mock(return_value=[])
    subprocess = types.ModuleType("subprocess")
    subprocess.run = Mock()
    def cargo_fixture(command, **kwargs):
        if command[-1] == "--exact" and (marker := kwargs.get("env", {}).get("PROTEUS_TEST_WIRE_COMPLETED")):
            Path(marker).touch(exist_ok=False)
        return DEFAULT

    subprocess.call = Mock(return_value=0, side_effect=cargo_fixture)
    runtime = types.ModuleType("runtime_paths")
    runtime.require_extensions = Mock()
    toolchain = types.ModuleType("desktop_toolchain")
    toolchain.prepare_desktop = Mock(side_effect=lambda root, args, env: dict(env, ZIG="/prepared/zig"))
    stubs = {"runtime_paths": runtime, "sources": sources, "limits": limits,
             "check_licenses": licenses, "subprocess": subprocess,
             "desktop_toolchain": toolchain}
    spec = importlib.util.spec_from_file_location("candidate_runner", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    with patch.dict(sys.modules, stubs):
        # Bind the real dev-package handshake to this runner's fake process boundary.
        sys.modules.pop("extension_packages", None)
        exec(fixture_code(RUNNER_PATH), vars(module))
    return module


class SelectionTests(unittest.TestCase):
    def setUp(self):
        self.runner = load_runner()

    def test_exact_headless_selectors(self):
        for args in (
            ["-p", "proteus-diff"], ["--package", "proteus-tabs"],
            ["-p", "proteus-codex-client"],
            ["-p", "proteus-terminal"],
            ["-p", "proteus-client-common"],
            ["--package=proteus-diff"], ["-pproteus-tabs"],
            ["-p", "proteus-diff", "-p", "proteus-tabs"],
            ["-p", "proteus-diff", "-p", "proteus-diff"],
            ["-p", "proteus-tabs", "--lib", "tests::history"],
            ["tests::history", "--package=proteus-tabs", "--offline"],
            ["-p", "proteus-diff", "--", "--nocapture", "--test-threads=2"],
            ["-p", "proteus-tabs", "--", "--package", "proteus-native"],
        ):
            with self.subTest(args=args):
                cargo, *_ = self.runner.runner_options(args)
                self.assertTrue(self.runner.headless_only(cargo))

    def test_known_non_selection_cargo_arguments(self):
        for extra in (
            ["--lib"], ["--doc"], ["--no-run"], ["--no-fail-fast"],
            ["--locked", "--frozen", "--offline"], ["-q"], ["-v"], ["-vv"],
            ["--quiet"], ["--verbose"], ["--jobs", "2"], ["-j", "2"],
            ["-j2"], ["--jobs=2"], ["--color", "never"],
            ["--message-format=json"], ["--message-format", "json"],
            ["--target-dir", "local cache"], ["--target-dir=out"],
            ["--release"], ["-r"], ["--profile", "release"], ["--profile=release"],
        ):
            with self.subTest(extra=extra):
                self.assertTrue(self.runner.headless_only(["-p", "proteus-diff", *extra]))

    def test_jobs_do_not_select_desktop_for_a_headless_package(self):
        package = ["-p", "proteus-diff"]
        for flags in (["--jobs=-1"], ["--jobs", "-2"], ["-j-1"], ["-j=+1"], ["-jdefault"]):
            with self.subTest(flags=flags):
                self.assertTrue(self.runner.headless_only([*package, *flags]))
                self.assertIsNotNone(self.runner.conformance_args(flags))
        for flags in (["--jobs", "--workspace"], ["--jobs=0"], ["-j-0"], ["-jbad"]):
            with self.subTest(flags=flags):
                self.assertFalse(self.runner.headless_only([*package, *flags]))
                self.assertIsNone(self.runner.conformance_args(flags))

    def test_one_literal_integration_target_is_headless_only_for_known_packages(self):
        positive = ["-p", "proteus-codex-client"]
        for target in (["--test", "transport"], ["--test=transport"]):
            with self.subTest(target=target):
                cargo, *_ = self.runner.runner_options([
                    *positive, *target, "initializes_and_routes_concurrent_out_of_order_replies",
                    "--", "--exact",
                ])
                self.assertTrue(self.runner.headless_only(cargo))
        for extra in (
            ["--test"], ["--test="], ["--test", "--release"], ["--test=--workspace"],
            ["--test=trans*"], ["--test", "*"], ["--test", "transport", "--test=other"],
            ["--tests"], ["--test=transport", "-p", "proteus-native"],
            ["--test=transport", "--workspace"], ["--test=transport", "--all-targets"],
            ["--test=transport", "--features", "proteus-terminal/ghostty-vt"],
            ["--test=transport", "--manifest-path=another/Cargo.toml"],
            ["--test=transport", "filter-one", "filter-two"],
        ):
            with self.subTest(extra=extra):
                self.assertFalse(self.runner.headless_only([*positive, *extra]))
        self.assertFalse(self.runner.headless_only(["--test", "transport"]))
        self.assertFalse(self.runner.headless_only(["-p", "proteus-native", "--test=transport"]))

    def test_no_implicit_headless_selection(self):
        for args in ([], ["--lib"], ["tests::diff"], ["--help"], ["full"],
                     ["--", "-p", "proteus-diff"], ["--", "--package=proteus-tabs"]):
            with self.subTest(args=args):
                cargo, *_ = self.runner.runner_options(args)
                self.assertFalse(self.runner.headless_only(cargo))

    def test_unknown_and_mixed_packages_keep_full_path(self):
        for package in ("proteus-native", "proteus-unknown", "proteus-*",
                        "proteus-diff@0.1.0", "*", "", "proteus-diff,proteus-tabs"):
            for selector in (["-p", package], ["--package=" + package]):
                with self.subTest(selector=selector):
                    self.assertFalse(self.runner.headless_only(selector))
                    self.assertFalse(self.runner.headless_only(["-p", "proteus-tabs", *selector]))

    def test_broader_or_ambiguous_cargo_options_keep_full_path(self):
        for extra in (
            ["--workspace"], ["--all"], ["--exclude", "proteus-native"],
            ["--manifest-path", "/other/Cargo.toml"],
            ["--manifest-path=/other/Cargo.toml"], ["--config", "x=y"],
            ["--config=x=y"], ["-C", "/other"], ["-Z", "unstable-options"],
            ["--features", "proteus-native/foo"], ["--all-features"],
            ["--target", "triple"], ["--unknown"], ["-vp", "proteus-native"],
            ["--packageX=proteus-native"], ["--exclude=proteus-native"],
        ):
            with self.subTest(extra=extra):
                self.assertFalse(self.runner.headless_only(["-p", "proteus-diff", *extra]))

    def test_malformed_options_are_not_proven_headless(self):
        for extra in (["-p"], ["--package"], ["--package="], ["-p", "--lib"],
                      ["--jobs"], ["--color", ""], ["--color=--package"],
                      ["--profile"], ["--profile="], ["--profile", "--release"],
                      ["-vp"], ["-vp="], ["-vp=", "proteus-tabs"],
                      ["one", "two"], ["--jobs", "-p", "proteus-tabs"]):
            with self.subTest(extra=extra):
                self.assertFalse(self.runner.headless_only(["-p", "proteus-diff", *extra]))


class RunnerTests(unittest.TestCase):
    def setUp(self):
        self.runner = load_runner()
        self.env = patch.dict(os.environ, {"PATH": "/synthetic/bin"}, clear=True)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.stderr = io.StringIO()
        redirect = contextlib.redirect_stderr(self.stderr)
        redirect.__enter__()
        self.addCleanup(redirect.__exit__, None, None, None)

    def test_cargo_reports_do_not_select_the_desktop_or_filter_wire_conformance(self):
        for flag in ("--timings", "--future-incompat-report"):
            with self.subTest(flag=flag):
                runner = load_runner()
                args = ["-p", "proteus-tabs", flag, "--lib"]
                runner.main(args)
                runner.prepare_desktop.assert_not_called()
                runner.check.assert_called_once_with(ROOT)
                self.assertEqual(runner.subprocess.call.call_args.args[0], ["cargo", "test", "--locked", *args])
                self.assertEqual(runner.conformance_args([flag]), [
                    flag, "-p", "proteus-native", "--bin", "proteus-native",
                    runner.CONFORMANCE, "--", "--ignored", "--exact",
                ])
                for broad in ("--workspace", "--all-features", "--unknown"):
                    self.assertFalse(runner.headless_only([*args, broad]))
                self.assertIsNone(runner.conformance_args([flag, "--", "--exact"]))

    def test_import_has_no_execution_side_effects(self):
        self.runner.prepare_desktop.assert_not_called()
        self.runner.limit.assert_not_called()
        self.runner.resolve.assert_not_called()
        self.runner.check.assert_not_called()
        self.runner.subprocess.run.assert_not_called()
        self.runner.subprocess.call.assert_not_called()

    def test_standalone_cargo_help_does_not_enter_workspace_gate(self):
        for flag in ("-h", "--help"):
            with self.subTest(flag=flag):
                runner = load_runner()
                runner.subprocess.call.return_value = 3
                self.assertEqual(runner.main([flag]), 3)
                runner.subprocess.call.assert_called_once_with(["cargo", "test", flag], cwd=ROOT)
                runner.limit.assert_not_called()
                runner.check.assert_not_called()
                runner.resolve.assert_not_called()
                runner.require_extensions.assert_not_called()
                runner.prepare_desktop.assert_not_called()
                runner.subprocess.run.assert_not_called()

    def test_help_after_libtest_boundary_keeps_the_requested_gate(self):
        args = ["-p", "proteus-diff", "--", "--help"]
        self.assertEqual(self.runner.main(args), 0)
        self.runner.limit.assert_called_once_with()
        self.runner.check.assert_called_once_with(ROOT)
        self.assertEqual(self.runner.subprocess.call.call_args.args[0],
                         ["cargo", "test", "--locked", *args])

    def test_default_gate_is_desktop_only(self):
        self.assertEqual(self.runner.main([]), 0)
        self.runner.limit.assert_called_once_with()
        self.runner.resolve.assert_not_called()
        self.runner.check.assert_called_once_with(ROOT)
        self.runner.require_extensions.assert_not_called()
        self.runner.subprocess.run.assert_not_called()
        cargo = self.runner.subprocess.call.call_args
        self.assertEqual(cargo.args[0], ["cargo", "test", "--locked", "--workspace"])
        self.assertEqual(cargo.kwargs["env"]["RUST_TEST_THREADS"], "4")
        self.assertEqual(cargo.kwargs["env"]["ZIG"], "/prepared/zig")
        self.runner.prepare_desktop.assert_called_once()
        self.assertNotIn("PROTEUS_TEST_EXTENSIONS_SOURCE", cargo.kwargs["env"])

    def test_extensions_are_ready_only_and_explicit(self):
        self.assertEqual(self.runner.main(["--extensions", "--release"]), 0)
        self.runner.resolve.assert_called_once_with("extensions")
        self.runner.subprocess.run.assert_not_called()
        self.runner.require_extensions.assert_called_once()
        calls = self.runner.subprocess.call.call_args_list
        self.assertEqual(calls[0].args[0], ["cargo", "test", "--locked", "--workspace", "--release"])
        self.assertEqual(calls[1].args[0], [
            "cargo", "test", "--locked", "--release", "-p", "proteus-native", "--bin",
            "proteus-native", self.runner.CONFORMANCE, "--", "--ignored", "--exact",
        ])
        env = calls[1].kwargs["env"]
        self.assertEqual(env["PROTEUS_TEST_EXTENSIONS_SOURCE"], str(EXTENSIONS))
        self.assertEqual(env["PROTEUS_EXTENSIONS_DIR"], str(EXTENSIONS / "packages"))
        self.assertEqual([c.args[0] for c in self.runner.check.call_args_list], [ROOT, EXTENSIONS])

    def test_short_release_flag_preserves_extension_conformance(self):
        self.runner.subprocess.call.side_effect = [0, 102]
        self.assertEqual(self.runner.main(["--extensions", "-r"]), 102)
        self.assertEqual([call.args[0] for call in self.runner.subprocess.call.call_args_list], [
            ["cargo", "test", "--locked", "--workspace", "-r"],
            ["cargo", "test", "--locked", "-r", "-p", "proteus-native", "--bin",
             "proteus-native", self.runner.CONFORMANCE, "--", "--ignored", "--exact"],
        ])

    def test_explicit_lock_is_not_inserted_twice(self):
        args = ["-p", "proteus-tabs", "--locked", "--lib"]
        self.runner.main(args)
        self.runner.subprocess.call.assert_called_once()
        self.assertEqual(self.runner.subprocess.call.call_args.args[0], ["cargo", "test", *args])

        runner = load_runner()
        runner.main(["--extensions", "--release", "--locked"])
        commands = [call.args[0] for call in runner.subprocess.call.call_args_list]
        self.assertEqual(commands, [
            ["cargo", "test", "--workspace", "--release", "--locked"],
            ["cargo", "test", "--release", "--locked", "-p", "proteus-native", "--bin",
             "proteus-native", runner.CONFORMANCE, "--", "--ignored", "--exact"],
        ])

        runner = load_runner()
        runner.main(["--", "--locked"])
        self.assertEqual(runner.subprocess.call.call_args.args[0],
                         ["cargo", "test", "--locked", "--workspace", "--", "--locked"])

    def test_build_extensions_is_the_only_build_opt_in(self):
        self.runner.main(["--build-extensions", "--release"])
        env = self.runner.subprocess.call.call_args.kwargs["env"]
        extensions_env = dict(env)
        extensions_env.pop("ZIG")
        extensions_env.pop("PROTEUS_TEST_WIRE_COMPLETED")
        self.runner.subprocess.run.assert_called_once_with(
            [sys.executable, str(EXTENSIONS / "package.py"), "--dev"], check=True, env=extensions_env)
        self.assertEqual(self.runner.subprocess.call.call_args.args[0][-3:], ["--", "--ignored", "--exact"])

    def test_explicit_scope_and_libtest_flags_are_not_widened_for_extensions(self):
        for args in (
            ["--manifest-path", "/unrelated/Cargo.toml"],
            ["-p", "proteus-tabs", "--lib"],
            ["-p", "proteus-native", "--bin", "proteus-native", "ui::reorder"],
            ["--", "--nocapture"],
            ["--", "--ignored"], ["--", "--include-ignored"],
        ):
            runner = load_runner()
            runner.main(["--extensions", *args])
            self.assertIsNone(runner.require_extensions.call_args.kwargs.get("native"))
            runner.subprocess.call.assert_called_once()
            cargo, *_ = runner.runner_options(args)
            selection = [] if runner.explicit_selection(cargo) else ["--workspace"]
            self.assertEqual(runner.subprocess.call.call_args.args[0],
                             ["cargo", "test", "--locked", *selection, *args])
        runner = load_runner()
        runner.main(["--", "--extensions", "--build-extensions"])
        runner.resolve.assert_not_called()
        runner.subprocess.run.assert_not_called()
        self.assertEqual(runner.subprocess.call.call_args.args[0][-3:], ["--", "--extensions", "--build-extensions"])

    def test_job_cap_does_not_skip_unfiltered_extension_conformance(self):
        for jobs in (["-j6"], ["-j=6"], ["-j", "6"], ["--jobs", "6"], ["--jobs=6"],
                     ["--jobs=default"], ["-j", "default"], ["--jobs=-1"], ["--jobs", "-2"],
                     ["-j-1"], ["-j=-3"], ["-j+2"]):
            for extension in ("--extensions", "--build-extensions"):
                with self.subTest(jobs=jobs, extension=extension):
                    runner = load_runner()
                    runner.subprocess.call.side_effect = [0, 102]
                    flags = ["--release", *jobs, "--offline"]
                    self.assertEqual(runner.main([extension, *flags]), 102)
                    self.assertEqual([call.args[0] for call in runner.subprocess.call.call_args_list], [
                        ["cargo", "test", "--locked", "--workspace", *flags],
                        ["cargo", "test", "--locked", *flags, "-p", "proteus-native", "--bin",
                         "proteus-native", runner.CONFORMANCE, "--", "--ignored", "--exact"],
                    ])

    def test_job_cap_does_not_widen_explicit_or_ambiguous_test_scope(self):
        for args in (["-j"], ["--jobs", "--release"], ["--jobs=foreign"],
                     ["--jobs=0"], ["--jobs=-0"], ["--jobs=+0"], ["-j--1"],
                     ["-j6", "--no-run"], ["-j6", "tests::history"],
                     ["-j6", "--test=transport"], ["-j6", "-p", "proteus-tabs"],
                     ["-j6", "--manifest-path", "/synthetic/other/Cargo.toml"],
                     ["-j6", "--", "--ignored"], ["--", "-j6"]):
            with self.subTest(args=args):
                runner = load_runner()
                self.assertEqual(runner.main(["--extensions", *args]), 0)
                runner.subprocess.call.assert_called_once()

    def test_output_and_profile_options_do_not_skip_extension_conformance(self):
        for flags in (["--target-dir", "target with spaces"], ["--profile=dev"],
                      ["--color", "never"], ["--message-format=json"], [
                          "--profile", "release", "--target-dir=temp", "--message-format", "human", "--color=auto"]):
            with self.subTest(flags=flags):
                runner = load_runner()
                runner.subprocess.call.side_effect = [0, 101]
                self.assertEqual(runner.main(["--extensions", *flags]), 101)
                self.assertEqual([item.args[0] for item in runner.subprocess.call.call_args_list], [
                    ["cargo", "test", "--locked", "--workspace", *flags],
                    ["cargo", "test", "--locked", *flags, "-p", "proteus-native", "--bin", "proteus-native",
                     runner.CONFORMANCE, "--", "--ignored", "--exact"],
                ])

        for flags in (["--target-dir"], ["--target-dir="], ["--profile", "--lib"],
                      ["--profile=dev", "-p", "proteus-tabs"], ["--color=auto", "some_test"],
                      ["--target-dir=out", "--", "--ignored"], ["--message-format=json", "--no-run"]):
            with self.subTest(flags=flags):
                self.assertIsNone(self.runner.conformance_args(flags))

    def test_workspace_failure_prevents_conformance_and_its_failure_is_reported(self):
        self.runner.subprocess.call.return_value = 101
        self.assertEqual(self.runner.main(["--extensions"]), 101)
        self.runner.subprocess.call.assert_called_once()
        runner = load_runner()
        runner.subprocess.call.side_effect = [0, 102]
        self.assertEqual(runner.main(["--extensions"]), 102)

    def test_successful_cargo_without_a_completed_wire_test_fails(self):
        # Zero selected/ignored tests is a successful Cargo/libtest exit too.
        self.runner.subprocess.call.side_effect = [0, 0]
        with tempfile.TemporaryDirectory() as directory:
            stale = Path(directory) / "passed"
            stale.touch()
            key = "PROTEUS_TEST_WIRE_COMPLETED"
            with patch.dict(os.environ, {key: str(stale)}):
                self.assertEqual(self.runner.main(["--extensions"]), 1)
            first, second = self.runner.subprocess.call.call_args_list
            self.assertNotIn(key, first.kwargs["env"])
            self.assertNotEqual(second.kwargs["env"][key], str(stale))
            self.assertFalse(Path(second.kwargs["env"][key]).parent.exists())
            self.assertTrue(stale.is_file())
            self.assertIn(self.runner.CONFORMANCE, self.stderr.getvalue())

    def test_extension_conformance_preflights_the_desktop_contract(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            contract = root / "src/declarative/protocol/advertised.rs"
            contract.parent.mkdir(parents=True)
            contract.write_text(
                'pub const PROTOCOL: u32 = 4;\n'
                'pub const FEATURES: &[&str] = &["ready.v1"];\n'
            )
            extensions = root / "extensions"
            package = extensions / "packages/example"
            program = package / "bin/ext"
            program.parent.mkdir(parents=True)
            program.write_bytes(b"inert extension fixture")
            program.chmod(0o700)
            manifest = package / "extension.json"
            self.runner.ROOT = root
            self.runner.resolve.return_value = extensions
            self.runner.require_extensions = require_extensions
            cases = (
                (5, ["ready.v1"], "protocol differs"),
                (4, ["missing.v1"], "unsupported Desktop features"),
            )
            for protocol, features, error in cases:
                with self.subTest(protocol=protocol, features=features):
                    manifest.write_text(json.dumps({
                        "id": "example", "protocol": protocol, "required_features": features,
                        "command": ["bin/ext"],
                    }))
                    with self.assertRaisesRegex(SystemExit, error):
                        self.runner.main(["--extensions"])
                    self.runner.prepare_desktop.assert_not_called()
                    self.runner.subprocess.run.assert_not_called()
                    self.runner.subprocess.call.assert_not_called()
            manifest.write_text(json.dumps({
                "id": "example", "protocol": 4, "required_features": ["ready.v1"],
                "command": ["bin/ext"],
            }))
            self.assertEqual(self.runner.main(["--extensions"]), 0)
            self.assertEqual(self.runner.subprocess.call.call_count, 2)

    def test_missing_ready_extensions_fail_before_cargo(self):
        self.runner.require_extensions.side_effect = SystemExit("missing executable; --build-extensions")
        with self.assertRaisesRegex(SystemExit, "--build-extensions"):
            self.runner.main(["--extensions"])
        self.runner.subprocess.run.assert_not_called()
        self.runner.subprocess.call.assert_not_called()

    def test_headless_skips_only_external_setup(self):
        args = ["-p", "proteus-diff", "--lib", "tests::parse", "--", "--nocapture"]
        self.runner.limit.side_effect = lambda: os.environ.setdefault("CARGO_BUILD_JOBS", "2")
        self.assertEqual(self.runner.main(args), 0)
        self.runner.limit.assert_called_once_with()
        self.runner.resolve.assert_not_called()
        self.runner.check.assert_called_once_with(ROOT)
        self.runner.subprocess.run.assert_not_called()
        self.runner.prepare_desktop.assert_not_called()
        cargo = self.runner.subprocess.call.call_args
        self.assertEqual(cargo.args[0], ["cargo", "test", "--locked", *args])
        self.assertEqual(cargo.kwargs["cwd"], ROOT)
        self.assertEqual(cargo.kwargs["env"]["CARGO_BUILD_JOBS"], "2")
        self.assertEqual(cargo.kwargs["env"]["RUST_TEST_THREADS"], "4")
        self.assertNotIn("PROTEUS_TEST_EXTENSIONS_SOURCE", cargo.kwargs["env"])
        self.assertNotIn("PROTEUS_EXTENSIONS_DIR", cargo.kwargs["env"])
        self.assertIn("not the client workspace gate", self.stderr.getvalue())

    def test_headless_package_profiles_skip_terminal_toolchain(self):
        for package in sorted(self.runner.HEADLESS_PACKAGES):
            for profile in ([], ["--release"], ["-r"], ["--profile", "release"], ["--profile=release"]):
                with self.subTest(package=package, profile=profile):
                    runner = load_runner()
                    args = ["-p", package, "--lib", *profile]
                    runner.main(args)
                    runner.prepare_desktop.assert_not_called()
                    runner.check.assert_called_once_with(ROOT)
                    cargo = runner.subprocess.call.call_args
                    self.assertEqual(cargo.args[0], ["cargo", "test", "--locked", *args])
                    self.assertNotIn("ZIG", cargo.kwargs["env"])

    def test_clustered_headless_package_does_not_prepare_terminal_tools(self):
        for selector in (["-vp", "proteus-tabs"], ["-qpproteus-tabs"],
                         ["-rqp=proteus-tabs"], ["-p=proteus-tabs"]):
            with self.subTest(selector=selector):
                runner = load_runner()
                runner.prepare_desktop.side_effect = RuntimeError("fixture Zig unavailable")
                args = [*selector, "--lib", "--", "--exact"]
                self.assertEqual(runner.main(args), 0)
                runner.prepare_desktop.assert_not_called()
                runner.resolve.assert_not_called()
                runner.check.assert_called_once_with(ROOT)
                runner.subprocess.call.assert_called_once()
                self.assertEqual(runner.subprocess.call.call_args.args[0],
                                 ["cargo", "test", "--locked", *args])

    def test_clustered_package_keeps_full_setup_for_broader_or_unknown_args(self):
        for extra in (["-zp", "proteus-tabs"],
                      ["--workspace", "--exclude", "proteus-native"],
                      ["-rqp=proteus-native"],
                      ["--manifest-path=other/Cargo.toml"]):
            with self.subTest(extra=extra):
                runner = load_runner()
                args = ["-vp", "proteus-tabs", *extra]
                self.assertEqual(runner.main(args), 0)
                runner.prepare_desktop.assert_called_once()
                runner.check.assert_called_once_with(ROOT)
                runner.subprocess.call.assert_called_once()
                self.assertEqual(runner.subprocess.call.call_args.args[0],
                                 ["cargo", "test", "--locked", *args])

    def test_toolchain_failure_prevents_cargo(self):
        self.runner.prepare_desktop.side_effect = RuntimeError("missing pinned Zig")
        with self.assertRaisesRegex(RuntimeError, "missing pinned Zig"):
            self.runner.main([])
        self.runner.subprocess.call.assert_not_called()

    def test_explicit_package_and_manifest_requests_are_never_widened(self):
        for args in (["-p", "proteus-diff", "--workspace"],
                     ["-p", "proteus-tabs", "-p", "proteus-native"],
                     ["-p", "proteus-tabs", "--release"],
                     ["-vp", "proteus-tabs"],
                     ["-qpproteus-tabs"],
                     ["-rqp=proteus-tabs"],
                     ["--package=proteus-client-common", "--profile", "release"],
                     ["--manifest-path", "/selected/Cargo.toml"],
                     ["-p", "proteus-diff", "--features", "chosen"],
                     ["-p", "proteus-diff", "--manifest-path", "elsewhere/Cargo.toml"]):
            with self.subTest(args=args):
                runner = load_runner()
                self.assertEqual(runner.main(args), 0)
                runner.resolve.assert_not_called()
                runner.subprocess.run.assert_not_called()
                self.assertEqual(runner.subprocess.call.call_args.args[0],
                                 ["cargo", "test", "--locked", *args])

    def test_named_transport_integration_does_not_prepare_desktop_or_lose_extensions(self):
        for flag in (["--test", "transport"], ["--test=transport"]):
            for extensions in ([], ["--extensions"], ["--build-extensions"]):
                with self.subTest(flag=flag, extensions=extensions):
                    runner = load_runner()
                    runner.prepare_desktop.side_effect = RuntimeError("unavailable Zig")
                    args = ["-p", "proteus-codex-client", *flag,
                            "initializes_and_routes_concurrent_out_of_order_replies",
                            "--", "--exact"]
                    self.assertEqual(runner.main([*extensions, *args]), 0)
                    runner.prepare_desktop.assert_not_called()
                    runner.subprocess.call.assert_called_once()
                    cargo = runner.subprocess.call.call_args
                    self.assertEqual(cargo.args[0], ["cargo", "test", "--locked", *args])
                    self.assertNotIn("ZIG", cargo.kwargs["env"])
                    checks = [check.args[0] for check in runner.check.call_args_list]
                    self.assertEqual(checks, [ROOT, EXTENSIONS] if extensions else [ROOT])
                    self.assertEqual(runner.require_extensions.call_count, bool(extensions))
                    self.assertEqual(runner.subprocess.run.call_count, extensions == ["--build-extensions"])
                    if extensions:
                        self.assertEqual(cargo.kwargs["env"]["PROTEUS_EXTENSIONS_DIR"],
                                         str(EXTENSIONS / "packages"))

    def test_nonselection_flags_do_not_override_the_workspace_default(self):
        for args in (["--", "-p", "proteus-tabs"],
                     ["--", "-vp", "proteus-tabs"],
                     ["-vFpreset"],
                     ["-vj2"]):
            with self.subTest(args=args):
                runner = load_runner()
                self.assertEqual(runner.main(args), 0)
                self.assertEqual(runner.subprocess.call.call_args.args[0],
                                 ["cargo", "test", "--locked", "--workspace", *args])

    def test_root_license_failure_blocks_both_paths(self):
        for args in ([], ["-p", "proteus-tabs"]):
            with self.subTest(args=args):
                runner = load_runner()
                runner.check.side_effect = lambda path: ["root license failure"] if path == ROOT else []
                with self.assertRaisesRegex(SystemExit, "root license failure"):
                    runner.main(args)
                runner.subprocess.run.assert_not_called()
                runner.subprocess.call.assert_not_called()

    def test_extension_license_failure_blocks_full_gate(self):
        self.runner.check.side_effect = lambda path: ["extension license failure"] if path == EXTENSIONS else []
        with self.assertRaisesRegex(SystemExit, "extension license failure"):
            self.runner.main(["--extensions"])
        self.runner.subprocess.run.assert_not_called()
        self.runner.subprocess.call.assert_not_called()

    def test_extension_build_failure_never_runs_cargo(self):
        self.runner.subprocess.run.side_effect = RuntimeError("fake build failed")
        with self.assertRaisesRegex(RuntimeError, "fake build failed"):
            self.runner.main(["--build-extensions"])
        self.runner.subprocess.call.assert_not_called()

    def test_nonzero_cargo_status_is_preserved(self):
        for args in ([], ["--package=proteus-tabs"]):
            with self.subTest(args=args):
                runner = load_runner()
                runner.subprocess.call.return_value = 101
                self.assertEqual(runner.main(args), 101)

    def test_environment_settings_are_not_overwritten(self):
        os.environ.update(RUST_TEST_THREADS="1", CARGO_BUILD_JOBS="1",
                          PROTEUS_TEST_EXTENSIONS_SOURCE="/prior/extensions")
        self.runner.main(["-pproteus-tabs"])
        env = self.runner.subprocess.call.call_args.kwargs["env"]
        self.assertEqual(env["RUST_TEST_THREADS"], "1")
        self.assertEqual(env["CARGO_BUILD_JOBS"], "1")
        self.assertEqual(env["PROTEUS_TEST_EXTENSIONS_SOURCE"], "/prior/extensions")
        self.assertNotIn("PROTEUS_EXTENSIONS_DIR", env)


if __name__ == "__main__":
    unittest.main()

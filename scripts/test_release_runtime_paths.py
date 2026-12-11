"""Ready artifact checks and development runner never compile external components."""
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import types
import unittest
from unittest.mock import Mock, patch

from _fixture_source import fixture_code

HERE = Path(__file__).parent


def load(name):
    path = HERE / (name + ".py")
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    # Run the shared code in a fresh module with this test's imports.
    exec(fixture_code(path), vars(module))
    return module


runtime = load("runtime_paths")


def binary(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\nexit 0\n")
    path.chmod(0o755)
    return path


def package(base, directory="share/extensions", manifest="extension.json", program="bin/sample"):
    folder = base / directory / "sample"
    folder.mkdir(parents=True)
    (folder / manifest).write_text(json.dumps({"command": [program]}))
    return folder


class ReadyTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def test_missing_extensions_fail_with_actionable_hint(self):
        with self.assertRaisesRegex(SystemExit, "explicit build"):
            runtime.require_extensions(self.root, hint="explicit build")

    def test_only_owned_bundle_requires_a_manifest_in_each_visible_directory(self):
        folder = package(self.root)
        binary(folder / "bin/sample")
        (folder.parent / "quota").mkdir()
        with self.assertRaisesRegex(SystemExit, r"quota/extension\.json"):
            runtime.require_extensions(folder.parent, hint="fixture", bundled=True)
        # An explicit development root can also contain unrelated directories.
        self.assertEqual(runtime.require_extensions(folder.parent, hint="fixture"), folder.parent)

    def test_manifest_commands_must_exist_and_be_executable(self):
        folder = package(self.root)
        for mode in (None, 0o644, 0o755):
            if mode is not None:
                binary(folder / "bin/sample").chmod(mode)
            if mode == 0o755:
                runtime.require_extensions(folder.parent, hint="build explicitly")
            else:
                with self.assertRaisesRegex(SystemExit, "sample.*missing executable"):
                    runtime.require_extensions(folder.parent, hint="build explicitly")

    def test_extension_command_path_must_not_require_a_directory(self):
        folder = package(self.root)
        binary(folder / "bin/sample")
        manifest = folder / "extension.json"
        # An internal dot is harmless; a final separator or dot requires a directory.
        manifest.write_text(json.dumps({"command": ["bin/./sample"]}))
        runtime.require_extensions(folder.parent, hint="fixture")
        for command in ("bin/sample/", "bin/sample/."):
            with self.subTest(command=command):
                manifest.write_text(json.dumps({"command": [command]}))
                self.assertFalse(os.path.isfile(os.path.join(folder, command)))
                with self.assertRaisesRegex(SystemExit, "Extension sample: missing executable"):
                    runtime.require_extensions(folder.parent, hint="fixture")

    def test_bare_extension_command_uses_package_cwd_for_relative_path_entries(self):
        folder = package(self.root, program="witness")
        caller = self.root / "runner"
        caller.mkdir()
        binary(caller / "only-caller/witness")
        binary(folder / "only-package/witness")
        binary(folder / "witness")
        absolute = binary(self.root / "absolute/witness").parent
        with contextlib.chdir(caller):
            for search, expected in (("only-package", True), ("only-caller", False),
                                     ("", True), ("absent:", True), (str(absolute), True),
                                     ("absent", False)):
                with self.subTest(search=search):
                    if expected:
                        subprocess.run(["witness"], cwd=folder, env={"PATH": search}, check=True)
                        runtime.require_extensions(folder.parent, hint="fixture", path=search)
                    else:
                        with self.assertRaises(FileNotFoundError):
                            subprocess.run(["witness"], cwd=folder, env={"PATH": search}, check=True)
                        with self.assertRaisesRegex(SystemExit, "missing executable"):
                            runtime.require_extensions(folder.parent, hint="fixture", path=search)

    def test_modules_use_runtime_root_relative_paths(self):
        package(self.root, "share/modules", "module.json", "bin/module")
        with self.assertRaisesRegex(SystemExit, "Module sample.*missing executable"):
            runtime.require_modules(self.root)
        binary(self.root / "bin/module")
        runtime.require_modules(self.root)

    def test_incompatible_extension_protocol_fails_before_a_desktop_build(self):
        native = self.root / "native"
        source = native / "src/declarative/protocol/advertised.rs"
        source.parent.mkdir(parents=True)
        source.write_text('pub const PROTOCOL: u32 = 5;\npub const FEATURES: &[&str] = &["supported.v1"];')
        folder = package(self.root)
        (folder / "extension.json").write_text(json.dumps({"command": ["bin/sample"], "protocol": 4}))
        with self.assertRaisesRegex(SystemExit, "protocol differs"):
            runtime.require_extensions(folder.parent, hint="explicit setup", native=native)

    def test_equal_protocol_still_rejects_missing_additive_features(self):
        native = self.root / "native"
        source = native / "src/declarative/protocol/advertised.rs"
        source.parent.mkdir(parents=True)
        source.write_text('pub const PROTOCOL: u32 = 4;\npub const FEATURES: &[&str] = &["supported.v1"];')
        folder = package(self.root)
        binary(folder / "bin/sample")
        manifest = folder / "extension.json"
        spec = {"id": folder.name, "command": ["bin/sample"], "protocol": 4, "required_features": ["future.v1"]}
        manifest.write_text(json.dumps(spec))
        with self.assertRaisesRegex(SystemExit, "unsupported.*future.v1"):
            runtime.require_extensions(folder.parent, hint="explicit setup", native=native)
        spec["required_features"] = ["supported.v1"]
        manifest.write_text(json.dumps(spec))
        runtime.require_extensions(folder.parent, hint="explicit setup", native=native)

    def test_ready_preflight_accepts_named_features_in_the_protocol(self):
        native = self.root / "native"
        source = native / "src/declarative/protocol/advertised.rs"
        source.parent.mkdir(parents=True)
        (native / "src/declarative/protocol.rs").write_text(
            '//! Example: pub const PROTOCOL: u32 = 3;\n'
            '//! Example: pub const FEATURES: &[&str] = &["not.supported"];\n'
        )
        source.write_text(
            '//! Historical example: pub const PROTOCOL: u32 = 2;\n'
            '//! Historical example: pub const FEATURES: &[&str] = &["removed"];\n'
            'pub const PROTOCOL: u32 = 4;\n'
            'pub const PANEL_VISIBILITY: &str = "surfaces.panel.visibility.v1";\n'
            'pub const UNUSED: &str = "future.v1";\n'
            'pub const FEATURES: &[&str] = &["supported.v1", PANEL_VISIBILITY];\n'
        )
        folder = package(self.root)
        binary(folder / "bin/sample")
        (folder / "extension.json").write_text(json.dumps({
            "id": folder.name, "command": ["bin/sample"], "protocol": 4,
            "required_features": ["surfaces.panel.visibility.v1"],
        }))
        runtime.require_extensions(folder.parent, hint="explicit setup", native=native)
        self.assertEqual(runtime.desktop_compatibility(native)["desktop_features"],
                         ["supported.v1", "surfaces.panel.visibility.v1"])


    def test_ready_preflight_reuses_each_manifest_and_keeps_feature_precedence(self):
        native = self.root / "native"
        source = native / "src/declarative/protocol/advertised.rs"
        source.parent.mkdir(parents=True)
        source.write_text('pub const PROTOCOL: u32 = 4;\npub const FEATURES: &[&str] = &["supported.v1"];')
        first = package(self.root)
        second = first.with_name("z-last")
        second.mkdir()
        for folder in (first, second):
            (folder / "extension.json").write_text(json.dumps({
                "id": folder.name, "command": ["bin/sample"], "protocol": 4, "required_features": ["supported.v1"],
            }))
            binary(folder / "bin/sample")
        expected = [first / "extension.json", second / "extension.json"]
        reads = []
        read_text = Path.read_text

        def observe(path, *args, **kwargs):
            if path.name == "extension.json":
                reads.append(path)
            return read_text(path, *args, **kwargs)

        with patch.object(Path, "read_text", observe):
            self.assertEqual(runtime.require_extensions(first.parent, hint="fixture", native=native), first.parent)
            self.assertEqual(reads, expected)
            reads.clear()
            runtime.require_extensions(first.parent, hint="fixture")
            self.assertEqual(reads, expected)
        (first / "bin/sample").unlink()
        (second / "extension.json").write_text(json.dumps({
            "id": second.name, "command": ["bin/sample"], "protocol": 4, "required_features": ["future.v1"],
        }))
        with self.assertRaisesRegex(SystemExit, "z-last.*unsupported.*future.v1"):
            runtime.require_extensions(first.parent, hint="fixture", native=native)

    def test_ready_preflight_does_not_import_the_portable_publisher(self):
        native = self.root / "native"
        source = native / "src/declarative/protocol/advertised.rs"
        source.parent.mkdir(parents=True)
        source.write_text('pub const PROTOCOL: u32 = 4;\npub const FEATURES: &[&str] = &["supported.v1"];')
        folder = package(self.root)
        binary(folder / "bin/sample")
        manifest = folder / "extension.json"
        spec = {"id": folder.name, "command": ["bin/sample"], "protocol": 4, "required_features": ["supported.v1"]}
        manifest.write_text(json.dumps(spec))
        with patch.dict(sys.modules, {"portable_state": None}):
            self.assertEqual(
                runtime.require_extensions(folder.parent, hint="fixture", native=native),
                folder.parent,
            )
            spec["required_features"] = ["future.v1"]
            manifest.write_text(json.dumps(spec))
            with self.assertRaisesRegex(SystemExit, "unsupported.*future.v1"):
                runtime.require_extensions(folder.parent, hint="fixture", native=native)


class RunTests(unittest.TestCase):
    def setUp(self):
        self.sources = types.ModuleType("sources")
        self.sources.ROOT = Path("/synthetic/desktop")
        self.sources.resolve = Mock(return_value=Path("/synthetic/extensions"))
        self.runtime = types.ModuleType("runtime_paths")
        self.runtime.portable_destination = runtime.portable_destination
        self.runtime.executable = Mock(return_value=Path("/ready/proteus"))
        self.runtime.require_extensions = Mock()
        self.runtime.require_modules = Mock()
        with patch.dict(sys.modules, {"sources": self.sources, "runtime_paths": self.runtime}):
            self.runner = load("run")
        self.prepare = patch.object(self.runner, "prepare_desktop",
                                    side_effect=lambda root, **options: dict(options["environ"], ZIG="/prepared/zig")).start()
        self.run = patch.object(self.runner.subprocess, "run").start()
        self.call = patch.object(self.runner.subprocess, "call", return_value=0).start()
        self.addCleanup(patch.stopall)
        patch.dict(os.environ, {"PATH": "/synthetic/bin"}, clear=True).start()
        # Use a managed redirect so unittest's following tests keep their stderr.
        self.redirect = contextlib.redirect_stderr(io.StringIO())
        self.redirect.__enter__()
        self.addCleanup(self.redirect.__exit__, None, None, None)

    def test_import_has_no_execution(self):
        self.prepare.assert_not_called()
        self.sources.resolve.assert_not_called()
        self.runtime.require_extensions.assert_not_called()
        self.run.assert_not_called()
        self.call.assert_not_called()

    def test_default_builds_desktop_only_with_ready_runtime(self):
        self.assertEqual(self.runner.main(["/workspace", "--config", "profile"]), 0)
        self.run.assert_not_called()
        self.sources.resolve.assert_not_called()
        base = Path("/synthetic/desktop/build/Proteus-Forge")
        self.runtime.require_modules.assert_called_once_with(
            base, path=os.pathsep.join(("/ready", str(base / "bin"), "/synthetic/bin")),
        )
        call = self.call.call_args
        self.assertEqual(call.args[0], ["cargo", "run", "--locked", "-p", "proteus-native", "--", "/workspace", "--config", "profile"])
        self.assertEqual(call.kwargs["env"]["PROTEUS_BIN"], "/ready/proteus")
        self.assertEqual(call.kwargs["env"]["PROTEUS_EXTENSIONS_DIR"], str(base / "share/extensions"))
        self.assertEqual(call.kwargs["env"]["ZIG"], "/prepared/zig")
        self.prepare.assert_called_once()
        self.assertTrue(call.kwargs["env"]["PATH"].startswith(f"{base / 'bin'}:"))

    def test_origin_does_not_require_local_backend_or_modules(self):
        self.runner.main(["--base", "/ready", "--", "--origin", "http://localhost:1", "--token", "fixture"])
        self.runtime.executable.assert_not_called()
        self.runtime.require_modules.assert_not_called()
        self.runtime.require_extensions.assert_called_once()
        self.assertEqual(self.call.call_args.args[0][-4:], ["--origin", "http://localhost:1", "--token", "fixture"])

    def test_codex_does_not_require_core_or_modules(self):
        self.runner.main(["/workspace", "--agent", "codex"])
        self.runtime.executable.assert_not_called()
        self.runtime.require_modules.assert_not_called()
        self.runtime.require_extensions.assert_called_once()
        self.assertEqual(self.call.call_args.args[0][-2:], ["--agent", "codex"])

    def test_codex_runner_leaves_native_discovery_to_desktop(self):
        with tempfile.TemporaryDirectory(prefix="codex runner ") as temporary:
            binary(Path(temporary) / ".npm-global/bin/codex")
            os.environ["HOME"] = temporary
            self.runner.main(["--agent", "codex"])
        environment = self.call.call_args.kwargs["env"]
        self.assertEqual(environment["HOME"], temporary)
        self.assertNotIn("PROTEUS_CODEX_EXECUTABLE", environment)
        self.assertEqual(environment["PATH"], "/synthetic/desktop/build/Proteus-Forge/bin:/synthetic/bin")

    def test_codex_runner_preserves_explicit_executable(self):
        os.environ["PROTEUS_CODEX_EXECUTABLE"] = "/missing/custom codex"
        self.runner.main(["--agent", "codex"])
        self.assertEqual(self.call.call_args.kwargs["env"]["PROTEUS_CODEX_EXECUTABLE"], "/missing/custom codex")

    def test_overrides_and_explicit_extension_build(self):
        os.environ.update(PROTEUS_BIN="/custom/proteus", PROTEUS_EXTENSIONS_DIR="/custom/extensions")
        self.runner.main(["--base", "/ready"])
        self.runtime.executable.assert_called_once_with("/custom/proteus", path="/ready/bin:/synthetic/bin")
        self.assertEqual(self.runtime.require_extensions.call_args.args[0], Path("/custom/extensions"))
        self.runner.main(["--build-extensions", "--base", "/ready", "/workspace"])
        self.sources.resolve.assert_called_once_with("extensions")
        self.run.assert_called_once()
        self.assertEqual(self.call.call_args.kwargs["env"]["PROTEUS_EXTENSIONS_DIR"], "/synthetic/extensions/packages")

    def test_version_does_not_drop_an_explicit_extension_build(self):
        self.runner.main(["--build-extensions", "--version"])
        self.sources.resolve.assert_called_once_with("extensions")
        self.run.assert_called_once()
        self.assertEqual(self.call.call_args.args[0][-2:], ["--", "--version"])

    def test_missing_ready_runtime_never_runs_cargo(self):
        self.runtime.executable.return_value = None
        with self.assertRaisesRegex(SystemExit, "ready backend"):
            self.runner.main([])
        self.call.assert_not_called()
        self.run.assert_not_called()
        self.runtime.require_extensions.assert_not_called()
        self.prepare.assert_not_called()

    def test_missing_ready_extensions_never_runs_cargo(self):
        self.runtime.require_extensions.side_effect = SystemExit("missing extension executable")
        with self.assertRaisesRegex(SystemExit, "missing extension"):
            self.runner.main([])
        self.call.assert_not_called()
        self.run.assert_not_called()
        self.prepare.assert_not_called()

    def test_toolchain_failure_never_runs_cargo(self):
        self.prepare.side_effect = RuntimeError("missing pinned Zig")
        with self.assertRaisesRegex(RuntimeError, "missing pinned Zig"):
            self.runner.main(["--agent", "codex"])
        self.call.assert_not_called()

    def test_argument_prefixes_are_forwarded_without_selecting_other_runtime_or_building(self):
        args = ["/workspace", "--build", "--bas=/other", "--config", "profile"]
        self.assertEqual(self.runner.main(args), 0)
        self.sources.resolve.assert_not_called()
        self.run.assert_not_called()
        self.runtime.require_extensions.assert_called_once()
        self.assertEqual(self.runtime.require_extensions.call_args.args[0],
                         Path("/synthetic/desktop/build/Proteus-Forge/share/extensions"))
        self.assertEqual(self.call.call_args.args[0],
                         ["cargo", "run", "--locked", "-p", "proteus-native", "--", *args])

    def test_wrapper_flags_after_delimiter_are_application_arguments(self):
        self.runner.main(["--", "--build-extensions", "--base", "/other"])
        self.sources.resolve.assert_not_called()
        self.assertEqual(self.call.call_args.args[0][-3:], ["--build-extensions", "--base", "/other"])


class RunCliTests(unittest.TestCase):
    """Run the launcher and its real file checks, but never build or launch Core."""

    @classmethod
    def setUpClass(cls):
        # These sources are read-only. All manifests, traces, PATH and HOME
        # used at runtime remain private to each test case.
        temporary = tempfile.TemporaryDirectory(prefix="proteus launcher ")
        cls.addClassCleanup(temporary.cleanup)
        native = Path(temporary.name) / "desktop"
        scripts = native / "scripts"
        scripts.mkdir(parents=True)
        for name in ("run", "sources", "runtime_paths", "desktop_toolchain",
                     "terminal_toolchain", "extension_packages"):
            shutil.copyfile(HERE / f"{name}.py", scripts / f"{name}.py")
        cls.launcher = scripts / "run.py"
        # Keep toolchain selection real, without a Ghostty download or build.
        (native / "Cargo.toml").write_text('[package]\nname = "proteus-native"\n')
        protocol = native / "src/declarative/protocol/advertised.rs"
        protocol.parent.mkdir(parents=True)
        shutil.copyfile(HERE.parent / "src/declarative/protocol/advertised.rs", protocol)
        cls.protocol = runtime.desktop_compatibility(native)["desktop_protocol"]

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="proteus runner ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.base = self.root / "base"
        self.trace = self.root / "cargo.txt"
        self.commands = self.root / "commands"
        extension = package(self.root, "extensions")
        binary(extension / "bin/sample")
        self.extension_manifest = extension / "extension.json"
        self.extension_manifest.write_text(json.dumps({
            "id": extension.name, "protocol": self.protocol, "command": ["bin/sample"],
        }))
        cargo = binary(self.commands / "cargo")
        cargo.write_text('#!/bin/sh\nprintf "%s\\n" "$PROTEUS_BIN" "$PROTEUS_EXTENSIONS_DIR" "$PATH" "$@" > "$TRACE"\n')

    def invoke(self, override=None, args=(), *, extensions_dir=None):
        self.trace.unlink(missing_ok=True)
        environment = {
            "HOME": str(self.root),
            "PATH": str(self.commands),
            "TRACE": str(self.trace),
            "PYTHONDONTWRITEBYTECODE": "1",
            "PROTEUS_EXTENSIONS_DIR": str(self.root / "extensions"),
        }
        if extensions_dir is not None:
            environment["PROTEUS_EXTENSIONS_DIR"] = extensions_dir
        if override is not None:
            environment["PROTEUS_BIN"] = str(override)
        return subprocess.run([sys.executable, self.launcher, "--base", self.base, *args],
                              cwd=self.root, env=environment, capture_output=True,
                              text=True, timeout=10)

    def assert_reached_cargo(self, result, backend, *application):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            str(backend), str(self.root / "extensions"),
            os.pathsep.join(map(str, (self.base / "bin", self.commands))),
            "run", "--locked", "-p", "proteus-native", "--", *application,
        ])

    def assert_blocked(self, result, message):
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(message, result.stderr)
        self.assertFalse(self.trace.exists())

    def test_empty_extensions_override_does_not_select_the_current_directory(self):
        backend = binary(self.root / "installed/bin/proteus")
        package = self.extension_manifest.parent
        shutil.copytree(package, self.root / package.name)

        explicit = self.invoke(backend, extensions_dir=".")
        self.assertEqual(explicit.returncode, 0, explicit.stderr)
        self.assertEqual(self.trace.read_text().splitlines()[1], str(self.root))
        self.assert_blocked(self.invoke(backend, extensions_dir=""), "PROTEUS_EXTENSIONS_DIR is empty")

    def test_standalone_native_version_does_not_require_a_ready_runtime(self):
        self.extension_manifest.unlink()
        missing = self.root / "unavailable backend"
        for arguments in (("--version",), ("--", "-V")):
            with self.subTest(arguments=arguments):
                result = self.invoke(missing, arguments)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.trace.read_text().splitlines(), [
                    str(missing), str(self.root / "extensions"), str(self.commands),
                    "run", "--locked", "-p", "proteus-native", "--", arguments[-1],
                ])
        for arguments in (("/workspace", "--version"), ("--config", "-V"), ("-V", "--version")):
            with self.subTest(arguments=arguments):
                self.assert_blocked(self.invoke(missing, arguments), "Ready Proteus backend not found")

    def test_explicit_backend_checks_only_its_own_packaged_modules(self):
        package(self.base, "share/modules", "module.json", "bin/missing-base-module")
        for layout in ("bin/proteus", "proteus"):
            with self.subTest(layout=layout):
                root = self.root / layout.replace("/", "-")
                backend = binary(root / layout)
                package(root, "share/modules", "module.json", "bin/selected-module")
                binary(root / "bin/selected-module")
                self.assert_reached_cargo(self.invoke(backend, ("/workspace", "--config", "profile")),
                                     backend, "/workspace", "--config", "profile")

    def test_bare_module_commands_follow_the_launched_backend_search_path(self):
        base_backend = binary(self.base / "bin/proteus")
        base_worker = binary(self.base / "bin/proteus-fixture-module")
        package(self.base, "share/modules", "module.json", base_worker.name)
        external = self.root / "installed"
        external_backend = binary(external / "bin/proteus")
        external_worker = binary(external / "bin/proteus-external-fixture-module")
        package(external, "share/modules", "module.json", external_worker.name)
        for override, backend, worker in (
            (None, base_backend, base_worker),
            ("proteus", base_backend, base_worker),
            (external_backend, external_backend, external_worker),
        ):
            with self.subTest(override=override):
                self.assert_reached_cargo(self.invoke(override), backend)
                worker.chmod(0o644)
                self.assert_blocked(self.invoke(override), f"missing executable {worker.name}")
                worker.chmod(0o755)
        external_worker.unlink()
        self.assert_blocked(self.invoke(external_backend), f"missing executable {external_worker.name}")

    @unittest.skipUnless(os.name == "posix", "native backend PATH assembly is Unix-specific")
    def test_backend_directory_containing_path_separator_is_rejected(self):
        external = self.root / f"installed{os.pathsep}with-separator"
        backend = binary(external / "bin/proteus")
        package(external, "share/modules", "module.json", "bin/proteus-fixture-module")
        binary(external / "bin/proteus-fixture-module")
        self.assert_blocked(self.invoke(backend), "Cannot add backend directory to PATH")

    def test_broken_selected_inventory_is_not_replaced_by_a_healthy_base(self):
        package(self.base, "share/modules", "module.json", "bin/base-module")
        binary(self.base / "bin/base-module")
        for case, expected in (("missing-binary", "missing executable bin/selected-module"),
                               ("bad-manifest", "Module sample:"),
                               ("empty", "No ready module metadata"),
                               ("dangling", "No ready module metadata")):
            with self.subTest(case=case):
                root = self.root / case
                backend = binary(root / "bin/proteus")
                modules = root / "share/modules"
                if case == "empty":
                    modules.mkdir(parents=True)
                elif case == "dangling":
                    modules.parent.mkdir(parents=True)
                    modules.symlink_to(root / "absent")
                else:
                    folder = package(root, "share/modules", "module.json", "bin/selected-module")
                    if case == "bad-manifest":
                        (folder / "module.json").write_text("{")
                self.assert_blocked(self.invoke(backend), expected)

    def test_independently_installed_wrapper_needs_no_base_metadata(self):
        backend = binary(self.root / "installed/bin/proteus")
        self.assert_reached_cargo(self.invoke(backend), backend)

    def test_base_symlink_and_its_canonical_alias_keep_the_base_module_check(self):
        backend = binary(self.root / "installed/bin/proteus")
        alias = self.base / "bin/proteus"
        alias.parent.mkdir(parents=True)
        alias.symlink_to(backend)
        package(self.base, "share/modules", "module.json", "bin/missing-base-module")
        for override in (None, alias, backend, "proteus"):
            with self.subTest(override=override):
                self.assert_blocked(self.invoke(override), "missing executable bin/missing-base-module")
        binary(self.base / "bin/missing-base-module")
        self.assert_reached_cargo(self.invoke(), backend)

    def test_attached_and_codex_paths_do_not_check_a_local_backend(self):
        missing = self.root / "not-installed"
        for arguments in (("--", "--origin", "http://127.0.0.1:1", "--token", "fixture"),
                          ("--agent", "codex")):
            with self.subTest(arguments=arguments):
                native_args = arguments[1:] if arguments[0] == "--" else arguments
                self.assert_reached_cargo(self.invoke(missing, arguments), missing, *native_args)

    def test_backend_check_uses_the_last_agent_and_consumes_option_values(self):
        missing = self.root / "not-installed"
        for arguments in (("--agent", "codex", "--agent", "proteus"),
                          ("--config", "--origin")):
            with self.subTest(arguments=arguments):
                self.assert_blocked(self.invoke(missing, arguments), "Ready Proteus backend not found")
        arguments = ("--agent", "proteus", "--agent", "codex")
        self.assert_reached_cargo(self.invoke(missing, arguments), missing, *arguments)

    def test_duplicate_required_feature_blocks_development_launcher(self):
        backend = binary(self.root / "installed/bin/proteus")
        feature = "widgets.steps.state.v1"
        spec = {
            "id": self.extension_manifest.parent.name, "protocol": self.protocol,
            "command": ["bin/sample"], "required_features": [feature],
        }
        self.extension_manifest.write_text(json.dumps(spec))
        self.assert_reached_cargo(self.invoke(backend), backend)
        spec["required_features"].append(feature)
        self.extension_manifest.write_text(json.dumps(spec))
        self.assert_blocked(self.invoke(backend), "Extension sample: required_features must not contain duplicate entries")

    def test_catalog_manifest_requires_its_installed_id_directory(self):
        example = HERE.parent / "examples/catalog/client/demo/extension.json"
        raw = example.read_bytes()
        identity = json.loads(raw)["id"]
        backend = binary(self.root / "installed/bin/proteus")
        binary(self.commands / "python3")
        prepared = self.extension_manifest.parent.with_name(example.parent.name)
        self.extension_manifest.parent.rename(prepared)
        (prepared / "extension.json").write_bytes(raw)
        runtime.require_extensions(prepared.parent, hint="prepared fixture", path=str(self.commands))
        self.assert_blocked(self.invoke(backend), f"manifest id {identity!r} does not match installed folder {prepared.name!r}")
        prepared.rename(prepared.with_name(identity))
        self.assert_reached_cargo(self.invoke(backend), backend)

    def test_malformed_extension_is_reported_before_cargo_with_package_name(self):
        backend = binary(self.root / "installed/bin/proteus")
        for contents in ("{", "[]", '{"required_features":[[]]}'):
            with self.subTest(contents=contents):
                self.extension_manifest.write_text(contents)
                result = self.invoke(backend)
                self.assert_blocked(result, "Extension sample:")
                self.assertNotIn("Traceback", result.stderr)

    def test_external_backend_does_not_bypass_extension_compatibility(self):
        backend = binary(self.root / "installed/bin/proteus")
        self.extension_manifest.write_text(json.dumps({
            "protocol": self.protocol + 1, "command": ["bin/sample"],
        }))
        self.assert_blocked(self.invoke(backend), "protocol differs")

    def test_malformed_extension_protocol_is_rejected_before_build(self):
        backend = binary(self.root / "installed/bin/proteus")
        for value in ("4.0", "4e0", "true", "null", "-1", "4294967296", '"4"'):
            with self.subTest(protocol=value):
                self.extension_manifest.write_text(
                    '{"protocol":' + value + ',"command":["bin/sample"]}',
                )
                self.assert_blocked(self.invoke(backend), "Extension sample: protocol must be an unsigned 32-bit JSON integer")
        for value in (0, 4294967295):
            with self.subTest(valid_but_incompatible=value):
                self.extension_manifest.write_text(json.dumps({
                    "protocol": value, "command": ["bin/sample"],
                }))
                self.assert_blocked(self.invoke(backend), "protocol differs")
        self.extension_manifest.write_text(json.dumps({
            "id": self.extension_manifest.parent.name, "protocol": self.protocol, "command": ["bin/sample"],
        }))
        self.assert_reached_cargo(self.invoke(backend), backend)



if __name__ == "__main__":
    unittest.main()

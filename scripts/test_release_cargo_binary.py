"""Stdlib-only regression tests; no Cargo, npm, builds or product binaries run."""

import contextlib
from functools import cached_property
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import types
import unittest
from unittest.mock import MagicMock, Mock, call, patch

from _fixture_source import load_file, write_advertised_protocol
from _fixture_source import write_text_fixture

SCRIPTS = Path(__file__).resolve().parent


cargo_binary = load_file("cargo_binary", SCRIPTS / "cargo_binary.py")


class CargoBinaryTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="portable artifact tests ")))
        self.cwd = self.root / "checkout with spaces"
        self.cwd.mkdir()
        self.manifest = self.cwd / "crates/core/Cargo.toml"
        self.manifest.parent.mkdir(parents=True)
        self.manifest.write_text("# inert fixture\n")
        self.output = self.root / "cache with spaces/x86_64-target/release/proteus"
        self.output.parent.mkdir(parents=True)
        self.output.write_text("inert fixture, never executed\n")

    def artifact(self, **changes):
        record = {
            "reason": "compiler-artifact",
            "package_id": "path+file:///inert#proteus-core@0.1.0",
            "manifest_path": str(self.manifest),
            "target": {"name": "proteus", "kind": ["bin"]},
            "profile": {"test": False},
            "executable": str(self.output),
            "fresh": False,
        }
        record.update(changes)
        return record

    def invoke(self, records, status=0, raw=None, finished=True):
        if finished:
            records = [*records, {"reason": "build-finished", "success": True}]
        stdout = raw if raw is not None else "\n".join(map(json.dumps, records)) + "\n"
        process = MagicMock()
        process.__enter__.return_value = process
        process.stdout = io.StringIO(stdout, newline=None)
        process.wait.return_value = status
        self.run = Mock(return_value=process)
        self.stderr = io.StringIO()
        with patch.object(cargo_binary.subprocess, "Popen", self.run):
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(self.stderr):
                return cargo_binary.build_binary(
                    self.cwd, "proteus-core", "proteus", ["--release"], self.manifest,
                )

    def test_exact_artifact_path_not_stale_default_target(self):
        stale = self.cwd / "target/release/proteus"
        stale.parent.mkdir(parents=True)
        stale.write_text("stale, never executed")
        self.assertEqual(self.invoke([self.artifact()]), self.output)
        self.assertEqual(stale.read_text(), "stale, never executed")

    def test_fresh_artifact_is_valid(self):
        self.assertEqual(self.invoke([self.artifact(fresh=True)]), self.output)

    def test_relative_artifact_paths_use_cargo_cwd(self):
        output = self.cwd / "relative cache/release/proteus"
        output.parent.mkdir(parents=True)
        output.write_text("inert")
        self.assertEqual(self.invoke([self.artifact(
            manifest_path="crates/core/Cargo.toml",
            executable="relative cache/release/proteus",
        )]), output)

    def test_target_environment_and_release_flags_are_preserved(self):
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": "cache with spaces"}):
            self.invoke([self.artifact()])
            self.assertEqual(os.environ["CARGO_TARGET_DIR"], "cache with spaces")
        args, kwargs = self.run.call_args
        self.assertEqual(args[0], [
            "cargo", "build", "--locked", "--release", "-p", "proteus-core",
            "--bin", "proteus", "--message-format=json-render-diagnostics",
        ])
        self.assertEqual(kwargs, {
            "cwd": self.cwd, "stdout": subprocess.PIPE, "encoding": "utf-8",
        })

    def test_pipe_interruption_kills_and_reaps_cargo(self):
        class Interrupted:
            def __iter__(self):
                raise KeyboardInterrupt()

        process = MagicMock()
        process.__enter__.return_value = process
        process.stdout = Interrupted()
        with patch.object(cargo_binary.subprocess, "Popen", return_value=process):
            with self.assertRaises(KeyboardInterrupt):
                cargo_binary.build_binary(self.cwd, "proteus-core", "proteus", ["--release"], self.manifest)
        process.kill.assert_called_once_with()
        process.wait.assert_called_once_with()

    def test_lone_carriage_return_keeps_existing_translation(self):
        raw = "\r".join(map(json.dumps, [self.artifact(), {"reason": "build-finished", "success": True}]))
        self.assertEqual(self.invoke([], raw=raw), self.output)

    def test_wrong_package_same_binary_name_rejected(self):
        with self.assertRaisesRegex(SystemExit, "exactly one"):
            self.invoke([self.artifact(
                package_id="path+file:///other#other-package@0.1.0",
                manifest_path=str(self.cwd / "other/Cargo.toml"),
            )])

    def test_wrong_name_kind_or_test_artifact_rejected(self):
        changes = [
            {"target": {"name": "another", "kind": ["bin"]}},
            {"target": {"name": "proteus", "kind": ["lib"]}},
            {"target": {"name": "proteus", "kind": ["custom-build"]}},
            {"profile": {"test": True}},
        ]
        for change in changes:
            with self.subTest(change=change), self.assertRaisesRegex(SystemExit, "exactly one"):
                self.invoke([self.artifact(**change)])

    def test_unrelated_artifact_does_not_override_selected_binary(self):
        wrong = self.artifact(manifest_path=str(self.cwd / "other/Cargo.toml"))
        self.assertEqual(self.invoke([wrong, self.artifact(), wrong]), self.output)

    def test_missing_or_empty_executable_rejected(self):
        for executable in (None, "", 42):
            with self.subTest(executable=executable), self.assertRaisesRegex(SystemExit, "exactly one"):
                self.invoke([self.artifact(executable=executable)])

    def test_no_artifact_rejected(self):
        with self.assertRaisesRegex(SystemExit, "exactly one"):
            self.invoke([{"reason": "build-finished", "success": True}])

    def test_duplicate_artifacts_rejected_even_if_identical(self):
        with self.assertRaisesRegex(SystemExit, "exactly one"):
            self.invoke([self.artifact(), self.artifact()])

    def test_missing_output_rejected(self):
        self.output.unlink()
        with self.assertRaisesRegex(SystemExit, "does not exist"):
            self.invoke([self.artifact()])

    def test_directory_output_rejected(self):
        self.output.unlink()
        self.output.mkdir()
        with self.assertRaisesRegex(SystemExit, "does not exist"):
            self.invoke([self.artifact()])

    def test_nonzero_exit_rejected_even_with_existing_artifact(self):
        diagnostics = {"reason": "compiler-message", "message": {"rendered": "error: test fixture\n"}}
        with self.assertRaises(subprocess.CalledProcessError) as caught:
            self.invoke([diagnostics, self.artifact()], status=101)
        self.assertEqual(caught.exception.returncode, 101)
        self.assertIn("error: test fixture", self.stderr.getvalue())

    def test_diagnostics_forwarded_on_success(self):
        diagnostic = {"reason": "compiler-message", "message": {"rendered": "warning: test fixture\n"}}
        self.assertEqual(self.invoke([diagnostic, self.artifact()]), self.output)
        self.assertEqual(self.stderr.getvalue(), "warning: test fixture\n")

    def test_diagnostic_unicode_separators_are_not_cargo_record_boundaries(self):
        # Cargo emits these characters as UTF-8, not as line endings.
        separators = "\u0085\u2028\u2029"
        for padding in ("", "x" * (192 * 1024)):
            with self.subTest(length=len(padding)):
                warning = f"warning: {padding}{separators}\n"
                records = [
                    {"reason": "compiler-message", "message": {"rendered": warning}},
                    self.artifact(),
                    {"reason": "build-finished", "success": True},
                ]
                stdout = "\r\n".join(json.dumps(record, ensure_ascii=False) for record in records)
                self.assertEqual(self.invoke([], raw=stdout), self.output)
                self.assertEqual(self.stderr.getvalue(), warning)

    def test_malformed_stdout_is_forwarded_and_rejected(self):
        with self.assertRaisesRegex(SystemExit, "exactly one"):
            self.invoke([], raw="not JSON\n" + json.dumps(self.artifact()) + "\n")
        self.assertIn("not JSON", self.stderr.getvalue())

    def test_malformed_messages_fail_closed_without_masking_cargo_exit(self):
        cases = [
            [],
            {"reason": "compiler-message", "message": []},
            {"reason": "compiler-message", "message": {"rendered": 123}},
            self.artifact(target=[]),
            self.artifact(profile=[]),
        ]
        for malformed in cases:
            with self.subTest(malformed=malformed), self.assertRaisesRegex(SystemExit, "exactly one"):
                self.invoke([malformed, self.artifact()])
            with self.subTest(status=101, malformed=malformed), self.assertRaises(subprocess.CalledProcessError):
                self.invoke([malformed, self.artifact()], status=101)

    def test_unsuccessful_build_finished_rejected_even_if_exit_zero(self):
        with self.assertRaisesRegex(SystemExit, "exactly one"):
            self.invoke([self.artifact(), {"reason": "build-finished", "success": False}], finished=False)

    def test_missing_build_finished_rejected(self):
        with self.assertRaisesRegex(SystemExit, "exactly one"):
            self.invoke([self.artifact()], finished=False)

    def test_duplicate_build_finished_rejected(self):
        with self.assertRaisesRegex(SystemExit, "exactly one"):
            self.invoke([self.artifact(), {"reason": "build-finished", "success": True}])

    def test_build_finished_success_must_be_boolean_true(self):
        for value in (None, 1, 0, "true", "false", {}, []):
            with self.subTest(value=value), self.assertRaisesRegex(SystemExit, "exactly one"):
                self.invoke([self.artifact(), {"reason": "build-finished", "success": value}], finished=False)


def portable_module():
    # Import real packaging helpers. Every compiler/process call is mocked by tests.
    with patch.dict(sys.path_importer_cache, {}):
        return load_file("portable_under_test", SCRIPTS / "portable.py")


class PortableSelectionTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="portable scope tests ")))
        self.native = self.root / "desktop"
        self.native.mkdir()
        write_advertised_protocol(self.native, 4)
        self.portable = portable_module()
        self.portable.NATIVE = self.native
        self.portable.BUILD = self.native / "build"
        self.portable.PORTABLE = self.portable.BUILD / "Proteus"
        self.client = self.root / "desktop executable"
        self.client.write_text("new desktop")
        self.resolved = []
        self.built = []
        self.executed = []
        for name in ("source_resolver", "limit", "build_binary", "prepare_desktop", "prepare_tui", "run", "install_file",
                     "install_component_notices", "assemble_modules", "require_node", "source_record", "version"):
            setattr(self, name, self.enterContext(patch.object(self.portable, name)))
        self.resolve = Mock(side_effect=self.fake_resolve)
        self.source_resolver.return_value = self.resolve
        self.build_binary.side_effect = self.fake_build
        self.prepare_desktop.side_effect = lambda root, flags, env: {
            **(os.environ if env is None else env), "ZIG": "/prepared/zig",
        }
        self.prepare_tui.side_effect = lambda desktop, source, build, env: (source / "packages/cli-rs", {
            **(os.environ if env is None else env), "OPENTUI_LIB_DIR": str(source / "native"),
        })
        self.install_component_notices.side_effect = self.notices
        self.run.side_effect = self.fake_run
        self.install_file.side_effect = self.copy_file
        self.version.return_value = "9.0.0"
        self.source_record.side_effect = lambda name, root: {"commit": "current-" + name}

    @cached_property
    def base(self):
        ready = self.root / "ready base"
        self.seed(ready)
        return ready

    def seed(self, base):
        files = ("bin/proteus", "bin/proteus-native", "bin/old-module", "proteus-native",
                 "install-shortcut", "share/system_proxy.py", "share/settings-migration.py", "share/icons/icon",
                 "share/configs/profile", "share/extensions/old/bin/ext")
        for name in files:
            executable = (name.startswith("bin/") or "/bin/" in name
                          or name in ("proteus-native", "install-shortcut"))
            write_text_fixture(base / name, "old " + name, executable=executable)
        # Old, otherwise complete bundle, built before Core included the TUI.
        names = [self.portable.SOURCE_NAMES[c] for c in self.portable.COMPONENTS]
        for name in names:
            path = base / "share/licenses" / name / "LICENSE"
            path.parent.mkdir(parents=True)
            path.write_text("old license " + name)
        self.write_json(base / "share/extensions/old/extension.json",
                        {"id": "old", "protocol": 4, "command": ["bin/ext"]})
        self.write_json(base / "share/modules/old/module.json", {"command": ["bin/old-module"]})
        self.write_json(base / "share/release-sources.json", {
            "version": "1.2.3", "desktop_protocol": 4, "desktop_features": [], "sources": {name: {"commit": "old-" + name}
                                                 for name in names},
        })

    @staticmethod
    def write_json(path, record):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(record))

    def copy_file(self, source, target, executable=False):
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(source.read_bytes() if source.is_file() else b"new desktop asset")
        if executable:
            target.chmod(0o755)

    def fake_resolve(self, name):
        self.resolved.append(name)
        root = self.root / name
        if name == "extensions" and not (root / "packages/new/extension.json").exists():
            self.write_json(root / "packages/new/extension.json", {"protocol": 4})
        return root

    def notices(self, stage, name, root):
        from component_names import TUI_AUDIO_LICENSE
        dest = stage / "share/licenses" / name
        dest.mkdir(parents=True, exist_ok=True)
        (dest / "LICENSE").write_text("fixture notice")
        if name == "Proteus-tui":
            self.copy_file(root / TUI_AUDIO_LICENSE, dest / TUI_AUDIO_LICENSE)

    def fake_build(self, root, package, binary, flags, manifest, *, environ=None):
        self.built.append((package, flags))
        if package == "proteus-native":
            self.assertEqual(environ["ZIG"], "/prepared/zig")
        if "--release" in flags:
            self.assertEqual(environ["CARGO_PROFILE_RELEASE_STRIP"], "none")
        return self.client

    def fake_run(self, command, cwd, *, env=None):
        if env is not None:
            self.assertEqual(env["CARGO_PROFILE_RELEASE_STRIP"], "none")
        self.executed.append((command, cwd))
        destination = Path(command[command.index("--bundle") + 1])
        if cwd.name == "extensions":
            self.write_json(destination / "new/extension.json", {"id": "new", "protocol": 4, "command": ["bin/ext"]})
            path = destination / "new/bin/ext"
        else:
            self.write_json(destination / "share/modules/new/module.json", {"command": ["bin/new-module"]})
            path = destination / "bin/new-module"
        write_text_fixture(path, "new selected binary", executable=True)

    def invoke(self, *args, base=None):
        base = self.base if base is None else base
        with contextlib.redirect_stdout(io.StringIO()):
            self.portable.main(["--base", str(base), "--no-archive", *args])

    def record(self):
        return json.loads((self.portable.PORTABLE / "share/release-sources.json").read_text())

    def test_default_builds_only_desktop_and_preserves_whole_reused_components(self):
        helper = self.base / "share/codex_executable.py"
        helper.parent.mkdir(parents=True, exist_ok=True)
        helper.write_text("# synthetic shared launcher helper\n")
        target = str(self.root / "custom target")
        with patch.dict(os.environ, {"PROTEUS_FORGE_BINARY": "", "CARGO_TARGET_DIR": target}):
            self.invoke()
        self.assertEqual(self.built, [("proteus-native", ["--release"])])
        self.prepare_desktop.assert_called_once()
        root, flags, env = self.prepare_desktop.call_args.args
        self.assertEqual((root, flags), (self.native, ["--release"]))
        self.assertEqual(env["CARGO_PROFILE_RELEASE_STRIP"], "none")
        self.assertEqual(self.build_binary.call_args.kwargs["environ"]["CARGO_TARGET_DIR"], target)
        self.assertEqual(self.resolved, [])
        self.prepare_tui.assert_not_called()
        self.assertFalse((self.portable.PORTABLE / "bin/proteus-tui").exists())
        self.run.assert_not_called()
        self.assemble_modules.assert_not_called()
        self.require_node.assert_not_called()
        for name in ("bin/proteus", "share/extensions/old/bin/ext", "share/extensions/old/extension.json",
                     "share/configs/profile", "share/licenses/Proteus-core/LICENSE", "share/modules/old/module.json"):
            self.assertEqual((self.portable.PORTABLE / name).read_bytes(), (self.base / name).read_bytes())
        record = self.record()
        self.assertEqual(record["sources"]["Proteus-core"]["commit"], "old-Proteus-core")
        self.assertEqual(record["sources"]["Proteus-desktop"]["commit"], "current-Proteus-desktop")
        self.assertEqual(record["build_components"], ["desktop"])
        self.assertEqual(record["build_mode"], "partial")
        self.assertIn("proteus", record["binary_sha256"])
        self.assertFalse((self.portable.PORTABLE / "share/codex_executable.py").exists())
        self.assertTrue(helper.is_file())

    def test_forge_portable_uses_distinct_cargo_targets_for_core_and_desktop(self):
        core = self.root / "harness"
        config = core / "configs/profile"
        config.parent.mkdir(parents=True)
        config.write_text("new Core profile")
        subprocess.run(["git", "init", "-q"], cwd=core, check=True)
        subprocess.run(["git", "add", "configs/profile"], cwd=core, check=True)
        target = self.root / "forge cache"
        with patch.dict(os.environ, {"PROTEUS_FORGE_BINARY": "/fixture/forge",
                                     "CARGO_TARGET_DIR": str(target)}):
            self.invoke("--components", "core", "desktop")
            self.assertEqual(os.environ["CARGO_TARGET_DIR"], str(target))
        self.assertTrue((self.portable.BUILD / "Proteus-Forge" / "bin/proteus-native").is_file())
        self.assertFalse(self.portable.PORTABLE.exists())
        self.assertEqual(
            {build.args[1]: build.kwargs["environ"]["CARGO_TARGET_DIR"]
             for build in self.build_binary.call_args_list if build.args[1] != "proteus-tui"},
            {"proteus-core": str(target / "core"), "proteus-native": str(target)},
        )
        self.prepare_tui.assert_called_once()

    def test_core_refresh_adds_native_frontend_and_reuses_it_offline(self):
        config = self.root / "harness/configs/profile"
        config.parent.mkdir(parents=True)
        config.write_text("Core profile")
        subprocess.run(["git", "init", "-q"], cwd=config.parents[1], check=True)
        subprocess.run(["git", "add", "configs/profile"], cwd=config.parents[1], check=True)
        def split(programs, debug_root):
            programs = {item.name: item for item in programs}
            self.assertEqual(set(programs), {"proteus", "proteus-tui"})
            programs["proteus-tui"].write_bytes(b"stripped client")
            return set(programs.values())
        with patch.object(self.portable, "split_symbols", side_effect=split):
            self.invoke("--components", "core")
        self.assertEqual(self.resolved, ["harness", "tui"])
        self.assertEqual(self.built, [("proteus-core", ["--release"]), ("proteus-tui", ["--release"])])
        workspace = self.root / "tui/packages/cli-rs"
        self.assertEqual(self.build_binary.call_args.args, (
            workspace, "proteus-tui", "proteus-tui", ["--release"], workspace / "crates/cli/Cargo.toml"))
        record = self.record()
        self.assertEqual(record["build_components"], ["core"])
        self.assertEqual(record["sources"]["Proteus-tui"]["commit"], "current-Proteus-tui")
        self.assertEqual(record["binary_sha256"]["proteus-tui"], hashlib.sha256(b"stripped client").hexdigest())
        self.assertEqual(record["module_sdk_source"]["commit"], "old-Proteus-core")
        self.assertFalse((self.base / "bin/proteus-tui").exists())
        for operation in (self.source_resolver, self.prepare_tui, self.build_binary, self.run):
            operation.side_effect = AssertionError("unexpected build or source fetch")
        self.invoke("--reuse-binaries", base=self.portable.PORTABLE)
        self.assertEqual(self.record(), record)
        self.assertEqual((self.portable.PORTABLE / "bin/proteus-tui").read_bytes(), b"stripped client")

    def test_extension_only_never_builds_desktop_or_resolves_core_and_replaces_assets(self):
        self.invoke("--components", "extensions")
        self.prepare_desktop.assert_not_called()
        self.build_binary.assert_not_called()
        self.assertEqual(self.resolved, ["extensions"])
        self.assertEqual(len(self.executed), 1)
        self.assertNotIn("--no-build", self.executed[0][0])
        self.assertFalse((self.portable.PORTABLE / "share/extensions/old").exists())
        self.assertEqual((self.portable.PORTABLE / "bin/proteus-native").read_text(), "old bin/proteus-native")
        self.assertEqual(self.record()["version"], "1.2.3")

    def test_modules_only_copy_sdk_sources_without_core_cargo(self):
        self.invoke("--components", "modules")
        self.prepare_desktop.assert_not_called()
        self.build_binary.assert_not_called()
        self.assertEqual(self.resolved, ["harness", "modules"])
        self.assemble_modules.assert_called_once()
        self.require_node.assert_called_once_with()
        self.assertEqual(self.record()["sources"]["Proteus-core"]["commit"], "old-Proteus-core")
        self.assertEqual(self.record()["module_sdk_source"]["commit"], "current-Proteus-core")
        self.assertFalse((self.portable.PORTABLE / "bin/old-module").exists())
        self.assertFalse((self.portable.PORTABLE / "share/modules/old").exists())

    def test_modules_failure_log_distinguishes_workers_from_hook_sdk(self):
        error = subprocess.CalledProcessError(23, ["synthetic"])
        # Use the real command logger, but never spawn a build or hook.
        run = portable_module().run
        for phase in ("workers", "hook-sdk"):
            with self.subTest(phase=phase):
                output = io.StringIO()

                with (patch.object(self.portable, "run", run),
                      patch.object(subprocess, "run",
                                   side_effect=error if phase == "workers" else None),
                      patch.object(self.portable, "assemble_modules", side_effect=error),
                      contextlib.redirect_stdout(output),
                      self.assertRaises(subprocess.CalledProcessError) as failure):
                    self.portable.main(["--base", str(self.base), "--components", "modules", "--no-archive"])

                self.assertIs(failure.exception, error)
                self.assertIn("package.py --profile release --bundle", output.getvalue())
                self.assertEqual("Modules: staging hook SDK" in output.getvalue(), phase == "hook-sdk")
                self.assertFalse(self.portable.PORTABLE.exists())

    def test_modules_node_prerequisite_precedes_source_staging_and_build(self):
        original = (self.base / "share/release-sources.json").read_bytes()
        self.require_node.side_effect = SystemExit("Node version fixture")
        self.resolve.side_effect = AssertionError("source resolution before Node prerequisite")
        for selection in (("--components", "modules"), ("--full",)):
            with self.subTest(selection=selection), patch.object(self.portable.shutil, "copytree") as stage:
                with self.assertRaisesRegex(SystemExit, "Node version fixture"):
                    self.invoke(*selection)
                stage.assert_not_called()
                self.assertFalse(list(self.portable.BUILD.glob("Proteus.next-*")))
        self.assertEqual(self.require_node.call_count, 2)
        self.resolve.assert_not_called()
        self.run.assert_not_called()
        self.build_binary.assert_not_called()
        self.assertFalse(self.portable.PORTABLE.exists())
        self.assertEqual((self.base / "share/release-sources.json").read_bytes(), original)

    def test_release_hashes_describe_the_final_stripped_module(self):
        def split(programs, _debug_root):
            only_worker, = programs
            self.assertEqual(only_worker.name, "new-module")
            only_worker.write_bytes(b"stripped")
            return {only_worker}

        with patch.object(self.portable, "split_symbols", side_effect=split):
            self.invoke("--components", "modules")

        worker = self.portable.PORTABLE / "bin/new-module"
        expected = hashlib.sha256(worker.read_bytes()).hexdigest()
        spec = json.loads((self.portable.PORTABLE / "share/modules/new/module.json").read_text())
        self.assertEqual(spec["sha256"], expected)
        self.assertEqual(self.record()["binary_sha256"]["new-module"], expected)

    def test_core_and_modules_record_the_same_selected_core_source_once(self):
        core_root = self.root / "harness"
        config = core_root / "configs/profile"
        config.parent.mkdir(parents=True)
        config.write_text("new Core profile")
        subprocess.run(["git", "init", "-q"], cwd=core_root, check=True)
        subprocess.run(["git", "add", "configs/profile"], cwd=core_root, check=True)
        self.invoke("--components", "core", "modules")
        record = self.record()
        core = self.portable.SOURCE_NAMES["core"]
        self.assertEqual(record["sources"][core], {"commit": "current-Proteus-core"})
        self.assertEqual(record["module_sdk_source"], record["sources"][core])
        self.assertEqual(
            [item for item in self.source_record.call_args_list if item.args[0] == core],
            [call(core, core_root)],
        )

    def seed_package_updates(self):
        path = self.base / "share/release-sources.json"
        record = json.loads(path.read_text())
        record["package_source_overrides"] = {
            group: {"old": {"source": {"commit": "old-package-" + group},
                            "sha256": "old-hash-" + group}}
            for group in ("modules", "extensions")
        }
        record["build_package_updates"] = {
            group: ["old"] for group in ("modules", "extensions")
        }
        record["local_extension_variant"] = {"enabled_additions": ["local-renderer"]}
        self.write_json(path, record)
        return record

    def test_whole_group_replacement_clears_only_selected_package_provenance(self):
        original = self.seed_package_updates()
        for selected, reused in (("modules", "extensions"), ("extensions", "modules")):
            with self.subTest(selected=selected):
                self.invoke("--components", selected)
                record = self.record()
                for key in ("package_source_overrides", "build_package_updates"):
                    self.assertEqual(record[key], {reused: original[key][reused]})
                self.assertEqual(record["local_extension_variant"], original["local_extension_variant"])
                self.assertEqual(record["sources"][self.portable.SOURCE_NAMES[reused]],
                                 original["sources"][self.portable.SOURCE_NAMES[reused]])
                self.assertEqual(json.loads((self.base / "share/release-sources.json").read_text()), original)

    def test_partial_rebuild_preserves_compiler_provenance_for_reused_components(self):
        path = self.base / "share/release-sources.json"
        base = json.loads(path.read_text())
        original = {"forge": "forge previous"}
        current = {"rustc": "fixture rustc", "cargo": "fixture cargo", "forge": "forge current"}
        base["component_build_environment"] = {"extensions": original, "desktop": original}
        self.write_json(path, base)
        with (patch.dict(os.environ, PROTEUS_FORGE_VERSION="forge current"),
              patch("release_metadata.command", side_effect=("fixture rustc", "fixture cargo")) as tools):
            self.invoke("--components", "modules", "extensions")
            self.assertEqual(tools.call_args_list, [call([name, "--version"], self.native)
                                                    for name in ("rustc", "cargo")])
        self.assertEqual(self.record()["component_build_environment"],
                         {"desktop": original, "modules": current, "extensions": current})
        updated = self.record()
        self.write_json(path, updated)
        with (patch.dict(os.environ, PROTEUS_FORGE_VERSION=""),
              patch("release_metadata.command") as tools):
            self.invoke("--components", "extensions")
            tools.assert_not_called()
        self.assertEqual(self.record()["component_build_environment"],
                         {"desktop": original, "modules": current})

    def test_replacing_both_groups_removes_empty_package_provenance_containers(self):
        original = self.seed_package_updates()
        self.invoke("--components", "modules", "extensions")
        record = self.record()
        for key in ("package_source_overrides", "build_package_updates"):
            self.assertNotIn(key, record)
        self.assertEqual(record["local_extension_variant"], original["local_extension_variant"])

    def test_desktop_update_preserves_reused_package_provenance(self):
        original = self.seed_package_updates()
        self.invoke()
        record = self.record()
        for key in ("package_source_overrides", "build_package_updates", "local_extension_variant"):
            self.assertEqual(record[key], original[key])

    def test_reuse_preserves_package_provenance_bytes(self):
        self.seed_package_updates()
        self.invoke("--reuse-binaries")
        self.assertEqual((self.portable.PORTABLE / "share/release-sources.json").read_bytes(),
                         (self.base / "share/release-sources.json").read_bytes())

    def test_reuse_is_exact_copy_no_resolve_build_or_metadata_rewrite(self):
        self.invoke("--reuse-binaries")
        for mock in (self.build_binary, self.prepare_desktop, self.run, self.limit,
                     self.resolve, self.source_record, self.require_node):
            mock.assert_not_called()
        for path in self.base.rglob("*"):
            if path.is_file():
                self.assertEqual(path.read_bytes(), (self.portable.PORTABLE / path.relative_to(self.base)).read_bytes())

    def test_plan_has_no_source_resolution_build_limits_or_base_requirement(self):
        base = self.root / "loop"
        base.symlink_to(base.name)
        for flags in (["--components", "modules"], ["--reuse-binaries"], ["--full"]):
            with self.subTest(flags=flags), contextlib.redirect_stdout(io.StringIO()) as output:
                self.portable.main(["--plan", *flags, "--base", str(base)])
                self.source_resolver.assert_not_called()
                self.assertIn("Base: not used" if flags == ["--full"] else str(base), output.getvalue())
        for mock in (self.build_binary, self.prepare_desktop, self.run, self.resolve, self.limit, self.require_node):
            mock.assert_not_called()
        self.assertFalse(self.portable.BUILD.exists())

    def test_missing_or_incomplete_base_fails_before_build_or_resolution(self):
        for missing in ("share/release-sources.json", "share/extensions/old/bin/ext", "bin/proteus"):
            path = self.base / missing
            data = path.read_bytes()
            path.unlink()
            with self.subTest(missing=missing), self.assertRaisesRegex(SystemExit, "--full"):
                self.invoke()
            path.write_bytes(data)
        self.build_binary.assert_not_called()
        self.resolve.assert_not_called()
        self.limit.assert_not_called()

    def test_protocol_mismatch_requires_explicit_extensions_before_cargo(self):
        self.write_json(self.base / "share/extensions/old/extension.json",
                        {"protocol": 3, "command": ["bin/ext"]})
        with self.assertRaisesRegex(SystemExit, "--components desktop extensions"):
            self.invoke()
        self.build_binary.assert_not_called()
        self.resolve.assert_not_called()

    def test_nonexecutable_ready_component_is_rejected_before_cargo(self):
        (self.base / "bin/proteus").chmod(0o644)
        with self.assertRaisesRegex(SystemExit, "not executable"):
            self.invoke()
        self.build_binary.assert_not_called()
        self.resolve.assert_not_called()

    def test_extension_only_checks_selected_protocol_independently_of_desktop_sources(self):
        self.write_json(self.root / "extensions/packages/new/extension.json", {"protocol": 5})
        with self.assertRaisesRegex(SystemExit, "--components desktop extensions"):
            self.invoke("--components", "extensions")
        self.build_binary.assert_not_called()
        self.run.assert_not_called()

    def test_selected_build_failure_keeps_previous_package(self):
        self.portable.PORTABLE.mkdir(parents=True)
        sentinel = self.portable.PORTABLE / "previous"
        sentinel.write_text("working")
        self.build_binary.side_effect = SystemExit("fake compiler failure")
        with self.assertRaisesRegex(SystemExit, "fake compiler failure"):
            self.invoke()
        self.assertEqual(sentinel.read_text(), "working")
        self.assertEqual(list(self.portable.BUILD.glob("Proteus.next-*")), [])

    def test_full_is_explicit_and_invokes_all_components_without_requiring_base(self):
        # Keep the real selector/installer paths, substitute metadata/config IO only.
        full_record = {"version": "9.0.0", "desktop_protocol": 4, "desktop_features": [],
                       "sources": {name: {"commit": "new"}
                       for name in self.portable.SOURCE_NAMES.values()}}
        def metadata(stage, *roots):
            self.write_json(stage / "share/release-sources.json", full_record)
        def core(stage, root, flags, env):
            self.fake_build(root, "proteus-core", "proteus", flags, root / "Cargo.toml",
                            environ=env)
            self.copy_file(self.client, stage / "bin/proteus", executable=True)
            path = stage / "share/configs/profile"
            path.parent.mkdir(parents=True)
            path.write_text("fresh")
        unused = self.root / "unused-base"
        unused.symlink_to(unused.name)
        with patch.object(self.portable, "install_core", side_effect=core), \
             patch.object(self.portable, "write_manifest", side_effect=metadata):
            self.invoke("--full", base=unused)
        self.assertEqual([name for name, flags in self.built], ["proteus-native", "proteus-core", "proteus-tui"])
        self.assertEqual(self.resolved, ["harness", "modules", "extensions", "tui"])
        self.assertEqual(len(self.executed), 2)
        self.assertNotIn("build_mode", self.record())

    def test_invalid_combinations_and_removed_fast_are_parser_errors(self):
        for flags in (("--full", "--components", "desktop"), ("--full", "--reuse-binaries"),
                      ("--components", "desktop", "--reuse-binaries"),
                      ("--reuse-binaries", "--debug"), ("--fast",), ("--reuse-hosts",),
                      ("--components", "desktop", "desktop")):
            with self.subTest(flags=flags), contextlib.redirect_stderr(io.StringIO()), \
                 self.assertRaises(SystemExit) as caught:
                self.invoke(*flags, base=self.root / "absent")
            self.assertEqual(caught.exception.code, 2)
        self.build_binary.assert_not_called()

    def test_publication_failure_restores_previous_package(self):
        from package_publication import publish
        destination = self.root / "published"
        destination.mkdir()
        (destination / "working").write_text("old")
        stage = self.root / "stage"
        stage.mkdir()
        original = Path.rename
        def rename(path, target):
            if path == stage:
                raise OSError("fake publish failure")
            return original(path, target)
        with patch("package_publication._exchange", return_value=False), \
                patch.object(Path, "rename", rename), self.assertRaisesRegex(OSError, "fake publish"):
            publish(stage, destination)
        self.assertEqual((destination / "working").read_text(), "old")
        self.assertFalse(destination.with_name("published.previous").exists())


    def test_publication_interrupted_after_moving_old_package_restores_it(self):
        import package_publication as publication
        destination, stage = self.root / "published", self.root / "stage"
        destination.mkdir()
        stage.mkdir()
        (destination / "working").write_text("old")
        original = Path.rename

        def interrupt(path, target):
            result = original(path, target)
            if path == destination:
                raise KeyboardInterrupt
            return result

        with patch.object(publication, "_exchange", return_value=False, create=True), \
                patch.object(Path, "rename", interrupt), self.assertRaises(KeyboardInterrupt):
            publication.publish(stage, destination)
        self.assertEqual((destination / "working").read_text(), "old")
        self.assertFalse(self.root.joinpath("published.previous").exists())

    def test_publication_swaps_before_retiring_the_old_tree(self):
        import package_publication as publication
        destination, stage = self.root / "публикация", self.root / "next release"
        for path, label in [(destination, "old"), (stage, "new")]:
            path.mkdir()
            (path / "working").write_text(label)
        exchange = publication._exchange

        def observe(left, right):
            swapped = exchange(left, right)
            if swapped:
                self.assertEqual((right / "working").read_text(), "new")
                self.assertEqual((left / "working").read_text(), "old")
            return swapped

        with patch.object(publication, "_exchange", side_effect=observe) as attempt:
            publication.publish(stage, destination)
        attempt.assert_called_once_with(stage, destination)
        self.assertEqual((destination / "working").read_text(), "new")
        self.assertFalse(stage.exists())
        self.assertFalse(destination.with_name("публикация.previous").exists())

    def test_offline_core_dependency_error_reaches_portable_cli(self):
        script = self.native / "scripts/portable.py"
        script.parent.mkdir()
        script.write_bytes((SCRIPTS / "portable.py").read_bytes())
        core = self.root / "core source"
        manifest = core / "crates/proteus-core/Cargo.toml"
        manifest.parent.mkdir(parents=True)
        manifest.touch()
        tui = self.root / "tui source"
        marker = tui / "packages/cli-rs/crates/cli/Cargo.toml"
        marker.parent.mkdir(parents=True)
        marker.touch()
        tools = self.root / "inert tools"
        tools.mkdir()
        cargo = tools / "cargo"
        error = "error: failed to resolve a Core dependency in offline mode"
        cargo.write_text(f"#!/bin/sh\nprintf '%s\\n' '{error}' >&2\nexit 101\n")
        cargo.chmod(0o755)
        result = subprocess.run(
            [sys.executable, script, "--components", "core", "--base", self.base],
            cwd=self.root, capture_output=True, text=True, timeout=10,
            env={"PATH": str(tools), "PYTHONPATH": str(SCRIPTS), "HOME": str(self.root),
                 "PROTEUS_HARNESS_SOURCE": str(core), "PROTEUS_TUI_SOURCE": str(tui),
                 "PROTEUS_BUILD_SHARE": "100",
                 "CARGO_NET_OFFLINE": "true", "PYTHONDONTWRITEBYTECODE": "1"},
        )
        self.assertEqual(result.returncode, 101, result.stderr)
        self.assertIn(error, result.stderr)
        self.assertNotIn("Portable:", result.stdout)
        self.assertFalse(self.portable.PORTABLE.exists())
        self.assertEqual(list(self.portable.BUILD.glob("Proteus.next-*")), [])


if __name__ == "__main__":
    unittest.main()

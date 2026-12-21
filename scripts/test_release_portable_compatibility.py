"""Final portable compatibility gate with inert files and synthetic builders."""
import contextlib
import errno
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

import storage_compatibility
from _fixture_source import write_text_fixture as put
from _fixture_source import load_file, portable_fixture, recorded_text_reads, write_advertised_protocol


HERE = Path(__file__).resolve().parent
FEATURE = "documents.active_panes.v1"


class LegacyLauncherProbeTests(unittest.TestCase):
    def test_marker_crosses_read_boundary(self):
        from portable_state import _launcher_seeds_profiles
        with tempfile.TemporaryDirectory() as root:
            launcher = Path(root) / "proteus-native"
            marker = b"--seed-profiles"
            for split in range(len(marker)):
                payload = b"x" * (64 * 1024 - split) + marker
                launcher.write_bytes(payload)
                self.assertTrue(_launcher_seeds_profiles(launcher))
                launcher.write_bytes(payload[:-1])
                self.assertFalse(_launcher_seeds_profiles(launcher))


def forbidden(*args, **kwargs):
    raise AssertionError("Unexpected build, source or command execution")


def desktop_files(stage):
    for name in ("bin/proteus-native", "proteus-native", "install-shortcut"):
        put(stage / name, executable=True)
    put(stage / "share/system_proxy.py")
    put(stage / "share/settings-migration.py")
    put(stage / "share/icons/icon.png")


def core_files(stage):
    put(stage / "bin/proteus", executable=True)
    put(stage / "share/configs/default.config.toml")


def tui_files(stage):
    from component_names import OPENTUI_NOTICE_NAMES, TUI_AUDIO_LICENSE
    put(stage / "bin/proteus-tui", executable=True)
    notices = stage / "share/licenses/Proteus-tui"
    for path in ("LICENSE", TUI_AUDIO_LICENSE, *(f"opentui/{n}" for n in OPENTUI_NOTICE_NAMES)):
        put(notices / path)


def module_files(stage):
    put(stage / "bin/module", executable=True)
    put(stage / "share/modules/sample/module.json", json.dumps({"command": ["bin/module"]}))


def extension_files(folder, protocol=1, required=(), *, name="sample"):
    put(folder / name / "bin/extension", executable=True)
    put(folder / name / "extension.json", json.dumps({
        "id": name, "command": ["bin/extension"], "protocol": protocol, "required_features": list(required),
    }))


def record(state, protocol=1, features=()):
    return {"version": "fixture", "desktop_protocol": protocol, "desktop_features": list(features),
            "sources": {name: {"commit": "synthetic"} for name in state.SOURCE_NAMES.values()}}


def seed(stage, state, protocol=1, features=(), extension_protocol=1, required=()):
    desktop_files(stage)
    core_files(stage)
    tui_files(stage)
    module_files(stage)
    extension_files(stage / "share/extensions", extension_protocol, required)
    for name in state.SOURCE_NAMES.values():
        put(stage / "share/licenses" / name / "LICENSE")
    put(stage / "share/release-sources.json", json.dumps(record(state, protocol, features)))


def snapshot(root):
    return {str(p.relative_to(root)): (p.read_bytes(), p.stat().st_mode)
            for p in root.rglob("*") if p.is_file()}


def shipped_protocols(base):
    return {json.loads(path.read_text())["protocol"]
            for path in (base / "share/extensions").glob("*/extension.json")}


class PortableCompatibilityTests(unittest.TestCase):
    def test_ready_record_checks_each_manifest_once_without_enforcing_compatibility(self):
        base = self.portable.PORTABLE
        second = base / "share/extensions/another"
        put(second / "bin/tool", executable=True)
        put(second / "extension.json", json.dumps({"command": ["bin/tool"], "protocol": 99}))
        with recorded_text_reads(lambda path: path.name in ("extension.json", "module.json"),
                            relative_to=base) as reads:
            saved = self.state.read_record(base)
        self.assertEqual(saved["desktop_protocol"], 1)
        self.assertCountEqual(reads, [
            "share/extensions/another/extension.json",
            "share/extensions/sample/extension.json",
            "share/modules/sample/module.json",
        ])
        with self.assertRaisesRegex(SystemExit, "another protocol"):
            self.state.read_record(base, verify_compatibility=True)

        path = second / "extension.json"
        for invalid in ({"command": ["bin/tool"]},
                        {"command": ["bin/tool"], "protocol": []}):
            path.write_text(json.dumps(invalid))
            with self.assertRaisesRegex(SystemExit, "No complete ready portable"):
                self.state.read_record(base)

    def test_module_refresh_keeps_installed_opencode_runtime_and_removes_old_bundled_files(self):
        stage = self.root / "installed"
        worker = stage / "share/opencode-runtime/workflow/opencode-runtime/worker.mjs"
        put(worker)
        for name, command in (("opencode-runtime", "bin/proteus-opencode-module"),
                              ("retired-alias", "bin/proteus-opencode-module"),
                              ("retired", "bin/unused")):
            put(stage / command)
            put(stage / "share/modules" / name / "module.json", json.dumps({"command": [command]}))
        self.state.clear_modules(stage)
        self.assertTrue(worker.is_file())
        self.assertTrue((stage / "bin/proteus-opencode-module").is_file())
        self.assertTrue((stage / "share/modules/opencode-runtime/module.json").is_file())
        self.assertFalse((stage / "bin/unused").exists())
        self.assertFalse((stage / "share/modules/retired").exists())
        self.assertFalse((stage / "share/modules/retired-alias").exists())

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="portable-compatibility-")))
        self.portable, self.state, self.replacements = portable_fixture(
            HERE, "_compatibility", forbidden, require_node=forbidden,
            NOTICE_README="synthetic notices", TUI_NOTICE="client",
        )
        p = self.portable
        p.NATIVE = self.root / "desktop"
        p.BUILD = self.root / "build"
        p.PORTABLE = p.BUILD / "Proteus"
        self.source = {name: self.root / name for name in ("harness", "modules", "extensions", "tui")}
        self.protocol = 1
        self.features = []
        self.shipped_protocol = 1
        self.shipped_required = []
        self.set_native()
        extension_files(self.source["extensions"] / "packages")
        seed(p.PORTABLE, self.state)
        p.source_resolver = Mock(return_value=self.source.__getitem__)
        p.limit = Mock()
        p.install_desktop = Mock(side_effect=lambda stage, flags, env: desktop_files(stage))
        p.install_core = Mock(side_effect=lambda stage, core, flags, env: core_files(stage))
        p.install_tui = Mock(side_effect=lambda stage, source, flags, env: tui_files(stage))
        p.assemble_modules = Mock()
        p.require_node = Mock()
        p.install_component_notices = lambda stage, name, root: put(stage / "share/licenses" / name / "LICENSE")
        p.source_record = lambda name, root: {"commit": "synthetic-new"}
        p.version = lambda root: "fixture-new"
        p.write_manifest = lambda stage, *roots: put(stage / "share/release-sources.json",
                                                    json.dumps(record(self.state, self.protocol, self.features)))

        def package(command, cwd, *, env=None):
            target = Path(command[command.index("--bundle") + 1])
            if cwd == self.source["modules"]:
                module_files(target)
            elif cwd == self.source["extensions"]:
                extension_files(target, self.shipped_protocol, self.shipped_required)
            else:
                forbidden()
        p.run = Mock(side_effect=package)
        p.publish = Mock(wraps=p.publish)
        p.archive = Mock(wraps=p.archive)

    def set_native(self):
        return write_advertised_protocol(self.portable.NATIVE, self.protocol, self.features, exist_ok=True)

    def run_main(self, args):
        # The full branch imports NOTICE_README during actual assemble.
        with patch.dict(sys.modules, {"release_metadata": self.replacements["release_metadata"]}), \
             patch("subprocess.run", side_effect=forbidden), \
             patch("subprocess.check_output", side_effect=forbidden), \
             contextlib.redirect_stdout(io.StringIO()) as output:
            self.portable.main([*args, "--no-archive"])
        return output.getvalue()

    def assert_rejected_unchanged(self, args, message):
        before = snapshot(self.portable.PORTABLE)
        with self.assertRaisesRegex(SystemExit, message):
            self.run_main(args)
        self.assertEqual(snapshot(self.portable.PORTABLE), before)
        self.portable.publish.assert_not_called()
        self.portable.archive.assert_not_called()
        self.assertEqual(list(self.portable.BUILD.glob("Proteus.next-*")), [])
        self.assertFalse(self.portable.PORTABLE.with_suffix(".previous").exists())

    def test_seed_launcher_requires_its_own_publisher_when_retained(self):
        base = self.portable.PORTABLE
        (base / "proteus-native").write_text("#!/bin/sh\nexec python3 proxy --seed-profiles\n")
        installer = base / "share/install.py"
        for empty in (False, True):
            with self.subTest(empty=empty):
                installer.unlink(missing_ok=True)
                if empty:
                    installer.touch()
                self.assert_rejected_unchanged(["--reuse-binaries"], "share/install.py")

    def test_core_refresh_cannot_publish_only_empty_config_directories(self):
        def install(stage, core, flags, env):
            core_files(stage)
            config = stage / "share/configs/default.config.toml"
            config.unlink()
            nested = config.parent / "profile.d/fragments"
            nested.mkdir(parents=True)
            if include_file:
                put(nested / "user-profile", "# valid nested profile")

        include_file = False
        self.portable.install_core.side_effect = install
        self.assert_rejected_unchanged(["--components", "core"], "empty runtime assets")
        include_file = True
        self.run_main(["--components", "core"])
        self.portable.publish.assert_called_once()
        self.assertTrue((self.portable.PORTABLE / "share/configs/profile.d/fragments/user-profile").is_file())

    def test_catalog_manifest_identity_is_checked_only_in_installed_layout(self):
        example = HERE.parent / "examples/catalog/client/demo/extension.json"
        raw = example.read_bytes()
        spec = json.loads(raw)
        identity = spec["id"]
        basename = example.parent.name
        source = self.source["extensions"] / "packages" / basename / "extension.json"
        put(source, raw.decode("utf-8"))

        def package_catalog(command, cwd, *, env=None):
            self.assertEqual(cwd, self.source["extensions"])
            bundle = Path(command[command.index("--bundle") + 1]) / basename
            put(bundle / "extension.json", raw.decode("utf-8"))
            put(bundle / spec["command"][0], executable=True)

        self.portable.run.side_effect = package_catalog
        args = ["--components", "extensions"]
        self.assert_rejected_unchanged(args, f"manifest id {identity!r} does not match installed folder {basename!r}")
        self.portable.run.assert_called_once()  # source layout was accepted; only the stage failed
        basename = identity
        self.run_main(args)
        self.portable.publish.assert_called_once()
        installed = self.portable.PORTABLE / "share/extensions" / identity / "extension.json"
        self.assertEqual(installed.read_bytes(), raw)

        misplaced = installed.parent.with_name(example.parent.name)
        installed.parent.rename(misplaced)
        before = snapshot(self.portable.PORTABLE)
        with self.assertRaisesRegex(SystemExit, f"manifest id {identity!r} does not match installed folder {misplaced.name!r}"):
            self.run_main(["--components", "desktop"])
        self.portable.install_desktop.assert_not_called()
        self.assertEqual(snapshot(self.portable.PORTABLE), before)
        self.run_main(["--components", "desktop", "extensions"])
        self.assertEqual(installed.read_bytes(), raw)
        self.assertFalse(misplaced.exists())

    def test_catalog_non_integer_protocol_does_not_replace_ready_portable(self):
        example = HERE.parent / "examples/catalog/client/demo/extension.json"
        raw = example.read_bytes()
        spec = json.loads(raw)
        identity = spec["id"]
        token = b'"protocol": 1,'
        self.assertEqual(raw.count(token), 1)
        manifest = raw

        def package_catalog(command, cwd, *, env=None):
            self.assertEqual(cwd, self.source["extensions"])
            bundle = Path(command[command.index("--bundle") + 1]) / identity
            put(bundle / spec["command"][0], executable=True)
            (bundle / "extension.json").write_bytes(manifest)

        self.portable.run.side_effect = package_catalog
        args = ["--components", "desktop", "extensions"]
        for protocol in (b"1.0", b"1e0"):
            manifest = raw.replace(token, b'"protocol": ' + protocol + b",")
            self.assert_rejected_unchanged(
                args, f"Extension {identity}: protocol must be an unsigned 32-bit JSON integer")
        self.assertEqual(self.portable.run.call_count, 2)
        manifest = raw
        self.run_main(args)
        self.portable.publish.assert_called_once()
        installed = self.portable.PORTABLE / "share/extensions" / identity / "extension.json"
        self.assertEqual(installed.read_bytes(), raw)

    def test_non_integer_retained_protocol_can_be_repaired_by_joint_update(self):
        base = self.portable.PORTABLE
        extension_files(base / "share/extensions", protocol=1.0)
        self.assertEqual(self.state.read_record(base)["desktop_protocol"], 1)
        self.assert_rejected_unchanged(["--components", "desktop"],
                                       "Extension sample: protocol must be an unsigned 32-bit JSON integer")
        self.portable.install_desktop.assert_not_called()
        self.run_main(["--components", "desktop", "extensions"])
        self.portable.publish.assert_called_once()
        self.assertEqual(shipped_protocols(base), {1})

    def test_joint_protocol_mismatch_preserves_destination(self):
        self.shipped_protocol = 5
        self.assert_rejected_unchanged(["--components", "desktop", "extensions"], "protocol")

    def test_full_protocol_mismatch_preserves_destination(self):
        self.shipped_protocol = 5
        self.assert_rejected_unchanged(["--full"], "protocol")

    def test_incompatible_retained_storage_preserves_destination(self):
        put(self.portable.PORTABLE / "share/modules/sample/module.json", json.dumps({
            "command": ["bin/module"], "exports": {"session_storage": ["jsonl"]},
        }))
        with patch.object(storage_compatibility, "_verify_backend",
                          side_effect=RuntimeError("cannot save metadata after resume")) as probe:
            self.assert_rejected_unchanged(["--components", "core"], "storage 'jsonl'.*save metadata")
        stage, command, backend = probe.call_args.args
        self.assertTrue(stage.name.startswith("Proteus.next-"))
        self.assertEqual((command, backend), (["bin/module"], "jsonl"))

    def test_joint_missing_feature_preserves_destination(self):
        self.shipped_required = [FEATURE]
        self.assert_rejected_unchanged(["--components", "desktop", "extensions"], "unsupported.*" + FEATURE)

    def test_joint_duplicate_required_feature_preserves_destination(self):
        self.features = [FEATURE]
        self.shipped_required = [FEATURE, FEATURE]
        self.set_native()
        self.assert_rejected_unchanged(["--components", "desktop", "extensions"],
                                       "required_features must not contain duplicate entries")

    def test_full_missing_feature_preserves_destination(self):
        self.shipped_required = [FEATURE]
        self.assert_rejected_unchanged(["--full"], "unsupported.*" + FEATURE)

    def test_compatible_full_pair_publishes(self):
        self.features = [FEATURE]
        self.shipped_required = [FEATURE]
        self.set_native()
        self.run_main(["--full"])
        self.portable.publish.assert_called_once()
        saved = self.state.read_record(self.portable.PORTABLE)
        self.assertEqual(saved["desktop_features"], [FEATURE])
        self.assertEqual(shipped_protocols(self.portable.PORTABLE), {1})

    def test_pinned_full_rejects_wrong_tui_revision_before_publication(self):
        p = self.portable
        put(p.NATIVE / "repositories.json", json.dumps({
            key: {"rev": "a" * 40} for key in p.PINNED_COMPONENTS
        }))
        def manifest(stage, roots):
            saved = record(self.state)
            for source in saved["sources"].values():
                source.update(commit="a" * 40, dirty=False)
            saved["sources"]["Proteus-tui"]["commit"] = "b" * 40
            put(stage / "share/release-sources.json", json.dumps(saved))
        p.write_manifest = manifest
        self.assert_rejected_unchanged(["--full", "--pinned"], "Staged tui does not match pinned revision")

    def test_reused_hooks_require_their_delivered_sdk_not_a_checkout(self):
        base = self.portable.PORTABLE
        adapter = base / "share/modules/claude-command-hooks"
        sdk = base / "share/modules/hook-process"
        worker = sdk / "worker.mjs"
        for folder in (sdk, adapter):
            put(folder / "LICENSE", "fixture")
        for launcher, entry in self.state.HOOK_LAUNCHERS.items():
            put(base / "bin" / launcher, "#!/bin/sh\nexit 0\n", executable=True)
            put(base / entry, "// fixture")
        source_files = [adapter / "src" / name for name in
                        ("entry.mjs", "config.mjs", "matcher.mjs", "sdk.mjs")]
        for path in source_files:
            put(path, "// fixture")
        pin = adapter / "sdk-pin.json"
        valid = json.dumps({"sha256": {"worker.mjs": hashlib.sha256(worker.read_bytes()).hexdigest()}})
        put(pin, valid)
        for path in source_files[1:]:
            for empty in (False, True):
                with self.subTest(missing_dependency=path.name, empty=empty):
                    if empty:
                        path.write_text("")
                    else:
                        path.unlink()
                    self.assert_rejected_unchanged(
                        ["--reuse-binaries"], f"Missing or invalid portable hook file: .*src/{path.name}",
                    )
                    put(path, "// fixture")
        worker.write_bytes(b"partial update")
        self.assert_rejected_unchanged(["--reuse-binaries"], "Portable hook SDK pin mismatch")
        worker.write_bytes(b"// fixture")
        pin.write_text('{"sha256":{}}')
        self.assert_rejected_unchanged(["--reuse-binaries"], "Missing portable hook SDK pin")

        def repair(_core, _modules, stage):
            shutil.copytree(base / "share/modules", stage / "share/modules", dirs_exist_ok=True)
            for name in self.state.HOOK_LAUNCHERS:
                shutil.copy2(base / "bin" / name, stage / "bin" / name)
            (stage / pin.relative_to(base)).write_text(valid)

        self.portable.assemble_modules.side_effect = repair
        self.run_main(["--components", "modules"])
        self.run_main(["--reuse-binaries"])
        self.assertEqual(pin.read_text(), valid)
        self.portable.assemble_modules.assert_called_once()

    def test_partial_updates_keep_the_source_of_the_packaged_hook_sdk(self):
        p = self.portable
        core = self.state.SOURCE_NAMES["core"]
        sdk = "share/modules/hook-process/worker.mjs"
        revision = "sdk-and-core-A"

        def assemble_sdk(checkout, _modules, stage):
            self.assertEqual(checkout, self.source["harness"])
            put(stage / sdk, revision)

        p.assemble_modules.side_effect = assemble_sdk
        release = load_file("_compatibility_metadata", HERE / "release_metadata.py", register=True)
        release.command = lambda *args: "synthetic tool"
        release.source_record = lambda name, path: {"commit": revision, "dirty": False}
        release.version = lambda root: "1.0.0"
        p.write_manifest = release.write_manifest
        p.source_record = release.source_record

        self.run_main(["--full"])
        full = self.state.read_record(p.PORTABLE)
        self.assertNotIn("module_sdk_source", full)
        old_core = full["sources"][core]
        self.assertEqual(old_core["commit"], "sdk-and-core-A")

        self.run_main(["--components", "desktop"])
        revision = "new-core-B"
        self.run_main(["--components", "core"])
        partial = self.state.read_record(p.PORTABLE)
        self.assertEqual(partial["sources"][core]["commit"], "new-core-B")
        self.assertEqual((p.PORTABLE / sdk).read_text(), "sdk-and-core-A")
        self.assertEqual(partial["module_sdk_source"], old_core)

        revision = "new-sdk-C"
        self.run_main(["--components", "modules"])
        updated = self.state.read_record(p.PORTABLE)
        self.assertEqual(updated["sources"][core]["commit"], "new-core-B")
        self.assertEqual((p.PORTABLE / sdk).read_text(), "new-sdk-C")
        self.assertEqual(updated["module_sdk_source"]["commit"], "new-sdk-C")

    def test_legacy_partial_without_sdk_provenance_does_not_guess_it(self):
        path = self.portable.PORTABLE / "share/release-sources.json"
        legacy = json.loads(path.read_text())
        legacy["build_mode"] = "partial"
        path.write_text(json.dumps(legacy))
        self.run_main(["--components", "core"])
        self.assertNotIn("module_sdk_source", self.state.read_record(self.portable.PORTABLE))

    def test_reuse_requires_a_root_license_file_but_rebuild_can_restore_it(self):
        notices = self.portable.PORTABLE / "share/licenses/Proteus-core"
        primary = notices / "LICENSE"
        primary.unlink()
        (notices / "LICENSE.old").write_text("not a shipped license name")
        primary.mkdir()
        self.assert_rejected_unchanged(["--reuse-binaries"], "missing notices for Proteus-core")
        primary.rmdir()
        self.assert_rejected_unchanged(["--reuse-binaries"], "missing notices for Proteus-core")

        self.run_main(["--components", "core"])
        self.assertTrue(primary.is_file())
        self.portable.publish.assert_called_once()

    def test_joint_update_repairs_incompatible_base(self):
        extension_files(self.portable.PORTABLE / "share/extensions", 5, [FEATURE])
        self.run_main(["--components", "desktop", "extensions"])
        self.portable.publish.assert_called_once()
        self.assertEqual(shipped_protocols(self.portable.PORTABLE), {1})

    def test_incomplete_launcher_helper_blocks_publish_but_desktop_update_repairs_it(self):
        for name in ("system_proxy.py", "settings-migration.py"):
            helper = self.portable.PORTABLE / "share" / name
            for kind in ("absent", "empty"):
                with self.subTest(name=name, kind=kind):
                    helper.unlink(missing_ok=True)
                    if kind == "empty":
                        helper.touch()
                    self.assert_rejected_unchanged(["--components", "core"], name)
                    self.portable.install_core.assert_not_called()
                    self.portable.source_resolver.assert_not_called()
                    self.run_main(["--components", "desktop"])
                    self.assertTrue(helper.read_bytes())
                    self.portable.publish.reset_mock()

    def test_incomplete_desktop_assembly_preserves_working_settings_helper(self):
        def broken(stage, flags, env):
            desktop_files(stage)
            (stage / "share/settings-migration.py").unlink()

        self.portable.install_desktop.side_effect = broken
        self.assert_rejected_unchanged(["--components", "desktop"], "settings-migration.py")

    def test_desktop_rebuild_restores_missing_provenance(self):
        path = self.portable.PORTABLE / "share/release-sources.json"
        old = json.loads(path.read_text())
        del old["desktop_protocol"]
        del old["desktop_features"]
        path.write_text(json.dumps(old))
        self.run_main(["--components", "desktop"])
        self.portable.publish.assert_called_once()
        saved = self.state.read_record(self.portable.PORTABLE)
        self.assertEqual(saved["desktop_protocol"], 1)
        self.assertEqual(saved["desktop_features"], [])

    def test_desktop_preflight_and_postbuild_each_read_one_compatibility_snapshot(self):
        p = self.portable
        self.features = ["old.snapshot.v1"]
        protocol_file = self.set_native()

        def rebuild(stage, flags, env):
            desktop_files(stage)
            self.features = [FEATURE, FEATURE]
            self.set_native()

        p.install_desktop.side_effect = rebuild
        with recorded_text_reads(lambda path: path == protocol_file) as reads:
            self.run_main(["--components", "desktop"])
        self.assertEqual(reads, [protocol_file, protocol_file])
        saved = self.state.read_record(p.PORTABLE)
        self.assertEqual(saved["desktop_protocol"], self.protocol)
        self.assertEqual(saved["desktop_features"], [FEATURE])

    def test_full_release_manifest_and_runtime_preflight_use_one_read_each(self):
        native = self.portable.NATIVE
        self.features = [FEATURE, FEATURE]
        protocol_file = self.set_native()

        release = load_file("_compatibility_metadata", HERE / "release_metadata.py", register=True)
        paths = load_file("_compatibility_paths", HERE / "runtime_paths.py", register=True)
        release.command = lambda *args: "synthetic"
        release.source_record = lambda *args: {"commit": "synthetic", "dirty": False}
        release.version = lambda *args: "1.0.0"
        folder = self.portable.PORTABLE / "share/extensions"
        extension_files(folder, required=[FEATURE])
        with patch.dict(sys.modules, {"portable_state": self.state}), \
             recorded_text_reads(lambda path: path == protocol_file) as reads:
            manifest = release.manifest({"desktop": native, "core": self.root,
                                         "modules": self.root, "extensions": self.root, "tui": self.root})
            self.assertEqual(reads, [protocol_file])
            self.assertEqual(manifest["desktop_protocol"], self.protocol)
            self.assertEqual(manifest["desktop_features"], [FEATURE])
            self.assertEqual(paths.require_extensions(folder, native=native, hint="fixture"), folder)
        self.assertEqual(reads, [protocol_file, protocol_file])

    def test_unrepaired_missing_provenance_rejected(self):
        path = self.portable.PORTABLE / "share/release-sources.json"
        original = json.loads(path.read_text())
        for key, message in (("desktop_protocol", "protocol provenance"),
                             ("desktop_features", "supported-feature provenance")):
            for args in (["--components", "core"], ["--reuse-binaries"]):
                with self.subTest(key=key, args=args):
                    old = dict(original)
                    del old[key]
                    path.write_text(json.dumps(old))
                    self.assert_rejected_unchanged(args, message)

    def test_reused_desktop_requires_typed_compatibility_provenance(self):
        base = self.portable.PORTABLE
        source_extensions = self.source["extensions"] / "packages"
        path = base / "share/release-sources.json"
        original = json.loads(path.read_text())
        for key, value, requirement, error in (
            ("desktop_protocol", 1.0, FEATURE, "unsigned 32-bit JSON integer"),
            ("desktop_protocol", [1], FEATURE, "unsigned 32-bit JSON integer"),
            ("desktop_features", {FEATURE: False}, FEATURE, "string array"),
            ("desktop_features", "xyz", "x", "string array"),
            ("desktop_features", [FEATURE, False], FEATURE, "string array"),
        ):
            for args in (["--reuse-binaries"], ["--components", "extensions"]):
                with self.subTest(key=key, value=value, args=args):
                    extension_files(base / "share/extensions", required=[requirement])
                    extension_files(source_extensions, required=[requirement])
                    path.write_text(json.dumps({**original, "desktop_features": [FEATURE], key: value}))
                    self.assert_rejected_unchanged(args, error)
                    self.portable.run.assert_not_called()

        # Only a retained Desktop consumes the old evidence. Rebuilding it
        # replaces both damaged fields and still verifies the retained package.
        path.write_text(json.dumps({**original, "desktop_protocol": [1], "desktop_features": FEATURE}))
        self.features = [FEATURE]
        self.set_native()
        self.run_main(["--components", "desktop"])
        saved = self.state.read_record(base, verify_compatibility=True)
        self.assertIs(type(saved["desktop_protocol"]), int)
        self.assertEqual(saved["desktop_features"], [FEATURE])

    def test_reuse_checks_shipped_metadata_not_checkout(self):
        self.protocol = 9
        self.features = [FEATURE]
        self.set_native()
        self.run_main(["--reuse-binaries"])
        self.portable.source_resolver.assert_not_called()
        self.portable.install_desktop.assert_not_called()
        self.portable.install_core.assert_not_called()
        self.portable.run.assert_not_called()
        self.portable.publish.assert_called_once()
        self.assertEqual(self.state.read_record(self.portable.PORTABLE)["desktop_protocol"], 1)

    def test_invalid_command_tail_cannot_be_published_but_its_component_can_be_repaired(self):
        for component, path in (("modules", "modules/sample/module.json"),
                                ("extensions", "extensions/sample/extension.json")):
            with self.subTest(component=component):
                base = shutil.copytree(self.portable.PORTABLE, self.root / f"bad-{component}")
                manifest = base / "share" / path
                spec = json.loads(manifest.read_text())
                spec["command"].append(42)
                manifest.write_text(json.dumps(spec))
                self.portable.publish.reset_mock()
                error = "command must be a nonempty string array"
                self.assert_rejected_unchanged(["--reuse-binaries", "--base", str(base)], error)
                if component == "extensions":
                    self.assert_rejected_unchanged(["--components", "desktop", "--base", str(base)], error)
                    self.portable.install_desktop.assert_not_called()
                self.run_main(["--components", component, "--debug", "--base", str(base)])
                installed = self.portable.PORTABLE / "share" / path
                self.assertEqual(json.loads(installed.read_text())["command"], spec["command"][:1])
                self.portable.publish.assert_called_once()

    def test_reuse_checks_raw_argv_before_normalizing_executable_paths(self):
        for component, path in (("modules", "modules/sample/module.json"),
                                ("extensions", "extensions/sample/extension.json")):
            base = shutil.copytree(self.portable.PORTABLE, self.root / f"argv-{component}")
            manifest = base / "share" / path
            spec = json.loads(manifest.read_text())
            program, = spec["command"]
            for argv, error in (([program + "/"], "missing executable"),
                                ([program + "/."], "missing executable"),
                                ([program, "one\0two"], "must not contain NUL")):
                with self.subTest(component=component, argv=argv):
                    manifest.write_text(json.dumps({**spec, "command": argv}))
                    self.portable.publish.reset_mock()
                    self.assert_rejected_unchanged(["--reuse-binaries", "--base", str(base)], error)
            # Keep the broken base repairable by replacing the affected group.
            self.run_main(["--components", component, "--debug", "--base", str(base)])
            self.portable.publish.assert_called_once()

    def test_reuse_checks_each_staged_extension_manifest_once(self):
        def staged_extension(path):
            return path.name == "extension.json" and any(
                part.startswith("Proteus.next-") for part in path.parts
            )

        with recorded_text_reads(staged_extension) as staged_reads:
            self.run_main(["--reuse-binaries"])
        self.assertEqual([path.parent.name for path in staged_reads], ["sample"])
        self.portable.publish.assert_called_once()

    def test_incompatible_reuse_is_rejected(self):
        extension_files(self.portable.PORTABLE / "share/extensions", 1, [FEATURE])
        self.assert_rejected_unchanged(["--reuse-binaries"], "unsupported.*" + FEATURE)
        self.portable.source_resolver.assert_not_called()
        self.portable.run.assert_not_called()

    def test_each_compatibility_gate_reads_its_extension_manifests_once(self):
        base = self.portable.PORTABLE
        native = self.portable.NATIVE
        source = self.source["extensions"]
        packaged_dir = base / "share/extensions"
        source_dir = source / "packages"
        # Missing manifests are normal for ancillary source directories. A
        # hidden directory with a manifest is a package in either layout.
        (source_dir / "docs").mkdir()
        for directory in (packaged_dir, source_dir):
            extension_files(directory, name="second")
            extension_files(directory, name=".second")
        calls = (
            (packaged_dir, lambda: self.state.read_record(base, desktop_update=native)),
            (packaged_dir, lambda: self.state.read_record(base, verify_compatibility=True)),
            (source_dir, lambda: self.state.verify_extension_source(source, record(self.state))),
        )
        for index, (directory, check) in enumerate(calls):
            with self.subTest(gate=index):
                with recorded_text_reads(lambda path: path.name == "extension.json") as reads:
                    check()
                self.assertCountEqual(reads, [
                    directory / "sample/extension.json",
                    directory / "second/extension.json",
                    directory / ".second/extension.json",
                ])

    def test_desktop_update_reads_retained_base_extension_manifest_once(self):
        base_manifest = self.portable.PORTABLE / "share/extensions/sample/extension.json"
        with recorded_text_reads(lambda path: path == base_manifest) as reads:
            self.run_main(["--components", "desktop"])
        self.assertEqual(reads, [base_manifest])
        self.portable.install_desktop.assert_called_once()
        self.portable.publish.assert_called_once()

    def test_protocol_mismatch_precedes_feature_validation(self):
        base = self.portable.PORTABLE
        manifest = base / "share/extensions/sample/extension.json"
        spec = json.loads(manifest.read_text())
        spec.update(protocol=5, required_features=None)
        manifest.write_text(json.dumps(spec))
        with self.assertRaisesRegex(SystemExit, "another protocol"):
            self.state.read_record(base, verify_compatibility=True)

    def test_incomplete_bundled_extension_cannot_reserve_id_in_published_stage(self):
        original = self.portable.run.side_effect

        def incomplete(command, cwd, *, env=None):
            original(command, cwd, env=env)
            target = Path(command[command.index("--bundle") + 1])
            put(target / "quota/bin/worker", executable=True)

        self.portable.run.side_effect = incomplete
        # One valid sibling is not evidence that the bundle is complete.
        self.assert_rejected_unchanged(["--components", "extensions"], r"quota/extension\.json")
        self.portable.run.assert_called_once()

    def test_retained_incomplete_extension_blocks_desktop_only_but_can_be_replaced(self):
        folder = self.portable.PORTABLE / "share/extensions"
        (folder / "quota").mkdir()
        (folder / ".unfinished").mkdir()
        put(folder / "README.txt")
        self.assert_rejected_unchanged(["--components", "desktop"], r"quota/extension\.json")
        self.portable.install_desktop.assert_not_called()
        (folder / "quota").rmdir()
        self.state.read_record(self.portable.PORTABLE, verify_compatibility=True)
        (folder / "quota").mkdir()
        self.run_main(["--components", "extensions"])
        self.portable.publish.assert_called_once()
        self.assertFalse((folder / "quota").exists())
        self.assertTrue((folder / "sample/extension.json").is_file())

    def test_extensions_output_is_checked_after_successful_preflight(self):
        self.shipped_required = [FEATURE]
        self.assert_rejected_unchanged(["--components", "extensions"], "unsupported.*" + FEATURE)
        self.portable.run.assert_called_once()

    @contextlib.contextmanager
    def copied_from(self, origin):
        copier = self.portable.shutil.copytree
        copy2 = self.portable.shutil.copy2
        reads = {}

        def observed_file(source, target):
            path = Path(source)
            reads[path.relative_to(origin).as_posix()] = path.stat().st_size
            return copy2(source, target)

        def observed_tree(source, target, *args, **kwargs):
            if Path(source) == origin:
                kwargs["copy_function"] = observed_file
            return copier(source, target, *args, **kwargs)

        with patch.object(self.portable.shutil, "copytree", side_effect=observed_tree):
            yield reads

    def test_desktop_only_skips_overwritten_binary_and_keeps_aliases(self):
        base = self.portable.PORTABLE
        binary = base / "bin/proteus-native"
        binary.write_bytes(b"old image")
        hardlink = base / "bin/kept-image"
        hardlink.hardlink_to(binary)
        (base / "bin/desktop-alias").symlink_to(binary.name)

        # Exercise the ordinary-file branch even on a labeled filesystem.
        with patch.object(os, "listxattr", return_value=[]), self.copied_from(base) as reads:
            self.run_main([])
        self.assertNotIn("bin/proteus-native", reads)
        self.assertEqual(reads["bin/kept-image"], len(b"old image"))
        self.assertEqual(hardlink.read_bytes(), b"old image")
        alias = base / "bin/desktop-alias"
        self.assertEqual(alias.readlink(), Path(binary.name))
        self.assertEqual(alias.read_bytes(), binary.read_bytes())
        self.assertNotEqual(binary.read_bytes(), hardlink.read_bytes())

    def test_ordered_desktop_core_refresh_omits_replaced_binaries_before_packages(self):
        base = self.portable.PORTABLE
        for selected, omitted in (
            (("desktop", "modules"), {"bin/proteus-native"}),
            (("core", "extensions"), {"bin/proteus", "bin/proteus-tui"}),
            (("desktop", "core", "modules"), {"bin/proteus-native", "bin/proteus", "bin/proteus-tui"}),
        ):
            with self.subTest(selected=selected):
                for name in omitted:
                    (base / name).write_text("old binary")
                package = self.portable.run.side_effect

                def check_binaries(command, cwd, *, env=None):
                    bundle = Path(command[command.index("--bundle") + 1])
                    stage = bundle if cwd == self.source["modules"] else bundle.parent.parent
                    for name in omitted:
                        self.assertEqual((stage / name).read_text(), "inert fixture")
                    package(command, cwd, env=env)

                with patch.object(os, "listxattr", return_value=[]), \
                     patch.object(self.portable, "run", check_binaries), \
                     self.copied_from(base) as reads:
                    self.run_main(["--components", *selected])
                self.assertTrue(omitted.isdisjoint(reads))
                saved = self.state.read_record(base, verify_compatibility=True)
                self.assertEqual(saved["build_components"], list(selected))

    def test_desktop_skip_keeps_the_ordinary_path_for_unusual_binaries(self):
        base = self.portable.PORTABLE
        binary = base / "bin/proteus-native"
        def plan(path):
            return self.portable._ignore_replaced_binaries(path, ("desktop",))
        binary.chmod(0o555)
        self.assertIsNone(plan(base))
        binary.chmod(0o755)
        for attributed in (binary, binary.parent):
            with patch.object(os, "listxattr", side_effect=lambda path, **_: ["x"] if path == attributed else []):
                self.assertIsNone(plan(base))
        binary.rename(binary.with_name("linked-native"))
        binary.symlink_to("linked-native")
        self.assertIsNone(plan(base))

    def test_desktop_install_disk_full_keeps_the_old_ready_package(self):
        base = self.portable.PORTABLE
        before = snapshot(base)

        def fail(stage, _flags, _env):
            self.assertFalse((stage / "bin/proteus-native").exists())
            raise OSError(errno.ENOSPC, "synthetic out of disk space")

        self.portable.install_desktop.side_effect = fail
        with patch.object(os, "listxattr", return_value=[]), \
             self.assertRaisesRegex(OSError, "out of disk space"):
            self.run_main([])
        self.assertEqual(snapshot(base), before)
        self.assertEqual(list(base.parent.glob("Proteus.next-*")), [])
        self.portable.publish.assert_not_called()

    def test_extensions_only_does_not_copy_payload_replaced_by_bundle(self):
        base = self.root / "ready-base"
        seed(base, self.state)
        old_payload = "share/extensions/sample/old.asset"
        dropped = base / old_payload
        dropped.write_bytes(b"old payload" * 65536)
        kept = "share/modules/sample/extensions/kept"
        put(base / kept, "retained module data")
        (base / kept).chmod(0o640)
        link = "share/module-alias"
        (base / link).symlink_to("modules/sample/extensions/kept")
        before = snapshot(base)

        with self.copied_from(base) as reads:
            self.run_main(["--components", "extensions", "--base", str(base)])

        stage = self.portable.PORTABLE
        self.assertNotIn(old_payload, reads)
        self.assertFalse(any(name.startswith("share/extensions/") for name in reads))
        self.assertEqual(reads[kept], len(b"retained module data"))
        self.assertFalse((stage / old_payload).exists())
        self.assertTrue((stage / link).is_symlink())
        self.assertEqual((stage / link).readlink(), (base / link).readlink())
        after = snapshot(stage)
        self.assertEqual(after[kept], before[kept])
        self.assertEqual(snapshot(base), before)
        self.assertEqual(shipped_protocols(stage), {1})
        saved = self.state.read_record(stage)
        self.assertEqual(saved["build_components"], ["extensions"])
        self.assertIn("share/extensions/sample/bin/extension", saved["binary_sha256"])
        self.assertEqual(saved["sources"]["Proteus-desktop-extensions"]["commit"], "synthetic-new")
        self.portable.install_desktop.assert_not_called()
        self.portable.install_core.assert_not_called()
        self.portable.publish.assert_called_once()

    def test_partial_hash_inventory_uses_the_release_extension_path_contract(self):
        p = self.portable
        # Both targets stay in the fixture. Debug packaging must reject the same
        # linked program directory as release-symbol and smoke enumeration.
        sample = p.PORTABLE / "share/extensions/sample"
        (sample / "bin").rename(sample / "actual-bin")
        (sample / "bin").symlink_to("actual-bin", target_is_directory=True)
        with self.assertRaisesRegex(SystemExit, "linked executable directory"):
            self.run_main(["--components", "core", "--debug"])
        p.publish.assert_not_called()

    def test_partial_release_hashes_stripped_worker_once_for_both_records(self):
        p = self.portable
        final_bytes = b"stripped worker bytes"
        reads = []
        file_digest = hashlib.file_digest

        def split(programs, debug):
            binary, = programs
            binary.write_bytes(final_bytes)
            return {binary}

        def observe(file, algorithm):
            reads.append(Path(file.name).name)
            return file_digest(file, algorithm)

        with patch.object(p, "split_symbols", side_effect=split), patch.object(
                hashlib, "file_digest", side_effect=observe):
            self.run_main(["--components", "modules"])
        expected = hashlib.sha256(final_bytes).hexdigest()
        module = json.loads((p.PORTABLE / "share/modules/sample/module.json").read_text())
        saved = self.state.read_record(p.PORTABLE)
        self.assertEqual(module["sha256"], expected)
        self.assertEqual(saved["binary_sha256"]["module"], expected)
        self.assertEqual(reads.count("module"), 1)
        self.assertEqual(reads.count("proteus-native"), 1)

    def test_modules_only_skips_replaced_payloads_without_changing_the_result(self):
        base = self.root / "ready-base"
        seed(base, self.state)
        old = "bin/module"
        old_contents = b"old executable" * 65536
        (base / old).write_bytes(old_contents)
        license_file = "share/modules/sample/licenses/old/LICENSE"
        hook_file = "share/modules/hook-process/sdk.mjs"
        runtime_file = "share/modules/opencode-runtime/nested/active.txt"
        unusual = base / "share/modules/sample/tools/readonly"
        put(unusual, "keep ordinary staging for unusual directories")
        unusual.parent.chmod(0o1755)
        put(base / license_file, "old license")
        put(base / hook_file, "old hook SDK")
        put(base / runtime_file, "retained runtime data")
        node = "share/opencode-runtime/workflow/opencode-runtime/worker.mjs"
        launcher = "bin/proteus-opencode-module"
        descriptor = "share/modules/opencode-runtime/module.json"
        put(base / node, "optional external worker")
        put(base / launcher, "optional launcher", executable=True)
        put(base / descriptor, json.dumps({"command": [launcher]}))
        put(base / "bin/unrelated", "not a module worker", executable=True)
        (base / "bin/alias").symlink_to("unrelated")
        before = snapshot(base)
        destination = self.portable.PORTABLE
        args = ["--components", "modules"]
        self.portable.shutil.copytree(base, destination, dirs_exist_ok=True, symlinks=True)

        with patch.object(self.portable, "_ignore_replaced_modules", return_value=None):
            with self.copied_from(destination) as copied_before:
                self.run_main(args)
        self.assertEqual(copied_before[old], len(old_contents))
        expected = snapshot(destination)
        destination.rename(self.root / "unoptimized-result")
        self.portable.shutil.copytree(base, destination, dirs_exist_ok=True, symlinks=True)

        with self.copied_from(destination) as copied_after:
            self.run_main(args)
        removed = {old, "share/modules/sample/module.json", license_file, hook_file}
        self.assertEqual(copied_before.keys() - copied_after.keys(), removed)
        self.assertTrue(removed.isdisjoint(copied_after))
        self.assertIn(unusual.relative_to(base).as_posix(), copied_after)
        self.assertEqual(copied_after[runtime_file], copied_before[runtime_file])
        self.assertEqual(snapshot(destination), expected)
        self.assertEqual(snapshot(base), before)
        self.assertEqual((destination / "bin/alias").readlink(), Path("unrelated"))
        for name in (node, launcher, descriptor, runtime_file, "bin/unrelated"):
            self.assertEqual(expected[name], before[name])

    def test_mixed_refresh_skips_old_workers_only_when_modules_go_first(self):
        base = self.portable.PORTABLE
        for order, copied in ((("modules", "extensions"), False), (("extensions", "modules"), True)):
            with self.subTest(order=order), self.copied_from(base) as reads:
                self.run_main(["--components", *order])
                self.assertEqual("bin/module" in reads, copied)
                self.assertTrue((base / "bin/module").is_file())

    def test_modules_only_keeps_legacy_copy_when_opencode_worker_is_linked(self):
        base = self.portable.PORTABLE
        node = base / "share/opencode-runtime/workflow/opencode-runtime/worker.mjs"
        node.parent.mkdir(parents=True)
        node.symlink_to("../../../../bin/module")
        self.assertTrue(node.is_file())
        with self.copied_from(base) as copied:
            self.run_main(["--components", "modules"])
        self.assertIn("bin/module", copied)

    def test_partial_update_rejects_external_base_replaced_after_preflight(self):
        from package_publication import publish

        base, replacement = self.root / "ready", self.root / "next"
        seed(base, self.state)
        seed(replacement, self.state)
        (replacement / "bin/proteus").write_bytes(b"second Core")
        record = self.state.read_record(replacement)
        record["sources"][self.state.SOURCE_NAMES["core"]]["commit"] = "second"
        (replacement / "share/release-sources.json").write_text(json.dumps(record))
        self.portable.limit.side_effect = lambda: publish(replacement, base)
        self.assert_rejected_unchanged(
            ["--components", "desktop", "--debug", "--base", str(base)], "Ready base changed",
        )
        self.portable.install_desktop.assert_not_called()
        self.assertEqual(self.state.read_record(base), record)

    def test_modules_only_keeps_legacy_copy_for_a_separate_base(self):
        base = self.root / "ready-base"
        seed(base, self.state)
        with self.copied_from(base) as copied:
            self.run_main(["--components", "modules", "--base", str(base)])
        self.assertIn("bin/module", copied)

    def test_modules_bundle_failure_keeps_the_ready_installation(self):
        base = self.portable.PORTABLE
        (base / "bin/module").write_bytes(b"old worker")
        self.portable.run.side_effect = SystemExit("inert module bundle failed")
        with self.copied_from(base) as copied:
            self.assert_rejected_unchanged(["--components", "modules"], "inert module bundle failed")
        self.assertNotIn("bin/module", copied)

    def test_old_subtree_is_copied_for_reuse_mixed_or_aliased_base(self):
        base = self.root / "ready-base"
        seed(base, self.state)
        alias = self.root / "alias"
        alias.symlink_to(base, target_is_directory=True)
        old = "share/extensions/sample/old.asset"
        put(base / old, "old bytes")
        for selection, requested_base in [
            (["--reuse-binaries"], base),
            (["--components", "desktop", "extensions"], base),
            (["--components", "extensions"], alias),
        ]:
            with self.subTest(selection=selection, base=requested_base.name):
                with self.copied_from(base) as reads:
                    self.run_main([*selection, "--base", str(requested_base)])
                self.assertEqual(reads[old], len(b"old bytes"))

    def test_linked_or_nonordinary_subtree_keeps_legacy_copy_without_bundling(self):
        ignore = self.portable._ignore_replaced_extensions
        base = self.root / "ready-base"
        seed(base, self.state)
        share = base / "share"
        ext = share / "extensions"
        renamed = self.root / "real-extensions"
        ext.rename(renamed)
        ext.symlink_to(renamed, target_is_directory=True)
        self.assertIsNone(ignore(base))

        def stop_before_bundle(stage, *_):
            staged = stage / "share/extensions"
            self.assertTrue(staged.is_symlink())
            self.assertEqual(staged.readlink(), renamed)
            raise SystemExit("inert stop before bundle")

        with patch.object(self.portable, "assemble", side_effect=stop_before_bundle):
            self.assert_rejected_unchanged(
                ["--components", "extensions", "--base", str(base)], "inert stop before bundle",
            )
        ext.unlink()
        renamed.rename(ext)
        ext.chmod(0o500)
        self.assertIsNone(ignore(base))
        ext.chmod(0o700)
        real_share = self.root / "real-share"
        share.rename(real_share)
        share.symlink_to(real_share, target_is_directory=True)
        self.assertIsNone(ignore(base))
        self.portable.run.assert_not_called()

    def test_replace_linked_extension_directory_only_in_private_stage(self):
        for kind in ("absolute", "relative"):
            with self.subTest(kind=kind):
                base = self.root / f"{kind}-ready"
                seed(base, self.state)
                link = base / "share/extensions"
                target = self.root / f"{kind}-retained-extensions"
                link.rename(target)
                put(target / "retained-only", "old ready data")
                link.symlink_to(target if kind == "absolute" else Path("../..") / target.name,
                                target_is_directory=True)
                before = snapshot(target)
                self.state.read_record(base)
                self.run_main(["--components", "extensions", "--base", str(base)])
                installed = self.portable.PORTABLE / "share/extensions"
                self.assertFalse(installed.is_symlink())
                self.assertFalse((installed / "retained-only").exists())
                self.assertTrue((installed / "sample/extension.json").is_file())
                self.assertTrue(link.is_symlink())
                self.assertEqual(snapshot(target), before)
        self.assertEqual(self.portable.publish.call_count, 2)

    def test_extensions_bundle_failure_preserves_destination_and_cleans_stage(self):
        self.portable.run.side_effect = SystemExit("inert extension bundle failed")
        self.assert_rejected_unchanged(["--components", "extensions"], "inert extension bundle failed")
        self.portable.run.assert_called_once()

    def test_extensions_only_requires_desktop_protocol_before_bundling(self):
        p = self.portable
        path = p.PORTABLE / "share/release-sources.json"
        legacy = json.loads(path.read_text())
        del legacy["desktop_protocol"]
        path.write_text(json.dumps(legacy))
        base_manifest = p.PORTABLE / "share/extensions/sample/extension.json"
        with recorded_text_reads(lambda path: path == base_manifest) as reads:
            self.assert_rejected_unchanged(
                ["--components", "extensions"], "protocol provenance")
        p.run.assert_not_called()
        self.assertEqual(reads, [base_manifest])

    def test_extensions_only_checks_old_ready_base_before_copy(self):
        old = self.portable.PORTABLE / "share/extensions/sample/bin/extension"
        old.unlink()
        self.assert_rejected_unchanged(["--components", "extensions"], "missing executable")
        self.portable.run.assert_not_called()

    def test_plan_never_validates_or_publishes(self):
        before = snapshot(self.root)
        self.portable.read_record = forbidden
        for flags in ([], ["--pinned"]):
            with self.subTest(flags=flags):
                output = self.run_main(["--full", "--plan", *flags])
                if flags:
                    self.assertIn("pinned Core, TUI, Modules and Extensions", output)
                    self.assertIn("Desktop uses this checkout", output)
                self.assertEqual(snapshot(self.root), before)
        self.portable.source_resolver.assert_not_called()
        self.portable.publish.assert_not_called()
        self.portable.run.assert_not_called()


if __name__ == "__main__":
    unittest.main()

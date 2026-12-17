"""Exercise the installed commands using isolated homes and tiny release archives."""
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import install
import smoke_install
from release_modules import split_release


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="proteus tests ")))
        self.prefix = self.home / ".local"
        self.root = self.prefix / "share/proteus"
        self.command = self.prefix / "bin/proteus"
        self.env = {"HOME": str(self.home), "PATH": os.environ["PATH"]}
        self.desktop = self.prefix / "share/applications/dev.proteus.native.desktop"

    def invoke(self, *args, ok=True):
        cmd = ([self.command] if args[0] in ("update", "rollback", "--version", "tui")
               else [sys.executable, install.__file__])
        result = subprocess.run([*cmd, *args], env=self.env, text=True, capture_output=True, timeout=20)
        self.assertEqual(result.returncode == 0, ok, result.stderr + result.stdout)
        self.assertNotIn("Traceback", result.stderr)
        return result.stdout if ok else result.stderr

    def bundle(self, version, *, broken=False, extra=None, helpers=True, overrides=None):
        base = self.home / version
        base.mkdir()
        path = base / install.asset_name(version, False)
        command = f"#!/bin/sh\necho proteus {version}\n".encode()
        files = {
            "bin/proteus": command, "bin/proteus-tui": command, "proteus-native": command,
            "bin/proteus-native": b"#!/bin/sh\nexit 1\n" if broken else command,
            "share/extensions/files/files": b"files",
            "share/icons/proteus-native.svg": b"svg",
            "bin/proteus-model-pack-module": command,
            "share/modules/model-pack/module.json": json.dumps({
                "id": "model-pack", "version": version, "command": ["bin/proteus-model-pack-module"],
                "sha256": hashlib.sha256(command).hexdigest(),
            }).encode(),
            "share/configs/config.toml": version.encode(),
            "share/configs/fragments/new.toml": b"seed",
            "share/install.py": Path(install.__file__).read_bytes(),
            "share/release-sources.json": json.dumps({
                "version": version, "platform": {"os": "Linux", "architecture": "x86_64"},
            }).encode(),
        }
        if helpers:
            files.update({"share/system_proxy.py": b"# proxy", "share/settings-migration.py": b"# migration"})
        files.update(overrides or {})
        with tarfile.open(path, "w:gz") as tar:
            for name, data in files.items():
                info = tarfile.TarInfo("Proteus/" + name)
                info.mode = 0o755 if data.startswith(b"#!") else 0o644
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
            if extra:
                tar.addfile(extra)
        self.sums(path)
        return path

    def sums(self, path):
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        path.with_name("SHA256SUMS").write_text(f"{digest}  {path.name}\n")

    def test_upgrade_and_offline_rollback_keep_profiles_and_running_version(self):
        self.invoke("--archive", self.bundle("0.2.0"))
        first = self.command.resolve()
        self.assertEqual(sorted(f.name for f in self.command.parent.iterdir()), ["proteus", "proteus-native"])
        entry = self.desktop.read_text()
        self.assertIn(str(self.prefix / "bin/proteus-native"), entry)
        profile = self.home / ".config/Proteus-harness/configs/config.toml"
        profile.write_text("custom")
        self.invoke("update", "--archive", self.bundle("0.2.1"))
        self.assertIn("0.2.1", self.invoke("--version"))
        self.assertIn("0.2.0", subprocess.check_output([first, "--version"], text=True, env=self.env))
        self.assertEqual(profile.read_text(), "custom")
        self.assertIn("0.2.1", self.invoke("update", "--version", "0.2.0"))
        self.assertEqual(self.desktop.read_text(), entry)
        self.invoke("rollback")
        self.assertEqual(first, self.command.resolve())
        self.assertEqual(profile.read_text(), "custom")
        self.assertIn("0.2.0", self.invoke("--version"))

    def test_cli_archive_and_legacy_fallback_have_no_gui(self):
        self.invoke("--archive", self.bundle("0.2.0"), "--cli")
        self.assertFalse(self.desktop.exists())
        self.assertEqual(list(self.command.parent.iterdir()), [self.command])
        self.assertFalse((self.root / "current/bin/proteus-native").exists())
        (self.home / "proteus-catalog.json").write_text(json.dumps({
            "format": 1, "entries": [{"id": "model-pack", "kind": "process_module", "version": "0.2.1"}],
        }))
        (self.home / "Cargo.toml").write_text('[workspace.metadata.proteus]\nrelease-version="0.2.1"\n')
        cli, _ = split_release(self.bundle("0.2.1"), self.home, "0.2.1", modules_source=self.home)
        self.sums(cli)
        with tarfile.open(cli) as tar:
            self.assertIn("Proteus/bin/proteus-tui", tar.getnames())
            self.assertFalse(any("extensions" in n or "native" in n for n in tar.getnames()))
        self.invoke("update", "--archive", cli)
        self.assertIn("0.2.1", self.invoke("--version"))
        self.invoke("rollback")
        self.assertIn("0.2.0", self.invoke("--version"))
        self.assertEqual(list(self.command.parent.iterdir()), [self.command])

    def test_installed_smoke_checks_the_active_release_field(self):
        # The staging binaries agree with the manifest. Only the command
        # reached from the active prefix reports a different version.
        for cli, version, expected in ((True, "0.2.1", "Core"), (False, "0.2.2", "Desktop")):
            with self.subTest(cli=cli):
                if cli:
                    core = (
                        '#!/bin/sh\n'
                        'if [ -n "${PROTEUS_CONFIG_HOME:-}" ]; then\n'
                        f'    printf "%s\\n" "Proteus {version}0 ({version})"\n'
                        'else\n'
                        f'    printf "%s\\n" "Proteus {version} (revision)"\n'
                        'fi\n'
                    ).encode()
                    overrides = {"bin/proteus": core}
                else:
                    overrides = {"proteus-native": f'#!/bin/sh\necho "Proteus {version}0 ({version})"\n'.encode()}
                full = self.bundle(version, overrides=overrides)
                archive = full
                if cli:
                    (self.home / "proteus-catalog.json").write_text(json.dumps({
                        "format": 1, "entries": [{"id": "model-pack", "kind": "process_module", "version": version}],
                    }))
                    (self.home / "Cargo.toml").write_text(f'[workspace.metadata.proteus]\nrelease-version="{version}"\n')
                    archive, _ = split_release(full, full.parent, version, modules_source=self.home)
                self.sums(archive)
                (archive.parent / "install.py").write_bytes(Path(install.__file__).read_bytes())
                with self.assertRaisesRegex(ValueError, f"{expected} version mismatch"):
                    smoke_install.check(archive.parent, version, cli)

    def test_failed_shortcut_close_keeps_the_menu_slot_free(self):
        from contextlib import contextmanager
        original = Path.open

        @contextmanager
        def failed_close(path, *args, **kwargs):
            with original(path, *args, **kwargs) as stream:
                yield stream
            raise OSError("shortcut close")

        with patch.dict(os.environ, {"XDG_DATA_HOME": str(self.prefix / "share")}):
            with patch.object(Path, "open", failed_close), self.assertRaisesRegex(OSError, "shortcut close"):
                install.menu_entry(self.root, self.prefix)
            self.assertFalse(os.path.lexists(self.desktop))
            install.menu_entry(self.root, self.prefix)
            self.assertIn("StartupWMClass=dev.proteus.native", self.desktop.read_text())

    def test_already_installed_commands_and_existing_shortcut_are_preserved(self):
        self.command.parent.mkdir(parents=True)
        self.command.write_text("dev checkout")
        archive = self.bundle("0.2.0")
        self.assertIn("--prefix", self.invoke("--archive", archive, ok=False))
        self.assertEqual(self.command.read_text(), "dev checkout")
        self.desktop.parent.mkdir(parents=True)
        self.desktop.write_text("local shortcut")
        self.invoke("--prefix", self.home / "test prefix", "--archive", archive)
        self.assertEqual(self.desktop.read_text(), "local shortcut")

    def test_reinstall_and_rollback_restore_missing_commands_not_profiles(self):
        self.invoke("--archive", self.bundle("0.2.0"))
        old = self.command.resolve()
        archive = self.bundle("0.2.1")
        self.invoke("update", "--archive", archive)
        current = self.command.resolve()
        versions = set(current.parent.parent.iterdir())
        profile = self.home / ".config/Proteus-harness/configs/config.toml"
        profile.write_text("custom")
        native = self.command.with_name("proteus-native")
        native.unlink()
        self.invoke("update", "--check", "--version", "0.2.1")
        self.assertFalse(os.path.lexists(native))
        self.invoke("--archive", archive)
        self.assertEqual(native.resolve(strict=True), current.with_name("proteus-native"))
        self.assertEqual(set(current.parent.parent.iterdir()), versions)
        native.unlink()
        self.invoke("rollback")
        self.assertEqual(native.resolve(strict=True), old.with_name("proteus-native"))
        self.assertEqual(profile.read_text(), "custom")

    def test_rollback_does_not_split_the_installation_around_a_foreign_command(self):
        self.invoke("--archive", self.bundle("0.2.0"))
        self.invoke("update", "--archive", self.bundle("0.2.1"))
        current = self.command.resolve()
        native = self.command.with_name("proteus-native")
        native.unlink()
        native.write_text("custom")
        self.assertIn(str(native), self.invoke("rollback", ok=False))
        self.assertEqual(self.command.resolve(), current)
        self.assertEqual(native.read_text(), "custom")

    def test_invalid_update_and_busy_installer_leave_the_old_version(self):
        self.invoke("--archive", self.bundle("0.2.0"))
        first = self.command.resolve()
        changed = self.bundle("0.2.1")
        with (self.root / ".install.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertIn("обновление", self.invoke("update", "--archive", changed, ok=False))
        changed.write_bytes(b"download interrupted")
        self.assertIn("SHA-256", self.invoke("update", "--archive", changed, ok=False))
        self.invoke("update", "--archive", self.bundle("0.2.2", broken=True), ok=False)
        self.assertEqual(self.command.resolve(), first)
        self.assertEqual(list(self.root.glob(".install-*")), [])
        self.assertIn("0.2.0", self.invoke("--version"))

    def test_desktop_helpers_required_for_update_and_rollback_but_not_cli(self):
        self.invoke("--archive", self.bundle("0.2.0"))
        original = self.command.resolve()
        partial = self.bundle("0.2.1", helpers=False)
        self.assertIn("system_proxy.py", self.invoke("update", "--archive", partial, ok=False))
        self.assertEqual(self.command.resolve(), original)
        self.invoke("update", "--archive", self.bundle("0.2.2"))
        upgraded = self.command.resolve()
        (original.parent / "share/settings-migration.py").write_bytes(b"")
        self.assertIn("settings-migration.py", self.invoke("rollback", ok=False))
        self.assertEqual(self.command.resolve(), upgraded)
        self.invoke("--archive", partial, "--cli", "--prefix", self.home / "cli")

    def test_no_links_or_paths_outside_bundle(self):
        symlink = tarfile.TarInfo("Proteus/link")
        symlink.type = tarfile.SYMTYPE
        symlink.linkname = "../outside"
        for i, extra in enumerate([symlink, tarfile.TarInfo("Proteus/../../outside")]):
            source = self.bundle(f"0.2.{i}", extra=extra)
            with self.assertRaisesRegex(ValueError, "запись архива"):
                install.unpack(source, hashlib.sha256(source.read_bytes()).hexdigest(),
                               self.home / str(i) / "package", False)
        self.assertFalse((self.home / "outside").exists())

    def test_cli_still_rejects_a_duplicate_even_when_both_entries_are_skipped(self):
        duplicate = tarfile.TarInfo("Proteus/bin/proteus-native")
        source = self.bundle("0.2.1", extra=duplicate)
        with self.assertRaisesRegex(ValueError, "Proteus/bin/proteus-native"):
            install.unpack(source, hashlib.sha256(source.read_bytes()).hexdigest(),
                           self.home / "cli", True)

    def test_releases_sorted_numerically_with_prereleases_and_drafts(self):
        def release(v, draft=False):
            return {"tag_name": "v" + v, "draft": draft, "assets": [
                {"name": install.asset_name(v, False)}, {"name": "SHA256SUMS"}]}
        items = [release("0.10.0-alpha.3"), release("0.9.0"),
                 release("0.10.0-alpha.12"), release("1.0.0", draft=True)]
        self.assertEqual(install.latest(items), "0.10.0-alpha.12")
        self.assertEqual(install.latest([*items, release("0.10.0")]), "0.10.0")
        for bad in ("1.0", "01.0.0", "1.0.0-012", "../1.0.0", "0.2.0\n"):
            with self.assertRaises(ValueError):
                install.version_key(bad)

    def test_release_lookup_uses_the_installed_variant_including_the_pre_split_release(self):
        def release(version, cli):
            return {"tag_name": "v" + version, "draft": False, "assets": [
                {"name": install.asset_name(version, cli)}, {"name": "SHA256SUMS"}]}

        legacy, cli, desktop = release("0.2.0", False), release("0.2.1", True), release("0.2.2", False)
        self.assertEqual(install.latest([legacy, cli, desktop]), "0.2.2")
        self.assertEqual(install.latest([legacy, cli, desktop], True), "0.2.1")
        self.assertEqual(install.latest([legacy, desktop], True), "0.2.0")
        with self.assertRaises(ValueError):
            install.latest([desktop], True)
        name = install.asset_name("0.2.0", False)
        with patch.object(install, "read_small", return_value="b" * 64 + "  " + name), \
                patch.object(install, "fetch", return_value=io.BytesIO(b"sample")):
            archive, _ = install.download(self.home, "0.2.0", True)
            self.assertEqual(archive.name, name)

    def test_select_cli_asset_and_reject_missing_or_ambiguous_checksums(self):
        name = install.asset_name("0.2.1", True)
        line = "a" * 64 + "  " + name + "\n"
        with patch.object(install, "read_small", return_value=line), \
                patch.object(install, "fetch", return_value=io.BytesIO(b"sample")) as fetch:
            archive, digest = install.download(self.home, "0.2.1", True)
            self.assertEqual(archive.name, name)
            self.assertEqual(digest, "a" * 64)
            self.assertTrue(fetch.call_args.args[0].endswith("/" + name))
        for bad in (line + line, "", "invalid  " + name):
            with self.assertRaises(ValueError):
                install.checksum(bad, name)

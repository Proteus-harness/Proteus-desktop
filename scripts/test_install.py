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
from release_modules import package_cli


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

    def bundle(self, version, *, broken=False, extra=None):
        base = self.home / version
        base.mkdir()
        path = base / install.asset_name(version, False)
        command = f"#!/bin/sh\necho proteus {version}\n".encode()
        files = {
            "bin/proteus": command, "bin/proteus-tui": command, "proteus-native": command,
            "bin/proteus-native": b"#!/bin/sh\nexit 1\n" if broken else command,
            "share/extensions/files/files": b"files",
            "share/icons/proteus-native.svg": b"svg",
            "share/modules/model-pack/module.json": b"{}",
            "share/configs/config.toml": version.encode(),
            "share/configs/fragments/new.toml": b"seed",
            "share/install.py": Path(install.__file__).read_bytes(),
            "share/release-sources.json": json.dumps({
                "version": version, "platform": {"os": "Linux", "architecture": "x86_64"},
            }).encode(),
        }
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
        cli = package_cli(self.bundle("0.2.1"), self.home, "0.2.1")
        self.sums(cli)
        with tarfile.open(cli) as tar:
            self.assertIn("Proteus/bin/proteus-tui", tar.getnames())
            self.assertFalse(any("extensions" in n or "native" in n for n in tar.getnames()))
        self.invoke("update", "--archive", cli)
        self.assertIn("0.2.1", self.invoke("--version"))
        self.invoke("rollback")
        self.assertIn("0.2.0", self.invoke("--version"))
        self.assertEqual(list(self.command.parent.iterdir()), [self.command])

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

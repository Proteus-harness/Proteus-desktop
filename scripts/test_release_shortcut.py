"""The installed application shortcut follows ordinary last-workspace startup."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest


def offline_shell_env(root):
    tools = root / "tools"
    tools.mkdir()
    # Keep optional desktop services out of these fixture processes.
    for name in ("sh", "dirname", "readlink", "mkdir", "basename", "cp", "python3", "cat", "rm", "sed"):
        executable = sys.executable if name == "python3" else shutil.which(name)
        if executable is None:
            raise FileNotFoundError(f"Missing shell fixture tool: {name}")
        (tools / name).symlink_to(Path(executable).resolve())
    for name in ("mktemp", "chmod", "mv"):
        executable = shutil.which(name)
        if executable is None:
            raise FileNotFoundError(f"Missing shell fixture tool: {name}")
        (tools / name).symlink_to(Path(executable).resolve())
    return {"HOME": str(root), "PATH": str(tools), "LC_ALL": "C"}


class ShortcutTests(unittest.TestCase):
    def test_install_does_not_force_folder_picker(self):
        self.check_install("portable folder", '"{base}/portable folder/proteus-native"')

    def test_percent_in_portable_path_is_not_an_exec_field_code(self):
        self.check_install("portable %f 100%20", '/usr/bin/env "{base}/portable %%f 100%%20/proteus-native"')

    def test_quoted_word_and_literal_backslash_in_portable_path(self):
        self.check_install('portable "A"', r'"{base}/portable \\"A\\"/proteus-native"')
        self.check_install(r'portable\name', r'"{base}/portable\\\\name/proteus-native"')

    def check_install(self, folder, expected_exec):
        source = Path(__file__).parent / "portable" / "install-shortcut"
        with tempfile.TemporaryDirectory(prefix="proteus-shortcut-test-") as temporary:
            base = Path(temporary)
            portable = base / folder
            portable.mkdir()
            installer = portable / "install-shortcut"
            installer.write_bytes(source.read_bytes())
            icon = portable / "share/icons/proteus-native.svg"
            icon.parent.mkdir(parents=True)
            icon.write_text("<svg/>")
            env = {**offline_shell_env(base), "XDG_DATA_HOME": str(base / "data")}
            subprocess.run(["sh", str(installer)], check=True, env=env, capture_output=True)
            entry = base / "data/applications/dev.proteus.native.desktop"
            installed_icon = base / "data/icons/hicolor/scalable/apps" / f"{entry.stem}.svg"
            text = entry.read_text()
            self.assertIn(f"Icon={entry.stem}\n", text)
            self.assertEqual(installed_icon.read_bytes(), icon.read_bytes())
            self.assertIn(f"Exec={expected_exec.format(base=base)}\n", text)
            try_exec = str(portable / "proteus-native").replace("\\", "\\\\")
            self.assertIn(f"TryExec={try_exec}\n", text)
            self.assertNotIn("--choose-workspace", text)
            subprocess.run(["sh", str(installer), "--remove"], check=True, env=env, capture_output=True)
            self.assertFalse(entry.exists())
            self.assertFalse(installed_icon.exists())

    def test_help_and_invalid_arguments_never_install_or_remove_a_shortcut(self):
        source = Path(__file__).with_name("portable") / "install-shortcut"
        with tempfile.TemporaryDirectory(prefix="portable shortcut usage ") as temporary:
            root = Path(temporary)
            installer = root / "relocated bundle/install-shortcut"
            installer.parent.mkdir()
            shutil.copy2(source, installer)
            bundled_icon = installer.parent / "share/icons/proteus-native.svg"
            bundled_icon.parent.mkdir(parents=True)
            bundled_icon.write_text("<svg/>")
            env = offline_shell_env(root)
            for installed in (False, True):
                for i, (args, status) in enumerate(((["--help"], 0), (["-h"], 0), (["--uninstall"], 2),
                                                    (["--remove", "extra"], 2), ([""], 2))):
                    with self.subTest(installed=installed, args=args):
                        data = root / f"data-{installed}-{i}"
                        entry = data / "applications/dev.proteus.native.desktop"
                        icon = data / "icons/hicolor/scalable/apps/dev.proteus.native.svg"
                        if installed:
                            for path in (entry, icon):
                                path.parent.mkdir(parents=True, exist_ok=True)
                                path.write_text("customized")
                        result = subprocess.run(["sh", str(installer), *args], env={**env, "XDG_DATA_HOME": str(data)},
                                                capture_output=True, text=True)
                        self.assertEqual(result.returncode, status)
                        self.assertIn("Usage:", result.stderr if status else result.stdout)
                        if installed:
                            self.assertEqual([path.read_text() for path in (entry, icon)],
                                             ["customized", "customized"])
                        else:
                            self.assertFalse(data.exists())

    def test_launcher_adds_missing_assets_and_preserves_restored_fragments(self):
        source = Path(__file__).parent / "portable" / "proteus-native"
        with tempfile.TemporaryDirectory(prefix="proteus restore test ") as temporary:
            base = Path(temporary)
            launcher = base / "proteus-native"
            launcher.write_bytes(source.read_bytes())
            bundled = base / "share/configs/fragments"
            bundled.mkdir(parents=True)
            (bundled.parent / "config.toml").write_text('[modules]\nsession_storage = "conversation"\n')
            (bundled / "codex.toml").write_text('mode = "bundled"\n')
            (bundled / "new.toml").write_text('mode = "new"\n')
            config = base / "custom XDG/Proteus-harness"
            existing = config / "configs/fragments"
            existing.mkdir(parents=True)
            (existing / "codex.toml").write_text('mode = "restored"\n')
            default = existing.parent / "config.toml"
            default.write_text('model = "restored"\n[modules]\ncontext = "simple"\n')
            helper = Path(__file__).with_name("settings-migration.py")
            (base / "share/settings-migration.py").write_bytes(helper.read_bytes())
            (base / "share/system_proxy.py").write_bytes(source.with_name("system_proxy.py").read_bytes())
            (base / "bin").mkdir()
            binary = base / "bin/proteus-native"
            binary.write_text('#!/bin/sh\nprintf "%s\\n" "$PROTEUS_CONFIG_HOME" "$@"\n')
            binary.chmod(0o755)

            env = {**offline_shell_env(base), "XDG_CONFIG_HOME": str(config.parent),
                   "XDG_STATE_HOME": str(base / "state")}
            result = subprocess.run(["sh", str(launcher)], env=env, check=True, capture_output=True, text=True)
            self.assertEqual(result.stdout.splitlines(), [str(config)])
            self.assertEqual((existing / "codex.toml").read_text(), 'mode = "restored"\n')
            self.assertEqual((existing / "new.toml").read_text(), 'mode = "new"\n')
            updated = tomllib.loads(default.read_text())
            self.assertEqual(updated["model"], "restored")
            self.assertEqual(updated["modules"], {"context": "simple", "session_storage": "conversation"})

            default.write_text('model = "restored again"\n')
            result = subprocess.run(["sh", str(launcher), "--choose-workspace"], env=env,
                                    check=True, capture_output=True, text=True)
            self.assertEqual(result.stdout.splitlines(), [str(config), "--choose-workspace"])
            self.assertEqual(default.read_text(), 'model = "restored again"\n')

            result = subprocess.run(["sh", str(launcher)], env={**env, "PROTEUS_CONFIG_PATH": ""},
                                    check=True, capture_output=True, text=True)
            self.assertEqual(result.stdout.splitlines(), [str(config)])
            self.assertEqual(default.read_text(), 'model = "restored again"\n')

            result = subprocess.run(["sh", str(launcher)], env=env, check=True, capture_output=True, text=True)
            self.assertEqual(result.stdout.splitlines(), [str(config)])
            self.assertEqual(tomllib.loads(default.read_text())["modules"]["session_storage"], "conversation")

            default.write_text('[broken\n')
            result = subprocess.run(["sh", str(launcher)], env=env, check=True, capture_output=True, text=True)
            self.assertEqual(result.stdout.splitlines(), [str(config)])
            self.assertIn("Expected ']'", result.stderr)
            self.assertEqual(default.read_text(), '[broken\n')


    def test_shortcut_write_failure_preserves_both_installed_files(self):
        import resource
        import signal

        def limit_output(maximum):
            def apply():
                signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
                resource.setrlimit(resource.RLIMIT_FSIZE, (maximum, maximum))
            return apply

        source = Path(__file__).with_name("portable") / "install-shortcut"
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            env = offline_shell_env(base)
            data = base / ".local/share"
            entry = data / "applications/dev.proteus.native.desktop"
            icon = data / "icons/hicolor/scalable/apps/dev.proteus.native.svg"
            entry.parent.mkdir(parents=True)
            icon.parent.mkdir(parents=True)
            entry.write_bytes(b"prior menu entry")
            icon.write_bytes(b"prior icon")
            bundled = base / "bundle/share/icons/proteus-native.svg"
            bundled.parent.mkdir(parents=True)
            installer = base / "bundle/install-shortcut"
            shutil.copy2(source, installer)
            for payload in (b"x" * 2000, b"small icon"):
                bundled.write_bytes(payload)
                result = subprocess.run(["sh", str(installer)], env=env, capture_output=True,
                                        preexec_fn=limit_output(100))
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(entry.read_bytes(), b"prior menu entry")
                self.assertEqual(icon.read_bytes(), b"prior icon")
                self.assertFalse(list(data.rglob(".proteus-shortcut.*")))

    def test_reinstall_preserves_link_targets_modes_and_entry_text(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            bundle = base / "portable folder"
            source = Path(__file__).with_name("portable") / "install-shortcut"
            installer = bundle / source.name
            bundled = bundle / "share/icons/proteus-native.svg"
            bundled.parent.mkdir(parents=True)
            bundled.write_bytes(b"<svg/>")
            shutil.copy2(source, installer)
            env = offline_shell_env(base)
            command = ["sh", str(installer)]
            subprocess.run(command, check=True, env=env, capture_output=True)
            entry = base / ".local/share/applications/dev.proteus.native.desktop"
            icon = base / ".local/share/icons/hicolor/scalable/apps/dev.proteus.native.svg"
            initial_entry = entry.read_bytes()
            for dest, mode in ((entry, 0o640), (icon, 0o600)):
                target = base / (dest.name + ".custom")
                dest.rename(target)
                target.chmod(mode)
                dest.symlink_to(target)
            bundled.write_bytes(b"<svg>v2</svg>")
            subprocess.run(command, check=True, env=env, capture_output=True)
            for dest, mode, expected in ((entry, 0o640, initial_entry), (icon, 0o600, bundled.read_bytes())):
                self.assertTrue(dest.is_symlink())
                self.assertEqual(dest.readlink(), base / (dest.name + ".custom"))
                self.assertEqual(dest.stat().st_mode & 0o777, mode)
                self.assertEqual(dest.read_bytes(), expected)


if __name__ == "__main__":
    unittest.main()

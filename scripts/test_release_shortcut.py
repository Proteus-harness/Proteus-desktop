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
    for name in ("sh", "dirname", "readlink", "mkdir", "basename", "cp", "python3", "cat", "rm"):
        executable = sys.executable if name == "python3" else shutil.which(name)
        if executable is None:
            raise FileNotFoundError(f"Missing shell fixture tool: {name}")
        (tools / name).symlink_to(Path(executable).resolve())
    return {"HOME": str(root), "PATH": str(tools), "LC_ALL": "C"}


class ShortcutTests(unittest.TestCase):
    def test_install_does_not_force_folder_picker(self):
        source = Path(__file__).parent / "portable" / "install-shortcut"
        with tempfile.TemporaryDirectory(prefix="proteus-shortcut-test-") as temporary:
            base = Path(temporary)
            portable = base / "portable folder"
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
            self.assertIn(f'Exec="{portable}/proteus-native"\n', text)
            self.assertNotIn("--choose-workspace", text)
            subprocess.run(["sh", str(installer), "--remove"], check=True, env=env, capture_output=True)
            self.assertFalse(entry.exists())
            self.assertFalse(installed_icon.exists())

    def test_launcher_adds_missing_assets_and_preserves_restored_fragments(self):
        source = Path(__file__).parent / "portable" / "proteus-native"
        with tempfile.TemporaryDirectory(prefix="proteus restore test ") as temporary:
            base = Path(temporary)
            launcher = base / "proteus-native"
            launcher.write_bytes(source.read_bytes())
            bundled = base / "share/configs/fragments"
            bundled.mkdir(parents=True)
            (bundled.parent / "config.toml").write_text('[modules]\nsession_storage = "jsonl"\n')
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
            self.assertEqual(updated["modules"], {"context": "simple", "session_storage": "jsonl"})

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
            self.assertEqual(tomllib.loads(default.read_text())["modules"]["session_storage"], "jsonl")

            default.write_text('[broken\n')
            result = subprocess.run(["sh", str(launcher)], env=env, check=True, capture_output=True, text=True)
            self.assertEqual(result.stdout.splitlines(), [str(config)])
            self.assertIn("Expected ']'", result.stderr)
            self.assertEqual(default.read_text(), '[broken\n')


if __name__ == "__main__":
    unittest.main()

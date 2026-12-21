"""Native frontend packaging and offline preparation with synthetic fixtures."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from _fixture_source import write_text_fixture
from component_names import OPENTUI_NOTICE_NAMES, TUI_AUDIO_LICENSE
from portable_state import verify_tui_files
from portable_tui import prepare_tui
import smoke_portable


class TerminalPackagingTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="terminal package ")))
        self.source = self.root / "tui"
        self.native = self.root / "static library"
        self.build = self.root / "build"
        write_text_fixture(self.root / "rust-toolchain.toml", '[toolchain]\nchannel="1.100.1"\n')
        for name in ("libopentui.a", "opentui.h", *(f"licenses/{n}" for n in OPENTUI_NOTICE_NAMES)):
            write_text_fixture(self.native / name, "fixture")
        self.enterContext(patch.object(sys, "platform", "linux"))

    def prepare(self, env):
        return prepare_tui(self.root, self.source, self.build, env)

    def test_pinned_bootstrap_is_offline_and_reuses_configured_target(self):
        with patch("portable_tui.subprocess.check_output", return_value=os.fsencode(self.native) + b"\n") as call:
            forge = {"CARGO_NET_OFFLINE": "true", "CARGO_TARGET_DIR": str(self.build),
                     "PROTEUS_FORGE_BINARY": "forge", "OPENTUI_LIB_DIR": "/ambient"}
            workspace, env = self.prepare(forge)
            self.assertEqual(forge["CARGO_TARGET_DIR"], str(self.build))
            self.assertEqual(env["CARGO_TARGET_DIR"], str(self.build / "tui"))
            self.assertEqual(env["RUSTUP_TOOLCHAIN"], "1.100.1")
            self.assertEqual(env["OPENTUI_LIB_DIR"], str(self.native))
            self.assertEqual(call.call_args.args[0], [sys.executable, "script/opentui_native.py",
                                                   "--cache-dir", str(self.build / "opentui"), "--offline"])
            self.assertEqual((workspace, call.call_args.kwargs["cwd"]), (self.source / "packages/cli-rs",) * 2)
            zip_path, existing = self.root / "pinned.zip", self.root / "existing target"
            _, env = self.prepare({**forge, "PROTEUS_TUI_TARGET_DIR": str(existing),
                                   "PROTEUS_OPENTUI_ARCHIVE": str(zip_path)})
            self.assertEqual(env["CARGO_TARGET_DIR"], str(existing))
            self.assertEqual(call.call_args.args[0][-3:], ["--archive", str(zip_path), "--offline"])

    def test_non_native_targets_and_incomplete_opentui_fail_before_cargo(self):
        with patch("portable_tui.subprocess.check_output") as command:
            with patch.object(sys, "platform", "darwin"), self.assertRaisesRegex(SystemExit, "Linux"):
                self.prepare({})
            command.assert_not_called()
            command.return_value = "host: x86_64-unknown-linux-gnu\n"
            with self.assertRaisesRegex(SystemExit, "native build"):
                self.prepare({"CARGO_BUILD_TARGET": "aarch64-unknown-linux-gnu"})
            command.return_value = os.fsencode(self.native) + b"\n"
            (self.native / "licenses/LICENSE-FFMPEG").unlink()
            with self.assertRaisesRegex(SystemExit, "LICENSE-FFMPEG"):
                self.prepare({})

    def test_legacy_base_is_accepted_but_incomplete_native_package_is_not(self):
        record = {"sources": {}}
        verify_tui_files(self.root, record)
        record["sources"]["Proteus-tui"] = {"commit": "synthetic"}
        with self.assertRaisesRegex(ValueError, "executable"):
            verify_tui_files(self.root, record)
        binary = self.root / "bin/proteus-tui"
        write_text_fixture(binary, "fixture", executable=True)
        notices = self.root / "share/licenses/Proteus-tui"
        for name in ("LICENSE", TUI_AUDIO_LICENSE, *(f"opentui/{n}" for n in OPENTUI_NOTICE_NAMES)):
            write_text_fixture(notices / name, "fixture")
        verify_tui_files(self.root, record)
        (notices / "opentui/FFMPEG-SOURCE.md").unlink()
        with self.assertRaisesRegex(ValueError, "FFMPEG-SOURCE"):
            verify_tui_files(self.root, record)

    def test_smoke_needs_real_entry_points_and_no_other_tools_on_path(self):
        record = {"sources": {"Proteus-tui": {"commit": "synthetic"}}}
        client = self.root / "bin/proteus-tui"
        write_text_fixture(client, "fixture", executable=True)
        env = {"PATH": "/ambient", "HOME": str(self.root), "PROTEUS_TUI_CLIENT": "/other"}
        with self.assertRaises(AssertionError):
            smoke_portable.verify_terminal_client(self.root, record, self.root, env)
        with patch.object(smoke_portable, "is_elf", return_value=True), \
             patch.object(subprocess, "check_output", side_effect=["proteus-tui 2.5.1\n"] * 2 + ["tui"]) as run:
            smoke_portable.verify_terminal_client(self.root, record, self.root, env)
        self.assertEqual(run.call_count, 3)
        for call in run.call_args_list:
            # Core's terminal help is Russian, even under a non-UTF-8 parent locale.
            self.assertEqual(call.kwargs["encoding"], "utf-8")
            self.assertEqual(call.kwargs["env"], {"HOME": str(self.root),
                                                 "PATH": str(self.root / "no-programs")})


if __name__ == "__main__":
    unittest.main()

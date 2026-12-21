"""Retained files may not survive replacement of a whole component tree."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import portable


class InstallFileTests(unittest.TestCase):
    def setUp(self):
        self.stage = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.kept = self.stage / "kept"
        self.kept.write_bytes(b"retained command")
        self.kept.chmod(0o640)
        self.target = self.stage / "selected"
        self.target.symlink_to(self.kept.name)
        self.source = self.stage / "built"
        self.source.write_bytes(b"rebuilt command")
        self.source.chmod(0o640)

    def test_rebuilding_a_linked_slot_keeps_the_reused_command(self):
        portable.install_file(self.source, self.target, executable=True)
        self.assertFalse(self.target.is_symlink())
        self.assertEqual(self.target.read_bytes(), b"rebuilt command")
        self.assertEqual(self.target.stat().st_mode & 0o777, 0o751)
        self.assertEqual(self.kept.read_bytes(), b"retained command")
        self.assertEqual(self.kept.stat().st_mode & 0o777, 0o640)

    def test_failed_copy_leaves_the_link_and_its_target_intact(self):
        def copy_then_fail(source, target):
            target.write_bytes(b"partial build")
            raise OSError("short write fixture")

        with patch.object(portable.shutil, "copy2", side_effect=copy_then_fail):
            with self.assertRaisesRegex(OSError, "short write"):
                portable.install_file(self.source, self.target, executable=True)
        self.assertTrue(self.target.is_symlink())
        self.assertEqual(self.kept.read_bytes(), b"retained command")
        self.assertEqual(sorted(p.name for p in self.stage.iterdir()), ["built", "kept", "selected"])


class ReplacePackagedTreeTests(unittest.TestCase):
    def test_only_a_missing_tree_is_optional(self):
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory) / 'share/configs'
            portable.remove_packaged_tree(tree)
            tree.mkdir(parents=True)
            (tree / 'retired-profile').write_text('old')
            error = PermissionError('fixture: retained profile could not be removed')
            with patch('portable.shutil.rmtree', side_effect=error):
                with self.assertRaises(PermissionError) as caught:
                    portable.remove_packaged_tree(tree)
            self.assertIs(caught.exception, error)
            portable.remove_packaged_tree(tree)
            self.assertFalse(tree.exists())

    def test_core_does_not_overlay_an_incompletely_removed_profile(self):
        with tempfile.TemporaryDirectory() as directory:
            stage = Path(directory)
            old = stage / 'share/configs/retired.toml'
            old.parent.mkdir(parents=True)
            old.touch()
            def cannot_remove(path, *, ignore_errors=False):
                self.assertEqual(path, old.parent)
                if not ignore_errors:
                    raise PermissionError('read-only profile tree')

            with patch.object(portable, 'build_binary'), patch.object(portable, 'install_file'), \
                    patch.object(portable.shutil, 'rmtree', side_effect=cannot_remove), \
                    patch.object(portable, 'copy_tracked') as overlay:
                with self.assertRaisesRegex(PermissionError, 'read-only profile tree'):
                    portable.install_core(stage, stage, [], None)
                overlay.assert_not_called()

    def test_no_tree_removal_below_linked_parent(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            retained = root / "retained-share"
            old = retained / "configs" / "default.toml"
            old.parent.mkdir(parents=True)
            old.write_text("ordinary ready data")
            stage = root / "private-stage"
            stage.mkdir()
            share = stage / "share"
            share.symlink_to(retained, target_is_directory=True)
            with self.assertRaisesRegex(SystemExit, "linked directory"):
                portable.remove_packaged_tree(share / "configs")
            self.assertEqual(old.read_text(), "ordinary ready data")
            self.assertTrue(share.is_symlink())

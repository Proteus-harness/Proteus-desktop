"""Retained files may not survive replacement of a whole component tree."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import portable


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

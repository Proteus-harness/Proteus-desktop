"""Artifact inventory for a completed Linux Portable, without building one."""
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from run import artifact


class ArtifactTests(unittest.TestCase):
    def test_regular_sizes_once_but_bin_aliases_still_have_target_sizes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bins, share = root / 'bin', root / 'share'
            bins.mkdir()
            share.mkdir()
            body = share / '.data'
            app = bins / 'app'
            body.write_bytes(b'abc')
            os.link(body, share / 'same-inode')
            os.mkfifo(share / 'fifo')
            (share / 'cycle').symlink_to(root, target_is_directory=True)
            app.write_bytes(b'code')
            (bins / 'alias').symlink_to('app')
            (bins / 'missing').symlink_to('absent')
            observed = []
            stat = Path.stat

            def count(path, *args, **kwargs):
                if path in (body, app):
                    observed.append((path, kwargs.get('follow_symlinks', True)))
                return stat(path, *args, **kwargs)

            with patch.object(Path, 'stat', count):
                self.assertEqual(artifact(root), {
                    'files': 3, 'bytes': 10, 'binaries': {'app': 4, 'alias': 4},
                })
            self.assertEqual(observed.count((body, False)), 1)
            self.assertEqual(observed.count((app, False)), 1)
            self.assertNotIn((app, True), observed)

    def test_linked_bin_is_listed_but_not_counted_as_a_second_payload(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            lib = root / 'libexec'
            lib.mkdir()
            (lib / 'app').write_bytes(b'code')
            with self.assertRaises(FileNotFoundError):
                artifact(root)
            (root / 'bin').symlink_to('libexec', target_is_directory=True)
            self.assertEqual(artifact(root), {'files': 1, 'bytes': 4, 'binaries': {'app': 4}})

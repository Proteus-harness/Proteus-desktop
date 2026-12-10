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
            body.write_bytes(b'abc')
            os.link(body, share / 'same-inode')
            os.mkfifo(share / 'fifo')
            (share / 'cycle').symlink_to(root, target_is_directory=True)
            (bins / 'app').write_bytes(b'code')
            (bins / 'alias').symlink_to('app')
            (bins / 'missing').symlink_to('absent')
            observed = []
            stat = Path.stat

            def count(path, *args, **kwargs):
                if path == body:
                    observed.append(path)
                return stat(path, *args, **kwargs)

            with patch.object(Path, 'stat', count):
                self.assertEqual(artifact(root), {
                    'files': 3, 'bytes': 10, 'binaries': {'app': 4, 'alias': 4},
                })
            self.assertLessEqual(len(observed), 1)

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

"""Local Linux publication transactions, without builds or product binaries."""
import contextlib
import errno
import io
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import package_publication as publication


@unittest.skipUnless(sys.platform == 'linux', 'Linux executable lifetime')
class PackagePublicationTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix='publish test ')))
        self.live = self.root / 'Proteus-Forge'
        self.previous = self.root / 'Proteus-Forge.previous'
        self.install('A')

    def stage(self, label):
        path = self.root / label
        (path / 'bin').mkdir(parents=True)
        shutil.copy2('/bin/sleep', path / 'bin/proteus')
        (path / 'resource').write_text(label)
        return path

    def install(self, label):
        with publication.update_lock(self.live):
            publication.publish(self.stage(label), self.live)
        self.assertFalse(os.path.lexists(self.previous))
        self.assertEqual((self.live / 'resource').read_text(), label)

    @contextlib.contextmanager
    def running(self, program):
        with subprocess.Popen([program, '60']) as process:
            try:
                yield Path(f'/proc/{process.pid}/exe')
            finally:
                process.terminate()

    def check_exe(self, exe, label):
        program = exe.readlink()
        self.assertTrue(program.samefile(exe))
        self.assertEqual((program.parent.parent / 'resource').read_text(), label)
        subprocess.run([program, '0'], check=True, timeout=5)
        return program

    def test_two_running_generations_and_child_surviving_parent(self):
        with contextlib.ExitStack() as children:
            with self.running(self.live / 'bin/proteus') as first:
                self.install('B')
                old = self.check_exe(first, 'A')
                child = children.enter_context(self.running(old))
                with self.running(self.live / 'bin/proteus') as second:
                    self.install('C')
                    other = self.check_exe(second, 'B')
                    self.assertNotEqual(old, other)
                    self.assertEqual(self.check_exe(first, 'A'), old)
            self.install('D')
            self.assertFalse(other.parent.parent.exists())
            self.assertEqual(self.check_exe(child, 'A'), old)
        self.install('E')
        self.assertFalse(old.parent.parent.exists())

    def test_fallback_and_executable_outside_bin(self):
        extension = self.live / 'share/extensions/worker'
        extension.parent.mkdir(parents=True)
        (self.live / 'bin/proteus').rename(extension)
        with patch.object(publication, '_exchange', return_value=False), self.running(extension) as exe:
            self.install('B')
            program = exe.readlink()
            self.assertTrue(program.samefile(exe))
        self.install('C')
        self.assertFalse(program.exists())

    def test_unrelated_trees_and_links_never_walked(self):
        foreign = self.stage('foreign')
        name = publication._retired_name(self.live, foreign.stat())
        foreign = foreign.rename(self.root / name)  # even the right inode is not a receipt
        (self.root / '.Proteus-Forge.retired-link').symlink_to(foreign)
        (self.live / 'linked').symlink_to(foreign)
        with patch.object(publication, '_guard_programs', wraps=publication._guard_programs) as walk:
            self.install('B')
            self.assertEqual([call.args[0] for call in walk.call_args_list], [self.previous, 'bin'])
        self.assertEqual((foreign / 'resource').read_text(), 'foreign')
        self.assertTrue((self.root / '.Proteus-Forge.retired-link').is_symlink())

    def test_shared_executable_not_write_opened_or_removed(self):
        program = self.live / 'bin/proteus'
        alias = self.root / 'other'
        alias.hardlink_to(program)
        with contextlib.redirect_stderr(io.StringIO()) as errors:
            self.install('B')
        self.assertIn('Shared executable inode', errors.getvalue())
        retired, = self.root.glob('.Proteus-Forge.retired-*')
        self.assertTrue((retired / 'bin/proteus').samefile(alias))
        alias.unlink()
        self.install('C')
        self.assertFalse(retired.exists())

    def test_replaced_retired_tree_is_not_deleted(self):
        with self.running(self.live / 'bin/proteus') as exe:
            self.install('B')
            retired = exe.readlink().parent.parent
        original = retired.rename(self.root / 'moved')
        shutil.copytree(original, retired)  # also copies the xattr, but not the inode
        self.install('C')
        self.assertTrue((retired / 'resource').is_file())
        self.assertTrue((original / 'resource').is_file())

    def test_uncertain_probe_retains_until_successful_retry(self):
        with patch.object(publication, '_guard_programs', side_effect=PermissionError('probe denied')), \
                contextlib.redirect_stderr(io.StringIO()) as errors:
            self.install('B')
        self.assertIn('probe denied', errors.getvalue())
        retired, = self.root.glob('.Proteus-Forge.retired-*')
        self.assertEqual((retired / 'resource').read_text(), 'A')
        self.install('C')
        self.assertFalse(retired.exists())

    def test_missing_receipt_support_preserves_backup_and_blocks_next_attempt(self):
        with self.running(self.live / 'bin/proteus') as exe, \
                patch.object(os, 'setxattr', side_effect=OSError(errno.ENOTSUP, 'no xattrs')):
            with self.assertRaisesRegex(OSError, 'no xattrs'):
                self.install('B')
            self.assertEqual(self.check_exe(exe, 'A'), self.previous / 'bin/proteus')
            self.assertEqual((self.live / 'resource').read_text(), 'B')
            with self.assertRaisesRegex(SystemExit, 'Unresolved previous'):
                self.install('C')

    def test_rollback_does_not_collect_running_generation(self):
        rename = Path.rename

        def fail(path, target):
            if path == self.root / 'C' and target == self.live:
                raise OSError('failed commit')
            return rename(path, target)

        with self.running(self.live / 'bin/proteus') as exe:
            self.install('B')
            with patch.object(publication, '_exchange', return_value=False), \
                    patch.object(Path, 'rename', fail), self.assertRaisesRegex(OSError, 'failed commit'):
                self.install('C')
            self.check_exe(exe, 'A')
            self.assertEqual((self.live / 'resource').read_text(), 'B')
            self.assertFalse(self.previous.exists())

    def test_interrupted_exchange_cannot_leave_old_tree_in_temporary_stage(self):
        exchange = publication._exchange

        def interrupt(left, right):
            if not exchange(left, right):
                self.skipTest('No directory exchange')
            raise KeyboardInterrupt

        with self.running(self.live / 'bin/proteus') as exe:
            with patch.object(publication, '_exchange', side_effect=interrupt), \
                    self.assertRaises(KeyboardInterrupt):
                self.install('B')
            self.assertFalse((self.root / 'B').exists())
            self.assertEqual(self.check_exe(exe, 'A'), self.previous / 'bin/proteus')
            self.assertEqual((self.live / 'resource').read_text(), 'B')


if __name__ == '__main__':
    unittest.main()

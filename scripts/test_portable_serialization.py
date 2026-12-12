"""Synthetic portable transactions: plain local files, no builders or executables."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import fcntl
import gzip
import importlib.util
import json
from pathlib import Path
import subprocess
import stat
import sys
import tarfile
import tempfile
import threading
import types
import unittest
from unittest.mock import patch

from _fixture_source import fixture_code


HERE = Path(__file__).resolve().parent


def forbidden(*args, **kwargs):
    raise AssertionError('Unexpected build/source operation')


def module(name, **attributes):
    value = types.ModuleType(name)
    value.__dict__.update(attributes)
    return value


def load_source(name, filename):
    path = HERE / filename
    spec = importlib.util.spec_from_file_location(name, path)
    value = importlib.util.module_from_spec(spec)
    with patch.dict(sys.modules, {name: value}):
        exec(fixture_code(path), vars(value))
    if Path(value.__file__).resolve() != path:
        raise AssertionError('Wrong source module')
    return value


def load_portable():
    state = load_source('_serialization_state', 'portable_state.py')
    # Scope fake imports to loading only, retaining any pre-existing modules.
    replacements = {
        'sources': module('sources', source_resolver=forbidden, copy_tracked=forbidden),
        'limits': module('limits', limit=forbidden),
        'cargo_binary': module('cargo_binary', build_binary=forbidden),
        'desktop_toolchain': module('desktop_toolchain', prepare_desktop=forbidden),
        'portable_modules': module('portable_modules', assemble=forbidden, require_node=lambda: None),
        'portable_state': state,
        'release_metadata': module('release_metadata',
            NOTICE_README='notices', TUI_NOTICE='terminal notice',
            forge_build_environment=lambda _root: {},
            install_component_notices=forbidden, source_record=forbidden,
            version=forbidden, write_manifest=forbidden),
    }
    with patch.dict(sys.modules, replacements):
        portable = load_source('_serialization_portable', 'portable.py')
    return portable


def read_fixture(base, *, verify_compatibility=False, desktop_update=None, retain_desktop=False):
    return json.loads((base / 'share/release-sources.json').read_text())


def seed(base, value):
    (base / 'share').mkdir(parents=True)
    (base / 'share/release-sources.json').write_text(json.dumps({'version': 'fixture'}))
    for component in ('desktop', 'core', 'modules', 'extensions'):
        (base / f'{component}.txt').write_text(value)


def assemble_fixture(stage, selected, roots, profile, record=None):
    (stage / 'share').mkdir(exist_ok=True)
    (stage / 'share/release-sources.json').write_text(json.dumps({'version': 'fixture'}))
    for component in selected:
        (stage / f'{component}.txt').write_text('new')


def configure(root):
    portable = load_portable()
    portable.NATIVE = root
    portable.BUILD = root / 'build'
    portable.PORTABLE = portable.BUILD / 'Proteus'
    portable.read_record = read_fixture
    portable.source_resolver = lambda *, pinned: lambda name: root / 'unused-source' / name
    portable.verify_extension_source = lambda *args: None
    portable.limit = lambda: None
    portable.assemble = assemble_fixture
    return portable


def lock_path(destination):
    return destination.parent / f'.{destination.name}.update.lock'


def is_locked(destination):
    with lock_path(destination).open('a') as stream:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        return False


class PortableSerializationTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='portable-serialization-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def test_overlapping_default_base_updates_preserve_both_components(self):
        first = configure(self.root)
        second = configure(self.root)
        seed(first.PORTABLE, 'old')
        first_staged = threading.Event()
        release_first = threading.Event()
        second_attempt = threading.Event()

        def hold_first(*args):
            assemble_fixture(*args)
            first_staged.set()
            if not release_first.wait(10):
                raise AssertionError('Fixture barrier timed out')

        first.assemble = hold_first
        original_read = second.read_record

        def signal_read(base, **kwargs):
            second_attempt.set()
            return original_read(base, **kwargs)

        second.read_record = signal_read
        # Candidate announces its attempt before the real blocking lock;
        # unchanged baseline announces it at its ordinary initial base read.
        if hasattr(second, 'update_lock'):
            original_lock = second.update_lock

            @contextmanager
            def signal_lock(destination):
                second_attempt.set()
                with original_lock(destination):
                    yield

            second.update_lock = signal_lock

        with ThreadPoolExecutor(max_workers=2) as pool:
            a = pool.submit(first.main, ['--components', 'core', '--no-archive'])
            try:
                self.assertTrue(first_staged.wait(5), 'first stage not reached')
                held = is_locked(first.PORTABLE)
                b = pool.submit(second.main, ['--components', 'extensions', '--no-archive'])
                self.assertTrue(second_attempt.wait(5), 'second invocation did not start')
                if not held:
                    # Deterministic old behavior: publish the second complete
                    # update before allowing the first stale stage to publish.
                    b.result(timeout=5)
            finally:
                release_first.set()
            a.result(timeout=5)
            b.result(timeout=5)
        self.assertEqual((first.PORTABLE / 'core.txt').read_text(), 'new')
        self.assertEqual((first.PORTABLE / 'extensions.txt').read_text(), 'new')
        self.assertEqual((first.PORTABLE / 'modules.txt').read_text(), 'old')

    def test_resource_wrapper_precedes_source_resolution(self):
        portable = configure(self.root)
        seed(portable.PORTABLE, 'old')
        calls = []
        original_read = portable.read_record

        class Reexec(Exception):
            pass

        def relaunch():
            calls.append('limit')
            raise Reexec

        def read(base, **kwargs):
            calls.append('validate_stage' if kwargs.get('verify_compatibility') else 'read_base')
            return original_read(base, **kwargs)

        def resolve(name):
            calls.append('resolve_' + name)
            return self.root / name

        portable.limit = relaunch
        portable.read_record = read
        portable.source_resolver = lambda *, pinned: resolve
        args = ['--components', 'core', '--no-archive']
        with self.assertRaises(Reexec):
            portable.main(args)
        self.assertEqual(calls, ['read_base', 'limit'])

        # The relaunched process revalidates its locked base but resolves
        # the component source for the first time.
        calls.clear()
        portable.limit = lambda: calls.append('limit')
        portable.main(args)
        self.assertEqual(calls, ['read_base', 'limit', 'resolve_harness', 'resolve_tui', 'validate_stage'])

    def test_lock_covers_snapshot_assembly_publication_and_archive(self):
        portable = configure(self.root)
        seed(portable.PORTABLE, 'old')
        (portable.PORTABLE / "core-link.txt").symlink_to("core.txt")
        calls = []
        for name in ('read_record', 'assemble', 'publish', 'archive'):
            original = getattr(portable, name)

            def checked(*args, _name=name, _original=original, **kwargs):
                self.assertTrue(is_locked(portable.PORTABLE), _name)
                calls.append('validate_stage' if kwargs.get('verify_compatibility') else _name)
                return _original(*args, **kwargs)

            setattr(portable, name, checked)
        portable.main(['--components', 'core'])
        self.assertEqual(calls, ['read_record', 'assemble', 'validate_stage', 'publish', 'archive'])
        archive = next(portable.BUILD.glob('*.tar.gz'))
        relocated = self.root / "relocated"
        with tarfile.open(archive) as saved:
            self.assertEqual(saved.extractfile('Proteus/core.txt').read(), b'new')
            self.assertEqual(saved.extractfile('Proteus/extensions.txt').read(), b'old')
            saved.extractall(relocated, filter="data")
        alias = relocated / "Proteus/core-link.txt"
        self.assertEqual(alias.readlink(), Path("core.txt"))
        self.assertEqual(alias.read_bytes(), b"new")
        self.assertFalse(is_locked(portable.PORTABLE))

    def test_archive_failure_preserves_previous_and_cleans_temporary(self):
        portable = configure(self.root)
        seed(portable.PORTABLE, 'old')
        archive = portable.archive()
        archive.chmod(0o640)
        old_bytes = archive.read_bytes()
        (portable.PORTABLE / 'core.txt').write_text('new')
        for operation in ('add', 'compress', 'close', 'replace'):
            with self.subTest(operation=operation):
                target, name = {
                    'add': (tarfile.TarFile, 'add'),
                    'compress': (gzip.GzipFile, 'write'),
                    'close': (gzip.GzipFile, 'close'),
                    'replace': (portable.os, 'replace'),
                }[operation]
                original_close = gzip.GzipFile.close

                def fail_close(stream):
                    was_closed = stream.closed
                    original_close(stream)
                    if not was_closed:
                        raise OSError('synthetic archive failure')

                failure = (patch.object(target, name, fail_close) if operation == 'close'
                           else patch.object(target, name, side_effect=OSError('synthetic archive failure')))
                with failure:
                    with self.assertRaisesRegex(OSError, 'synthetic archive failure'):
                        portable.archive()
                self.assertEqual(archive.read_bytes(), old_bytes)
                self.assertEqual(list(portable.BUILD.glob(f'.{archive.name}.*')), [])
        self.assertEqual(portable.archive(), archive)
        self.assertEqual(stat.S_IMODE(archive.stat().st_mode), 0o640)
        with tarfile.open(archive) as saved:
            self.assertEqual(saved.extractfile('Proteus/core.txt').read(), b'new')
        self.assertEqual(list(portable.BUILD.glob(f'.{archive.name}.*')), [])

    def test_archive_bytes_ignore_build_clock_and_local_ownership(self):
        def packed(root, stamp):
            portable = configure(root)
            seed(portable.PORTABLE, 'same')
            member = portable.PORTABLE / 'core.txt'
            member.chmod(0o751)
            (portable.PORTABLE / 'share/core-hardlink').hardlink_to(member)
            alias = portable.PORTABLE / 'alias'
            alias.symlink_to('core.txt')
            for path in [portable.PORTABLE, *portable.PORTABLE.rglob('*')]:
                portable.os.utime(path, (stamp, stamp), follow_symlinks=False)
            with patch('time.time', return_value=stamp):
                return portable.archive()

        first = packed(self.root / 'a', 123456789)
        second = packed(self.root / 'b', 987654321)
        self.assertEqual(first.read_bytes(), second.read_bytes())
        with tarfile.open(first) as archive:
            self.assertTrue(all((m.mtime, m.uid, m.gid, m.uname, m.gname) ==
                                (0, 0, 0, '', '') for m in archive))
            self.assertEqual(archive.getmember('Proteus/core.txt').mode, 0o751)
            self.assertEqual(archive.extractfile('Proteus/core.txt').read(), b'same')
            hardlink = archive.getmember('Proteus/share/core-hardlink')
            self.assertTrue(hardlink.islnk())
            self.assertEqual(hardlink.linkname, 'Proteus/core.txt')
            link = archive.getmember('Proteus/alias')
            self.assertTrue(link.issym())
            self.assertEqual(link.linkname, 'core.txt')

    def test_new_archive_keeps_normal_creation_permissions(self):
        portable = configure(self.root)
        seed(portable.PORTABLE, 'old')
        reference = portable.BUILD / 'ordinary-created-file'
        reference.write_bytes(b'')
        archive = portable.archive()
        self.assertEqual(stat.S_IMODE(archive.stat().st_mode),
                         stat.S_IMODE(reference.stat().st_mode))

    def test_update_names_archive_from_validated_stage_without_reopening_provenance(self):
        relative = Path('share/release-sources.json')
        for mode in ('partial', 'full', 'reuse'):
            with self.subTest(mode=mode):
                portable = configure(self.root / mode)
                seed(portable.PORTABLE, 'old')
                (portable.PORTABLE / relative).write_text('{"version":"0.1.0-old"}')

                def assemble(stage, *args):
                    assemble_fixture(stage, *args)
                    (stage / relative).write_text('{"version":"0.1.0-new"}')

                portable.assemble = assemble
                reads = []
                real_read_text = Path.read_text

                def read_text(path, *args, **kwargs):
                    if path.name == relative.name:
                        reads.append(path)
                    return real_read_text(path, *args, **kwargs)

                args = {'partial': ['--components', 'core'],
                        'full': ['--full'], 'reuse': ['--reuse-binaries']}[mode]
                with patch.object(Path, 'read_text', read_text):
                    portable.main(args)

                if mode != 'full':
                    self.assertEqual(reads.pop(0), portable.PORTABLE / relative)
                self.assertEqual(len(reads), 1, reads)
                self.assertTrue(reads[0].parent.parent.name.startswith('Proteus.next-'))
                version = '0.1.0-old' if mode == 'reuse' else '0.1.0-new'
                archive, = portable.BUILD.glob('*.tar.gz')
                self.assertEqual(archive.name, f'Proteus-{version}-linux-{portable.os.uname().machine}.tar.gz')
                with tarfile.open(archive) as saved:
                    self.assertEqual(json.load(saved.extractfile(f'Proteus/{relative}'))['version'], version)

    def test_plan_does_not_create_build_or_lock(self):
        portable = configure(self.root)
        portable.read_record = forbidden
        portable.main(['--components', 'core', '--plan'])
        self.assertFalse(portable.BUILD.exists())

    def test_forge_publishes_to_a_separate_bundle_and_archive(self):
        portable = configure(self.root)
        seed(portable.PORTABLE, 'old')
        ordinary_archive = portable.archive()
        with patch.dict(portable.os.environ, {'PROTEUS_FORGE_BINARY': '/fixture/forge'}):
            portable.main(['--forge', '--components', 'core', 'modules', 'extensions',
                           '--base', str(portable.PORTABLE)])
        forge_portable = portable.BUILD / 'Proteus-Forge'
        self.assertEqual((forge_portable / 'desktop.txt').read_text(), 'old')
        self.assertEqual((forge_portable / 'core.txt').read_text(), 'new')
        self.assertEqual((portable.PORTABLE / 'core.txt').read_text(), 'old')
        forge_archive, = portable.BUILD.glob('Proteus-Forge-*.tar.gz')
        with tarfile.open(forge_archive) as saved:
            self.assertEqual(saved.extractfile('Proteus/core.txt').read(), b'new')
        with tarfile.open(ordinary_archive) as saved:
            self.assertEqual(saved.extractfile('Proteus/core.txt').read(), b'old')

    def test_pending_backup_stops_before_build_or_base_read(self):
        portable = configure(self.root)
        previous = portable.PORTABLE.with_suffix('.previous')
        seed(previous, 'recoverable')
        seed(portable.PORTABLE, 'current')
        portable.read_record = portable.source_resolver = portable.assemble = portable.limit = forbidden
        for args in ([], ['--full'], ['--reuse-binaries']):
            with self.subTest(args=args), self.assertRaisesRegex(SystemExit, 'Unresolved previous'):
                portable.main(args)
            self.assertFalse(is_locked(portable.PORTABLE))
        self.assertEqual((previous / 'core.txt').read_text(), 'recoverable')
        self.assertEqual((portable.PORTABLE / 'core.txt').read_text(), 'current')

    def test_regular_file_at_destination_is_not_built_over_or_moved(self):
        portable = configure(self.root)
        portable.BUILD.mkdir()
        portable.PORTABLE.write_text('keep this file')
        portable.read_record = portable.source_resolver = portable.assemble = portable.limit = forbidden
        for args in ([], ['--full'], ['--reuse-binaries']):
            with self.subTest(args=args), self.assertRaisesRegex(SystemExit, 'Expected package directory'):
                portable.main(args)
            self.assertFalse(is_locked(portable.PORTABLE))
        self.assertEqual(portable.PORTABLE.read_text(), 'keep this file')
        self.assertFalse(portable.PORTABLE.with_suffix('.previous').exists())

    def test_file_appearing_during_assembly_aborts_before_publication(self):
        portable = configure(self.root)

        def assemble(*args):
            assemble_fixture(*args)
            portable.PORTABLE.write_text('appeared after preflight')

        portable.assemble = assemble
        with self.assertRaisesRegex(SystemExit, 'Expected package directory'):
            portable.main(['--full', '--no-archive'])
        self.assertEqual(portable.PORTABLE.read_text(), 'appeared after preflight')
        self.assertFalse(portable.PORTABLE.with_suffix('.previous').exists())
        self.assertFalse(is_locked(portable.PORTABLE))

    def test_backup_appearing_during_assembly_is_still_preserved(self):
        portable = configure(self.root)
        seed(portable.PORTABLE, 'current')
        previous = portable.PORTABLE.with_suffix('.previous')

        def introduce_backup(*args):
            assemble_fixture(*args)
            seed(previous, 'recoverable')

        portable.assemble = introduce_backup
        with self.assertRaisesRegex(SystemExit, 'Unresolved previous'):
            portable.main(['--full', '--no-archive'])
        self.assertEqual((previous / 'core.txt').read_text(), 'recoverable')
        self.assertEqual((portable.PORTABLE / 'core.txt').read_text(), 'current')

    def test_unavailable_backup_target_still_reserves_the_previous_name(self):
        for installed in (False, True):
            with self.subTest(installed=installed):
                portable = configure(self.root / str(installed))
                if installed:
                    seed(portable.PORTABLE, 'current')
                previous = portable.PORTABLE.with_suffix('.previous')

                def introduce(*args):
                    assemble_fixture(*args)
                    previous.symlink_to('temporarily-offline')

                # Arriving during staging must block publication; the next
                # attempt must stop before even beginning another build.
                for builder in (introduce, forbidden):
                    portable.assemble = builder
                    with self.assertRaisesRegex(SystemExit, 'Unresolved previous'):
                        portable.main(['--full', '--no-archive'])
                    self.assertEqual(previous.readlink(), Path('temporarily-offline'))
                    self.assertFalse(is_locked(portable.PORTABLE))
                self.assertEqual(portable.PORTABLE.exists(), installed)
                if installed:
                    self.assertEqual((portable.PORTABLE / 'core.txt').read_text(), 'current')

    def test_build_failure_releases_lock_and_preserves_base(self):
        portable = configure(self.root)
        seed(portable.PORTABLE, 'old')

        def fail(*args):
            self.assertTrue(is_locked(portable.PORTABLE))
            raise RuntimeError('synthetic assembly failure')

        portable.assemble = fail
        with self.assertRaisesRegex(RuntimeError, 'synthetic assembly failure'):
            portable.main(['--components', 'core', '--no-archive'])
        self.assertEqual((portable.PORTABLE / 'core.txt').read_text(), 'old')
        self.assertEqual(list(portable.BUILD.glob('Proteus.next-*')), [])
        self.assertTrue(lock_path(portable.PORTABLE).exists())
        self.assertFalse(is_locked(portable.PORTABLE))

    def test_full_and_explicit_reuse_share_destination_transaction(self):
        for mode in ('full', 'reuse'):
            with self.subTest(mode=mode):
                root = self.root / mode
                root.mkdir()
                portable = configure(root)
                external = root / 'external'
                seed(external, 'external')
                original_publish = portable.publish

                def checked_publish(stage, destination):
                    self.assertTrue(is_locked(destination))
                    original_publish(stage, destination)

                portable.publish = checked_publish
                args = ['--full'] if mode == 'full' else ['--reuse-binaries', '--base', str(external)]
                portable.main([*args, '--no-archive'])
                expected = 'new' if mode == 'full' else 'external'
                self.assertEqual((portable.PORTABLE / 'core.txt').read_text(), expected)
                self.assertEqual((external / 'core.txt').read_text(), 'external')
                self.assertFalse(is_locked(portable.PORTABLE))

    def test_lock_excludes_another_process_and_keeps_same_inode(self):
        portable = configure(self.root)
        code = (
            'import fcntl,sys\n'
            'with open(sys.argv[1], "a") as f:\n'
            ' try: fcntl.flock(f, fcntl.LOCK_EX|fcntl.LOCK_NB)\n'
            ' except BlockingIOError: sys.exit(23)\n'
        )

        def probe():
            return subprocess.run(
                [sys.executable, '-I', '-B', '-S', '-c', code, str(lock_path(portable.PORTABLE))],
                cwd=self.root, capture_output=True, text=True, timeout=5,
            )

        with portable.update_lock(portable.PORTABLE):
            inode = lock_path(portable.PORTABLE).stat().st_ino
            result = probe()
            self.assertEqual(result.returncode, 23, result.stderr)
        result = probe()
        self.assertEqual(result.returncode, 0, result.stderr)
        with portable.update_lock(portable.PORTABLE):
            self.assertEqual(lock_path(portable.PORTABLE).stat().st_ino, inode)


if __name__ == '__main__':
    unittest.main()

"""Native Rust renderers and their Node worker belong to the extension total."""
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
import tomllib
from unittest.mock import patch

from native_memory import idle_medians
from run import (check_snapshot, process_group, canonical_files, validate_canonical, profile, storage_binary,
                 extension_tree_sha256, generation, verify_inputs, idle_cpu, observe_readiness,
                 save_case_report, traces)


class ProcessGroups(unittest.TestCase):
    def test_profile_selects_explicit_jsonl_storage_and_records_its_command(self):
        core = Path('/portable/bin/proteus')
        storage = storage_binary(core)
        self.assertEqual(storage, Path('/portable/bin/proteus-journal-fixture'))
        custom = Path('/custom path/storage-module')
        self.assertEqual(storage_binary(core, custom), custom)
        config = tomllib.loads(profile(Path('/portable/bin/proteus-reference-module'), custom))
        self.assertEqual(config['modules']['session_storage'], 'jsonl')
        component = config['components']['session-storage']
        self.assertEqual(component['command'], str(custom))
        self.assertEqual(component['exports']['session_storage'], {'jsonl': {}})

    def test_canonical_oracle_detects_added_deleted_and_modified_blobs(self):
        verify = Path(__file__).resolve().parents[3] / "build/verification"
        verify.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(dir=verify) as directory:
            root = Path(directory)
            (root / 'journal.jsonl').write_text('synthetic journal\n')
            (root / 'blobs').mkdir()
            blob = root / 'blobs/first'
            blob.write_text('first')
            expected = canonical_files(root)
            validate_canonical(root, expected)
            (root / 'derived-ui-cache').write_text('rebuildable')
            validate_canonical(root, expected)
            (root / 'blobs/new').write_text('unexpected')
            with self.assertRaisesRegex(AssertionError, 'added='):
                validate_canonical(root, expected)
            (root / 'blobs/new').unlink()
            blob.unlink()
            with self.assertRaisesRegex(AssertionError, 'deleted='):
                validate_canonical(root, expected)
            blob.write_text('changed')
            with self.assertRaisesRegex(AssertionError, 'changed='):
                validate_canonical(root, expected)

    def test_canonical_oracle_checks_types_only_for_durable_candidate_paths(self):
        with TemporaryDirectory() as directory:
            # A "blobs" component outside the comparison root is not evidence.
            root = Path(directory) / 'blobs'
            blob_dir = root / 'nested/blobs'
            blob_dir.mkdir(parents=True)
            journal = root / 'journal.jsonl'
            blob = blob_dir / 'attachment.bin'
            durable = {journal: b'a journal', blob: b'an attachment'}
            for path, content in durable.items():
                path.write_bytes(content)
            cache = root / 'blobs-old'
            cache.mkdir()
            for number in range(64):
                (cache / f'view-cache-{number}.bin').write_bytes(b'derived')

            candidates = []
            real_is_file = Path.is_file

            def is_file(path):
                candidates.append(path)
                return real_is_file(path)

            with patch.object(Path, 'is_file', is_file):
                actual = canonical_files(root)

            expected = {path.relative_to(root).as_posix(): hashlib.sha256(content).hexdigest()
                        for path, content in durable.items()}
            self.assertEqual(actual, expected)
            self.assertEqual(len(candidates), 3)
            self.assertEqual(set(candidates), {journal, blob_dir, blob})

    def test_rust_packages_and_workers_are_counted_as_extensions(self):
        root = Path('/portable/share/extensions')
        core = Path('/portable/bin/proteus')
        module = Path('/portable/bin/proteus-reference-module')
        storage = Path('/portable/bin/proteus-journal-fixture')

        def group(row):
            return process_group(row, root, core=core, module=module, storage=storage)

        for executable in (root / 'markdown-render/bin/markdown-render',
                           root / 'files/bin/files', Path('/usr/bin/node'),
                           Path('/usr/bin/python3')):
            self.assertEqual(group({'exe': str(executable)}), 'extensions')
        self.assertEqual(group({'exe': '/usr/bin/node-22', 'name': 'node'}), 'extensions')
        self.assertEqual(group({'exe': '/portable/share/extensions-old/bin/files'}), 'other')
        self.assertEqual(group({'exe': str(core)}), 'backend')
        self.assertEqual(group({'exe': str(module)}), 'modules')
        self.assertEqual(group({'exe': str(storage)}), 'modules')

    def test_exact_selected_paths_win_without_basename_or_argv_fallback(self):
        extensions = Path('/portable/share/extensions')
        core = Path('/alternate/core debug')
        module = Path('/alternate/reference debug')
        storage = extensions / 'nested/storage release'

        def group(row):
            return process_group(row, extensions, core=core, module=module, storage=storage)

        for exe, expected in ((core, 'backend'), (module, 'modules'), (storage, 'modules')):
            self.assertEqual(group({'exe': str(exe), 'argv': ['/unrelated/proteus']}), expected)
        for unknown in ('/unrelated/proteus', '/unrelated/proteus-reference-module',
                        '/unrelated/proteus-journal-fixture', str(core) + ' (deleted)',
                        str(storage.name), '', None):
            self.assertEqual(group({'exe': unknown, 'argv': [str(core)], 'name': 'proteus'}), 'other')
        self.assertEqual(group({'name': 'node'}), 'extensions')
        self.assertEqual(group({'exe': str(extensions / 'deep/old/proteus')}), 'extensions')


class SnapshotValidation(unittest.TestCase):
    def fixture(self, rows, model_rows=None, window=50):
        messages = [dict(message_id=str(i), text=f'message {i}') for i in range(rows)]
        expected = dict(session_id='seed', rows=rows, tail=messages[-50:],
                        model_history_rows=rows, seed_compaction=None)
        if model_rows is not None:
            expected.update(model_history_rows=model_rows,
                            seed_compaction=dict(changed=True, input_messages=rows, output_messages=model_rows))
            messages.append(dict(role='system', message_id=None, text='Контекст автоматически сжат'))
        return dict(session_id='seed', transcript=messages[-window:],
                    history=dict(before=max(0, len(messages) - window))), expected

    def test_compaction_counts_notice_even_when_model_keeps_every_message(self):
        for rows, model_rows in ((128, 100), (50, 50), (49, 1), (1, 1)):
            with self.subTest(rows=rows, model_rows=model_rows):
                snapshot, expected = self.fixture(rows, model_rows)
                self.assertEqual(check_snapshot(snapshot, expected), dict(
                    session_id='seed', messages=rows + 1, visible_messages=min(rows + 1, 50),
                    history_before=max(0, rows - 49), tail_matched=True))

    def test_full_compacted_snapshot_without_cursor(self):
        snapshot, expected = self.fixture(128, 100, window=129)
        del snapshot['history']
        self.assertEqual(check_snapshot(snapshot, expected), dict(
            session_id='seed', messages=129, visible_messages=129, history_before=0, tail_matched=True))

    def test_compaction_requires_exact_notice_and_total(self):
        snapshot, expected = self.fixture(128, 100)
        tail = snapshot['transcript']
        for change in (dict(role='assistant'), dict(message_id='128'), dict(text='other')):
            with self.subTest(change=change), self.assertRaisesRegex(AssertionError, 'compaction notice'):
                check_snapshot(dict(snapshot, transcript=tail[:-1] + [dict(tail[-1], **change)]), expected)
        for before in (78, 80):
            with self.subTest(before=before), self.assertRaisesRegex(AssertionError, 'message count'):
                check_snapshot(dict(snapshot, history=dict(before=before)), expected)

    def test_tail_checks_first_and_last_seeded_message_in_each_window(self):
        for model_rows in (None, 100):
            snapshot, expected = self.fixture(128, model_rows)
            for index, field in ((0, 'message_id'), (-1 if model_rows is None else -2, 'text')):
                with self.subTest(model_rows=model_rows, field=field):
                    tail = snapshot['transcript'].copy()
                    tail[index] = dict(tail[index], **{field: 'wrong'})
                    with self.assertRaisesRegex(AssertionError, 'message IDs/text'):
                        check_snapshot(dict(snapshot, transcript=tail), expected)

    def test_plain_snapshot_keeps_original_count_and_report(self):
        snapshot, expected = self.fixture(128)
        self.assertEqual(check_snapshot(snapshot, expected), dict(
            session_id='seed', messages=128, visible_messages=50, history_before=78, tail_matched=True))
        compacted, _ = self.fixture(128, 128)
        with self.assertRaisesRegex(AssertionError, 'message count'):
            check_snapshot(compacted, expected)
        with self.assertRaisesRegex(AssertionError, 'wrong resumed session'):
            check_snapshot(dict(snapshot, session_id='other'), expected)


class CaseReports(unittest.TestCase):
    def test_pressure_snapshot_preserves_available_counters_and_marks_absent_ones(self):
        from run import pressure_snapshot

        with TemporaryDirectory() as directory:
            root = Path(directory) / 'pressure'
            self.assertEqual(pressure_snapshot(root), dict(cpu=None, memory=None, io=None))
            root.mkdir()
            zero = 'some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n'
            busy = 'some avg10=1.50 avg60=0.28 avg300=0.06 total=350000\n'
            (root / 'memory').write_text(busy)
            (root / 'io').write_text(zero)
            self.assertEqual(pressure_snapshot(root), dict(cpu=None, memory=busy, io=zero))
            (root / 'cpu').write_text(zero)
            self.assertEqual(pressure_snapshot(root), dict(cpu=zero, memory=busy, io=zero))

    def test_pressure_snapshot_does_not_mask_other_read_errors(self):
        from run import pressure_snapshot

        with patch.object(Path, 'read_text', side_effect=PermissionError), self.assertRaises(PermissionError):
            pressure_snapshot()

    def test_republished_worker_invalidates_the_measured_generation_even_with_equal_bytes(self):
        with TemporaryDirectory() as directory:
            worker = Path(directory) / 'storage'
            worker.write_bytes(b'fixture')
            before = {worker: generation(worker)}
            replacement = worker.with_name('next')
            replacement.write_bytes(worker.read_bytes())
            verify_inputs(before)
            replacement.replace(worker)
            with self.assertRaisesRegex(RuntimeError, 'input changed.*storage'):
                verify_inputs(before)

    def test_extension_evidence_tracks_layout_content_permissions_and_new_packages(self):
        with TemporaryDirectory() as directory:
            a, b = (Path(directory) / name for name in ('before', 'after'))
            for tree in (a, b):
                (tree / 'граф/bin').mkdir(parents=True)
                (tree / 'граф/bin/view').write_bytes(b'worker')
                (tree / 'граф/extension.json').write_text('{}')
            expected = extension_tree_sha256(a, {})
            tracked = {}
            self.assertEqual(extension_tree_sha256(b, tracked), expected)
            verify_inputs(tracked)
            worker = b / 'граф/bin/view'
            worker.write_bytes(b'Worker')
            self.assertNotEqual(extension_tree_sha256(b, {}), expected)
            with self.assertRaises(RuntimeError):
                verify_inputs(tracked)
            worker.write_bytes(b'worker')
            worker.chmod(worker.stat().st_mode | 0o100)
            executable = extension_tree_sha256(b, {})
            self.assertNotEqual(executable, expected)
            worker.rename(worker.with_name('new'))
            tracked = {}
            self.assertNotEqual(extension_tree_sha256(b, tracked), executable)
            (b / 'new-package').mkdir()
            with self.assertRaises(RuntimeError):
                verify_inputs(tracked)
            (b / 'external').symlink_to(a, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, 'self-contained'):
                extension_tree_sha256(b, {})

    def test_standalone_case_and_aggregate_publish_the_same_result(self):
        for history_rows in (None, 7):
            with self.subTest(history_rows=history_rows), TemporaryDirectory() as directory:
                output = Path(directory)
                results = []
                for repeat, cache in enumerate(('first-app-cache', 'restart')):
                    target = output / cache
                    target.mkdir()
                    measured = dict(status='passed', cache=cache, stages={})
                    save_case_report(output, target, measured, results, messages=50, repeat=repeat,
                                     model_history_rows=history_rows)
                    standalone = json.loads((target / 'report.json').read_text())
                    aggregate = json.loads((output / 'report.json').read_text())
                    self.assertEqual(aggregate['status'], 'running')
                    self.assertEqual(aggregate['results'], results)
                    self.assertEqual(standalone, aggregate['results'][repeat])
                    self.assertEqual((standalone['messages'], standalone['repeat']), (50, repeat))
                    if history_rows is None:
                        self.assertNotIn('model_history_rows', standalone)
                    else:
                        self.assertEqual(standalone['model_history_rows'], history_rows)


class RunnerGuards(unittest.TestCase):
    def test_incomplete_memory_stops_before_validation_and_tears_down(self):
        import sys
        from types import SimpleNamespace
        from unittest.mock import MagicMock
        import run

        with TemporaryDirectory() as directory:
            case = Path(directory)
            journal = case / 'journal.jsonl'
            journal.write_text('fixture')
            args = SimpleNamespace(output=case, core='core', extensions='extensions',
                                   native='native', readiness='layout')
            sampler = MagicMock()
            recorder = sampler.Recorder.return_value.__enter__.return_value
            recorder.sample.return_value = dict(memory_incomplete_pids=[17])
            with patch.dict(sys.modules, proc_sampler=sampler), patch.object(run, 'terminate') as stop, \
                    patch.object(run.subprocess, 'Popen') as spawn:
                spawn.return_value.pid = 10
                spawn.return_value.poll.return_value = None
                with self.assertRaisesRegex(RuntimeError, r'incomplete process memory: \[17\]'):
                    run.run_case(args, case, case, case / 'bench.toml', False, {}, journal)
                stop.assert_called_once_with(spawn.return_value, sampler.Tree.return_value)

    def test_no_empty_or_unbounded_run_under_optimized_python(self):
        import os
        import subprocess
        import sys

        with TemporaryDirectory() as directory:
            root = Path(directory)
            runner = Path(__file__).with_name('run.py')
            flags = ('native', 'core', 'module', 'seeder', 'extensions', 'core-source', 'output', 'bgui')
            args = [arg for flag in flags for arg in ('--' + flag, root / flag)]
            for option, value in (('--repeats', '0'), ('--timeout', 'nan')):
                with self.subTest(option=option):
                    run = subprocess.run(
                        [sys.executable, '-O', runner, *args, '--bgui-session', 'synthetic', option, value],
                        env=dict(os.environ, WAYLAND_DISPLAY='synthetic'), capture_output=True, text=True, timeout=10)
                    self.assertEqual(run.returncode, 2, run.stderr)
                    self.assertIn(option, run.stderr.splitlines()[-1])
                    self.assertFalse((root / 'output').exists())


class ReadinessPolling(unittest.TestCase):
    def test_reads_only_new_complete_lines_and_preserves_final_trace(self):
        stage = 'chat.transcript.layout'
        with TemporaryDirectory() as directory:
            path = Path(directory) / 'native.log'
            path.write_bytes(
                b'backend noise\nPROTEUS_STARTUP malformed\n'
                b'PROTEUS_STARTUP {"stage":"backend.ready","elapsed_ms":2}\r\n'
                b'PROTEUS_HISTORY {"payload_bytes":250}\n'
            )
            with path.open('rb') as log, path.open('ab') as append:
                self.assertFalse(observe_readiness(log, stage))
                end = log.tell()
                for _ in range(3):
                    self.assertFalse(observe_readiness(log, stage))
                    self.assertEqual(log.tell(), end)
                append.write(b'PROTEUS_STARTUP {"stage":"chat.transcript.')
                append.flush()
                self.assertFalse(observe_readiness(log, stage))
                self.assertEqual(log.tell(), end)
                append.write(b'layout","elapsed_ms":8}')
                append.flush()
                self.assertFalse(observe_readiness(log, stage))
                self.assertEqual(log.tell(), end)
                append.write(b'\n')
                append.flush()
                self.assertTrue(observe_readiness(log, stage))
            append_event = b'PROTEUS_STARTUP {"stage":"chat.transcript.layout","elapsed_ms":9}\n'
            with path.open('ab') as append:
                append.write(append_event)
            stages, windows = traces(path)
            self.assertEqual(stages[stage]['elapsed_ms'], 8)
            self.assertEqual(stages['backend.ready']['elapsed_ms'], 2)
            self.assertEqual(windows, [{'payload_bytes': 250}])

    def test_final_trace_streams_mixed_line_boundaries_and_preserves_first_marker(self):
        from unittest.mock import patch

        with TemporaryDirectory() as directory:
            path = Path(directory) / 'native.log'
            path.write_bytes(
                b'log with bad byte \xff and PROTEUS_STARTUP {"stage":"boot","elapsed_ms":4}\r\n'
                b'PROTEUS_HISTORY {"rows":50}\vPROTEUS_HISTORY malformed\r'
                b'PROTEUS_STARTUP {"stage":"boot","elapsed_ms":8}\xe2\x80\xa8'
                b'PROTEUS_HISTORY {"rows":51}'
            )
            with patch.object(Path, 'read_text', side_effect=AssertionError('whole log read')):
                stages, windows = traces(path)
            self.assertEqual(stages, {'boot': {'stage': 'boot', 'elapsed_ms': 4}})
            self.assertEqual(windows, [{'rows': 50}, {'rows': 51}])


class RecorderLifecycle(unittest.TestCase):
    def test_recorder_failures_still_reap_the_tree_before_summary(self):
        import sys
        from types import SimpleNamespace
        from unittest.mock import MagicMock
        import run

        for failure in ('open', 'enter', 'startup', 'sample', 'teardown', 'summary'):
            with self.subTest(failure=failure), TemporaryDirectory() as directory:
                case = Path(directory)
                journal = case / 'journal.jsonl'
                journal.write_text('fixture')
                args = SimpleNamespace(output=case, core='core', extensions='extensions',
                                       native='native', readiness='layout')
                events = []

                def record(event, **details):
                    events.append(event)
                    if event == failure:
                        raise OSError(failure)

                sampler = MagicMock()
                manager = sampler.Recorder.return_value
                recorder = manager.__enter__.return_value
                sampler.Recorder.side_effect = lambda *_: record('open') or manager
                manager.__enter__.side_effect = lambda *_: record('enter') or recorder
                manager.__exit__.side_effect = lambda *_: record('summary')
                recorder.mark.side_effect = record
                # Force teardown without a real GUI or any idle timing assumptions.
                recorder.sample.side_effect = lambda: record('sample') or dict(memory_incomplete_pids=[17])
                with patch.dict(sys.modules, proc_sampler=sampler), patch.object(run.subprocess, 'Popen') as spawn, \
                        patch.object(run, 'terminate', side_effect=lambda *_: events.append('reap')) as stop:
                    spawn.return_value.pid = 10
                    spawn.return_value.poll.return_value = None
                    with self.assertRaisesRegex(OSError, failure):
                        run.run_case(args, case, case, case / 'bench.toml', False, {}, journal)
                    stop.assert_called_once_with(spawn.return_value, sampler.Tree.return_value)
                if failure in ('open', 'enter'):
                    self.assertEqual(events[-1], 'reap')
                else:
                    self.assertEqual(events[-3:], ['teardown', 'reap', 'summary'])


class IdleMemory(unittest.TestCase):
    def test_optional_breakdown_preserves_missing_and_zero(self):
        rows = [dict(pss_kib=10, pss_anon_kib=10, pss_shmem_kib=0),
                dict(pss_kib=20, pss_anon_kib=18, pss_file_kib=2, pss_shmem_kib=0)]
        self.assertEqual(idle_medians(rows, ('pss_kib',)),
                         dict(pss_kib=15, pss_anon_kib=14, pss_file_kib=None, pss_shmem_kib=0))


class IdleCpu(unittest.TestCase):
    def test_crossing_sample_is_not_idle_cpu_in_either_sampler(self):
        for modern in (False, True):
            with self.subTest(modern=modern):
                samples = [
                    dict(phase='settle'),
                    dict(phase='idle', interval_seconds=.30, interval_counters={'cpu_ticks': 30}),
                    dict(phase='idle', interval_seconds=.15, interval_counters={'cpu_ticks': 0}),
                ]
                if modern:
                    samples[1]['phase_interval_eligible'] = False
                    samples[2]['phase_interval_eligible'] = True
                self.assertEqual(idle_cpu(samples, 100), (0, 0, 1))

    def test_modern_flag_seen_before_idle_prevents_legacy_fallback(self):
        idle = [dict(phase='idle', interval_seconds=.25, interval_counters={'cpu_ticks': t})
                for t in (10, 0)]
        self.assertEqual(idle_cpu(idle, 100), (0, 0, 1))
        self.assertEqual(idle_cpu(idle, 100, prior_interval_flags=True), (None, None, 0))

    def test_both_cpu_summaries_use_the_same_intervals(self):
        samples = [
            dict(phase='idle', interval_seconds=.25, interval_counters={'cpu_ticks': 25},
                 phase_interval_eligible=True),
            dict(phase='idle', interval_seconds=.75, interval_counters={'cpu_ticks': 0},
                 phase_interval_eligible=True),
            dict(phase='idle', interval_seconds=2, interval_counters={'cpu_ticks': 2000},
                 phase_interval_eligible=False),
            dict(phase='idle', interval_seconds=5, interval_counters={'cpu_ticks': 5000}),
        ]
        self.assertEqual(idle_cpu(samples, 100), (50, 25, 2))

    def test_absent_or_invalid_intervals_do_not_mean_zero_cpu(self):
        samples = [
            dict(phase='idle', interval_seconds=None, interval_counters=None),
            dict(phase='idle', interval_seconds=float('inf'), interval_counters={'cpu_ticks': 2}),
        ]
        self.assertEqual(idle_cpu(samples, 100), (None, None, 0))


class FixtureIdentity(unittest.TestCase):
    def test_seeded_journal_is_bound_to_this_case_and_row_count(self):
        from run import seeded_journal

        with TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            config = root / 'config'
            session = config / 'sessions/workspace/seed'
            session.mkdir(parents=True)
            journal = session / 'journal.jsonl'
            journal.write_bytes(b'synthetic history')
            self.assertEqual(seeded_journal(config, dict(rows=5, session_dir=str(session)), 5), journal)
            with self.assertRaisesRegex(ValueError, 'unexpected history row count'):
                seeded_journal(config, dict(rows=4, session_dir=str(session)), 5)
            other = root / 'other-case'
            other.mkdir()
            (other / 'journal.jsonl').write_bytes(b'other synthetic history')
            with self.assertRaisesRegex(ValueError, 'outside this benchmark case'):
                seeded_journal(config, dict(rows=5, session_dir=str(other)), 5)

    def test_second_journal_breaks_single_fixture_evidence(self):
        from run import require_single_journal, seeded_journal

        with TemporaryDirectory() as directory:
            config = Path(directory).resolve() / 'config'
            session = config / 'sessions/workspace/seed'
            session.mkdir(parents=True)
            journal = session / 'journal.jsonl'
            journal.write_bytes(b'synthetic history')
            seed = dict(rows=5, session_dir=str(session))
            self.assertEqual(seeded_journal(config, seed, 5), journal)
            extra = session.with_name('extra') / 'journal.jsonl'
            extra.parent.mkdir()
            extra.write_bytes(b'unexpected distinct session')
            with self.assertRaisesRegex(ValueError, 'only the declared journal'):
                seeded_journal(config, seed, 5)
            with self.assertRaisesRegex(ValueError, 'only the declared journal'):
                require_single_journal(config, journal)


if __name__ == '__main__':
    unittest.main()

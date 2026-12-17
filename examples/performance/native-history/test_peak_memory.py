"""The total-tree peak, not each role's peak, selects the attribution sample."""
import hashlib
import json
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from peak_memory import inspect


class PeakMemoryTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.case = Path(temp.name)
        (self.case / 'report.json').write_text(json.dumps(dict(
            status='passed', messages=5000, cache='restart', repeat=0,
            measured_peak_kib={'pss_kib': 120}, median={'pss_kib': 60})))

    def sample(self, i, phase, gui, modules):
        return dict(type='sample', sequence=i, phase=phase, pss_kib=gui + modules,
                    memory_incomplete_pids=[], groups={
                        'gui': dict(pss_kib=gui, process_count=1),
                        'modules': dict(pss_kib=modules, process_count=2)})

    def write_rows(self, *rows):
        (self.case / 'samples.jsonl').write_text(''.join(json.dumps(r) + '\n' for r in rows))

    def test_complete_receipt_rejects_partial_and_mixed_streams_even_with_matching_peak(self):
        report = self.case / 'report.json'
        saved = json.loads(report.read_text())
        # The sampler keeps the last tied peak; attribution still uses the first.
        counters = dict(samples=4, peak_samples={'pss_kib': dict(sequence=1, monotonic_ns=42)})
        report.write_text(json.dumps(dict(saved, counters=counters)))
        start = self.sample(0, 'startup', 100, 20)
        tie = self.sample(1, 'startup', 20, 100)
        settle = self.sample(2, 'settle', 20, 70)
        idle = self.sample(3, 'idle', 20, 40)
        summary = dict(type='summary', **counters)
        marker = dict(type='phase', phase='settle')
        rows = [start, tie, marker, settle, idle]
        self.write_rows(*rows, summary)
        self.assertEqual(inspect(self.case)['sequence'], 0)
        for broken in (rows, [*rows[:-1], summary], [start, tie, marker, idle, summary],
                       [start, tie, tie, idle, summary], [*rows, summary, summary],
                       [*rows, dict(summary, peak_samples={})]):
            with self.subTest(events=broken), self.assertRaisesRegex(ValueError, 'sample'):
                self.write_rows(*broken)
                inspect(self.case)

    def test_idle_receipt_checks_displayed_medians_even_with_the_same_peaks_and_counts(self):
        report = self.case / 'report.json'
        saved = json.loads(report.read_text())
        saved['counters'] = dict(samples=3)
        first = dict(self.sample(1, 'idle', 19, 40), phase_interval_eligible=False,
                     private_kib=50, swap_pss_kib=2, pss_anon_kib=53, pss_shmem_kib=0)
        last = dict(self.sample(2, 'idle', 22, 40), phase_interval_eligible=True,
                    private_kib=53, swap_pss_kib=0, pss_anon_kib=55, pss_file_kib=7, pss_shmem_kib=0)
        self.write_rows(self.sample(0, 'startup', 100, 20), first, last, dict(type='summary', samples=3))
        median = dict(pss_kib=60.5, private_kib=51.5, swap_pss_kib=1, pss_anon_kib=54,
                      pss_file_kib=None, pss_shmem_kib=0)
        report.write_text(json.dumps(dict(saved, median=median)))
        self.assertEqual(inspect(self.case)['idle_median'], median)
        for key, value in median.items():
            wrong = {**median, key: 0 if value is None else value + 1}
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, 'idle median.*' + key):
                report.write_text(json.dumps(dict(saved, median=wrong)))
                inspect(self.case)

    def test_tracked_case_needs_idle_samples_and_the_recorded_fields(self):
        report = self.case / 'report.json'
        saved = json.loads(report.read_text())
        for row, median in ((self.sample(0, 'startup', 100, 20), {'pss_kib': 120}),
                            (self.sample(0, 'idle', 100, 20), {}),
                            (self.sample(0, 'idle', 100, 20), {'pss_kib': 120, 'private_kib': 42})):
            with self.subTest(row=row, median=median), self.assertRaisesRegex(ValueError, 'idle'):
                report.write_text(json.dumps(dict(saved, counters=dict(samples=1), median=median)))
                self.write_rows(row, dict(type='summary', samples=1))
                inspect(self.case)

    def test_native_termination_census_is_counted_but_not_measured(self):
        report = self.case / 'report.json'
        saved = json.loads(report.read_text())
        counters = dict(samples=4, peak_samples={'pss_kib': dict(sequence=3, phase='teardown')})
        report.write_text(json.dumps(dict(saved, counters=counters)))
        summary = dict(type='summary', **counters)
        start = self.sample(0, 'startup', 100, 20)
        first = self.sample(1, 'idle', 20, 40)
        last = self.sample(2, 'idle', 30, 30)
        marker = dict(type='phase', phase='teardown', details={})
        # The runner's final census updates Tree.totals() only. A recorder
        # that actually persisted that sample must not get a second credit.
        for extra in ([], [self.sample(3, 'teardown', 200, 10)]):
            self.write_rows(start, first, last, marker, *extra, summary)
            result = inspect(self.case)
            self.assertEqual(result['peak']['pss_kib'], 120)
            self.assertEqual(result['phase_samples'], dict(startup=1, settle=0, idle=2))
        for broken in ([start, first, marker], [start, first, last],
                       [start, marker, first, last], [start, first, last, marker, marker],
                       [start, first, dict(last, phase='settle'), marker]):
            with self.subTest(events=broken), self.assertRaisesRegex(ValueError, 'sample'):
                self.write_rows(*broken, summary)
                inspect(self.case)

    def test_first_tied_maximum_preserves_group_attribution_and_missing_category(self):
        self.write_rows(self.sample(0, 'startup', 95, 5), self.sample(1, 'settle', 30, 90),
                        self.sample(2, 'idle', 40, 80), self.sample(3, 'teardown', 200, 10))
        result = inspect(self.case)
        self.assertEqual((result['sequence'], result['peak']['pss_kib']), (1, 120))
        self.assertEqual(result['groups_at_peak']['gui']['pss_kib'], 30)
        self.assertIsNone(result['groups_at_peak']['modules']['pss_file_kib'])

    def test_phase_peaks_use_first_simultaneous_sample_and_check_startup_receipt(self):
        report = self.case / 'report.json'
        saved = json.loads(report.read_text())
        saved['startup_peak_kib'] = {'pss_kib': 100}
        report.write_text(json.dumps(saved))
        self.write_rows(self.sample(0, 'startup', 95, 5), self.sample(1, 'startup', 5, 95),
                        self.sample(2, 'settle', 30, 90), self.sample(3, 'idle', 40, 75),
                        self.sample(4, 'teardown', 200, 10))
        result = inspect(self.case)
        self.assertEqual(result['phase_samples'], {'startup': 2, 'settle': 1, 'idle': 1})
        peaks = result['phase_peaks']
        self.assertEqual([peaks[p]['sequence'] for p in ('startup', 'settle', 'idle')], [0, 2, 3])
        self.assertEqual(peaks['startup']['groups_at_peak']['modules']['pss_kib'], 5)
        self.assertEqual(peaks['settle']['groups_at_peak'], result['groups_at_peak'])
        self.assertEqual(peaks['idle']['peak']['pss_kib'], 115)
        saved['startup_peak_kib']['pss_kib'] = 120
        report.write_text(json.dumps(saved))
        with self.assertRaisesRegex(ValueError, 'startup'):
            inspect(self.case)

    def test_missing_startup_is_not_zero_and_bad_non_global_phase_cannot_be_attributed(self):
        report = self.case / 'report.json'
        saved = json.loads(report.read_text())
        saved['startup_peak_kib'] = {'pss_kib': None}
        report.write_text(json.dumps(saved))
        idle = self.sample(1, 'idle', 30, 90)
        self.write_rows(idle)
        self.assertIsNone(inspect(self.case)['phase_peaks']['startup'])
        self.write_rows(dict(self.sample(0, 'settle', 1, 2), groups={}), idle)
        with self.assertRaisesRegex(ValueError, 'group PSS'):
            inspect(self.case)

    def test_incomplete_and_mismatched_sources_are_not_a_comparison(self):
        valid = self.sample(1, 'settle', 30, 90)
        for row in (dict(valid, memory_incomplete_pids=[17]), dict(valid, pss_kib=119),
                    dict(valid, groups={}), self.sample(1, 'teardown', 30, 90)):
            with self.subTest(row=row), self.assertRaises(ValueError):
                self.write_rows(row)
                inspect(self.case)


def digest(label):
    return hashlib.sha256(label.encode()).hexdigest()


class ComparisonTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.roots = [Path(temp.name) / tag for tag in ('before', 'after')]
        self.cases = [root / 'rows-50000-repeat-0' / 'first' for root in self.roots]
        for index, case in enumerate(self.cases):
            case.mkdir(parents=True)
            (case / 'report.json').write_text(json.dumps(dict(
                status='passed', messages=50000, cache='first-app-cache', repeat=0,
                measured_peak_kib={'pss_kib': 120 + index}, median={'pss_kib': 60})))
            (case / 'samples.jsonl').write_text(json.dumps(dict(
                type='sample', phase='startup', sequence=1, pss_kib=120 + index,
                memory_incomplete_pids=[], groups={
                    'gui': dict(pss_kib=120 + index, process_count=1)})))
            manifest = dict(
                parameters=dict(text_repeats=4, append_chunk_rows=None, readiness='layout',
                                settle=5, idle=5, interval=0.2),
                os_cache='warm', scope='tree',
                harness_sources={str(self.roots[index] / name): digest(name)
                                 for name in ('run.py', 'proc_sampler.py', 'verify.py', 'journal.py')},
                binaries={key: dict(path=str(self.roots[index] / key), sha256=digest(label))
                          for key, label in [('native', f'native-{index}'), ('core', 'core'),
                                              ('module', 'module'), ('storage', 'storage'),
                                              ('seeder', 'seed')]})
            (self.roots[index] / 'manifest.json').write_text(json.dumps(manifest))

    def run_cli(self, *cases):
        return subprocess.run([sys.executable, str(Path(__file__).with_name('peak_memory.py')), *cases],
                              text=True, capture_output=True)

    def test_different_build_hashes_and_paths_keep_a_valid_comparison(self):
        run = self.run_cli(*self.cases)
        self.assertEqual(run.returncode, 0, run.stderr)
        result = json.loads(run.stdout)
        self.assertEqual(result['peak_delta_kib']['pss_kib'], 1)
        self.assertEqual([result['binary_sha256'][side]['native'] for side in ('before', 'after')],
                         [digest('native-0'), digest('native-1')])

    def test_legacy_warning_preserves_stdout_but_a_stale_tracked_median_has_no_delta(self):
        run = self.run_cli(*self.cases)
        self.assertEqual(json.loads(run.stdout)['idle_median_delta_kib']['pss_kib'], 0)
        self.assertIn('idle median not verified', run.stderr)
        case = self.cases[1]
        report = case / 'report.json'
        saved = json.loads(report.read_text())
        saved['counters'] = dict(samples=1)
        report.write_text(json.dumps(saved))
        stream = case / 'samples.jsonl'
        row = dict(json.loads(stream.read_text()), sequence=0, phase='idle')
        stream.write_text(json.dumps(row) + '\n' + json.dumps(dict(type='summary', samples=1)))
        for args in ([case], self.cases):
            run = self.run_cli(*args)
            self.assertEqual((run.returncode, run.stdout), (2, ''))
            self.assertIn('idle median', run.stderr)

    def test_idle_helper_requires_matching_version_and_hash_on_both_sides(self):
        paths = [root / 'manifest.json' for root in self.roots]
        for i, path in enumerate(paths):
            data = json.loads(path.read_text())
            data['idle_memory_version'] = 1
            key = str(self.roots[i] / 'native_memory.py')
            data['harness_sources'][key] = digest('native_memory.py')
            path.write_text(json.dumps(data))
            run = self.run_cli(*self.cases)
            self.assertEqual((run.returncode, run.stdout), (2, ''))
            self.assertIn('counters.samples' if i else 'harness_sources', run.stderr)
        for case in self.cases:
            report = case / 'report.json'
            row = json.loads((case / 'samples.jsonl').read_text())
            saved = json.loads(report.read_text())
            saved['counters'] = dict(samples=1)
            saved['median'] = {'pss_kib': row['pss_kib']}
            report.write_text(json.dumps(saved))
            (case / 'samples.jsonl').write_text(
                json.dumps(dict(row, sequence=0, phase='idle')) + '\n' +
                json.dumps(dict(type='summary', samples=1)))
        verified = self.run_cli(*self.cases)
        self.assertEqual((verified.returncode, verified.stderr), (0, ''))
        self.assertEqual(json.loads(verified.stdout)['idle_median_delta_kib']['pss_kib'], 1)
        for version, sha in ((1, None), (1, digest('changed')), (True, digest('native_memory.py')),
                             (2, digest('native_memory.py')), (None, digest('native_memory.py'))):
            bad = dict(data, idle_memory_version=version, harness_sources=dict(data['harness_sources']))
            if version is None:
                del bad['idle_memory_version']
            if sha is not None:
                bad['harness_sources'][key] = sha
            else:
                del bad['harness_sources'][key]
            path.write_text(json.dumps(bad))
            run = self.run_cli(*self.cases)
            self.assertEqual((run.returncode, run.stdout), (2, ''))
            self.assertIn('harness_sources', run.stderr)

    def test_global_delta_can_hide_a_shift_from_startup_to_settle(self):
        for case, startup, settle in zip(self.cases, (120, 80), (81, 121)):
            rows = [dict(type='sample', sequence=i, phase=phase, memory_incomplete_pids=[],
                         pss_kib=pss, groups={'gui': dict(pss_kib=pss, process_count=1)})
                    for i, (phase, pss) in enumerate((('startup', startup), ('settle', settle)))]
            (case / 'samples.jsonl').write_text(''.join(json.dumps(r) + '\n' for r in rows))
        run = self.run_cli(*self.cases)
        self.assertEqual(run.returncode, 0, run.stderr)
        result = json.loads(run.stdout)
        self.assertEqual(result['peak_delta_kib']['pss_kib'], 1)
        delta = result['phase_peak_delta_kib']
        self.assertEqual(delta['startup']['pss_kib'], -40)
        self.assertEqual(delta['settle']['pss_kib'], 40)
        self.assertIsNone(delta['settle']['pss_file_kib'])
        self.assertIsNone(delta['idle'])

    def test_same_row_count_but_different_workload_has_no_delta(self):
        path = self.roots[1] / 'manifest.json'
        baseline = path.read_text()
        for key, value in dict(text_repeats=16, append_chunk_rows=782, readiness='render',
                               settle=2, idle=10, interval=.05).items():
            with self.subTest(key=key):
                altered = json.loads(baseline)
                altered['parameters'][key] = value
                path.write_text(json.dumps(altered))
                run = self.run_cli(*self.cases)
                self.assertEqual(run.returncode, 2)
                self.assertIn(key, run.stderr)
                self.assertEqual(run.stdout, '')

    def test_different_harness_or_seeder_has_no_delta(self):
        path = self.roots[1] / 'manifest.json'
        baseline = path.read_text()
        for field in ('harness_sources', 'seeder'):
            with self.subTest(field=field):
                altered = json.loads(baseline)
                if field == 'harness_sources':
                    a, b = list(altered[field])[:2]
                    altered[field][a], altered[field][b] = altered[field][b], altered[field][a]
                else:
                    altered['binaries'][field]['sha256'] = 'changed'
                path.write_text(json.dumps(altered))
                run = self.run_cli(*self.cases)
                self.assertEqual(run.returncode, 2)
                self.assertIn(field, run.stderr)
                self.assertEqual(run.stdout, '')

    def test_missing_binary_or_ambiguous_harness_has_no_delta(self):
        path = self.roots[1] / 'manifest.json'
        baseline = path.read_text()
        for key in ('storage', 'harness_sources', 'SHA-256'):
            with self.subTest(key=key):
                altered = json.loads(baseline)
                if key == 'storage':
                    del altered['binaries'][key]
                elif key == 'SHA-256':
                    altered['binaries']['native']['sha256'] = None
                else:
                    altered[key]['/other/run.py'] = digest('other-runner')
                path.write_text(json.dumps(altered))
                run = self.run_cli(*self.cases)
                self.assertEqual(run.returncode, 2)
                self.assertIn(key, run.stderr)
                self.assertEqual(run.stdout, '')

    def test_extension_change_needs_two_receipts_and_explicit_intent(self):
        def fingerprint(index, value):
            path = self.roots[index] / 'manifest.json'
            data = json.loads(path.read_text())
            data['extension_tree_sha256'] = value
            path.write_text(json.dumps(data))

        allow = '--allow-extension-change'
        legacy = self.run_cli(*self.cases)
        self.assertEqual(json.loads(legacy.stdout)['extension_tree_sha256'], dict(before=None, after=None))
        fingerprint(0, digest('A'))
        self.assertEqual(self.run_cli(allow, *self.cases).returncode, 2)
        fingerprint(1, digest('A'))
        self.assertEqual(self.run_cli(*self.cases).returncode, 0)
        fingerprint(1, digest('B'))
        rejected = self.run_cli(*self.cases)
        self.assertEqual((rejected.returncode, rejected.stdout), (2, ''))
        self.assertIn('extension_tree_sha256', rejected.stderr)
        explicit = json.loads(self.run_cli(allow, *self.cases).stdout)
        self.assertEqual(explicit['extension_tree_sha256'], dict(before=digest('A'), after=digest('B')))
        fingerprint(1, None)
        self.assertEqual(self.run_cli(allow, *self.cases).returncode, 2)

    def test_single_inspection_without_manifest_still_works(self):
        (self.roots[1] / 'manifest.json').unlink()
        self.assertEqual(self.run_cli(self.cases[1]).returncode, 0)
        self.assertEqual(self.run_cli(*self.cases).returncode, 2)

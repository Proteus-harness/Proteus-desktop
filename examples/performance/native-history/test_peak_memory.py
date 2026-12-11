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

    def test_first_tied_maximum_preserves_group_attribution_and_missing_category(self):
        self.write_rows(self.sample(0, 'startup', 95, 5), self.sample(1, 'settle', 30, 90),
                        self.sample(2, 'idle', 40, 80), self.sample(3, 'teardown', 200, 10))
        result = inspect(self.case)
        self.assertEqual((result['sequence'], result['peak']['pss_kib']), (1, 120))
        self.assertEqual(result['groups_at_peak']['gui']['pss_kib'], 30)
        self.assertIsNone(result['groups_at_peak']['modules']['pss_file_kib'])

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

    def test_single_inspection_without_manifest_still_works(self):
        (self.roots[1] / 'manifest.json').unlink()
        self.assertEqual(self.run_cli(self.cases[1]).returncode, 0)
        self.assertEqual(self.run_cli(*self.cases).returncode, 2)

"""Build-report parsing only: no compiler, sampler or Portable process."""
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock, patch

import run
from run import build_log_summary


class BuildLogTests(unittest.TestCase):
    def test_streamed_lines_keep_the_same_evidence_in_order(self):
        lines = iter(["ignored\n", "   Compiling a v1\n", "+ cmd \n",
                      "   Compiling a v1\v  Finished `dev` profile in 1s\n",
                      "+ echo Finished `release` profile"])
        self.assertEqual(build_log_summary(lines), {
            "compiled_packages": ["Compiling a v1", "Compiling a v1"],
            "cargo_finished": ["Finished `dev` profile in 1s", "+ echo Finished `release` profile"],
            "commands": ["+ cmd ", "+ echo Finished `release` profile"],
        })
        self.assertEqual(build_log_summary([]),
                         {"compiled_packages": [], "cargo_finished": [], "commands": []})


class BuildArtifactTests(unittest.TestCase):
    def test_measure_inventories_the_build_environment_destination_not_the_base(self):
        scripts = Path(__file__).resolve().parents[3] / 'scripts'
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for dirname, size in (('Proteus', 7), ('Proteus-Forge', 19), ('input-base', 31)):
                directory = root / 'build' / dirname / 'bin'
                directory.mkdir(parents=True)
                (directory / 'client').write_bytes(b'x' * size)
                share = directory.parent / 'share'
                share.mkdir()
                manifest = {'build_mode': 'partial', 'sources': {
                    'Proteus-core': {'commit': 'retained', 'dirty': False},
                    'Proteus-modules': {'commit': 'modules', 'dirty': False},
                }, 'module_sdk_source': {'commit': dirname, 'dirty': False}}
                (share / 'release-sources.json').write_text(json.dumps(manifest))
            args = SimpleNamespace(output=root, portable_flags=['--components', 'modules', '--base',
                                                               str(root / 'build/input-base')],
                                   components=['modules'], jobs=1, interval=0.1, source_revisions={
                                       'core': {'head': 'Proteus', 'changes': []},
                                       'modules': {'head': 'modules', 'changes': []},
                                   })
            process = MagicMock(returncode=0)
            process.poll.return_value = 0
            sampler = SimpleNamespace(Tree=MagicMock(), Recorder=MagicMock())
            sampler.Tree.return_value.totals.return_value = {}
            with (patch.object(run, 'ROOT', root), patch.dict(sys.modules, proc_sampler=sampler),
                  patch.object(sys, 'path', [str(scripts), *sys.path]),
                  patch.object(run.subprocess, 'Popen', return_value=process)):
                for i, (env, size) in enumerate((
                    ({}, 7), ({'PROTEUS_FORGE_BINARY': ''}, 7),
                    ({'PROTEUS_FORGE_BINARY': '/somewhere/forge'}, 19),
                )):
                    with self.subTest(env=env):
                        result = run.measure(args, i, env)
                        self.assertEqual(result['portable']['binaries'], {'client': size})
                        dirname = 'Proteus' if size == 7 else 'Proteus-Forge'
                        self.assertEqual(result['portable']['root'], str(root / 'build' / dirname))
                        packaged = result['portable']['source_manifest']
                        self.assertEqual(packaged['sources']['Proteus-core']['commit'], 'retained')
                        self.assertEqual(packaged['module_sdk_source']['commit'], dirname)
                        self.assertEqual(result['portable']['source_checks'], {
                            'modules': 'same_clean_head',
                            'module_sdk': 'same_clean_head' if size == 7 else 'different_head',
                        })
                        saved = json.loads((root / f'run-{i:02}/report.json').read_text())
                        self.assertEqual(saved['portable'], result['portable'])

    def test_sdk_follows_core_only_for_full_packages_and_dirty_is_not_a_clean_match(self):
        scripts = Path(__file__).resolve().parents[3] / 'scripts'
        inputs = {'core': {'head': 'A', 'changes': []}, 'modules': {'head': 'B', 'changes': []},
                  'tui': {'head': 'C', 'changes': []}}
        manifest = {'sources': {'Proteus-core': {'commit': 'A', 'dirty': False},
                                'Proteus-modules': {'commit': 'B', 'dirty': False},
                                'Proteus-tui': {'commit': 'C', 'dirty': False}}}
        with patch.object(sys, 'path', [str(scripts), *sys.path]):
            self.assertEqual(run.source_checks(manifest, ['core', 'modules'], inputs),
                             dict.fromkeys(['core', 'modules', 'tui', 'module_sdk'], 'same_clean_head'))
            manifest['build_mode'] = 'partial'
            inputs['modules']['changes'] = [' M lib.rs']
            self.assertEqual(run.source_checks(manifest, ['modules'], inputs),
                             {'modules': 'dirty', 'module_sdk': 'unknown'})
            manifest['module_sdk_source'] = {'commit': 'A', 'dirty': True}
            self.assertEqual(run.source_checks(manifest, ['modules'], inputs)['module_sdk'], 'dirty')
            manifest['sources']['Proteus-tui']['commit'] = 'D'
            self.assertEqual(run.source_checks(manifest, ['core'], inputs),
                             {'core': 'same_clean_head', 'tui': 'different_head'})
            del manifest['sources']['Proteus-tui']
            self.assertEqual(run.source_checks(manifest, ['core'], inputs)['tui'], 'unknown')

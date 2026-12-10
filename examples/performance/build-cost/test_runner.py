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
            args = SimpleNamespace(output=root, portable_flags=['--base', str(root / 'build/input-base')],
                                   jobs=1, interval=0.1)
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
                        saved = json.loads((root / f'run-{i:02}/report.json').read_text())
                        self.assertEqual(saved['portable'], result['portable'])

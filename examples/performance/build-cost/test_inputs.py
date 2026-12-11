"""Build-cost source reporting without a compiler, sampler or Portable launch."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
import types
import unittest
from unittest.mock import Mock, call, patch

import run


class InputScopeTests(unittest.TestCase):
    def test_read_only_core_sdk_is_recorded_without_building_its_cargo_graph(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # measure() is stubbed, but the runner still resolves and fingerprints
            # the sampler. Supply a real, inert source in the requested checkout.
            sampler = root / "sampler/examples/performance/common/proc_sampler.py"
            sampler.parent.mkdir(parents=True)
            sampler.touch()
            paths = {name: root / name for name in ("harness", "modules")}
            for index, selected in enumerate((["modules"], ["core", "modules"], ["desktop"])):
                with self.subTest(components=selected):
                    output = root / f"report-{index}"
                    resolver = Mock(side_effect=paths.__getitem__)
                    revision = Mock(side_effect=lambda path: {"root": str(path)})
                    result = {"exit_code": 0, "time": {"wall_seconds": 0},
                              "sampled_tree": {"sampled_simultaneous_peaks_kib": {"pss_kib": 0}}}
                    with (
                        patch.object(run, "ROOT", root / "desktop"),
                        patch.object(run, "revision", revision),
                        patch.object(run, "complexity", return_value={}) as graph,
                        patch.object(run, "measure", return_value=result) as measure,
                        patch.object(run.sys, "path", run.sys.path.copy()),
                        patch.object(run.sys, "argv", ["run.py", "--runs", "1", "--output", str(output),
                                                       "--components", *selected, "--core-source", str(root / "sampler")]),
                        patch.dict(run.sys.modules, {"sources": types.SimpleNamespace(resolve=resolver)}),
                        contextlib.redirect_stdout(io.StringIO()),
                    ):
                        run.main()
                    report = json.loads((output / "report.json").read_text())
                    inputs = ({"core": paths["harness"], "modules": paths["modules"]}
                              if "modules" in selected else {"desktop": root / "desktop"})
                    self.assertEqual(report["sources"], {key: {"root": str(path)} for key, path in inputs.items()})
                    self.assertCountEqual(revision.call_args_list, [call(path) for path in inputs.values()])
                    self.assertCountEqual(resolver.call_args_list,
                                          [call("harness"), call("modules")] if "modules" in selected else [])
                    self.assertCountEqual(graph.call_args_list, [call(inputs[key]) for key in selected])
                    self.assertEqual(measure.call_args.args[0].portable_flags, ["--components", *selected])

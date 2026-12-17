"""Build-cost source reporting without a compiler, sampler or Portable launch."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
import types
import unittest
from unittest.mock import ANY, Mock, call, patch

import run


class InputScopeTests(unittest.TestCase):
    def test_read_only_core_sdk_is_recorded_without_building_its_cargo_graph(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "desktop").mkdir()
            # measure() is stubbed, but the runner still resolves and fingerprints
            # the sampler. Supply a real, inert source in the requested checkout.
            sampler = root / "sampler/examples/performance/common/proc_sampler.py"
            sampler.parent.mkdir(parents=True)
            sampler.touch()
            scripts = Path(__file__).resolve().parents[3] / "scripts"
            paths = {name: root / name for name in ("harness", "modules", "extensions", "tui")}
            cases = (["modules"], ["core", "modules"], ["desktop"], ["core"], ["extensions"], None)
            for index, selected in enumerate(cases):
                flags = ["--components", *selected] if selected else ["--full"]
                selected = selected or ["desktop", "core", "modules", "extensions"]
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
                        patch.object(run.sys, "path", [str(scripts), *run.sys.path]),
                        patch.object(run.sys, "argv", ["run.py", "--runs", "1", "--output", str(output),
                                                       *flags, "--core-source", str(root / "sampler")]),
                        patch.dict(run.sys.modules, {"sources": types.SimpleNamespace(source_resolver=lambda: resolver)}),
                        patch.dict(run.os.environ, {"RUSTUP_TOOLCHAIN": "native",
                                                    "PROTEUS_TUI_TARGET_DIR": "../tui-target"}),
                        contextlib.redirect_stdout(io.StringIO()),
                    ):
                        run.main()
                    report = json.loads((output / "report.json").read_text())
                    inputs = {key: root / ("harness" if key == "core" else key) for key in selected}
                    if "core" in selected:
                        inputs["tui"] = paths["tui"]
                    if "modules" in selected:
                        inputs["core"] = paths["harness"]
                    self.assertEqual(report["components"], selected)
                    self.assertEqual(report["sources"], {key: {"root": str(path)} for key, path in inputs.items()})
                    self.assertCountEqual(revision.call_args_list, [call(path) for path in inputs.values()])
                    self.assertCountEqual(resolver.call_args_list,
                                          [call(path.name) for key, path in inputs.items() if key != "desktop"])
                    graphs = [call(inputs[key]) for key in selected]
                    if "core" in selected:
                        graphs.append(call(paths["tui"] / "packages/cli-rs", ANY))
                        tui_env = graph.call_args.args[1]
                        self.assertEqual(tui_env["CARGO_TARGET_DIR"], str(root / "tui-target"))
                        self.assertEqual(tui_env["RUSTUP_TOOLCHAIN"], "native")
                    self.assertCountEqual(graph.call_args_list, graphs)
                    self.assertEqual(measure.call_args.args[0].portable_flags, flags)

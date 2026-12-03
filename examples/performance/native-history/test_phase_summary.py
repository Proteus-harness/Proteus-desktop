"""Phase extraction from invented saved reports; no runtime or GUI."""
import contextlib
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from phase_summary import main, phases, summarize


def stages(**marks):
    return {name: {"stage": name, "elapsed_ms": value} for name, value in marks.items()}


def result(cache, marks, **extra):
    return dict(status="passed", messages=50000, cache=cache, stages=marks, **extra)


class PhaseSummaryTests(unittest.TestCase):
    def test_pairs_use_one_run_and_keep_cache_modes_separate(self):
        runs = [
            result("first-app-cache", stages(**{"backend.ready": backend, "chat.snapshot.applied": apply}))
            for backend, apply in ((120, 121), (200, 500), (300, 301))
        ]
        runs.append(result("restart", stages(**{"backend.ready": 70, "chat.snapshot.applied": 90})))
        first, warm = summarize(dict(status="passed", results=runs))["cases"]
        # Subtracting the endpoint medians would give 101 instead of 1.
        self.assertEqual(first["phases_ms"]["backend_ready_to_snapshot_apply_entry"],
                         dict(observed=3, missing=0, median=1, min=1, max=300))
        self.assertEqual(warm["phases_ms"]["backend_ready_to_snapshot_apply_entry"]["median"], 20)

    def test_ordered_marks_and_optional_span(self):
        trace = stages(**{"process.start": 1, "window.create": 5, "backend.ready": 100,
                          "workspace.boot.applied": 110, "chat.saved_tail.applied": 115,
                          "chat.snapshot.applied": 123,
                          "chat.transcript.layout": 160, "workspace.boot": 125})
        trace["workspace.boot"]["duration_ms"] = 100
        detail = phases(trace)
        self.assertEqual(detail["process_to_backend_ready"], 99)
        self.assertEqual(detail["process_to_window_create"], 4)
        self.assertEqual(detail["backend_ready_to_first_layout"], 60)
        self.assertEqual(detail["workspace_boot_duration"], 100)
        self.assertEqual(detail["workspace_boot_start_to_backend_ready"], 75)
        self.assertEqual(detail["backend_ready_to_snapshot_apply_entry"], 23)
        self.assertEqual(detail["backend_ready_to_workspace_apply_entry"], 10)
        self.assertEqual(detail["workspace_apply_entry_to_snapshot_apply_entry"], 13)
        self.assertEqual(detail["snapshot_apply_entry_to_first_layout"], 37)
        self.assertEqual(detail["saved_tail_applied_to_first_layout"], 45)
        trace["chat.transcript.layout"]["elapsed_ms"] = 120
        trace["backend.ready"]["elapsed_ms"] = 130
        self.assertIsNone(phases(trace)["snapshot_apply_entry_to_first_layout"])
        self.assertIsNone(phases(trace)["workspace_boot_start_to_backend_ready"])
        self.assertIsNone(phases(trace)["backend_ready_to_workspace_apply_entry"])

    def test_missing_old_layout_and_invalid_values_are_not_inferred(self):
        legacy = stages(**{"process.start": 0, "chat.transcript.render": 90,
                           "backend.ready": float("nan"), "chat.snapshot.applied": True})
        legacy["chat.saved_tail.applied"] = {"stage": "another.mark", "elapsed_ms": 50}
        run = result("restart", legacy, external_readiness_observed_s=0.001)
        current = result("restart", stages(**{"process.start": 0, "chat.transcript.layout": 120}))
        details = summarize(dict(results=[run, current]))["cases"][0]["phases_ms"]
        self.assertEqual(details["process_to_first_render"]["median"], 90)
        self.assertEqual(details["process_to_first_layout"], dict(observed=1, missing=1, median=120, min=120, max=120))
        self.assertEqual(details["backend_ready_to_snapshot_apply_entry"],
                         dict(observed=0, missing=2, median=None, min=None, max=None))
        self.assertEqual(details["saved_tail_applied_to_first_layout"]["observed"], 0)
        self.assertEqual(details["workspace_apply_entry_to_snapshot_apply_entry"]["missing"], 2)

    def test_incomplete_report_and_different_model_history_stay_separate(self):
        self.assertEqual(summarize({"results": []})["cases"], [])
        with self.assertRaisesRegex(ValueError, "results array"):
            summarize({"runs": []})
        report = summarize(dict(status="running", results=[
            {}, {"status": "failed"}, 22, result("restart", {}, model_history_rows=5),
            result("restart", None), result("restart", {}, model_history_rows=True),
        ]))
        self.assertEqual(report["report_status"], "running")
        self.assertEqual(report["skipped_runs"], 4)
        self.assertEqual([row["model_history_rows"] for row in report["cases"]], [None, 5])
        self.assertEqual([row["runs"] for row in report["cases"]], [1, 1])

    def test_cli_reads_an_existing_report_without_mutating_it(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / "report.json"
            original = b'{"status":"passed","results":[]}\n'
            path.write_bytes(original)
            with contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertEqual(main([str(path)]), 0)
            self.assertEqual(json.loads(output.getvalue())["cases"], [])
            self.assertEqual(path.read_bytes(), original)


if __name__ == "__main__":
    unittest.main()

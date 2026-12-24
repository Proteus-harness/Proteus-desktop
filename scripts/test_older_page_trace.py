import json
import unittest

from older_page_trace import summarize


def record(attempt, source, stage, stamp):
    return "PROTEUS_OLDER_PAGE " + json.dumps({
        "attempt": attempt, "source": source, "stage": stage, "since_wheel_ms": stamp,
    })


class OlderPageTraceTests(unittest.TestCase):
    def test_overlapping_sources_and_incomplete_pages_are_not_conflated(self):
        self.assertEqual(summarize([
            'PROTEUS_HISTORY {"start":100,"rows":200}',
            record(0, "core", "dispatch", 20),
            record(0, "core", "worker", 25),
            record(1, "codex", "dispatch", 2),
            record(1, "codex", "worker", 3),
            record(0, "core", "reply", 125),
            record(1, "codex", "reply", 30),
            record(0, "core", "applied", 185),
            record(0, "core", "viewport", 205),
        ]), [
            {
                "attempt": 0, "source": "core", "wheel_to_dispatch_ms": 20,
                "dispatch_to_worker_ms": 5, "worker_to_reply_ms": 100,
                "reply_to_applied_ms": 60, "applied_to_viewport_ms": 20,
                "wheel_to_viewport_ms": 205,
            },
            {
                "attempt": 1, "source": "codex", "wheel_to_dispatch_ms": 2,
                "dispatch_to_worker_ms": 1, "worker_to_reply_ms": 27,
                "reply_to_applied_ms": None, "applied_to_viewport_ms": None,
                "wheel_to_viewport_ms": None,
            },
        ])

    def test_geometry_or_an_accepted_window_alone_do_not_prove_older_rows_in_view(self):
        self.assertEqual(summarize([
            'PROTEUS_SCROLL {"state":{"phase":"layout"}}',
            'PROTEUS_HISTORY {"start":100,"rows":200}',
        ]), [])

    def test_invalid_clocks_and_stage_reuse_are_rejected(self):
        for extra in [
            record(0, "core", "worker", 1),
            record(0, "core", "worker", True),
            record(0, "core", "worker", float("inf")),
            record(0, "core", "reply", 8),
            record(0, "codex", "worker", 8),
            record(0, "core", "dispatch", 8),
        ]:
            with self.subTest(extra=extra), self.assertRaisesRegex(ValueError, "line 2"):
                summarize([record(0, "core", "dispatch", 3), extra])

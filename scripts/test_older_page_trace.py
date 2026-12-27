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

    def test_a_reused_startup_reply_has_no_wheel_dispatch_or_worker_phases(self):
        self.assertEqual(summarize([
            record(0, "core", "startup_applied", 50),
            record(1, "core", "dispatch", 4),
            record(0, "core", "viewport", 60),
            record(1, "core", "worker", 7),
        ])[0], {
            "attempt": 0, "source": "core", "origin": "startup_prefetch",
            "wheel_to_dispatch_ms": None, "dispatch_to_worker_ms": None,
            "worker_to_reply_ms": None, "reply_to_applied_ms": None,
            "wheel_to_applied_ms": 50, "applied_to_viewport_ms": 10,
            "wheel_to_viewport_ms": 60,
        })
        self.assertIsNone(summarize([
            record(0, "core", "startup_applied", 50),
        ])[0]["wheel_to_viewport_ms"])

    def test_a_reused_startup_trace_cannot_be_mixed_with_an_ordinary_request(self):
        for extra in [
            record(0, "core", "dispatch", 55),
            record(0, "core", "applied", 55),
            record(0, "core", "startup_applied", 55),
            record(0, "codex", "viewport", 55),
            record(0, "core", "viewport", 45),
        ]:
            with self.subTest(extra=extra), self.assertRaisesRegex(ValueError, "line 2"):
                summarize([record(0, "core", "startup_applied", 50), extra])
        with self.assertRaisesRegex(ValueError, "line 1"):
            summarize([record(0, "codex", "startup_applied", 50)])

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

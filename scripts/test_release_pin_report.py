"""Pin mismatch diagnostics from an inert release source snapshot."""
from pathlib import Path
import unittest
from unittest.mock import Mock, call, patch

import release


class ReleasePinReportTests(unittest.TestCase):
    def test_check_rejects_matching_revision_outside_the_delivery_pin_format(self):
        revision = "a" * 64  # Git can report this exact HEAD in a SHA-256 repository.
        root = Path("/synthetic/core")
        with patch.multiple(release, SPECS={"harness": {"rev": revision}},
                            paths=lambda: {"harness": root}, worktree_status=lambda _: (revision, False)), \
             self.assertRaisesRegex(SystemExit, "harness must pin a full commit SHA"):
            release.check_sources()

    def test_pin_mismatch_identifies_both_revisions_without_reprobing(self):
        desktop = Path("/synthetic/desktop")
        harness = Path("/synthetic/harness")
        expected, checked_out = "1" * 40, "2" * 40
        status = Mock(side_effect=[("3" * 40, False), (checked_out, False)])
        fallback = Mock(side_effect=AssertionError("HEAD already came from worktree_status"))
        with patch.multiple(release, ROOT=desktop, SPECS={"harness": {"rev": expected}},
                            paths=lambda: {"harness": harness}, worktree_status=status, command=fallback):
            with self.assertRaises(SystemExit) as failure:
                release.check_sources()

        message = str(failure.exception)
        self.assertIn("does not match repositories.json: harness", message)
        self.assertIn(f"expected {expected}", message)
        self.assertIn(f"found {checked_out}", message)
        self.assertEqual(status.call_args_list, [call(desktop), call(harness)])
        fallback.assert_not_called()

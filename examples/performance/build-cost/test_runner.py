"""Build-report parsing only: no compiler, sampler or Portable process."""
import unittest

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

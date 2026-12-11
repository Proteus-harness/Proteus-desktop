"""Local build limits: check Cargo and the systemd scope without starting a build."""
import os
import unittest
from unittest.mock import patch

import limits


class BuildLimitsTests(unittest.TestCase):
    def capture(self, affinity, host_cpus, **environment):
        with patch.dict(os.environ, {"XDG_RUNTIME_DIR": "/fixture", **environment}, clear=True), \
             patch.object(limits.sys, "platform", "linux"), \
             patch.object(os, "sched_getaffinity", create=True) as available, \
             patch.object(os, "cpu_count", return_value=host_cpus), \
             patch.object(limits.shutil, "which", side_effect=lambda name: name == "systemd-run"), \
             patch.object(limits, "memory_mib", return_value=None), \
             patch.object(os, "execvp") as execute:
            if isinstance(affinity, OSError):
                available.side_effect = affinity
            else:
                available.return_value = affinity
            limits.limit()
            return os.environ.get("CARGO_BUILD_JOBS"), execute.call_args

    def test_inactive_limiter_does_not_consume_local_share(self):
        for marker in ("CI", limits.MARK):
            with self.subTest(marker=marker):
                jobs, command = self.capture({0}, 1, **{
                    marker: "1", "PROTEUS_BUILD_SHARE": "unused", "CARGO_BUILD_JOBS": "3",
                })
                self.assertEqual((jobs, command), ("3", None))

    def test_sparse_affinity_limits_jobs_and_scope_but_preserves_explicit_jobs(self):
        for environment, expected in (({}, "1"), ({"CARGO_BUILD_JOBS": "7"}, "7")):
            jobs, call = self.capture({2, 7}, 16, **environment)
            self.assertEqual(jobs, expected)
            self.assertIn("CPUQuota=80%", call.args[1])

    def test_affinity_unavailable_uses_host_or_one_cpu(self):
        for count, jobs, quota in ((16, "7", "640%"), (None, "1", "40%")):
            with self.subTest(count=count):
                actual_jobs, call = self.capture(OSError(), count)
                self.assertEqual(actual_jobs, jobs)
                self.assertIn(f"CPUQuota={quota}", call.args[1])

"""Fail-closed checks for the synthetic, two-release operation probe."""
from copy import deepcopy
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
import uuid

import test_operations_upgrade as upgrade


def key(number):
    return str(uuid.UUID(int=number))


class PreviousChatExport(unittest.TestCase):
    def test_chat_selection_does_not_change_operation_storage(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = root / "share/modules/session-storage/module.json"
            manifest.parent.mkdir(parents=True)
            for backend in ("jsonl", "sqlite"):
                for exports, expected in [(["conversation"], "conversation"), (["jsonl", "sqlite"], backend)]:
                    with self.subTest(backend=backend, exports=exports):
                        manifest.write_text(json.dumps({"exports": {"session_storage": exports}}))
                        lab = SimpleNamespace(root=root, previous=root, backend=backend,
                                              previous_chat=upgrade.previous_chat_export(root, backend))
                        profile = json.loads(upgrade.write_profile(lab, root).read_text())
                        self.assertEqual(profile["app_server"]["standalone_operations"]["storage"], backend)
                        self.assertEqual(profile["modules"]["session_storage"], expected)
                        self.assertEqual(profile["components"]["storage"]["exports"]["session_storage"],
                                         {expected: {}})


class ReportAssertions(unittest.TestCase):
    def setUp(self):
        operations = [
            ({"values": [7, -3, 5]}, {"execution_id": key(1)}),
            ({"values": [2, 11]}, {"execution_id": key(2)}),
        ]
        with patch.object(upgrade.uuid, "uuid4", return_value=uuid.UUID(int=3)):
            self.report = upgrade.report_for(operations)
        self.updates = [{"type": "row", "row": row} for row in self.report["rows"]]
        self.updates.append({"type": "completed", "report_id": key(3), "count": 2,
                             "sha256": self.report["sha256"]})

    def test_existing_report_requires_get_before_retry_and_after_conflict(self):
        self.assertEqual(self.report["sha256"],
                         "98af31a4cd36dcb8e060492326a0f1405493e067b33bc31c2eff8cb2f0deb03a")
        request = Mock(side_effect=[self.report, self.updates, self.report, {}, self.report])
        self.assertTrue(upgrade.check_report(request, self.report, existing=True))
        path = f"{upgrade.REPORTS}/{key(3)}"
        self.assertEqual([call.args[0] for call in request.call_args_list],
                         [path, upgrade.REPORTS, path, upgrade.REPORTS, path])
        self.assertEqual(request.call_args_list[1].args[1]["execution_ids"], [key(1), key(2)])
        self.assertEqual(request.call_args_list[3].args[1]["execution_ids"], [key(2), key(1)])
        self.assertEqual(request.call_args_list[3].kwargs["status"], 409)
        missing = Mock(return_value=None)
        with self.assertRaises(AssertionError):
            upgrade.check_report(missing, self.report, existing=True)
        missing.assert_called_once_with(path)

    def test_missing_or_corrupt_report_cannot_downgrade_to_a_legacy_success(self):
        unsupported = Mock(side_effect=[upgrade.OLD_POST, upgrade.OLD_GET])
        self.assertFalse(upgrade.check_report(unsupported, self.report, allow_legacy=True))
        self.assertEqual(unsupported.call_args_list[1].kwargs["status"], 400)
        wrong_hash = deepcopy(self.updates)
        wrong_hash[-1]["sha256"] = "0" * 64
        for result in ({"error": "report not found"}, self.updates[:-1],
                       [self.updates[1], self.updates[0], self.updates[2]],
                       wrong_hash, self.updates + [self.updates[-1]]):
            with self.subTest(result=result), self.assertRaises(AssertionError):
                upgrade.check_report(Mock(return_value=result), self.report, allow_legacy=True)
        with self.assertRaises(AssertionError):
            upgrade.check_report(Mock(side_effect=[upgrade.OLD_POST, {}]), self.report,
                                 allow_legacy=True)
        with self.assertRaises(AssertionError):
            upgrade.check_report(Mock(return_value=upgrade.OLD_POST), self.report)

    def test_previous_component_rejection_is_not_a_missing_result(self):
        items = [({"submission_id": key(1), "values": [2]}, {"execution_id": key(2)})]
        request = Mock(return_value=upgrade.OLD_WORKER)
        upgrade.reject_components(request, items)
        self.assertEqual([call.kwargs["status"] for call in request.call_args_list], [503, 503])
        with self.assertRaises(AssertionError):
            upgrade.reject_components(Mock(return_value={"error": "execution not found"}), items)


class StorageAssertions(unittest.TestCase):
    def test_only_old_readers_may_add_empty_wal_and_shm(self):
        before = {"operation/records.sqlite": (19, "committed")}
        after = {**before, "operation/records.sqlite-wal": (0, "empty"),
                 "operation/records.sqlite-shm": (32768, "index")}
        with self.assertRaises(AssertionError):
            upgrade.unchanged(before, after)
        self.assertEqual(upgrade.unchanged(before, after, old_sqlite=True),
                         ["records.sqlite-shm", "records.sqlite-wal"])
        after["operation/records.sqlite-wal"] = (1, "written")
        for additions in (False, True):
            with self.assertRaises(AssertionError):
                upgrade.unchanged(before, after, old_sqlite=True, additions=additions)
            with self.assertRaises(AssertionError):
                upgrade.unchanged(after, before, old_sqlite=True, additions=additions)

    def test_new_operations_cannot_rewrite_old_data(self):
        before = {"operation/records.jsonl": (10, "committed"), "report.json": (12, "original")}
        after = {**before, "new/records.jsonl": (10, "added")}
        upgrade.unchanged(before, after, additions=True)
        for name in before:
            with self.assertRaises(AssertionError):
                upgrade.unchanged(before, {**after, name: (12, "rewritten")}, additions=True)
            with self.assertRaises(AssertionError):
                upgrade.unchanged(before, {key: value for key, value in after.items() if key != name},
                                  additions=True)

    def test_only_local_plain_http_servers_are_accepted(self):
        for origin in ("http://example.invalid:80", "https://127.0.0.1:443", "http://127.0.0.1"):
            with self.assertRaises(AssertionError):
                upgrade.endpoint(origin, "synthetic")


if __name__ == "__main__":
    unittest.main()

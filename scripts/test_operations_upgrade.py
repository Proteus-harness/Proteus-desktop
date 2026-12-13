#!/usr/bin/env python3
"""Exercise installed operations and reports across an upgrade and a rollback.

Pass --previous and --current as package roots or directories containing both
binaries. Only copies run, always on loopback with new synthetic profiles.
The older server must read new reports if it implements the report endpoint.
Only the exact pair of legacy route errors qualifies as a pre-report release.
Use --require-previous-reports when both releases are known to support reports.

With --previous-component-v3, an alpha CLI must reject a new worker without
changing any operation. Rollback must still work with its original worker.
For two releases with external aggregates and reports, run
  python3 scripts/test_operations_upgrade.py --previous OLD --current NEW --require-previous-reports
"""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from threading import Thread
import time
import urllib.parse
import uuid


AGGREGATE = "/executions/aggregate"
REPORTS = "/executions/reports"
FORMAT = "proteus.execution-report/v1"
STORAGE = "proteus-session-storage-module"
BINARIES = "proteus", STORAGE
OLD_POST = {"ok": False, "error": "unknown app-server HTTP endpoint"}
OLD_GET = {"ok": False, "error": "invalid execution ID"}
OLD_WORKER = {"ok": False, "error": "execution storage unavailable"}


def checksum(value):
    return hashlib.sha256(json.dumps(value, separators=(",", ":")).encode()).hexdigest()


def result(values):
    # Keep the canonical field order of AggregateResult when hashing the report.
    return {"count": len(values), "sum": sum(values), "min": min(values), "max": max(values)}


def wait_for(file, timeout=15):
    deadline = time.monotonic() + timeout
    while not file.exists():
        if time.monotonic() >= deadline:
            raise TimeoutError(f"Missing worker signal {file.name}")
        time.sleep(0.01)


def worker(root):
    """A callback-free aggregate/v1 component with a deterministic in-flight operation."""
    export = {"slot": "aggregate", "module_id": "numbers"}
    binding = {**export, "contract_version": "v1", "composition": "select_one"}
    generation = None

    def log(event, values=None):
        with (root / "worker.jsonl").open("a") as events:
            print(json.dumps([event, generation, os.getpid(), values]), file=events)

    def finish_a(reply):
        wait_for(root / "release-A", timeout=35)
        print(json.dumps(reply), flush=True)

    for line in sys.stdin:
        message = json.loads(line)
        if "id" not in message:
            continue
        method, params = message["method"], message["params"]
        reply = {"jsonrpc": "2.0", "id": message["id"]}
        if method == "initialize":
            [slot] = params["exports"]
            assert params["protocol_version"] == "proteus.component/v1" and not slot["host_features"]
            assert all(slot[key] == value for key, value in binding.items())
            generation = slot["module_config"]["version"]
            assert generation in ("A", "B", "broken")
            log("start")
            if generation == "broken":
                (root / "ready-broken").touch()
                reply["error"] = {"code": -32602, "message": "synthetic replacement rejected"}
            else:
                reply["result"] = {
                    "protocol_version": "proteus.component/v1", "component_id": params["component_id"],
                    "exports": [{**binding, "module_features": [], "config_schema": None}],
                }
        else:
            assert method == "aggregate.calculate" and params["export"] == export
            assert generation in ("A", "B")
            values = params["params"]["values"]
            log("call", values)
            reply["result"] = result(values if generation == "A" else sorted(values))
            if generation == "A" and values == [41]:
                # A can still answer a probe if it wins the publication race.
                Thread(target=finish_a, args=(reply,), daemon=True).start()
                (root / "pending-A").touch()
                continue
        print(json.dumps(reply), flush=True)
        if method == "initialize" and generation != "broken":
            (root / f"ready-{generation}").touch()


def freeze(source, target):
    from test_storage_upgrade import digest
    directory = source / "bin" if (source / "bin").is_dir() else source
    files = {name: digest(directory / name) for name in BINARIES}
    (target / "bin").mkdir(parents=True)
    for name in BINARIES:
        shutil.copy2(directory / name, target / "bin" / name)
        assert digest(target / "bin" / name) == files[name]
    assert {name: digest(directory / name) for name in BINARIES} == files, "bundle changed during copy"
    return files


def snapshot(folder):
    from test_storage_upgrade import digest
    files = {}
    for path in folder.rglob("*"):
        assert not path.is_symlink(), "unexpected operation symlink"
        if path.is_file():
            files[str(path.relative_to(folder))] = (path.stat().st_size, digest(path))
    return files


def unchanged(before, after, *, additions=False, old_sqlite=False):
    """Protect every committed byte, including nonempty WAL files and report artifacts."""
    sidecars = []
    existing = {Path(name).parts[0] for name in before}
    for name in sorted(before.keys() | after.keys()):
        if before.get(name) == after.get(name):
            continue
        basename = Path(name).name
        if old_sqlite and (basename == "records.sqlite-shm" or (
                basename == "records.sqlite-wal"
                and all(files.get(name, (0,))[0] == 0 for files in (before, after)))):
            sidecars.append(basename)
            continue
        # An added operation gets its own directory. A new nonempty WAL in
        # any previously committed directory is an alteration of that result.
        assert additions and name not in before and Path(name).parts[0] not in existing, (
            f"Changed operation file {name}")
    return sidecars


def previous_chat_export(source, backend):
    # Old binary-only fixtures predate the Conversation export. Operation
    # storage still uses both physical formats independently of chat storage.
    root = source.parent if source.name == "bin" else source
    manifest = root / "share/modules/session-storage/module.json"
    if not manifest.is_file():
        return backend
    exports = json.loads(manifest.read_text())["exports"]["session_storage"]
    if "conversation" in exports:
        return "conversation"
    assert backend in exports, f"Missing previous session storage export: {backend}"
    return backend


def write_profile(lab, bundle, generation=None, *, offline=False, current_store=False):
    settings = {"root": "operations", "storage": lab.backend}
    config = {"app_server": {"standalone_operations": settings}}
    if bundle == lab.previous:
        # The original Forge host requires a session-storage export to start HTTP.
        # No model or workflow is needed and no chat is ever written.
        config["modules"] = {"session_storage": lab.previous_chat}
        config["components"] = {"storage": {
            "command": str(bundle / "bin" / STORAGE),
            "exports": {"session_storage": {lab.previous_chat: {}}},
        }}
    if current_store:
        settings["store_worker"] = str(lab.current / "bin" / STORAGE)
    if generation == "sorted":
        settings["aggregate"] = "sorted"
    elif generation:
        settings["aggregate"] = {"component": "numbers"}
        config["components"] = {"calculator": {
            "command": sys.executable,
            "args": ["-I", "-B", str(Path(__file__).resolve()), "--worker", str(lab.root)],
            "exports": {"aggregate": {"numbers": {"timeout_ms": 40000}}},
        }}
        config["module_config"] = {"aggregate": {"numbers": {"version": generation}}}
    if offline:
        settings["store_worker"] = str(lab.root / "absent-worker")
    staged, profile = lab.root / "pending.json", lab.root / "operations.json"
    staged.write_text(json.dumps(config))
    staged.replace(profile)
    return profile


def endpoint(origin, token):
    url = urllib.parse.urlsplit(origin)
    assert url.scheme == "http" and url.hostname == "127.0.0.1" and url.port
    headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/json"}

    def request(path, body=None, *, status=200, stream=False):
        # Each concurrent request has its own local connection, without redirects or proxies.
        conn = http.client.HTTPConnection("127.0.0.1", url.port, timeout=45)
        try:
            conn.request("GET" if body is None else "POST", path,
                         None if body is None else json.dumps(body), headers)
            response = conn.getresponse()
            data = response.read(65537)
            assert len(data) <= 65536, "oversized operation response"
            assert response.status in ((status,) if isinstance(status, int) else status), (
                path, response.status, data[:512])
            if response.status == 200 and stream:
                assert response.headers.get_content_type() == "application/x-ndjson"
                assert data.endswith(b"\n"), "unterminated report"
                return [json.loads(line) for line in data.splitlines()]
            return json.loads(data) if data else None
        finally:
            conn.close()
    return request


@contextmanager
def server(lab, bundle, generation=None, *, offline=False, current_store=False):
    from smoke_portable import relocated_http
    profile = write_profile(lab, bundle, generation, offline=offline, current_store=current_store)
    cli = [bundle / "bin/proteus", "--config", profile, "--cwd", lab.cwd]
    if bundle == lab.previous:
        cli.append("--new-session")
    with relocated_http(cli, lab.cwd, lab.environment(bundle), lab.root / "server.log",
                        connect=endpoint, early_exit="Server failed to start") as request:
        assert request("/sessions") == []
        yield request
        assert request("/sessions") == []
    for pattern in ("session.json", "journal.jsonl", "journal.sqlite"):
        assert not list(lab.root.rglob(pattern)), "unexpected chat was created"


def submit(request, values):
    submission = {"submission_id": str(uuid.uuid4()), "values": values}
    receipt = request(AGGREGATE, submission)
    execution_id = receipt["execution_id"]
    assert uuid.UUID(execution_id).int and str(uuid.UUID(execution_id)) == execution_id
    assert receipt == {"state": "completed", "execution_id": execution_id, "result": result(values)}
    return submission, receipt


def replay(request, operations):
    for submission, receipt in operations:
        assert request("/executions/" + receipt["execution_id"]) == receipt
        assert request(AGGREGATE, submission) == receipt
        request(AGGREGATE, {**submission, "values": [999]}, status=409)


def report_for(operations):
    rows = [{"execution_id": receipt["execution_id"], "result": result(submission["values"])}
            for submission, receipt in operations]
    report_id = str(uuid.uuid4())
    return {"report_id": report_id, "rows": rows, "sha256": checksum([FORMAT, report_id, rows])}


def check_report(request, report, *, allow_legacy=False, existing=False):
    report_id, rows = report["report_id"], report["rows"]
    query = {"report_id": report_id, "execution_ids": [row["execution_id"] for row in rows]}
    path = f"{REPORTS}/{report_id}"
    if existing:
        assert request(path) == report
    updates = request(REPORTS, query, stream=True, status=(200, 404) if allow_legacy else 200)
    if allow_legacy and updates == OLD_POST:
        # 404 for a missing ID on a report-capable host does not qualify.
        assert request(path, status=400) == OLD_GET
        return False
    expected = [{"type": "row", "row": row} for row in rows]
    expected.append({"type": "completed", "report_id": report_id, "count": len(rows),
                     "sha256": report["sha256"]})
    assert updates == expected, "invalid report order, values, checksum or completion"
    assert request(path) == report
    request(REPORTS, {**query, "execution_ids": query["execution_ids"][::-1]}, status=409)
    assert request(path) == report
    return True


def events(root):
    file = root / "worker.jsonl"
    return [json.loads(line) for line in file.read_text().splitlines()] if file.exists() else []


def replace_generation(lab, request, repeated_values):
    def last_call():
        return [row for row in events(lab.root) if row[0] == "call"][-1]

    assert not events(lab.root), "cold reads unexpectedly started the new producer"
    probes = []
    with ThreadPoolExecutor(max_workers=1) as executor:
        pending = executor.submit(submit, request, [41])
        try:
            wait_for(lab.root / "pending-A")
            _, version_a, process_a, values_a = last_call()
            assert (version_a, values_a) == ("A", [41])
            write_profile(lab, lab.current, "B")
            wait_for(lab.root / "ready-B")
            # Initialization is visible immediately before the new binding is published.
            for _ in range(10):
                probes.append(submit(request, repeated_values))
                _, version_b, process_b, values_b = last_call()
                if version_b == "B":
                    break
            assert version_b == "B" and process_a != process_b and values_b == repeated_values
            assert not pending.done(), "A was retired while its reply was still outstanding"
        finally:
            (lab.root / "release-A").touch()
        old = pending.result(timeout=15)
    write_profile(lab, lab.current, "broken")
    wait_for(lab.root / "ready-broken")
    retained = submit(request, [13])
    assert last_call() == ["call", "B", process_b, [13]], "failed replacement displaced B"
    return [old, *probes, retained]


def reject_components(request, operations):
    # Do not treat a missing operation, an empty result or silent recompute as
    # compatibility. The explicit store-worker selection must recover it later.
    for submission, receipt in operations:
        assert request("/executions/" + receipt["execution_id"], status=503) == OLD_WORKER
        assert request(AGGREGATE, submission, status=503) == OLD_WORKER


def verify(lab, require_previous_reports, previous_worker_without_components, previous_component_v3):
    root = lab.root / "operations"
    with server(lab, lab.previous) as request:
        earlier = [submit(request, [7, -3, 5]), submit(request, [2, 11])]
        old_report = report_for(earlier[::-1])
        before_probe = snapshot(root)
        previous_reports = check_report(request, old_report, allow_legacy=not require_previous_reports)
        if not previous_reports:
            unchanged(before_probe, snapshot(root))
    original = snapshot(root)
    with server(lab, lab.current, "sorted") as request:
        replay(request, earlier)
        if previous_reports:
            check_report(request, old_report, existing=True)
        unchanged(original, snapshot(root))
        # A new submission with the same input must remain independently addressable.
        earlier.append(submit(request, earlier[0][0]["values"]))
    builtins = snapshot(root)
    unchanged(original, builtins, additions=True)
    with server(lab, lab.current, "A") as request:
        replay(request, earlier)
        unchanged(builtins, snapshot(root))
        changed = replace_generation(lab, request, earlier[0][0]["values"])
        operations = earlier + changed
        assert len({receipt["execution_id"] for _, receipt in operations}) == len(operations)
        mixed = report_for([changed[-2], earlier[0], changed[0], earlier[1], changed[-1]])
        check_report(request, mixed)
        before_error = snapshot(root)
        failed_id = str(uuid.uuid4())
        first_row = mixed["rows"][0]
        failed = {"report_id": failed_id,
                  "execution_ids": [first_row["execution_id"], str(uuid.uuid4())]}
        assert request(REPORTS, failed, stream=True) == [
            {"type": "row", "row": first_row}, {"type": "failed", "code": "not_found"}]
        request(f"{REPORTS}/{failed_id}", status=404)
        unchanged(before_error, snapshot(root))
    upgraded = snapshot(root)
    unchanged(builtins, upgraded, additions=True)
    recorded = events(lab.root)
    with server(lab, lab.previous) as request:
        replay(request, earlier)
        if previous_worker_without_components:
            reject_components(request, changed)
        else:
            replay(request, changed)
        if previous_reports:
            check_report(request, old_report, existing=True)
            check_report(request, mixed, existing=True)
        else:
            assert not check_report(request, mixed, allow_legacy=True)
        after_cold = snapshot(root)
        sidecars = unchanged(upgraded, after_cold, old_sqlite=lab.backend == "sqlite")
        operations.append(submit(request, [-4, 23]))
    old_pair = snapshot(root)
    unchanged(after_cold, old_pair, additions=True, old_sqlite=lab.backend == "sqlite")
    if previous_component_v3:
        # A different wire version cannot be substituted, even though both
        # matched CLI/worker pairs can read and append the same records.
        with server(lab, lab.previous, current_store=True) as request:
            failed = request("/executions/" + operations[0][1]["execution_id"], status=503)
            assert failed == {"ok": False, "error": "execution unavailable"}, failed
            unchanged(old_pair, snapshot(root))
    with server(lab, lab.previous, current_store=not previous_component_v3) as request:
        replay(request, operations)
        if previous_reports:
            check_report(request, mixed, existing=True)
        unchanged(old_pair, snapshot(root))
        last = submit(request, [5, 19])
        operations.append(last)
        if previous_reports:
            rollback_report = report_for([last, changed[0]])
            check_report(request, rollback_report)
    rolled_back = snapshot(root)
    unchanged(old_pair, rolled_back, additions=True)
    reports = {"mixed": mixed}
    if previous_reports:
        reports.update(previous=old_report, rollback=rollback_report)
    with server(lab, lab.current, "broken") as request:
        replay(request, operations)
        for report in reports.values():
            check_report(request, report, existing=True)
    unchanged(rolled_back, snapshot(root))
    # A saved report remains readable without either the log worker or its producer.
    with server(lab, lab.current, "broken", offline=True) as request:
        request("/executions/" + last[1]["execution_id"], status=503)
        for report in reports.values():
            check_report(request, report, existing=True)
    unchanged(rolled_back, snapshot(root))
    assert events(lab.root) == recorded, "reading published work launched another producer"
    ids = [receipt["execution_id"] for _, receipt in operations]
    assert len(set(ids)) == len(ids)
    assert sum(Path(file).name == f"records.{lab.backend}" for file in rolled_back) == len(ids)
    return {
        "execution_ids": ids, "first_submission_id": earlier[0][0]["submission_id"],
        "reports": {key: {"report_id": report["report_id"], "sha256": report["sha256"],
                           "execution_ids": [row["execution_id"] for row in report["rows"]]}
                    for key, report in reports.items()},
        "previous_reports": "verified_both_ways" if previous_reports else "legacy_route_rejected",
        "previous_component_reader": ("verified_matched_pairs_rejected_cross_version_worker"
            if previous_component_v3 else "requires_current_store_worker"
            if previous_worker_without_components else "verified_bundled_and_selected_worker"),
        "reports_read_without_store": len(reports), "previous_read_sidecars": dict(Counter(sidecars)),
        "producer_calls": [generation for event, generation, _, _ in recorded if event == "call"],
        "store_snapshot_sha256": checksum(sorted(rolled_back.items())),
        "chat_sessions": 0,
    }


def main():
    from test_storage_upgrade import Lab
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--current", type=Path, required=True)
    parser.add_argument("--previous", type=Path, required=True)
    parser.add_argument("--require-previous-reports", action="store_true")
    previous_protocol = parser.add_mutually_exclusive_group()
    previous_protocol.add_argument("--previous-worker-without-components", action="store_true")
    previous_protocol.add_argument("--previous-component-v3", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="proteus-operation-upgrade-") as tmp:
        root = Path(tmp).resolve()
        previous, current = root / "previous", root / "current"
        fingerprints = {"previous": freeze(args.previous, previous),
                        "current": freeze(args.current, current)}
        assert fingerprints["previous"]["proteus"] != fingerprints["current"]["proteus"], (
            "supply distinct Core binaries for the upgrade")
        results = {"sha256": fingerprints,
                   "different_storage_binaries": fingerprints["previous"][STORAGE] != fingerprints["current"][STORAGE]}
        for backend in ("jsonl", "sqlite"):
            lab = Lab(root / backend, current, previous, backend)
            lab.previous_chat = previous_chat_export(args.previous, backend)
            if backend == "jsonl":
                results["versions"] = {bundle.name: lab.run(
                    bundle, [bundle / "bin/proteus", "--version"]).strip()
                    for bundle in (previous, current)}
            results[backend] = verify(lab, args.require_previous_reports,
                                      args.previous_worker_without_components, args.previous_component_v3)
        print(json.dumps({"status": "passed", **results}, indent=2))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to enable verification")
    if len(sys.argv) == 3 and sys.argv[1] == "--worker":
        worker(Path(sys.argv[2]))
    else:
        main()

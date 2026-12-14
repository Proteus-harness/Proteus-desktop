#!/usr/bin/env python3
"""Hold a synthetic sidebar tree; assert browsing never opens child sessions."""
import copy
import json
import secrets
import uuid
from urllib.request import ProxyHandler, Request, build_opener

from fixture_server import Fixture, SESSION_ID, message, require
from run import hold_demo, hold_parser, prepare_hold, run_cli, save


def session_id(number):
    return str(uuid.UUID(int=number))


class SidebarFixture(Fixture):
    """Summary-only descendants. Only MAIN is resumable, intentionally.

    Opening a child is outside this oracle: it fails the same strict transport
    used by all native-stream fixtures rather than silently serving MAIN data.
    """
    def __init__(self, output, token):
        super().__init__(output / "workspace", output / "session", token,
                         [message("SIDEBAR MAIN · этот чат уже существует.\n"
                                  "Раскрытие и поиск потомков не должны загружать их историю.", 100)])
        idle = self.activity()

        def summary(number, title, parent=None, other=False):
            return {"session_dir": self.session if number == 1 else str(output / f"session-{number}"),
                    "session_id": session_id(number), "parent_session_id": parent,
                    "workspace_path": str(output / "other-project") if other else self.workspace,
                    "message_count": 2,
                    "updated_at_ms": 1793059200000 + (100000 if number == 1 else number * 1000),
                    "preview": title, "activity": copy.deepcopy(idle)}

        self.catalog = [
            summary(1, "SIDEBAR MAIN · основной чат"),
            summary(2, "NEEDLE CHILD · исследование", SESSION_ID),
            summary(3, "NESTED CHILD · проверка", session_id(2)),
            summary(4, "ORPHAN · родитель недоступен", session_id(999)),
            summary(5, "OTHER PROJECT · основной чат", other=True),
            summary(6, "SECOND MAIN · тот же проект"),
        ]

    def session_summaries(self):
        return copy.deepcopy(self.catalog)


def assert_lazy(requests, session, errors=()):
    """A catalog can be read repeatedly; only the selected MAIN may be opened."""
    require(not errors, "Fixture rejected a request: " + "; ".join(errors))
    for row in requests:
        require(row["path"] in ("/bootstrap", "/sessions", "/events", "/config",
                                "/config/local", "/context", "/resume"),
                "Browsing created or mutated a session: " + row["path"])
        if row.get("session") is not None:
            require(row["session"] == session, "Browsing subscribed to another session")
        if row["path"] == "/resume":
            require(row.get("body", {}).get("session_dir") == session,
                    "Browsing resumed another session")
    return {"passed": True, "request_count": len(requests),
            "resumes": sum(row["path"] == "/resume" for row in requests),
            "subscriptions": sum(row["path"] == "/events" for row in requests),
            "catalog_reads": sum(row["path"] == "/sessions" for row in requests)}


def record(output, fixture, state):
    with fixture.lock:
        state["fixture_errors"] = list(fixture.errors)
        state["audit"] = assert_lazy(fixture.requests, fixture.session, fixture.errors)
        save(output / "trace.json", fixture.trace)
    save(output / "state.json", state)


def check_fixture(output):
    fixture = SidebarFixture(output, "synthetic-sidebar-smoke-token").start()
    try:
        client = build_opener(ProxyHandler({}))

        def request(path, body=None):
            req = Request(fixture.origin + path,
                          data=None if body is None else json.dumps(body).encode(),
                          headers={"Authorization": "Bearer " + fixture.token,
                                   "Content-Type": "application/json"})
            with client.open(req, timeout=3) as response:
                return json.load(response)

        catalog = request("/sessions")
        require(len(catalog) == 6, "Catalog changed")
        require(catalog[1]["parent_session_id"] == SESSION_ID, "Missing direct child")
        require(catalog[2]["parent_session_id"] == catalog[1]["session_id"], "Missing nested child")
        require(catalog[3]["parent_session_id"] not in {row["session_id"] for row in catalog},
                "Missing orphan case")
        require(catalog[4]["workspace_path"] != fixture.workspace, "Missing second project")
        require(request("/bootstrap")["session_dir"] == fixture.session, "Wrong initial session")
        request("/resume", {"id": "sidebar-smoke", "session_dir": fixture.session})
        record(output, fixture, {"status": "fixture-smoke-passed", "native_verified": False,
                                 "session": fixture.session})
        print("PASS fixture: 6 summaries, nested child, orphan, two projects; no GUI checked")
    finally:
        fixture.close()


def _tick(output, fixture, state):
    control = output / "control/check"
    if control.exists():
        control.unlink()
        state["checks"] += 1
        print("CHECK " + json.dumps(assert_lazy(fixture.requests, fixture.session,
                                                fixture.errors)), flush=True)
    record(output, fixture, state)


def hold(args):
    fixture = SidebarFixture(args.output, secrets.token_hex(24)).start()
    hold_demo(args, fixture, _tick, script="sidebar_demo.py", checks=0,
              deadline="Sidebar demo deadline reached",
              ready="READY · MAIN SSE connected; check the native window separately",
              instructions="Expand MAIN, expand CHILD, search NEEDLE, clear search, "
                           "open current project; never click a child row.")


def main():
    parser = hold_parser(__doc__, "Already built Native; omitted for server-only hold")
    args = prepare_hold(parser, max_timeout=1800, scenario_dirs=("other-project", "session"))
    check_fixture(args.output) if args.check_fixture else hold(args)


if __name__ == "__main__":
    run_cli(main, AssertionError)

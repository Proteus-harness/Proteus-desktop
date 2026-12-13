#!/usr/bin/env python3
"""Synthetic workflow/v1. Each installed executable embeds its own version."""
import json
from pathlib import Path
import sys
import time
import uuid

VERSION = "@VERSION@"


def initialize(params):
    export, = params["exports"]
    assert (export["slot"], export["contract_version"], export["composition"]) == (
        "workflow", "v1", "select_one"
    )
    manifest = {key: export[key] for key in ("slot", "module_id", "contract_version", "composition")}
    manifest.update(module_features=[], config_schema=None)
    return {"protocol_version": "proteus.component/v1", "component_id": params["component_id"], "exports": [manifest]}


def run(params):
    task = params["task"]
    if task["text"] == "hold":
        root = Path(task["cwd"])
        (root / f"entered-{VERSION}").touch()
        deadline = time.monotonic() + 50
        while not (root / f"release-{VERSION}").exists():
            if not root.exists():
                raise SystemExit(0)
            if time.monotonic() >= deadline:
                raise TimeoutError("test did not release the worker")
            time.sleep(0.02)
    text = f"completed-{VERSION}"
    part = {"part_id": str(uuid.uuid4()), "provenance": "model", "scope": "conversation",
            "payload": {"Text": {"text": text}}}
    message = {"id": str(uuid.uuid4()), "role": "Assistant", "phase": None, "parts": [part],
               "name": None, "tool_call_id": None, "metadata": None}
    return {"status": "success", "result": {"output": {"text": text, "metadata": None},
            "new_messages": [message], "history_replacement": None, "compactions": []}}


for line in sys.stdin:
    request = json.loads(line)
    if request["method"] == "initialize":
        result = initialize(request["params"])
    else:
        assert request["method"] == "run"
        result = run(request["params"]["params"])
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)

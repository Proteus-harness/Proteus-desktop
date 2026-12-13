#!/usr/bin/env python3
"""Exercise an installed storage upgrade and rollback using only synthetic sessions."""
import argparse
import base64
from contextlib import closing, contextmanager
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import uuid


IMAGES = (
    base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jT1sAAAAASUVORK5CYII="),
    base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGP4DwABAQEAsTj2FAAAAABJRU5ErkJggg=="),
)
DIGESTS = [hashlib.sha256(png).hexdigest() for png in IMAGES]
STORAGE = "proteus-session-storage-module"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def image_reply(images):
    return "Images received: " + str(len(images)) + " " + ",".join(images)


def model_result(root, method, params):
    """Minimal synchronous model/v14 fixture. Read and hash the actual provider inputs."""
    if method == "initialize":
        [export] = params["exports"]
        assert params["protocol_version"] == "v3" and export["contract_version"] == "v14"
        return {
            "component_id": params["component_id"], "protocol_version": "v3",
            "exports": [{"slot": "model", "module_id": "vision", "composition": "select_one",
                         "contract_version": "v14", "module_features": [], "config_schema": None}],
        }
    if method == "describe":
        return {
            "adapter_id": "vision-probe", "hosted_tools": [], "session_options": [],
            "capabilities": {
                "supports_tools": True, "supports_parallel_tool_calls": False,
                "supports_freeform_tools": False, "supports_streaming": True,
                "supports_json_schema": False, "supports_system_role": True,
                "supports_developer_role": True, "supports_cache_hints": False,
                "supports_reasoning_config": False, "supports_image_input": True,
                "supports_file_input": False, "provider_hosted_tools": [],
                "max_input_tokens": 16000, "max_output_tokens": 2048,
            },
        }
    assert method == "stream", method
    images = []
    for message in params["params"]["request"]["messages"]:
        for part in message["parts"]:
            if "Image" in part["payload"]:
                image = part["payload"]["Image"]["image"]
                path = Path(image["path"]).resolve(strict=True)
                assert path.is_relative_to(root) and path.name == image["id"] and path.name in DIGESTS
                images.append(digest(path))
                assert images[-1] == image["id"]
    answer = {"id": str(uuid.uuid4()), "role": "Assistant", "metadata": {}, "parts": [{
        "part_id": str(uuid.uuid4()), "provenance": "model", "scope": "conversation",
        "payload": {"Text": {"text": image_reply(images)}},
    }]}
    return {"event_count": 0, "terminal": {"kind": "response", "response": {
        "messages": [answer], "finish_reason": "Stop", "tool_calls": [], "provider_metadata": {},
    }}}


def image_model(root):
    for line in sys.stdin:
        request = json.loads(line)
        if "id" in request:
            result = model_result(root, request["method"], request["params"])
            print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)


def profile(root, bundle, backend, *, preference=None, tools=False):
    def component(name, slot, export):
        binary = (bundle / "bin" / f"proteus-{name}-module").resolve(strict=True)
        return {"command": str(binary), "exports": {slot: {export: {}}}}

    components = {
        "storage": component("session-storage", "session_storage", backend),
        "workflow": component("coding-workflow", "workflow", "coding.codex_loop"),
        "context": component("context-pack", "context", "simple"),
        "policy": component("policy-pack", "policy", "allow_all"),
    }
    settings = {}
    if preference is not None:
        settings["session_storage"] = {backend: {"new_conversations": preference}}
    if tools:
        components["model"] = component("model-pack", "model", "fake")
        settings["model"] = {"fake": {"implementation": "fake"}}
        components["patch"] = component("direct-patch", "tool", "direct_patch")
        components["hook"] = {"command": str(bundle / "bin/proteus-hook-worker"),
                              "exports": {"hook": {"migration_verify": {}}}}
        settings["hook"] = {"migration_verify": {"entry": str(root / "verify.mjs")}}
        provider = "fake"
    else:
        components["vision"] = {
            "command": sys.executable,
            "args": ["-I", "-B", str(Path(__file__).resolve()), "--image-model", str(root)],
            "exports": {"model": {"vision": {}}},
        }
        provider = "vision"
    return {
        "active_provider": provider,
        "providers": {provider: {"provider": provider, "model": "fixture", "stream": True}},
        "agent_control": {"surface": "none", "roles": []},
        "tools": {"enabled": ["apply_patch"] if tools else []},
        "modules": {"workflow": "coding.codex_loop", "context": "simple", "policy": "allow_all",
                    "session_storage": backend, "hooks": ["migration_verify"] if tools else []},
        "components": components, "module_config": settings,
    }


class Lab:
    def __init__(self, root, current, previous, backend, *, tools=False):
        self.root, self.current, self.previous = root, current, previous
        self.backend, self.tools = backend, tools
        self.cwd = root / "workspace"
        (self.cwd / ".git").mkdir(parents=True)
        self.env = {"LANG": "C.UTF-8", "TZ": "UTC", "PYTHONDONTWRITEBYTECODE": "1"}
        for name in ("HOME", "PROTEUS_HOME", "PROTEUS_CONFIG_HOME", "TMPDIR", "XDG_CONFIG_HOME",
                     "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"):
            folder = root / name.lower()
            folder.mkdir()
            self.env[name] = str(folder)

    def environment(self, bundle):
        return {**self.env, "PATH": os.pathsep.join([str(bundle / "bin"), os.defpath])}

    def cli(self, bundle, preference):
        config = self.root / "synthetic.json"
        config.write_text(json.dumps(profile(self.root, bundle, self.backend, preference=preference, tools=self.tools)))
        return [bundle / "bin/proteus", "--config", config, "--cwd", self.cwd, "--new-session"]

    def run(self, bundle, args, *, reject=None):
        result = subprocess.run(args, cwd=self.cwd, env=self.environment(bundle), timeout=45,
                                text=True, capture_output=True)
        if reject:
            assert result.returncode and reject in result.stderr.lower(), result.stderr[-1500:]
        else:
            assert result.returncode == 0, result.stderr[-1500:]
        return result.stdout

    def create(self, bundle, title, *, native=False, preference=None):
        before = set(self.root.rglob("session.json"))
        self.run(bundle, [*self.cli(bundle, preference), title])
        [created] = set(self.root.rglob("session.json")) - before
        folder = created.parent
        if native:
            assert (folder / ".conversation/prepared-conversation.json").is_file()
            assert not list(folder.glob("journal.*"))
        else:
            assert (folder / f"journal.{self.backend}").is_file() and not (folder / ".conversation").exists()
        return folder

    def server(self, bundle, *, preference=None):
        from smoke_portable import relocated_http
        return relocated_http(self.cli(bundle, preference), self.cwd, self.environment(bundle), self.root / "server.log")

    def transfer(self, folder, session_id, *, rollback=False, wrong_id=False):
        operation = "--rollback-conversation" if rollback else "--activate-conversation"
        worker = self.current / "bin" / STORAGE
        if wrong_id:
            self.run(self.current, [worker, operation, folder, str(uuid.uuid4())], reject="uuid differs")
            return None
        return json.loads(self.run(self.current, [worker, operation, folder, session_id]))


def resume(request, folder):
    response = request("/resume", {"session_dir": str(folder), "id": "resume"})
    assert response["ok"] and response["output"]["session_dir"] == str(folder), response


def send(request, folder, text, expected, attachment=None):
    body = {"session_dir": str(folder), "id": str(uuid.uuid4()), "text": text}
    if attachment is not None:
        body["images"] = [{"name": f"photo-{attachment}.png", "mime_type": "image/png",
                           "data": base64.b64encode(IMAGES[attachment]).decode()}]
    result = request("/send", body)
    assert result["ok"] and result["output"]["text"].strip() == image_reply(DIGESTS[:expected]).strip(), result


def read_history(request, folder, *, active):
    query = "?" + urllib.parse.urlencode({"session_dir": folder})
    messages = request("/history" + query)
    page = request("/history/page" + query)
    assert page["start"] == 0 and page["total"] == len(messages) and page["messages"] == messages
    assert request("/history" + query) == messages
    session_id = json.loads((folder / "session.json").read_text())["session_id"]
    caches = (json.loads(f.read_text()) for f in folder.glob(".storage-cache-*.json"))
    assert any(row["value"] == messages and row["source"]["session"]["session_id"] == session_id
               for row in caches), "missing or stale display cache"
    # Compare the complete projection, including IDs and timestamps. The only
    # allowed difference is the checked, content-addressed image location.
    storage = folder / ".conversation" if active else folder
    for message in messages:
        for image in message["images"]:
            path = storage / "images" / image["id"]
            assert image["id"] in DIGESTS and image.pop("path") == str(path)
            assert path.read_bytes() == IMAGES[DIGESTS.index(image["id"])]
    return messages


def across_versions(previous, current):
    # Some CLI releases predate the optional turn_metrics projection. Compare
    # all common fields here. Returning to either CLI must reproduce *its* full
    # rows, including any original metrics, as checked in verify().
    for old, new in zip(previous, current, strict=True):
        if ("turn_metrics" in old) != ("turn_metrics" in new):
            old = {k: v for k, v in old.items() if k != "turn_metrics"}
            new = {k: v for k, v in new.items() if k != "turn_metrics"}
        assert old == new, (old, new)
    return current


def appended(request, folder, previous, text, expected, *, active, attachment=None):
    send(request, folder, text, expected, attachment)
    messages = read_history(request, folder, active=active)
    assert messages[:-2] == previous and messages[-2]["text"] == text
    assert [row["role"] for row in messages[-2:]] == ["user", "assistant"]
    assert [img["id"] for row in messages for img in row["images"]] == DIGESTS[:expected]
    return messages


@contextmanager
def disposable_copy(folder, root):
    # The absolute path occurs in the journal. Park the real synthetic session
    # outside the workspace and put the sacrificial copy in the same location.
    with tempfile.TemporaryDirectory(dir=root.parent) as tmp:
        saved = Path(tmp) / "saved"
        folder.rename(saved)
        try:
            shutil.copytree(saved, folder)
            yield
        finally:
            if folder.exists():
                folder.rename(Path(tmp) / "discard")
            saved.rename(folder)


def previous_probe(lab, folder, history):
    def snapshot():
        # A rejected read/write may create a writer lock and SQLite's shared
        # index. Include all database bytes and every nonempty WAL in the check.
        return {
            file.relative_to(folder): digest(file) for file in folder.rglob("*")
            if file.is_file() and not file.name.endswith((".write.lock", ".sqlite-shm"))
            and not (file.name.endswith(".sqlite-wal") and file.stat().st_size == 0)
        }

    with disposable_copy(folder, lab.root):
        before = snapshot()
        with lab.server(lab.previous) as request:
            opened = request("/resume", {"id": "probe", "session_dir": str(folder)})
            if not opened["ok"]:
                assert "conversation" in opened["error"].lower(), opened
                status = "resume_rejected"
            else:
                try:
                    prior = read_history(request, folder, active=True)
                except urllib.error.HTTPError as error:
                    detail = json.load(error)["error"]
                    assert error.code == 400 and "canonical part" in detail, detail
                    denied = request("/send", {"id": "probe-write", "session_dir": str(folder),
                                               "text": "Only in the disposable copy"})
                    assert not denied["ok"] and "canonical part" in denied["error"], denied
                    status = "history_and_write_rejected"
                else:
                    across_versions(history, prior)
                    status = "active_history_readable"
        after = snapshot()
        modified = []
        for key in before.keys() | after.keys():
            if before.get(key) == after.get(key):
                continue
            # A compatible reader may regenerate display pages. Only accept
            # verified cache files in the session root after a successful read.
            if status == "active_history_readable" and re.fullmatch(r"\.storage-cache-[a-f0-9]{64}\.json", str(key)):
                cache = json.loads((folder / key).read_text())
                assert cache["source"]["session"]["session_id"] == json.loads((folder / "session.json").read_text())["session_id"]
                continue
            modified.append(str(key))
        assert not modified, f"previous package modified the active session copy: {modified}"
        with lab.server(lab.current) as request:
            resume(request, folder)
            assert read_history(request, folder, active=True) == history
    return status


def verify(lab):
    current, previous = lab.current, lab.previous
    folder = lab.create(previous, "Existing legacy transcript")
    session_id = json.loads((folder / "session.json").read_text())["session_id"]
    legacy = folder / f"journal.{lab.backend}"
    receiver = folder / ".conversation"
    with lab.server(previous) as request:
        resume(request, folder)
        first = read_history(request, folder, active=False)
        assert len(first) == 2 and first[0]["text"] == "Existing legacy transcript"
        original = appended(request, folder, first, "Before transfer", 1, active=False, attachment=0)
    sibling = lab.create(previous, "Unmigrated sibling")
    sibling_id = json.loads((sibling / "session.json").read_text())["session_id"]
    before = digest(legacy)

    lab.transfer(folder, session_id, wrong_id=True)
    receipt = lab.transfer(folder, session_id)
    assert receipt["session_seq"] > 0 and receipt["history_revision"] > 0
    assert digest(legacy) == before
    prepared = json.loads((receiver / "prepared-conversation.json").read_text())
    assert prepared["source_revision"] == receipt
    assert prepared["launch"]["binding"]["session_id"] == session_id
    [database] = receiver.rglob("conversation.sqlite")
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("SELECT base_session_seq FROM conversation_canonical").fetchone() == (receipt["session_seq"],)

    (folder / "images").rename(lab.root / "donor-offline")
    with lab.server(current) as request:
        listed = {entry["session_id"]: entry for entry in request("/sessions")}
        assert Path(listed[session_id]["session_dir"]) == folder
        assert Path(listed[sibling_id]["session_dir"]) == sibling
        # Some versions initially list only identities until projections rebuild.
        initial_previews = {"migrated": bool(listed[session_id].get("preview")),
                            "sibling": bool(listed[sibling_id].get("preview"))}
        resume(request, folder)
        history = across_versions(original, read_history(request, folder, active=True))
        metrics = {"previous": any("turn_metrics" in row for row in original),
                   "current": any("turn_metrics" in row for row in history)}
        refreshed = next(entry for entry in request("/sessions") if entry["session_id"] == session_id)
        assert refreshed["message_count"] == len(history) and refreshed["preview"] == "Existing legacy transcript"
        history = appended(request, folder, history, "First continued turn", 2, active=True, attachment=1)

    # Force one cold rebuild after successfully reading through warm caches.
    offline = lab.root / "caches-offline"
    offline.mkdir()
    for cache in folder.glob(".storage-cache-*.json"):
        cache.rename(offline / cache.name)
    with lab.server(current) as request:
        resume(request, folder)
        assert read_history(request, folder, active=True) == history
        history = appended(request, folder, history, "Second continued turn", 2, active=True)
        resume(request, sibling)
        sibling_rows = read_history(request, sibling, active=False)
        assert len(sibling_rows) == 2 and sibling_rows[0]["text"] == "Unmigrated sibling"
        appended(request, sibling, sibling_rows, "Still using the previous journal", 0, active=False)
    assert not (sibling / ".conversation").exists()
    assert lab.transfer(folder, session_id) == receipt
    assert digest(legacy) == before and not (folder / "images").exists()
    probe = previous_probe(lab, folder, history)

    returned = lab.transfer(folder, session_id, rollback=True)
    assert returned["session_seq"] > receipt["session_seq"]
    assert lab.transfer(folder, session_id, rollback=True) == returned
    # The previous worker must be able to use both PNGs without any access
    # to the receiver, and its new turn must survive the next activation.
    receiver.rename(lab.root / "receiver-offline")
    with lab.server(previous) as request:
        resume(request, folder)
        restored = across_versions(history, read_history(request, folder, active=False))
        assert restored[:len(original)] == original
        restored = appended(request, folder, restored, "After rollback", 2, active=False)
    (lab.root / "receiver-offline").rename(receiver)
    continued = digest(legacy)
    again = lab.transfer(folder, session_id)
    assert again["session_seq"] > returned["session_seq"]
    (folder / "images").rename(lab.root / "second-donor-offline")
    with lab.server(current) as request:
        resume(request, folder)
        final = across_versions(restored, read_history(request, folder, active=True))
        assert final[:len(history)] == history
        appended(request, folder, final, "After reactivation", 2, active=True)
    assert digest(legacy) == continued

    native = lab.create(current, "Native only", native=True)
    # The packaged default must work without a profile override. Switching
    # preferences only affects creation, never the owner of an existing chat.
    lab.create(current, "Explicit legacy", preference=False)
    with lab.server(current, preference=False) as request:
        resume(request, native)
        send(request, native, "Continue a native conversation", 0)
    assert not list(native.glob("journal.*"))
    return {"previous_on_active_copy": probe, "active_copy_data_unchanged": True,
            "initial_list_previews": initial_previews, "turn_metrics": metrics,
            "history_rows_after_rollback_write": len(restored),
            "session_seq": [x["session_seq"] for x in (receipt, returned, again)],
            "verified_images": len(IMAGES), "cold_cache_rebuild": True, "native_new": True}


def verify_tool(lab):
    (lab.root / "verify.mjs").write_text('''export default function setup(hooks) {
  hooks.on("after_tool", ({result}) => ({
    action: "tool_output", output: result.output + "\\nMIGRATED_HOOK_SUCCESS"
  }), {tools: ["apply_patch"]})
}
''')
    folder = lab.create(lab.previous, "Before tool transfer")
    session_id = json.loads((folder / "session.json").read_text())["session_id"]
    journal = folder / f"journal.{lab.backend}"
    before = digest(journal)
    lab.transfer(folder, session_id)
    with lab.server(lab.current) as request:
        resume(request, folder)
        result = request("/send", {"session_dir": str(folder), "id": "effect",
                                   "text": "apply_patch migrated session test"})
        assert result["ok"] and "MIGRATED_HOOK_SUCCESS" in json.dumps(result["output"]), result
    assert (lab.cwd / "smoke.txt").read_text() == "smoke\n"
    with lab.server(lab.current) as request:
        resume(request, folder)
        history = read_history(request, folder, active=True)
        assert "MIGRATED_HOOK_SUCCESS" in json.dumps(history)
    assert digest(journal) == before


def main():
    if not __debug__:
        raise SystemExit("Run without -O to enable verification")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--current", required=True, type=Path)
    parser.add_argument("--previous", required=True, type=Path)
    args = parser.parse_args()
    current = args.current.resolve(strict=True)
    previous = args.previous.resolve(strict=True)
    assert not current.samefile(previous), "supply two distinct package roots"
    def fingerprints():
        return {label: {name: digest(bundle / "bin" / name) for name in ("proteus", STORAGE)}
                for label, bundle in (("current", current), ("previous", previous))}

    results = {"sha256": fingerprints()}
    with tempfile.TemporaryDirectory(prefix="proteus-upgrade-") as tmp:
        root = Path(tmp).resolve()
        for backend in ("jsonl", "sqlite"):
            results[backend] = verify(Lab(root / backend, current, previous, backend))
            verify_tool(Lab(root / f"{backend}-tool", current, previous, backend, tools=True))
            results[backend]["tool_and_hook_after_restart"] = True
    assert fingerprints() == results["sha256"], "package changed during verification"
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--image-model":
        image_model(Path(sys.argv[2]).resolve(strict=True))
    else:
        main()

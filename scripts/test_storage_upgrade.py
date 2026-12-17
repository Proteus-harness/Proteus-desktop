#!/usr/bin/env python3
"""Check Conversation cold resume and rejection of old physical journals."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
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


def model_result(root, method, params, *, alpha):
    """Minimal synchronous model/v1 fixture. Read and hash the actual provider inputs."""
    if method == "initialize":
        [export] = params["exports"]
        # Only the retired journal producer runs the alpha test peer.
        wire, contract = ("v3", "v14") if alpha else ("proteus.component/v1", "v1")
        assert params["protocol_version"] == wire and export["contract_version"] == contract
        return {
            "component_id": params["component_id"], "protocol_version": wire,
            "exports": [{"slot": "model", "module_id": "vision", "composition": "select_one",
                         "contract_version": contract, "module_features": [], "config_schema": None}],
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


def image_model(root, *, alpha):
    for line in sys.stdin:
        request = json.loads(line)
        if "id" in request:
            result = model_result(root, request["method"], request["params"], alpha=alpha)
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
            "args": ["-I", "-B", str(Path(__file__).resolve()),
                     "--image-model" if backend == "conversation" else "--alpha-image-model", str(root)],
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
        config.write_text(json.dumps(profile(self.root, bundle, self.backend if bundle == self.previous else "conversation", preference=preference, tools=self.tools)))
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

def resume(request, folder):
    response = request("/resume", {"session_dir": str(folder), "id": "resume"})
    assert response["ok"] and response["output"]["session_dir"] == str(folder), response


def read_history(request, folder):
    query = "?" + urllib.parse.urlencode({"session_dir": folder})
    messages = request("/history" + query)
    page = request("/history/page" + query)
    assert page["start"] == 0 and page["total"] == len(messages) and page["messages"] == messages
    assert request("/history" + query) == messages
    session_id = json.loads((folder / "session.json").read_text())["session_id"]
    caches = (json.loads(f.read_text()) for f in folder.glob(".storage-cache-*.json"))
    # The display source hint shares this glob but is a digest string, not a
    # cache envelope. Check for the full projection regardless of file order.
    assert any(isinstance(row, dict) and row["value"] == messages
               and row["source"]["session"]["session_id"] == session_id
               for row in caches), "missing or stale display cache"
    # Compare the complete projection, including IDs and timestamps. The only
    # allowed difference is the checked, content-addressed image location.
    images = folder / ".conversation" / "images"
    for message in messages:
        for image in message["images"]:
            path = images / image["id"]
            assert image["id"] in DIGESTS and image.pop("path") == str(path)
            assert path.read_bytes() == IMAGES[DIGESTS.index(image["id"])]
    return messages


def appended(request, folder, previous, text, expected, *, attachment):
    body = {"session_dir": str(folder), "id": str(uuid.uuid4()), "text": text,
            "images": [{"name": f"photo-{attachment}.png", "mime_type": "image/png",
                        "data": base64.b64encode(IMAGES[attachment]).decode()}]}
    result = request("/send", body)
    assert result["ok"] and result["output"]["text"].strip() == image_reply(DIGESTS[:expected]).strip(), result
    messages = read_history(request, folder)
    assert messages[:-2] == previous and messages[-2]["text"] == text
    assert [row["role"] for row in messages[-2:]] == ["user", "assistant"]
    assert [img["id"] for row in messages for img in row["images"]] == DIGESTS[:expected]
    return messages


def verify(lab):
    previous = lab.create(lab.previous, "Retired physical journal", preference=False)
    journal = previous / f"journal.{lab.backend}"
    before = digest(journal)
    native = lab.create(lab.current, "New conversation", native=True)
    with lab.server(lab.current) as request:
        listed = {Path(item["session_dir"]) for item in request("/sessions")}
        assert native in listed and previous not in listed
        rejected = request("/resume", {"id": "old", "session_dir": str(previous)})
        assert not rejected["ok"], rejected
        resume(request, native)
        first = read_history(request, native)
        assert first[0]["text"] == "New conversation"
        history = appended(request, native, first, "First photo", 1, attachment=0)
    for cache in native.glob(".storage-cache-*.json"):
        cache.unlink()
    with lab.server(lab.current) as request:
        resume(request, native)
        assert read_history(request, native) == history
        appended(request, native, history, "Second photo", 2, attachment=1)
    assert digest(journal) == before and not (previous / ".conversation").exists()
    assert not list(native.glob("journal.*"))
    return {"retired_journal_rejected": True, "unchanged": True, "cold_resume": True, "verified_images": 2}


def verify_tool(lab):
    (lab.root / "verify.mjs").write_text('''export default function setup(hooks) {
  hooks.on("after_tool", ({result}) => ({
    action: "tool_output", output: result.output + "\\nMIGRATED_HOOK_SUCCESS"
  }), {tools: ["apply_patch"]})
}
''')
    folder = lab.create(lab.current, "Before tool call", native=True)
    with lab.server(lab.current) as request:
        resume(request, folder)
        result = request("/send", {"session_dir": str(folder), "id": "effect",
                                   "text": "apply_patch migrated session test"})
        assert result["ok"] and "MIGRATED_HOOK_SUCCESS" in json.dumps(result["output"]), result
    assert (lab.cwd / "smoke.txt").read_text() == "smoke\n"
    with lab.server(lab.current) as request:
        resume(request, folder)
        history = read_history(request, folder)
        assert "MIGRATED_HOOK_SUCCESS" in json.dumps(history)
    assert not list(folder.glob("journal.*"))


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
        retired = ("jsonl", "sqlite")
        for backend in retired:
            results[backend] = verify(Lab(root / backend, current, previous, backend))
        # The tool and hook only use the current Conversation store. Share
        # their restart check but keep the existing per-backend report keys.
        verify_tool(Lab(root / "conversation-tool", current, previous, "conversation", tools=True))
        for backend in retired:
            results[backend]["tool_and_hook_after_restart"] = True
    assert fingerprints() == results["sha256"], "package changed during verification"
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] in ("--image-model", "--alpha-image-model"):
        image_model(Path(sys.argv[2]).resolve(strict=True), alpha=sys.argv[1] == "--alpha-image-model")
    else:
        main()

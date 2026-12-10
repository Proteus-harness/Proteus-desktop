"""Check storage compatibility using the exact binaries about to ship."""

from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import tempfile


def verify_storage(base, module_specs):
    for manifest, spec in module_specs:
        for backend in spec.get("exports", {}).get("session_storage", []):
            try:
                _verify_backend(base.resolve(), spec["command"], backend)
            except (OSError, ValueError, KeyError, RuntimeError, subprocess.SubprocessError) as error:
                detail = str(error).split("\n", 1)[0][:600]
                raise SystemExit(
                    f"Packaged Core and session storage {backend!r} ({manifest.parent.name}) "
                    f"failed the saved-session check: {detail}. "
                    "Select compatible Core and modules (--components core modules)."
                ) from error


def _verify_backend(base, storage, backend):
    with tempfile.TemporaryDirectory(prefix="proteus-storage-check-") as directory:
        root = Path(directory).resolve()
        config = root / "compatibility.json"
        config.write_text(json.dumps({
            "profile": {"name": "storage-compatibility"},
            "active_provider": "fake",
            "providers": {"fake": {"provider": "fake", "model": "fake-tool-model"}},
            "components": {
                "model": {"command": str(base / "bin/proteus-model-pack-module"),
                          "exports": {"model": {"fake": {}}}},
                "storage": {"command": str(base / storage[0]), "args": storage[1:],
                            "exports": {"session_storage": {backend: {}}}},
                "workflow": {"command": str(base / "bin/proteus-coding-workflow-module"),
                             "exports": {"workflow": {"coding.single_loop": {}}}},
            },
            "modules": {"session_storage": backend, "workflow": "coding.single_loop"},
            "module_config": {"model": {"fake": {"implementation": "fake"}}},
            "agent_control": {"surface": "none", "roles": []},
        }))
        env = {
            "PATH": os.pathsep.join([str(base / "bin"), os.defpath]),
            "HOME": str(root),
            "XDG_CACHE_HOME": str(root / "cache"),
            "PROTEUS_HOME": str(root / "runtime"),
            "PROTEUS_CONFIG_HOME": str(root / "config"),
        }
        core = [str(base / "bin/proteus"), "--config", str(config), "--cwd", str(root)]
        session = _set_mode(core + ["--new-session"], "full_access", root, env)
        if not session.is_absolute() or not session.resolve().is_relative_to(root) or not session.is_dir():
            raise RuntimeError("the probe did not create a local saved session")
        resumed = _set_mode(core + ["--resume-session", str(session)], "plan", root, env)
        if resumed != session:
            raise RuntimeError("Core did not reopen the session it created")


def _set_mode(command, mode, root, env):
    requests = (
        {"type": "set_permission_mode", "id": "mode", "mode": mode},
        {"type": "config_summary", "id": "config"},
    )
    result = subprocess.run(
        [*command, "server", "stdio"],
        input="".join(json.dumps(request) + "\n" for request in requests),
        capture_output=True, encoding="utf-8", cwd=root, env=env, timeout=15,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or f"Core exited with code {result.returncode}")
    replies = {}
    # JSONL uses LF: Unicode line and paragraph separators can be session-path data.
    for line in StringIO(result.stdout):
        message = json.loads(line)
        if message.get("type") == "response" and message.get("id") in {"mode", "config"}:
            if not message.get("ok"):
                raise RuntimeError(message.get("error") or f"{message['id']} failed")
            replies[message["id"]] = message["output"]
    if (replies.get("mode") or {}).get("mode") != mode:
        raise RuntimeError("Core did not confirm the requested mode")
    return Path(replies["config"]["session_dir"])

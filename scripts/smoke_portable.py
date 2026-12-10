#!/usr/bin/env python3
"""Relocate the actual release archive and exercise only synthetic local sessions."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import selectors
import subprocess
import tarfile
import tempfile
import urllib.error
import urllib.parse
import urllib.request
import uuid

from component_names import SOURCE_NAMES
from release_symbols import binary_paths, build_id, is_elf

ROOT = Path(__file__).resolve().parent.parent


def requests_to(origin, token):
    """Reuse this probe's direct transport, with authentication per request."""
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def request(path, body=None, authenticated=True):
        headers = {"Content-Type": "application/json"}
        if authenticated:
            headers["Authorization"] = "Bearer " + token
        req = urllib.request.Request(origin + path, headers=headers,
            data=None if body is None else json.dumps(body).encode())
        with opener.open(req, timeout=30) as response:
            content = response.read()
            return json.loads(content) if content else None

    return request


def check_journal_evidence(journal):
    instructions = script_result = False
    hooks = ("codex_compact", "release_script")
    invoked = set()
    lines = iter(journal.splitlines())
    for line in lines:
        # Search the same decoded, re-encoded text as the smoke checks did
        # previously. Each hook name must occur on an invocation row.
        record = json.dumps(json.loads(line))
        instructions = instructions or "SYNTHETIC_RELEASE_INSTRUCTIONS" in record
        script_result = script_result or "RELOCATED_SCRIPT_HOOK" in record
        if len(invoked) < len(hooks) and "hook_invoked" in record:
            invoked.update(hook for hook in hooks if hook in record)
        if instructions and script_result and len(invoked) == len(hooks):
            break
    # The tail still has to parse, but there are no remaining markers to find.
    for line in lines:
        json.loads(line)
    assert instructions
    assert script_result
    for hook in hooks:
        assert hook in invoked


def probe(archive, extensions):
    if not __debug__:
        raise SystemExit("Portable smoke checks require Python assertions; unset PYTHONOPTIMIZE and omit -O")
    # The packager atomically replaces the same versioned path. Hash the
    # descriptor we extracted, not whichever build owns that path at exit.
    with tempfile.TemporaryDirectory(prefix="proteus-release-smoke-") as temporary, archive.open("rb") as stream:
        work = Path(temporary)
        relocated = work / "relocated"
        relocated.mkdir()
        with tarfile.open(archive, fileobj=stream) as bundle:
            bundle.extractall(relocated, filter="data")
        portable = relocated / "Proteus"
        source_manifest = json.loads((portable / "share/release-sources.json").read_text())
        portable_root = portable.resolve()
        elf_build_ids = {
            path.relative_to(portable_root).as_posix(): build_id(path)
            for path in binary_paths(portable_root) if is_elf(path)
        }
        env = os.environ.copy()
        for key in list(env):
            if key.startswith("PROTEUS_"):
                env.pop(key)
        env.update({
            "PATH": str(portable / "bin") + os.pathsep + env.get("PATH", ""),
            "HOME": str(work / "home"), "PROTEUS_HOME": str(work / "runtime"),
            "PROTEUS_CONFIG_HOME": str(work / "config"),
            "XDG_CONFIG_HOME": str(work / "xdg-config"),
            "XDG_DATA_HOME": str(work / "xdg-data"),
            "XDG_STATE_HOME": str(work / "xdg-state"),
            "NO_PROXY": "localhost,127.0.0.1,::1", "no_proxy": "localhost,127.0.0.1,::1",
        })
        Path(env["HOME"]).mkdir()
        workspace = work / "workspace"
        workspace.mkdir()
        (workspace / ".git").mkdir()
        (workspace / "AGENTS.md").write_text("SYNTHETIC_RELEASE_INSTRUCTIONS\n")

        def command(args, timeout=90):
            result = subprocess.run(list(map(str, args)), cwd=workspace, env=env,
                                    capture_output=True, text=True, timeout=timeout)
            if result.returncode:
                raise RuntimeError(f"Smoke command failed: {args[0]} ({result.returncode})\n"
                                   f"{result.stdout[-3000:]}\n{result.stderr[-3000:]}")
            return result.stdout

        checks = []
        for executable in ("proteus", "proteus-native"):
            output = command([portable / "bin" / executable, "--version"])
            assert source_manifest["version"] in output, output
        # The real launcher installs profiles under an isolated configuration home;
        # --version exits before opening a window or starting a server.
        assert source_manifest["version"] in command([portable / "proteus-native", "--version"])
        checks.append("relocated_cli_desktop_launcher_versions")
        for component in ("core", "modules", "desktop", "extensions"):
            name = SOURCE_NAMES[component]
            assert list((portable / "share/licenses" / name).glob("LICENSE*")), name
        for relative in ("tool/codex-patch", "hook/codex-context-preparation/src/upstream"):
            for notice in ("LICENSE", "NOTICE"):
                assert (portable / "share/licenses/Proteus-modules" / relative / notice).is_file()
        checks.append("root_and_vendored_notices")
        assert not (portable / "bin/proteus-dcp").exists()
        assert not (portable / "share/modules/dcp").exists()
        checks.append("experimental_dcp_excluded")
        subprocess.run(["python3", str(ROOT / "scripts/test_portable_hooks.py"), str(portable)],
                       cwd=workspace, env=env, check=True, timeout=120)
        checks.append("relocated_hook_launchers_inspection_and_adapter_node_gate")
        wire = command(["python3", extensions / "tests/wire.py", "--wire", "--packages",
                        portable / "share/extensions"])
        assert [json.loads(line) for line in wire.splitlines() if line.strip()]
        checks.append("packaged_extensions_wire")
        # The fixture stays out of the launcher's profile list. Keep this
        # overlay at the same depth so its inherited prompt paths resolve.
        config = work / "config/configs/fixtures/release-smoke.toml"
        config.parent.mkdir(parents=True, exist_ok=True)
        hook = work / "release-hook.mjs"
        hook.write_text(r"""export default function setup(hooks) {
  hooks.on("after_tool", ({ result }) => ({
    action: "tool_output",
    output: result.output + "\nRELOCATED_SCRIPT_HOOK",
  }), { tools: ["apply_patch"] });
}
""")
        config.write_text("include = " + json.dumps(str(portable / "share/configs/fixtures/restricted.toml")) + "\n" + '''active_provider = "fake"
[providers.fake]
provider = "fake"
model = "fake-tool-model"
stream = true
[agent_control]
surface = "none"
roles = []
[components.reference-model.exports.model.fake]
[module_config.model.fake]
implementation = "fake"
[modules]
hooks = ["codex_compact", "release_script"]
[components.release-script]
command = "proteus-hook-worker"
[components.release-script.exports.hook.release_script]
[module_config.hook.release_script]
entry = ''' + json.dumps(str(hook)) + "\n")
        with config.open("a") as output:
            for component in ("reference-model", "skill-pack", "memory-pack", "file-tools",
                              "git-tools", "shell-tool", "plan-tool", "rust-lsp", "policy-pack", "codex-patch"):
                output.write(f"\n[components.{component}]\nenv_allowlist = []\n")
                output.write(f"[components.{component}.env]\n")
                for key in ("HOME", "PROTEUS_HOME", "XDG_DATA_HOME"):
                    output.write(key + " = " + json.dumps(env[key]) + "\n")
        cli = [portable / "bin/proteus", "--config", config, "--cwd", workspace]
        assert "config loaded" in command(cli + ["doctor"])
        assert "готов к запуску" in command(cli + ["inspect", "plan"])
        checks.append("restricted_profile_doctor_and_assembly")
        first_task = "apply_patch release portable"
        assert "smoke.txt" in command(cli + ["--new-session", first_task])
        assert (workspace / "smoke.txt").read_text() == "smoke\n"
        journals = list((work / "config").rglob("journal.jsonl"))
        assert len(journals) == 1, journals
        journal = journals[0]
        before = journal.read_bytes()
        check_journal_evidence(before)
        checks.append("restricted_workflow_context_policy_hooks_and_file_turn")
        token = uuid.uuid4().hex
        with (work / "server.log").open("w") as log:
            process = subprocess.Popen(list(map(str, cli + ["server", "http", "--port", "0",
                "--token", token, "--ready-stdout"])), cwd=workspace, env=env,
                stdout=subprocess.PIPE, stderr=log, text=True)
            try:
                with selectors.DefaultSelector() as selector:
                    selector.register(process.stdout, selectors.EVENT_READ)
                    if not selector.select(30):
                        raise RuntimeError("Portable HTTP readiness timeout")
                    ready = json.loads(process.stdout.readline())
                assert ready["type"] == "http_ready"
                request = requests_to(ready["origin"], token)
                request("/health", authenticated=False)
                try:
                    request("/sessions", authenticated=False)
                except urllib.error.HTTPError as error:
                    assert error.code in (401, 403)
                else:
                    raise AssertionError("Unauthenticated sessions were accepted")
                session = str(journal.parent)
                opened = request("/resume", {
                    "id": "synthetic-release-resume", "session_dir": session,
                })
                assert opened["ok"] and opened["output"]["session_dir"] == session, opened
                history_path = "/history?" + urllib.parse.urlencode({"session_dir": session})
                first_history = json.dumps(request(history_path))
                assert first_task in first_history and "smoke.txt" in first_history
                assert journal.read_bytes() == before
                checks.append("authenticated_http_cold_history_preserves_journal")
                second_task = "release HTTP smoke after cold resume"
                answer = request("/send", {
                    "id": "synthetic-release-http", "text": second_task, "session_dir": session,
                })
                assert answer["ok"] and "Fake final answer." in json.dumps(answer["output"]), answer
                history = json.dumps(request(history_path))
                assert first_task in history and second_task in history
                after = journal.read_bytes()
                assert len(after) > len(before) and after.startswith(before)
                assert (workspace / "smoke.txt").read_text() == "smoke\n"
                request("/shutdown", {})
                assert process.wait(timeout=15) == 0
                checks.append("authenticated_http_continues_same_session")
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
        stream.seek(0)
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
        return {"status": "passed", "checks": checks, "source_manifest": source_manifest,
                "archive": archive.name, "archive_sha256": digest,
                "elf_build_ids": elf_build_ids,
                "scope": "synthetic headless; native window and live provider not exercised"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--extensions-source", type=Path,
                        default=os.environ.get("PROTEUS_EXTENSIONS_SOURCE", ROOT / "build/sources/extensions"))
    parser.add_argument("--report", type=Path, default=ROOT / "build/verification/release-smoke.json")
    args = parser.parse_args()
    report = probe(args.archive.resolve(), args.extensions_source.resolve())
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + "\n")
    print(f"PASS: {len(report['checks'])} relocated portable checks "
          f"({report['scope']}); {args.report}")


if __name__ == "__main__":
    main()

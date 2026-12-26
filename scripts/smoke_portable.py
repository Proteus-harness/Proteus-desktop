#!/usr/bin/env python3
"""Relocate the actual release archive and exercise only synthetic local sessions."""
import argparse
import codecs
from configparser import ConfigParser
from contextlib import closing, contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import stat
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

from json_lines import output_lines
from extension_packages import PACKAGES_SUBDIR
import package_record
from package_publication import publish_report
from component_names import OPENTUI_NOTICES, SOURCE_NAMES, TUI_BINARY, primary_license_files
from install import reports_version
from release_metadata import EXTRA_NOTICES
from runtime_paths import binary_paths, extension_manifests
from release_symbols import build_id, is_elf
from sources import ROOT, checkout_path, release_source_path


DIAGNOSTIC_CHARS = 3000
MAX_READY_BYTES = 64 * 1024


def log_tail(path):
    # Count decoded characters, not bytes: preserve replacement and newline handling.
    with path.open(errors="replace") as stream:
        if codecs.lookup(stream.encoding).name == "utf-8" and stream.seekable():
            # Four bytes per character, plus a full character of margin for
            # a split UTF-8 sequence or CRLF at the beginning of the slice.
            window = 4 * (DIAGNOSTIC_CHARS + 1)
            raw = stream.buffer
            end = raw.seek(0, os.SEEK_END)
            start = max(0, end - window)
            raw.seek(start)
            text = raw.read(end - start).decode("utf-8", errors="replace")
            return text.replace("\r\n", "\n").replace("\r", "\n")[-DIAGNOSTIC_CHARS:]
        tail = ""
        while chunk := stream.read(DIAGNOSTIC_CHARS):
            tail = (tail + chunk)[-DIAGNOSTIC_CHARS:]
        return tail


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


def _read_ready_line(pipe, log_path, *, timeout=30):
    """Wait for the entire stdout record under one deadline, not just its first byte."""
    deadline = time.monotonic() + timeout
    line = bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(pipe, selectors.EVENT_READ)
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not selector.select(remaining):
                raise RuntimeError(f"Portable HTTP readiness timeout: {log_path}")
            chunk = os.read(pipe.fileno(), 8192)
            # JSON records cannot contain unescaped CR or LF. A closed pipe may
            # also terminate a final record without a newline, as readline did.
            end = re.search(rb"[\r\n]", chunk)
            size = end.start() if end else len(chunk)
            if len(line) + size > MAX_READY_BYTES:
                raise RuntimeError(f"Portable HTTP readiness line exceeds {MAX_READY_BYTES} bytes: {log_path}")
            if end:
                line.extend(chunk[:end.end()])
                break
            if not chunk:
                break
            line.extend(chunk)
    return line.decode(pipe.encoding, errors=pipe.errors)


@contextmanager
def relocated_http(cli, workspace, env, log_path, *, connect=requests_to,
                   early_exit="Portable HTTP exited before readiness"):
    """Own the local child; callers retain their transport and scenario checks."""
    token = uuid.uuid4().hex
    with log_path.open("w") as log, subprocess.Popen(
        list(map(str, cli + ["server", "http", "--port", "0", "--token", token, "--ready-stdout"])),
        cwd=workspace, env=env, stdout=subprocess.PIPE, stderr=log, text=True,
    ) as process:
        try:
            line = _read_ready_line(process.stdout, log_path)
            if not line:
                raise RuntimeError(f"{early_exit}: {log_tail(log_path)}")
            ready = json.loads(line)
            assert ready["type"] == "http_ready"
            request = connect(ready["origin"], token)
            yield request
            request("/shutdown", {})
            assert process.wait(timeout=15) == 0
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)


def relocated_operations(cli, workspace, work, env):
    first = {"submission_id": str(uuid.uuid4()), "values": [7, -3, 5]}
    with relocated_http(cli, workspace, env, work / "operations-first.log") as request:
        assert request("/sessions") == []
        receipt = request("/executions/aggregate", first)
        assert receipt["state"] == "completed", receipt
        assert receipt["result"] == {"count": 3, "sum": 9, "min": -3, "max": 7}
        other = request("/executions/aggregate", {"submission_id": str(uuid.uuid4()), "values": [2]})
        assert other["result"] == {"count": 1, "sum": 2, "min": 2, "max": 2}
        assert receipt["execution_id"] != other["execution_id"]
        assert request("/sessions") == []
    with relocated_http(cli, workspace, env, work / "operations-restart.log") as request:
        assert request("/executions/" + receipt["execution_id"]) == receipt
        assert request("/executions/aggregate", first) == receipt
        assert request("/sessions") == []


def check_release_version(output, expected):
    # Core and Native print "<label> <version> (<build revision>)".
    first_line = output.strip().partition("\n")[0]
    assert reports_version(first_line, expected), f"Expected release {expected!r}; --version reported {output!r}"


def conversation_body(db, blob):
    # Two big-endian revisions and a SHA-256 digest precede each body. The
    # high bit of the first revision marks a tree stored in conversation_chunks.
    assert len(blob) > 48, 'Truncated Conversation record'
    if not blob[0] & 0x80:
        return blob[48:]
    root = blob[48:]
    assert len(root) == 37 and root[4] <= 9, 'Invalid Conversation chunk root'
    size = int.from_bytes(root[:4], 'big')
    assert 16 * 1024 <= size <= 65 << 20, 'Invalid Conversation body size'
    pending = [(root[4], root[5:])]
    body = bytearray()
    while pending:
        depth, key = pending.pop()
        row = db.execute('SELECT body FROM conversation_chunks WHERE key=?', (key,)).fetchone()
        assert row and 0 < len(row[0]) <= 16384, 'Missing or invalid Conversation chunk'
        block = row[0]
        assert hashlib.sha256(block).digest() == key, 'Conversation chunk digest mismatch'
        if depth:
            assert len(block) % 32 == 0 and len(block) <= 32 * 32, 'Invalid Conversation index'
            pending.extend((depth - 1, block[i:i+32]) for i in reversed(range(0, len(block), 32)))
        else:
            assert len(body) + len(block) <= size, 'Oversized Conversation body'
            body.extend(block)
    assert len(body) == size, 'Incomplete Conversation body'
    return body


def conversation_records(session, *, verify_hooks=False):
    """Read committed rows including the WAL, without checkpointing the writer."""
    [db_path] = (session / ".conversation").rglob("conversation.sqlite")
    with closing(sqlite3.connect(db_path.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute('BEGIN')
        records = [blob for blob, in db.execute("SELECT payload FROM journal ORDER BY sequence")]
        if verify_hooks:
            check_journal_evidence((conversation_body(db, blob) for blob in records), full_trace=True)
        return records


def matches_journal(session, snapshot, *, appended):
    rows = conversation_records(session)
    return rows[:len(snapshot)] == snapshot and (len(rows) > len(snapshot)) == appended


def check_journal_evidence(journal, *, full_trace=False):
    instructions = script_result = False
    # A default journal records the applied script, but can omit idle compaction.
    hooks = ("codex_compact", "release_script") if full_trace else ("release_script",)
    invoked = set()
    for body in journal:
        row = json.loads(body)["entry"]
        if not (instructions and script_result):
            record = json.dumps(row)
            instructions = instructions or "SYNTHETIC_RELEASE_INSTRUCTIONS" in record
            script_result = script_result or "RELOCATED_SCRIPT_HOOK" in record
        if len(invoked) < len(hooks) and isinstance(row, dict) and row.get("kind") == "hook_invoked":
            trace = row["payload"]
            if "trace" in trace:
                trace = trace["trace"]
            invoked.update(step["module_id"] for step in trace["steps"]
                           if step["module_id"] in hooks and step["outcome"]["status"] == "accepted")
    assert instructions
    assert script_result
    for hook in hooks:
        assert hook in invoked, f"Missing accepted hook step in the relocated journal: {hook}"


def check_wire_output(output):
    """Require at least one report and parse every nonblank line, including the tail."""
    seen = False
    for line in output_lines(output):
        if line.strip(" \t\r"):
            json.loads(line)
            seen = True
    assert seen, "Wire probe returned no JSON reports"


def verify_extension_inventory(extensions, installed):
    # Match package.py's full bundle selection, not just whichever packages
    # survived archive assembly. The wire gate still exercises their binaries.
    def names(root):
        return {path.parent.name for path in extension_manifests(root, require_visible=False)}

    packaged = extensions / PACKAGES_SUBDIR
    expected = names(packaged)
    if not expected:
        raise SystemExit(f"No release extension manifests under {packaged}")
    delivered = names(installed)
    if delivered != expected:
        raise SystemExit(f"Release extension inventory differs: "
                         f"missing={sorted(expected - delivered)}, extra={sorted(delivered - expected)}")
    # Packages copy these files unchanged. Wire tests exercise the shipped
    # commands, but cannot tell if the same ID carries an older surface or notice.
    for name in sorted(expected):
        source = packaged / name
        for filename in ("extension.json", *primary_license_files(source)):
            target = installed / name / filename
            if (not target.is_file()
                    or package_record.file_sha256(target) != package_record.file_sha256(source / filename)):
                raise SystemExit(f"Release extension package differs from source: {name}/{filename}")


def verify_release_notices(licenses):
    for name in SOURCE_NAMES.values():
        assert any(primary_license_files(licenses / name)), name
    for name, notices in (*EXTRA_NOTICES.items(), (SOURCE_NAMES["tui"], OPENTUI_NOTICES.values())):
        component = licenses / name
        for relative in notices:
            path = component / relative
            assert path.is_file(), f"Missing packaged notice: {path}"


def verify_terminal_client(portable, source_manifest, workspace, env):
    """Exercise both entry points after relocation, with no PATH fallback or JS runtime."""
    assert source_manifest["sources"][SOURCE_NAMES["tui"]]["commit"]
    client = portable / "bin" / TUI_BINARY
    assert not client.is_symlink() and is_elf(client) and os.access(client, os.X_OK), client
    clean = {key: value for key, value in env.items() if key == "HOME" or key.startswith("XDG_")}
    clean["PATH"] = str(workspace / "no-programs")

    def run(program, *args):
        return subprocess.check_output([program, *args], cwd=workspace, env=clean,
                                       timeout=15, encoding="utf-8").strip()

    version = run(client, "--version")
    assert version.startswith(f"{TUI_BINARY} "), version
    assert run(client, "--version") == version
    assert "tui" in run(portable / "bin/proteus", "tui", "--help")


def verify_process_peers(portable, workspace, work, env):
    """Start the shipped inline roles on the parent's stdio route, without a model turn."""
    root = work / "peers"
    profile = root / "configs/config.toml"
    profile.parent.mkdir(parents=True)
    profile.write_bytes((portable / "share/configs/config.toml").read_bytes())
    peer_env = dict(env, PROTEUS_CONFIG_HOME=str(root), PROTEUS_PROCESS_PEER_EVENTS="1",
                    PROTEUS_AGENT_CONTROL_REMAINING_DEPTH="0")
    parent = str(uuid.uuid4())
    for role in ("explore", "editor"):
        output = subprocess.check_output(
            [portable / "bin/proteus", "--config", f"{profile}#agent=/{role}", "--cwd", workspace,
             "--new-session", "--parent-session-id", parent, "server", "stdio"],
            cwd=workspace, env=peer_env, input='{"type":"shutdown","id":"stop"}\n',
            encoding="utf-8", timeout=30,
        )
        frames = [json.loads(line) for line in output_lines(output)]
        first, last = frames[0], frames[-1]
        assert first["type"] == "event" and first["event"]["type"] == "runtime", role
        envelope = first["event"]["envelope"]
        started = envelope["event"]["SessionStarted"]
        assert started["session_id"] == envelope["session_id"] != parent, role
        assert Path(started["session_dir"]).is_absolute(), role
        assert last["type"] == "response" and last["id"] == "stop" and last["ok"], role


def relocated_settings(portable, work, command):
    """Exercise the shipped transfer tool, independently of the launcher's best-effort migration."""
    source, destination = work / "settings-source", work / "settings-destination"
    preferences = Path(".config/dev.proteus.native/preferences.json")
    for home, theme, tab in ((source, "light", "source-tab"), (destination, "dark", "local-tab")):
        path = home / preferences
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps({"theme": theme, "tabs": [tab]}))
    helper = portable / "share/settings-migration.py"
    archive = work / "settings.tar.gz"
    command(["python3", helper, "export", archive, "--home", source])
    command(["python3", helper, "restore", archive, "--home", destination])
    assert json.loads((destination / preferences).read_text()) == {
        "theme": "light", "tabs": ["local-tab"],
    }, "relocated settings transfer did not restore preferences and keep destination tabs"


def relocated_profile_fixture(portable, config_home, command):
    """Seed stock assets into the isolated home, without launching Desktop."""
    command([sys.executable, portable / "share/system_proxy.py", "--seed-profiles",
             config_home, sys.executable, "-c", "pass"])
    # Keep the overlay at the shipped fixture depth; inherited relative
    # prompts resolve from the private copy next to it.
    config = config_home / "configs/fixtures/release-smoke.toml"
    config.parent.mkdir(parents=True, exist_ok=True)
    return config


def verify_menu_entry(entry, launcher, app_id):
    # Desktop keys are case-sensitive and cannot inherit from another group.
    config = ConfigParser(interpolation=None, default_section=None, delimiters=("=",))
    config.optionxform = str
    with entry.open(encoding="utf-8") as source:
        config.read_file(source)
    # TryExec is a string, not an Exec command: percent signs stay literal,
    # and each literal backslash in the installed path is written twice.
    expected = str(launcher).replace("\\", "\\\\")
    assert (config.get("Desktop Entry", "TryExec", fallback=None) == expected
            and config.get("Desktop Entry", "Icon", fallback=None) == app_id), (
                f"Wrong TryExec or Icon in relocated menu entry: {entry}")


def _archive_stamp(stream):
    try:
        st = os.fstat(stream.fileno())
    except OSError:
        return None
    return (st.st_size, st.st_mtime_ns, st.st_ctime_ns) if stat.S_ISREG(st.st_mode) else None


class _ArchiveDigest:
    """Keep a SHA only for the entire unchanged, sequential raw archive."""

    def __init__(self, stream):
        self.stream = stream
        self.stamp = _archive_stamp(stream)
        self.offset = 0
        self.digest = hashlib.sha256() if self.stamp is not None else None

    def __getattr__(self, name):
        return getattr(self.stream, name)

    def read(self, size=-1):
        if self.digest is not None and self.stream.tell() != self.offset:
            self.digest = None
        data = self.stream.read(size)
        if self.digest is not None:
            self.digest.update(data)
            self.offset += len(data)
        return data

    def _check_unchanged(self):
        if self.stamp is not None and _archive_stamp(self.stream) != self.stamp:
            raise RuntimeError("Portable archive changed during extraction; rerun release smoke")

    def sha256(self):
        self._check_unchanged()
        if (self.digest is not None and self.offset == self.stamp[0]
                and self.stream.tell() == self.offset):
            return self.digest.hexdigest()
        self.stream.seek(0)
        digest = hashlib.file_digest(self.stream, "sha256").hexdigest()
        self._check_unchanged()
        return digest


def probe(archive, extensions):
    if not __debug__:
        raise SystemExit("Portable smoke checks require Python assertions; unset PYTHONOPTIMIZE and omit -O")
    with tempfile.TemporaryDirectory(prefix="proteus-release-smoke-") as temporary:
        work = Path(temporary)
        relocated = work / "relocated"
        relocated.mkdir()
        # Bind the receipt to the bytes just extracted before running any probes.
        # The versioned path may be replaced or rewritten while the tests run.
        with archive.open("rb") as stream:
            checksum = _ArchiveDigest(stream)
            with tarfile.open(archive, fileobj=checksum) as bundle:
                bundle.extractall(relocated, filter="data")
            digest = checksum.sha256()
        portable = relocated / "Proteus"
        verify_extension_inventory(extensions, portable / "share/extensions")
        source_manifest = package_record.read(portable)
        portable_root = portable.resolve()
        # The separately downloadable LICENSES.txt must match this archive, not a later build.
        license_summary_digest = package_record.read_license_summary(portable)[1]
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
            "XDG_CACHE_HOME": str(work / "xdg-cache"),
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
                                   f"{result.stdout[-DIAGNOSTIC_CHARS:]}\n{result.stderr[-DIAGNOSTIC_CHARS:]}")
            return result.stdout

        checks = []
        verify_terminal_client(portable, source_manifest, workspace, env)
        checks.append("native_terminal_entry_points_without_path")
        verify_process_peers(portable, workspace, work, env)
        checks.append("inline_process_peers_forward_session_start")
        # Test the delivered installer and assets, not their checkout copies.
        # Only this private XDG home is populated; no menu or GUI is launched.
        installer = portable / "install-shortcut"
        data = Path(env["XDG_DATA_HOME"])
        app_id = "dev.proteus.native"
        entry = data / "applications" / f"{app_id}.desktop"
        icon = data / "icons/hicolor/scalable/apps" / f"{app_id}.svg"
        command([installer])
        verify_menu_entry(entry, portable / "proteus-native", app_id)
        shipped_icon = (portable / "share/icons/proteus-native.svg").read_bytes()
        assert shipped_icon and icon.read_bytes() == shipped_icon, f"Installed menu icon differs: {icon}"
        command([installer, "--remove"])
        assert not entry.exists() and not icon.exists(), "relocated shortcut was not removed"
        checks.append("relocated_menu_shortcut_install_remove")
        for executable in ("proteus", "proteus-native"):
            output = command([portable / "bin" / executable, "--version"])
            check_release_version(output, source_manifest["version"])
        # The real launcher also reports its version without touching the profile.
        check_release_version(command([portable / "proteus-native", "--version"]), source_manifest["version"])
        checks.append("relocated_cli_desktop_launcher_versions")
        verify_release_notices(portable / "share/licenses")
        checks.append("root_and_vendored_notices")
        relocated_settings(portable, work, command)
        checks.append("relocated_settings_transfer")
        assert not (portable / "bin/proteus-dcp").exists()
        assert not (portable / "share/modules/dcp").exists()
        checks.append("experimental_dcp_excluded")
        subprocess.run([sys.executable, str(ROOT / "scripts/test_portable_hooks.py"), str(portable)],
                       cwd=workspace, env=env, check=True, timeout=120)
        checks.append("relocated_hook_launchers_inspection_and_adapter_node_gate")
        check_wire_output(command([sys.executable, extensions / "tests/wire.py", "--wire", "--packages",
                                   portable / "share/extensions"]))
        checks.append("packaged_extensions_wire")
        config = relocated_profile_fixture(portable, Path(env["PROTEUS_CONFIG_HOME"]), command)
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
            output.write('\n[app_server.standalone_operations]\nroot = "operations"\n')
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
        relocated_operations(cli, workspace, work, env)
        checks.append("standalone_operations_after_core_restart_without_chat")
        native_task = "release smoke with the default conversation store"
        assert "Fake final answer." in command(cli + ["--new-session", native_task])
        [marker] = (work / "config").rglob(".conversation/prepared-conversation.json")
        native_dir = marker.parent.parent
        assert not list(native_dir.glob("journal.*"))
        with relocated_http(cli, workspace, env, work / "server.log") as request:
            opened = request("/resume", {"id": "native-resume", "session_dir": str(native_dir)})
            assert opened["ok"] and opened["output"]["session_dir"] == str(native_dir), opened
            history_path = "/history?" + urllib.parse.urlencode({"session_dir": str(native_dir)})
            assert native_task in json.dumps(request(history_path))
        checks.append("default_conversation_cold_resume")
        first_task = "apply_patch release portable"
        # The fixture asserts that both hooks were invoked, even when
        # the compactor has no work. The normal journal omits empty passes.
        env["PROTEUS_HOOK_TRACE"] = "full"
        try:
            assert "smoke.txt" in command(cli + ["--new-session", first_task])
        finally:
            env.pop("PROTEUS_HOOK_TRACE")
        assert (workspace / "smoke.txt").read_text() == "smoke\n"
        [journal] = [p.parent for p in (work / "config").rglob("session.json") if p.parent != native_dir]
        assert not list(journal.glob("journal.*"))
        before = conversation_records(journal, verify_hooks=True)
        checks.append("restricted_workflow_context_policy_hooks_and_file_turn")
        with relocated_http(cli, workspace, env, work / "server.log") as request:
            request("/health", authenticated=False)
            try:
                request("/sessions", authenticated=False)
            except urllib.error.HTTPError as error:
                assert error.code in (401, 403)
            else:
                raise AssertionError("Unauthenticated sessions were accepted")
            session = str(journal)
            opened = request("/resume", {
                "id": "synthetic-release-resume", "session_dir": session,
            })
            assert opened["ok"] and opened["output"]["session_dir"] == session, opened
            history_path = "/history?" + urllib.parse.urlencode({"session_dir": session})
            first_history = json.dumps(request(history_path))
            assert first_task in first_history and "smoke.txt" in first_history
            assert matches_journal(journal, before, appended=False)
            checks.append("authenticated_http_cold_history_preserves_journal")
            second_task = "release HTTP smoke after cold resume"
            answer = request("/send", {
                "id": "synthetic-release-http", "text": second_task, "session_dir": session,
            })
            assert answer["ok"] and "Fake final answer." in json.dumps(answer["output"]), answer
            history = json.dumps(request(history_path))
            assert first_task in history and second_task in history
            assert matches_journal(journal, before, appended=True)
            assert (workspace / "smoke.txt").read_text() == "smoke\n"
        checks.append("authenticated_http_continues_same_session")
        return {"status": "passed", "checks": checks, "source_manifest": source_manifest,
                "archive": archive.name, "archive_sha256": digest,
                "license_summary_sha256": license_summary_digest, "elf_build_ids": elf_build_ids,
                "scope": "synthetic headless; native window and live provider not exercised"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--extensions-source",
                        type=lambda value: release_source_path(value, "--extensions-source / PROTEUS_EXTENSIONS_SOURCE"),
                        default=os.environ.get("PROTEUS_EXTENSIONS_SOURCE",
                                               checkout_path(ROOT / "build", "extensions")))
    parser.add_argument("--report", type=Path, default=ROOT / "build" / package_record.SMOKE_REPORT)
    args = parser.parse_args()
    report = probe(args.archive.resolve(), args.extensions_source.resolve())
    publish_report(args.report, report)
    print(f"PASS: {len(report['checks'])} relocated portable checks "
          f"({report['scope']}); {args.report}")


if __name__ == "__main__":
    main()

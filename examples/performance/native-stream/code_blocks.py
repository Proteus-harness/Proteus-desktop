#!/usr/bin/env python3
"""Hold synthetic code fences in a ready Native for geometry and exact Copy checks."""
import argparse
import json
import os
from pathlib import Path
import secrets
import time

from fixture_server import Fixture, MESSAGE_ID, SESSION_ID, THREAD_ID, TURN_ID, message
from run import digest, prepare_output, run_cli, save
from status_demo import fixture_events, record, run_stages

SOURCES = {
    "rust": ('let emoji = "☕ 🚀";\nprintln!("{emoji}");\n', "rust"),
    "text": ("short plain text\n", "text"),
    "markdown": ("**short markdown**\n", "md"),
    # The CJK row has more UTF-8 bytes, but fewer monospace cells than the
    # ASCII row. Tabs and emoji exercise actual shaping rather than len().
    "unicode": ("// " + "a" * 56 + "\n// " + "界" * 22
                + '\n\t\tlet emoji = "☕ 🚀";\n', "rust"),
    "long": ('let payload = "' + "0123456789" * 20 + '";\n', "rust"),
}
PLAIN_SOURCES = {
    # One logical line must wrap in a narrow chat instead of gaining an inner
    # horizontal scrollbar. Spaces and Cyrillic exercise actual text layout.
    "plain-paragraph": (("Длинный абзац с кириллицей и пробелами: текст должен "
                         "переноситься по ширине узкого окна. " * 24).rstrip() + "\n", "text"),
    "plain-lines": ("\n".join(f"Строка {index:02d}: синтетический текст для раскрытия блока."
                               for index in range(1, 81)) + "\n", "text"),
    # Narrow content must still leave room for the preview/reveal header.
    "plain-short-lines": ("x\n" * 80, "text"),
    # The fence is a literal example, not a second rendered Markdown document.
    "plain-markdown": ("# Литеральный Markdown\n\n**жирный исходник**, `код` и [ссылка](https://example.com).\n\n"
                       "| Поле | Значение |\n| --- | --- |\n| Пример | Синтетический текст |\n\n"
                       "- [ ] Не превращать пример в виджет\n", "md"),
}
TOOL_SOURCES = (
    ("preview-short", "read_file", {"path": "synthetic/short.txt"},
     "SHORT TOOL RESULT\nsecond synthetic line\n"),
    ("preview-long", "exec_command",
     {"cmd": "\n".join(f"printf 'synthetic subject line {index:02d}\\n'"
                         for index in range(1, 25))},
     "\n".join(f"LONG TOOL RESULT · line {index:02d} · synthetic output"
               for index in range(1, 81)) + "\n"),
    ("preview-search", "grep", {"pattern": "synthetic", "path": "synthetic/"},
     "synthetic/short.txt:1:SHORT TOOL RESULT\n"),
)
TOOL_MARKER = "AFTER TOOL GROUP · неподвижный маркер"
# Match ViewPreferences validation in src/preferences.rs.
SCALES = (75, 80, 90, 100, 110, 125, 150, 175, 200)


def validate_view(scale, surface_radius):
    if scale not in SCALES:
        raise ValueError(f"--scale must be one of {SCALES}")
    if not 0 <= surface_radius <= 32:
        raise ValueError("--surface-radius must be between 0 and 32")


def prepare_preferences(output, scale=100, surface_radius=16):
    validate_view(scale, surface_radius)
    path = output / "xdg-config/dev.proteus.native/preferences.json"
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    view = {"scale": scale, "surface_radius": surface_radius}
    # Private XDG_CONFIG_HOME only; serde fills every omitted preference.
    save(path, {"view": view})
    return {"view_preferences": view, "preferences_path": str(path),
            "preferences_sha256": digest(path)}


def sources(stage, *, plain_previews=False):
    result = dict(SOURCES)
    if plain_previews:
        result.update(PLAIN_SOURCES)
    if stage == "updated":
        result["rust"] = (SOURCES["rust"][0] + 'println!("updated");\n', "rust")
        if plain_previews:
            result["plain-lines"] = (PLAIN_SOURCES["plain-lines"][0]
                                     + "Обновлённая строка: тот же блок и message id.\n", "text")
            # Same retained programming fence loses its horizontal overflow.
            # The scrollbar's reserved space must disappear with the track.
            result["long"] = ('let payload = "updated";\n', "rust")
    return result


def text(stage, *, plain_previews=False):
    return "CODE BLOCK FIXTURE · " + stage + "\n\n" + "\n".join(
        "```" + language + "\n" + source + "```\n"
        for source, language in sources(stage, plain_previews=plain_previews).values())


def transcript(*, tool_previews=False, plain_previews=False):
    row = message(text("initial", plain_previews=plain_previews), int(MESSAGE_ID.replace("-", ""), 16))
    row["timestamp_ms"] = 1793059200000
    assert row["message_id"] == MESSAGE_ID
    rows = [row]
    if tool_previews:
        # Public AppTranscriptMessage/AppTranscriptTool snapshot DTOs. These
        # are completed synthetic tools, never invocations of real commands.
        for index, (call_id, name, args, result) in enumerate(TOOL_SOURCES):
            tool_row = message("", 200 + index, role="system")
            tool_row.update(message_id=None, timestamp_ms=1793059200001 + index,
                            tool={"call_id": call_id, "name": name, "args": dict(args),
                                  "effective_args": None, "status": "done",
                                  "result": result, "metadata": None})
            rows.append(tool_row)
        marker = message(TOOL_MARKER, 999)
        marker["timestamp_ms"] = 1793059200004
        rows.append(marker)
    return rows


def update(fixture, *, plain_previews=False):
    fixture.run_id = "run-synthetic-code-blocks"
    fixture.execution("running")
    fixture.runtime("TurnStarted", {"session_id": SESSION_ID,
                                   "thread_id": THREAD_ID, "turn_id": TURN_ID})
    # Replace the same message explicitly, with closed fences on both sides.
    # A tool barrier exposes Copy without a second snapshot or completion.
    fixture.delta(0, text("updated", plain_previews=plain_previews))
    fixture.tool("codeblockfreeze")
    fixture.execution("success", terminal=True)


def expected(output, *, tool_previews=False, plain_previews=False):
    for stage in ("initial", "updated"):
        directory = output / "expected" / stage
        directory.mkdir(parents=True, mode=0o700)
        for name, (source, _language) in sources(stage, plain_previews=plain_previews).items():
            (directory / (name + ".txt")).write_bytes(source.encode())
        (directory / "message.txt").write_bytes(text(stage, plain_previews=plain_previews).encode())
    if tool_previews:
        directory = output / "expected/tools"
        directory.mkdir(mode=0o700)
        for call_id, name, args, result in TOOL_SOURCES:
            (directory / (call_id + "-result.txt")).write_bytes(result.encode())
            subject = args[{"read_file": "path", "exec_command": "cmd", "grep": "pattern"}[name]]
            (directory / (call_id + "-subject.txt")).write_bytes(subject.encode())
        tools = [row for row in transcript(tool_previews=True) if row["role"] == "system"]
        (directory / "snapshot.json").write_text(json.dumps(tools, ensure_ascii=False,
                                                           indent=2) + "\n")
        (directory / "after-group-marker.txt").write_bytes(TOOL_MARKER.encode())


def select_renderer(output, installed):
    """Expose only the ready Markdown package; unrelated badges stay unloaded."""
    source = (installed / "markdown-render").resolve(strict=True)
    manifest_path = source / "extension.json"
    manifest = json.loads(manifest_path.read_text())
    if (manifest.get("id") != "markdown-render"
            or "text/markdown" not in manifest.get("surfaces", {}).get("content", {}).get("formats", [])):
        raise ValueError("--extensions must contain the installed markdown-render content package")
    command = manifest.get("command", [])
    if not command or not isinstance(command[0], str):
        raise ValueError("markdown-render has no executable command")
    executable = source / command[0]
    if not executable.is_file() or not os.access(executable, os.X_OK):
        raise ValueError("markdown-render must already be built and executable")
    selected = output / "renderer-extensions"
    selected.mkdir(mode=0o700)
    (selected / "markdown-render").symlink_to(source, target_is_directory=True)
    return {"selected_extensions": str(selected), "renderer": str(source),
            "renderer_manifest_sha256": digest(manifest_path),
            "renderer_executable_sha256": digest(executable)}


def check_fixture(output, *, tool_previews=False, plain_previews=False, scale=100, surface_radius=16):
    """Wire/source oracle only; never launches Native or claims GUI acceptance."""
    preferences = prepare_preferences(output, scale, surface_radius)
    fixture = Fixture(output / "workspace", output / "session",
                      secrets.token_hex(24), transcript(tool_previews=tool_previews,
                                                       plain_previews=plain_previews)).start()
    try:
        with fixture_events(fixture) as read:
            snapshot = read()["snapshot"]
            rows = snapshot["transcript"]
            assert rows == transcript(tool_previews=tool_previews, plain_previews=plain_previews)
            assert len(rows) == (5 if tool_previews else 1)
            assert rows[0]["message_id"] == MESSAGE_ID
            assert snapshot["transcript"][0]["streaming"] is False
            if tool_previews:
                assert [row["role"] for row in rows] == ["assistant", "system", "system", "system", "assistant"]
                tools = [row for row in rows if row["role"] == "system"]
                assert len(tools) == 3
                assert all(row["message_id"] is None and not row["streaming"] for row in tools)
                for row, (call_id, name, args, result) in zip(tools, TOOL_SOURCES):
                    tool = row["tool"]
                    assert tool["call_id"] == call_id and tool["name"] == name
                    assert tool["args"] == args and tool["status"] == "done"
                    assert tool["result"] == result
                    assert tool["effective_args"] is None and tool["metadata"] is None
                    assert (output / "expected/tools" / (call_id + "-result.txt")).read_bytes() == result.encode()
                    subject = args[{"read_file": "path", "exec_command": "cmd", "grep": "pattern"}[name]]
                    assert (output / "expected/tools" / (call_id + "-subject.txt")).read_bytes() == subject.encode()
                assert len(tools[1]["tool"]["result"].splitlines()) == 80
                assert len(tools[1]["tool"]["args"]["cmd"].splitlines()) == 24
                assert tools == json.loads((output / "expected/tools/snapshot.json").read_text())
                assert rows[-1]["message_id"] == "00000000-0000-0000-0000-0000000003e7"
                assert rows[-1]["message_id"] != MESSAGE_ID
                assert rows[-1]["timestamp_ms"] == 1793059200004
                assert rows[-1]["text"].encode() == (output / "expected/tools/after-group-marker.txt").read_bytes()
                assert rows[-1]["text"] == TOOL_MARKER
            update(fixture, plain_previews=plain_previews)
            running, turn, delta, barrier, done = (read() for _ in range(5))
            assert running["execution"]["active"]["status"] == "running"
            assert turn["envelope"]["event"]["TurnStarted"]["thread_id"] == THREAD_ID
            body = delta["envelope"]["event"]["AssistantTextDelta"]
            assert body["message_id"] == MESSAGE_ID and body["offset"] == 0
            assert body["text"] == (output / "expected/updated/message.txt").read_text()
            assert "ToolCallRequested" in barrier["envelope"]["event"]
            assert barrier["envelope"]["event"]["ToolCallRequested"]["call"]["id"] == "codeblockfreeze-call"
            # Updating the known assistant id does not replace/reorder snapshot
            # tools; only the explicit freeze barrier is appended by runtime.
            assert all(event["type"] != "session_snapshot" for event in
                       (running, turn, delta, barrier, done))
            assert done["execution"]["active"] is None
            assert done["execution"]["last"]["status"] == "success"
        for stage in ("initial", "updated"):
            for name, (source, _language) in sources(stage, plain_previews=plain_previews).items():
                assert (output / "expected" / stage / (name + ".txt")).read_bytes() == source.encode()
        unicode_rows = SOURCES["unicode"][0].splitlines()
        assert len(unicode_rows[1].encode()) > len(unicode_rows[0].encode())
        assert len(SOURCES["long"][0].rstrip("\n")) > 180
        record(output, fixture, {"status": "fixture-smoke-passed", "rows": len(rows),
                                 "tool_previews": tool_previews,
                                 "plain_previews": plain_previews,
                                 **preferences,
                                 "stages": ["initial", "updated"], "native_verified": False})
        fences = len(sources("initial", plain_previews=plain_previews))
        print(f"PASS fixture: {len(rows)} rows, {fences} fences, explicit revision; no GUI checked", flush=True)
    finally:
        fixture.close()


def run(args):
    preferences = prepare_preferences(args.output, args.scale, args.surface_radius)
    fixture = Fixture(args.output / "workspace", args.output / "session",
                      secrets.token_hex(24), transcript(tool_previews=args.tool_previews,
                                                       plain_previews=args.plain_previews)).start()
    started = time.monotonic()
    state = {"status": "starting", "stage": "connecting", "rows": len(fixture.transcript),
             "tool_previews": args.tool_previews,
             "plain_previews": args.plain_previews,
             **preferences,
             "origin": fixture.origin, "timeout_s": args.timeout,
             "launcher": str(args.native), "launcher_sha256": digest(args.native),
             "extensions": str(args.extensions), "expected_dir": str(args.output / "expected"),
             **args.renderer,
             "source_sha256": {name: digest(Path(__file__).with_name(name)) for name in
                               ("code_blocks.py", "status_demo.py", "fixture_server.py", "run.py")}}

    def advance(fixture, control, stage):
        if stage == "initial" and (control / "update").exists():
            update(fixture, plain_previews=args.plain_previews)
            return "updated"
        return stage

    run_stages(args, fixture, state, started, initial_stage="initial", advance=advance,
               deadline="Code block demo deadline reached", renderer=args.renderer)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", type=Path)
    parser.add_argument("--extensions", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=600)
    parser.add_argument("--check-fixture", action="store_true")
    parser.add_argument("--tool-previews", action="store_true",
                        help="Append three synthetic completed tools for reveal/preview/chain checks")
    parser.add_argument("--plain-previews", action="store_true",
                        help="Append wrapping text, long text and literal Markdown fences for narrow-window checks")
    parser.add_argument("--scale", type=int, default=100, choices=SCALES,
                        help="Private interface scale in percent (default: 100)")
    parser.add_argument("--surface-radius", type=int, default=16,
                        help="Private large-surface radius at 100%%, 0–32 px (default: 16)")
    args = parser.parse_args()
    try:
        validate_view(args.scale, args.surface_radius)
    except ValueError as exc:
        parser.error(str(exc))
    if not 10 <= args.timeout <= 600:
        parser.error("--timeout must be between 10 and 600 seconds")
    if not args.check_fixture:
        if args.native is None or args.extensions is None:
            parser.error("--native READY and --extensions INSTALLED_DIR are required")
        args.native = args.native.resolve(strict=True)
        args.extensions = args.extensions.resolve(strict=True)
        if not os.access(args.native, os.X_OK) or not args.native.is_file():
            parser.error("--native must be an already-built executable")
        if not args.extensions.is_dir():
            parser.error("--extensions must be an installed extensions directory")
    args.output = args.output.resolve()
    prepare_output(args.output)
    expected(args.output, tool_previews=args.tool_previews, plain_previews=args.plain_previews)
    if args.check_fixture:
        check_fixture(args.output, tool_previews=args.tool_previews, plain_previews=args.plain_previews,
                      scale=args.scale, surface_radius=args.surface_radius)
    else:
        args.renderer = select_renderer(args.output, args.extensions)
        run(args)


if __name__ == "__main__":
    run_cli(main, AssertionError)

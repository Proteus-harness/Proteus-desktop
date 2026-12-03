"""Summarize existing native-history reports without launching a benchmark."""
import argparse
import json
import math
from pathlib import Path

PAIRS = {
    "process_to_window_create": ("process.start", "window.create"),
    "process_to_backend_ready": ("process.start", "backend.ready"),
    "process_to_first_layout": ("process.start", "chat.transcript.layout"),
    "process_to_first_render": ("process.start", "chat.transcript.render"),
    "backend_ready_to_first_layout": ("backend.ready", "chat.transcript.layout"),
    "backend_ready_to_workspace_apply_entry": ("backend.ready", "workspace.boot.applied"),
    "workspace_apply_entry_to_snapshot_apply_entry": ("workspace.boot.applied", "chat.snapshot.applied"),
    "backend_ready_to_snapshot_apply_entry": ("backend.ready", "chat.snapshot.applied"),
    "snapshot_apply_entry_to_first_layout": ("chat.snapshot.applied", "chat.transcript.layout"),
    "backend_ready_to_saved_tail_applied": ("backend.ready", "chat.saved_tail.applied"),
    "saved_tail_applied_to_first_layout": ("chat.saved_tail.applied", "chat.transcript.layout"),
}
MARKS = frozenset(stage for endpoints in PAIRS.values() for stage in endpoints)
PHASES = (*PAIRS, "workspace_boot_duration", "workspace_boot_start_to_backend_ready")


def milliseconds(value):
    if type(value) not in (int, float):
        return None
    try:
        value = float(value)
    except OverflowError:
        return None
    return value if math.isfinite(value) and value >= 0 else None


def timing(stages, stage, field="elapsed_ms"):
    row = stages.get(stage)
    if isinstance(row, dict) and row.get("stage", stage) == stage:
        return milliseconds(row.get(field))
    return None


def elapsed(start, end):
    return end - start if start is not None and end is not None and start <= end else None


def phases(stages):
    if not isinstance(stages, dict):
        stages = {}
    marks = {stage: timing(stages, stage) for stage in MARKS}
    result = {key: elapsed(marks[start], marks[end]) for key, (start, end) in PAIRS.items()}
    end = timing(stages, "workspace.boot")
    duration = timing(stages, "workspace.boot", "duration_ms")
    backend = marks["backend.ready"]
    if end is not None and duration is not None and duration > end:
        duration = None
    result["workspace_boot_duration"] = duration
    # A span carries its duration and ending mark in the same Desktop clock.
    # Only attribute the first part if the backend mark is inside that span.
    result["workspace_boot_start_to_backend_ready"] = (
        elapsed(end - duration, backend)
        if end is not None and duration is not None
        and backend is not None and backend <= end else None
    )
    return result


def summary(values, count):
    values = sorted(value for value in values if value is not None)
    observed = len(values)
    if not observed:
        return dict(observed=0, missing=count, median=None, min=None, max=None)
    middle = observed // 2
    median = values[middle]
    if observed % 2 == 0:
        left = values[middle - 1]
        median = left + (median - left) / 2
    return dict(observed=observed, missing=count - observed, median=median, min=values[0], max=values[-1])


def summarize(report):
    if not isinstance(report, dict) or not isinstance(report.get("results"), list):
        raise ValueError("expected the native-history runner's aggregate report.json with a results array")
    groups = {}
    skipped = 0
    for run in report["results"]:
        if not isinstance(run, dict) or run.get("status") != "passed":
            skipped += 1
            continue
        rows, cache, tail = run.get("messages"), run.get("cache"), run.get("model_history_rows")
        if (type(rows) is not int or rows <= 0 or not isinstance(cache, str) or not cache.strip()
                or (tail is not None and (type(tail) is not int or not 1 <= tail <= rows))):
            skipped += 1
            continue
        groups.setdefault((rows, cache, tail), []).append(phases(run.get("stages")))
    cases = []
    for (rows, cache, tail), runs in sorted(
            groups.items(), key=lambda item: (*item[0][:2], item[0][2] or 0)):
        cases.append(dict(
            messages=rows, cache=cache, model_history_rows=tail, runs=len(runs),
            phases_ms={key: summary((run[key] for run in runs), len(runs)) for key in PHASES},
        ))
    status = report.get("status")
    return dict(
        report_status=status if isinstance(status, str) else None, skipped_runs=skipped,
        clock="Desktop PROTEUS_STARTUP, milliseconds; no external polling clock",
        scope="Process-wide startup markers; first layout/render is not a presented frame or session-specific.",
        apply_note=("workspace.boot.applied and chat.snapshot.applied mark entry into "
                    "their application paths, not completion."),
        cases=cases,
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path, help="aggregate report.json produced by native-history/run.py")
    args = parser.parse_args(argv)
    try:
        result = summarize(json.loads(args.report.read_text()))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2, allow_nan=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

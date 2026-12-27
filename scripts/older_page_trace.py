#!/usr/bin/env python3
"""Read one Desktop process's stderr and attribute older-page wheel latency."""
import json
import math
import sys


PREFIX = "PROTEUS_OLDER_PAGE "
STAGES = ("dispatch", "worker", "reply", "applied", "viewport")
STARTUP_STAGES = ("startup_applied", "viewport")


def summarize(lines):
    attempts = {}
    for number, line in enumerate(lines, 1):
        if not line.startswith(PREFIX):
            continue
        try:
            record = json.loads(line[len(PREFIX):])
            key = record["attempt"]
            stage = record["stage"]
            stamp = record["since_wheel_ms"]
            source = record["source"]
            if (type(key) is not int or not 0 <= key < 128 or source not in ("core", "codex")
                    or stage not in STAGES + STARTUP_STAGES or type(stamp) not in (int, float)
                    or (stage == "startup_applied" and source != "core")
                    or not math.isfinite(stamp) or stamp < 0):
                raise ValueError("invalid stage record")
            order = STARTUP_STAGES if stage == "startup_applied" else STAGES
            actual_source, order, stages = attempts.setdefault(key, (source, order, {}))
            if (source != actual_source or len(stages) == len(order)
                    or stage != order[len(stages)]
                    or stamp < next(reversed(stages.values()), 0)):
                raise ValueError("duplicate, out-of-order, or mismatched stage")
            stages[stage] = stamp
        except (KeyError, TypeError, ValueError, OverflowError) as error:
            raise ValueError(f"older-page trace line {number}: {error}") from error

    def diff(stages, start, end):
        if start in stages and end in stages:
            return stages[end] - stages[start]
        return None

    summary = []
    for key, (source, order, stages) in sorted(attempts.items()):
        startup = order == STARTUP_STAGES
        applied = "startup_applied" if startup else "applied"
        result = {
            "attempt": key,
            "source": source,
            "wheel_to_dispatch_ms": stages.get("dispatch"),
            "dispatch_to_worker_ms": diff(stages, "dispatch", "worker"),
            "worker_to_reply_ms": diff(stages, "worker", "reply"),
            "reply_to_applied_ms": diff(stages, "reply", "applied"),
            "applied_to_viewport_ms": diff(stages, applied, "viewport"),
            "wheel_to_viewport_ms": stages.get("viewport"),
        }
        if startup:
            result.update(origin="startup_prefetch", wheel_to_applied_ms=stages[applied])
        summary.append(result)
    return summary


if __name__ == "__main__":
    try:
        print(json.dumps(summarize(sys.stdin), indent=2))
    except ValueError as error:
        raise SystemExit(str(error)) from error

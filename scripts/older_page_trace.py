#!/usr/bin/env python3
"""Read one Desktop process's stderr and attribute older-page wheel latency."""
import json
import math
import sys


PREFIX = "PROTEUS_OLDER_PAGE "
STAGES = ("dispatch", "worker", "reply", "applied", "viewport")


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
                    or stage not in STAGES or type(stamp) not in (int, float)
                    or not math.isfinite(stamp) or stamp < 0):
                raise ValueError("invalid stage record")
            actual_source, stages = attempts.setdefault(key, (source, {}))
            if (source != actual_source or len(stages) == len(STAGES)
                    or stage != STAGES[len(stages)]
                    or stamp < next(reversed(stages.values()), 0)):
                raise ValueError("duplicate, out-of-order, or mismatched stage")
            stages[stage] = stamp
        except (KeyError, TypeError, ValueError, OverflowError) as error:
            raise ValueError(f"older-page trace line {number}: {error}") from error

    def diff(stages, start, end):
        if end in stages:
            return stages[end] - stages[start]
        return None

    return [{
        "attempt": key,
        "source": source,
        "wheel_to_dispatch_ms": stages["dispatch"],
        "dispatch_to_worker_ms": diff(stages, "dispatch", "worker"),
        "worker_to_reply_ms": diff(stages, "worker", "reply"),
        "reply_to_applied_ms": diff(stages, "reply", "applied"),
        "applied_to_viewport_ms": diff(stages, "applied", "viewport"),
        "wheel_to_viewport_ms": stages.get("viewport"),
    } for key, (source, stages) in sorted(attempts.items())]


if __name__ == "__main__":
    try:
        print(json.dumps(summarize(sys.stdin), indent=2))
    except ValueError as error:
        raise SystemExit(str(error)) from error

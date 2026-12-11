"""The packaged source record, shared by writers, validation, smoke and release."""
import json


def path(portable):
    return portable / "share/release-sources.json"


def read(portable):
    return json.loads(path(portable).read_text())


def write(portable, record):
    path(portable).write_text(json.dumps(record, indent=2) + "\n")

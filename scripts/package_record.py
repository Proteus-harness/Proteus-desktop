"""Portable source records and file digests shared by packaging and release."""
import hashlib
import json

LICENSE_SUMMARY = "share/licenses/README.txt"
SMOKE_REPORT = "verification/release-smoke.json"


def file_sha256(artifact):
    with artifact.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_license_summary(portable) -> tuple[bytes, str]:
    """Hash the same bytes that the release exports, even if the package changes."""
    data = (portable / LICENSE_SUMMARY).read_bytes()
    return data, hashlib.sha256(data).hexdigest()


def path(portable):
    return portable / "share/release-sources.json"


def read(portable):
    return json.loads(path(portable).read_text())


def write(portable, record):
    path(portable).write_text(json.dumps(record, indent=2) + "\n")

"""Check release metadata staging without building or launching anything."""
import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import release


class ReleaseAssetMetadataTests(unittest.TestCase):
    def test_source_manifest_publishes_the_validated_bytes(self):
        with tempfile.TemporaryDirectory() as temporary:
            build = Path(temporary)
            share = build / "Proteus/share"
            (share / "licenses").mkdir(parents=True)
            (share / "licenses/README.txt").write_text("fixture notices")
            record = {"version": "0.1.0", "sources": {"Proteus-desktop": {"dirty": False}}}
            original = (json.dumps(record, separators=(",", ":")) + "\r\n").encode()
            provenance = share / "release-sources.json"
            provenance.write_bytes(original)

            binary = build / f"Proteus-0.1.0-linux-{os.uname().machine}.tar.gz"
            binary.write_bytes(b"fixture portable")
            digest = hashlib.sha256(binary.read_bytes()).hexdigest()
            identifier = "a1b2"
            debug = release.debug_file(build / "debug", identifier)
            debug.parent.mkdir(parents=True)
            debug.write_bytes(b"\x7fELF fixture")
            smoke = build / "verification/release-smoke.json"
            smoke.parent.mkdir()
            smoke.write_text(json.dumps({
                "status": "passed", "source_manifest": record, "archive_sha256": digest,
                "elf_build_ids": {"bin/proteus": identifier},
            }))

            def export(_sources, target, _records):
                provenance.write_text("{}\n")
                target.write_bytes(b"fixture source archive")

            with (
                patch.object(release, "BUILD", build),
                patch.object(release, "check_sources", return_value=dict.fromkeys(("harness", "modules", "extensions"))),
                patch.object(release, "manifest", return_value=record),
                patch.object(release, "source_archive", side_effect=export),
                patch.object(release, "build_id", return_value=identifier),
                patch("subprocess.Popen", side_effect=AssertionError("unexpected subprocess")),
            ):
                release.assets()

            distribution = build / "release"
            self.assertEqual((distribution / provenance.name).read_bytes(), original)
            checksums = (distribution / "SHA256SUMS").read_text().splitlines()
            self.assertIn(f"{hashlib.sha256(original).hexdigest()}  {provenance.name}", checksums)

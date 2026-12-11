"""Check release metadata staging without building or launching anything."""
import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import release
import release_symbols


class ReleaseAssetMetadataTests(unittest.TestCase):
    def test_successful_smoke_is_required_to_publish_the_validated_manifest(self):
        with tempfile.TemporaryDirectory() as temporary:
            build = Path(temporary)
            share = build / "Proteus/share"
            (share / "licenses").mkdir(parents=True)
            summary = share / "licenses/README.txt"
            original_summary = b"fixture notices\r\n"
            summary.write_bytes(original_summary)
            record = {"version": "0.1.0", "sources": {"Proteus-desktop": {"dirty": False}}}
            original = (json.dumps(record, separators=(",", ":")) + "\r\n").encode()
            provenance = share / "release-sources.json"
            provenance.write_bytes(original)

            binary = build / f"Proteus-0.1.0-linux-{os.uname().machine}.tar.gz"
            binary.write_bytes(b"fixture portable")
            digest = hashlib.sha256(binary.read_bytes()).hexdigest()
            identifier = "a1b2"
            debug = release_symbols.debug_file(build / "debug", identifier)
            debug.parent.mkdir(parents=True)
            debug.write_bytes(b"\x7fELF fixture")
            smoke = build / "verification/release-smoke.json"
            smoke.parent.mkdir()
            smoke_record = {
                "status": "passed", "source_manifest": record, "archive_sha256": digest,
                "license_summary_sha256": hashlib.sha256(original_summary).hexdigest(),
                "elf_build_ids": {"bin/proteus": identifier},
            }

            def export(_sources, target, _records):
                provenance.write_text("{}\n")
                summary.write_bytes(b"later build")
                target.write_bytes(b"fixture source archive")

            with (
                patch.object(release, "BUILD", build),
                patch.object(release, "check_sources", return_value=(dict.fromkeys(("harness", "modules", "extensions")), "0.1.0")),
                patch.object(release, "manifest", return_value=record),
                patch.object(release, "source_archive", side_effect=export) as export_sources,
                patch.object(release_symbols, "build_id", return_value=identifier),
                patch("subprocess.Popen", side_effect=AssertionError("unexpected subprocess")),
            ):
                smoke.write_text(json.dumps({**smoke_record, "status": "failed"}))
                with self.assertRaisesRegex(SystemExit, "Portable smoke evidence does not match"):
                    release.assets()
                export_sources.assert_not_called()
                self.assertFalse((build / "release").exists())

                legacy = {k: v for k, v in smoke_record.items() if k != "license_summary_sha256"}
                smoke.write_text(json.dumps(legacy))
                with self.assertRaisesRegex(SystemExit, "rerun release smoke"):
                    release.assets()
                smoke.write_text(json.dumps(smoke_record))
                summary.write_bytes(b"stale notices")
                with self.assertRaisesRegex(SystemExit, "License summary differs"):
                    release.assets()
                export_sources.assert_not_called()
                self.assertFalse((build / "release").exists())
                summary.write_bytes(original_summary)
                release.assets()

            distribution = build / "release"
            self.assertEqual((distribution / provenance.name).read_bytes(), original)
            self.assertEqual((distribution / "LICENSES.txt").read_bytes(), original_summary)
            checksums = (distribution / "SHA256SUMS").read_text().splitlines()
            self.assertIn(f"{hashlib.sha256(original).hexdigest()}  {provenance.name}", checksums)

    def test_invalid_archive_sha_is_rejected_before_artifact_work(self):
        with tempfile.TemporaryDirectory() as temporary:
            build = Path(temporary)
            share = build / "Proteus/share"
            share.mkdir(parents=True)
            record = {"version": "0.1.0", "sources": {"Proteus-desktop": {"dirty": False}}}
            (share / "release-sources.json").write_text(json.dumps(record))
            archive = build / f"Proteus-0.1.0-linux-{os.uname().machine}.tar.gz"
            archive.write_bytes(b"fixture portable")
            smoke = build / "verification/release-smoke.json"
            smoke.parent.mkdir()
            previous = build / "release/SHA256SUMS"
            previous.parent.mkdir()
            previous.write_text("previous release")
            base_report = {"status": "passed", "source_manifest": record, "elf_build_ids": {"bin/proteus": "a1b2"}}

            with (
                patch.object(release, "BUILD", build),
                patch.object(release, "check_sources", return_value=(dict.fromkeys(("harness", "modules", "extensions")), "0.1.0")),
                patch.object(release, "manifest", return_value=record),
                patch.object(release, "release_symbol_files", side_effect=AssertionError("unexpected symbol lookup")) as symbols,
                patch.object(release.shutil, "copy2", side_effect=AssertionError("unexpected archive copy")) as copy,
                patch.object(release, "source_archive") as export,
            ):
                for value in (None, 12, ["a" * 64], "a" * 63, "A" * 64, " " + "a" * 64, "G" * 64):
                    with self.subTest(archive_sha256=value):
                        report = base_report if value is None else {**base_report, "archive_sha256": value}
                        smoke.write_text(json.dumps(report))
                        with self.assertRaisesRegex(SystemExit, "no valid archive SHA-256"):
                            release.assets()

            symbols.assert_not_called()
            copy.assert_not_called()
            export.assert_not_called()
            self.assertEqual(previous.read_text(), "previous release")
            self.assertEqual(archive.read_bytes(), b"fixture portable")

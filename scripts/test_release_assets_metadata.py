"""Check release metadata staging without building or launching anything."""
import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import MagicMock, patch

import release
import release_symbols


class ReleaseAssetMetadataTests(unittest.TestCase):
    def setUp(self):
        self.build = Path(self.enterContext(tempfile.TemporaryDirectory()))
        version = "0.1.0"
        self.record = {"version": version, "sources": {"Proteus-desktop": {"dirty": False}}}
        self.provenance = self.build / "Proteus/share/release-sources.json"
        self.provenance.parent.mkdir(parents=True)
        self.archive = self.build / f"Proteus-{version}-linux-{os.uname().machine}.tar.gz"
        self.archive.write_bytes(b"fixture portable")
        self.smoke = self.build / "verification/release-smoke.json"
        self.smoke.parent.mkdir()
        sources = dict.fromkeys(("harness", "modules", "extensions"))
        self.pinned_sources = patch.multiple(
            release, BUILD=self.build, check_sources=MagicMock(return_value=(sources, version)),
            manifest=MagicMock(return_value=self.record),
        )

    def test_successful_smoke_is_required_to_publish_the_validated_manifest(self):
        summary = self.provenance.parent / "licenses/README.txt"
        summary.parent.mkdir()
        original_summary = b"fixture notices\r\n"
        summary.write_bytes(original_summary)
        original = (json.dumps(self.record, separators=(",", ":")) + "\r\n").encode()
        self.provenance.write_bytes(original)

        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        identifier = "a1b2"
        debug = release_symbols.debug_file(self.build / "debug", identifier)
        debug.parent.mkdir(parents=True)
        debug.write_bytes(b"\x7fELF fixture")
        smoke_record = {
            "status": "passed", "source_manifest": self.record, "archive_sha256": digest,
            "license_summary_sha256": hashlib.sha256(original_summary).hexdigest(),
            "elf_build_ids": {"bin/proteus": identifier},
        }

        def export(_sources, target, _records):
            self.provenance.write_text("{}\n")
            summary.write_bytes(b"later build")
            target.write_bytes(b"fixture source archive")

        with (
            self.pinned_sources,
            patch.object(release, "split_release"),
            patch.object(release, "source_archive", side_effect=export) as export_sources,
            patch.object(release_symbols, "build_id", return_value=identifier),
            patch("subprocess.Popen", side_effect=AssertionError("unexpected subprocess")),
        ):
            self.smoke.write_text(json.dumps({**smoke_record, "status": "failed"}))
            with self.assertRaisesRegex(SystemExit, "Portable smoke evidence does not match"):
                release.assets()
            export_sources.assert_not_called()
            self.assertFalse((self.build / "release").exists())

            legacy = {k: v for k, v in smoke_record.items() if k != "license_summary_sha256"}
            self.smoke.write_text(json.dumps(legacy))
            with self.assertRaisesRegex(SystemExit, "rerun release smoke"):
                release.assets()
            self.smoke.write_text(json.dumps(smoke_record))
            summary.write_bytes(b"stale notices")
            with self.assertRaisesRegex(SystemExit, "License summary differs"):
                release.assets()
            export_sources.assert_not_called()
            self.assertFalse((self.build / "release").exists())
            summary.write_bytes(original_summary)
            release.assets()

        distribution = self.build / "release"
        self.assertEqual((distribution / self.provenance.name).read_bytes(), original)
        self.assertEqual((distribution / "LICENSES.txt").read_bytes(), original_summary)
        checksums = (distribution / "SHA256SUMS").read_text().splitlines()
        self.assertIn(f"{hashlib.sha256(original).hexdigest()}  {self.provenance.name}", checksums)

    def test_invalid_archive_sha_is_rejected_before_artifact_work(self):
        self.provenance.write_text(json.dumps(self.record))
        previous = self.build / "release/SHA256SUMS"
        previous.parent.mkdir()
        previous.write_text("previous release")
        base_report = {"status": "passed", "source_manifest": self.record, "elf_build_ids": {"bin/proteus": "a1b2"}}

        with (
            self.pinned_sources,
            patch.object(release, "release_symbol_files", side_effect=AssertionError("unexpected symbol lookup")) as symbols,
            patch.object(release.shutil, "copy2", side_effect=AssertionError("unexpected archive copy")) as copy,
            patch.object(release, "source_archive") as export,
        ):
            for value in (None, 12, ["a" * 64], "a" * 63, "A" * 64, " " + "a" * 64, "G" * 64):
                with self.subTest(archive_sha256=value):
                    report = base_report if value is None else {**base_report, "archive_sha256": value}
                    self.smoke.write_text(json.dumps(report))
                    with self.assertRaisesRegex(SystemExit, "no valid archive SHA-256"):
                        release.assets()

        symbols.assert_not_called()
        copy.assert_not_called()
        export.assert_not_called()
        self.assertEqual(previous.read_text(), "previous release")
        self.assertEqual(self.archive.read_bytes(), b"fixture portable")

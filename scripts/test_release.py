"""Synthetic repositories prove release guards and exact-source export behavior."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import DEFAULT, patch

import portable
import release
import smoke_portable
import sources
from release_metadata import NOTICE_README, VERSION_PATTERN


class ReleaseSourcesTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        template = tempfile.TemporaryDirectory(prefix="proteus-release-template-")
        cls.addClassCleanup(template.cleanup)
        cls.template = Path(template.name)
        cls.components = ("harness", "modules", "extensions")
        roots = {name: cls.template / name for name in ("desktop", *cls.components)}
        for path in roots.values():
            path.mkdir()
            (path / ".gitignore").write_text("build/\nignored-secret.txt\n")
            (path / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.1.0-alpha.2"\n')
            (path / "LICENSE").write_text("synthetic MIT notice\n")
            subprocess.run(["git", "init", "--template=", "-q", path], check=True)
        for name, relative in (("harness", "crates/proteus-core"),
                               ("modules", "components/process-module")):
            package = roots[name] / relative
            package.mkdir(parents=True)
            (package / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.1.0-alpha.2"\n')
        cls.revisions = {}
        for name, path in roots.items():
            cls.commit(path)
            (path / "ignored-secret.txt").write_text("must never enter source archive")
            cls.revisions[name] = release.git(path, "rev-parse", "HEAD")
        elf = cls.template / "test-elf"
        cls.symbols = cls.template / "test-elf.debug"
        subprocess.run(["cc", "-g", "-Wl,--build-id=sha1", "-x", "c", "-o", elf, "-"],
                       input="int main(void) { return 0; }\n", text=True, check=True)
        cls.symbol_id = release.build_id(elf)
        subprocess.run(["objcopy", "--only-keep-debug", elf, cls.symbols], check=True)

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="proteus-release-test-")
        self.addCleanup(temporary.cleanup)
        # Each test still owns its worktrees and Git history, including dirty
        # files, branch changes and new commit objects. Never use hard links.
        base = shutil.copytree(self.template, Path(temporary.name) / "sources", symlinks=True)
        self.desktop = base / "desktop"
        self.source = {name: base / name for name in self.components}
        self.specs = {}
        self.env = {"GITHUB_REF_TYPE": "branch", "PROTEUS_RELEASE_TAG": ""}
        for name, path in self.source.items():
            key = "PROTEUS_TEST_SOURCE_" + name.upper()
            self.env[key] = str(path)
            self.specs[name] = {"env": key, "marker": "Cargo.toml", "rev": self.revisions[name]}
        for target, value in (("ROOT", self.desktop), ("BUILD", self.desktop / "build"), ("SPECS", self.specs)):
            patcher = patch.object(release, target, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        patcher = patch.dict(os.environ, self.env)
        patcher.start()
        self.addCleanup(patcher.stop)

    @staticmethod
    def commit(root):
        subprocess.run(["git", "add", "."], cwd=root, check=True)
        subprocess.run(["git", "-c", "user.name=Release Test", "-c", "user.email=test@example.invalid",
                        "commit", "-qm", "synthetic fixture"], cwd=root, check=True)

    def initial_source_records(self):
        # These fixtures describe the committed template each test starts from.
        return {
            release.SOURCE_NAMES["core" if name == "harness" else name]: {
                "dirty": False, "commit": revision,
            }
            for name, revision in self.revisions.items()
        }

    def test_prepare_fetches_exact_historical_and_non_default_branch_pins(self):
        build = self.desktop / "build"
        env_file = build / "github.env"
        for index, (name, source) in enumerate(self.source.items()):
            self.specs[name]["url"] = source.as_uri()
            if index == 1:
                release.run(["git", "checkout", "-b", "non-default"], source)
                (source / "branch-only.txt").write_text("pinned branch")
                self.commit(source)
                self.specs[name]["rev"] = release.git(source, "rev-parse", "HEAD")
                release.run(["git", "checkout", "-"], source)
            (source / "not-in-pin.txt").write_text("unrelated branch tip")
            self.commit(source)
        with patch.dict(os.environ, {"GITHUB_ENV": str(env_file)}):
            release.prepare()
        published = dict(line.split("=", 1) for line in env_file.read_text().splitlines())
        for name, spec in self.specs.items():
            checkout = build / "sources" / name
            self.assertEqual(published[spec["env"]], str(checkout))
            self.assertEqual(release.git(checkout, "rev-parse", "HEAD"), spec["rev"])
            self.assertEqual(release.git(checkout, "rev-parse", "HEAD^{tree}"),
                             release.git(self.source[name], "rev-parse", spec["rev"] + "^{tree}"))
            self.assertEqual(release.git(checkout, "status", "--porcelain"), "")
            self.assertEqual(release.git(checkout, "rev-parse", "--is-shallow-repository"), "true")
            self.assertFalse((checkout / "not-in-pin.txt").exists())
        with patch.dict(os.environ, published | {"GITHUB_ENV": str(env_file)}):
            self.assertEqual(set(release.check_sources()), set(self.specs))
            release.prepare()
        self.assertEqual({path.name for path in (build / "sources").iterdir()}, set(self.specs))

    def test_prepare_leaves_no_partial_checkout_on_missing_pin_and_checks_origin(self):
        env_file = self.desktop / "github.env"
        name, source = next(iter(self.source.items()))
        spec = self.specs[name]
        spec["url"] = source.as_uri()
        valid = spec["rev"]
        spec["rev"] = "f" * 40
        with patch.dict(os.environ, {"GITHUB_ENV": str(env_file)}):
            with self.assertRaises(subprocess.CalledProcessError):
                release.prepare()
            parent = self.desktop / "build" / "sources"
            self.assertEqual(list(parent.iterdir()), [])
            self.assertFalse(env_file.exists())

            spec["rev"] = valid
            checkout = parent / name
            release.run(["git", "init", "--quiet", checkout])
            release.run(["git", "remote", "add", "origin", self.desktop.as_uri()], checkout)
            with self.assertRaisesRegex(SystemExit, "Unexpected source origin"):
                release.prepare()
            self.assertEqual(release.git(checkout, "remote", "get-url", "origin"), self.desktop.as_uri())
            self.assertFalse(env_file.exists())

    def test_local_fallback_stages_only_the_pinned_tree(self):
        source = self.source["extensions"]
        content = source / "tracked.txt"
        content.write_text("historical snapshot")
        self.commit(source)
        pin = release.git(source, "rev-parse", "HEAD")
        content.write_text("newer snapshot")
        self.commit(source)
        newer = release.git(source, "rev-parse", "HEAD")

        repositories = self.desktop / "repositories.json"
        target = self.desktop / "build/sources/extensions"
        env = "PROTEUS_TEST_LOCAL_EXTENSIONS_SOURCE"

        def select(revision):
            repositories.write_text(json.dumps({"extensions": {
                "url": source.as_uri(), "rev": revision, "env": env,
                "marker": "Cargo.toml", "local": "no-sibling",
            }}))

        def reject_missing():
            select("f" * 40)
            with self.assertRaises(subprocess.CalledProcessError):
                sources.resolve("extensions")

        with patch.object(sources, "ROOT", self.desktop), patch.dict(os.environ, {env: ""}):
            reject_missing()
            self.assertEqual(list(target.parent.iterdir()), [])

            select(pin)
            self.assertEqual(sources.resolve("extensions"), target)
            self.assertEqual(release.git(target, "rev-parse", "HEAD"), pin)
            self.assertEqual(release.git(target, "rev-list", "--all", "--count"), "1")
            self.assertEqual((target / "tracked.txt").read_text(), "historical snapshot")

            select(newer)
            self.assertEqual(sources.resolve("extensions"), target)
            self.assertEqual((target / "tracked.txt").read_text(), "newer snapshot")
            reject_missing()
            self.assertEqual(release.git(target, "rev-parse", "HEAD"), newer)
            self.assertEqual(list(target.parent.iterdir()), [target])

    def test_pinned_resolution_ignores_development_overrides(self):
        source = self.source["extensions"]
        pin = release.git(source, "rev-parse", "HEAD")
        (source / "tracked.txt").write_text("development version")
        self.commit(source)
        checkout = self.desktop / "build/sources/extensions"
        env = "PROTEUS_TEST_LOCAL_EXTENSIONS_SOURCE"
        (self.desktop / "repositories.json").write_text(json.dumps({"extensions": {
            "url": source.as_uri(), "rev": pin, "env": env,
            "marker": "Cargo.toml", "local": "no-sibling",
        }}))
        with patch.object(sources, "ROOT", self.desktop), patch.dict(os.environ, {env: str(source)}):
            self.assertEqual(sources.resolve("extensions"), source)
            self.assertEqual(sources.resolve("extensions", pinned=True), checkout)
            self.assertEqual(release.git(checkout, "rev-parse", "HEAD"), pin)

    def test_clean_exact_sources_and_matching_tag_are_accepted(self):
        self.assertEqual(release.check_sources("v0.1.0-alpha.2"), self.source)

    def test_changed_commit_is_rejected_even_when_checkout_is_clean(self):
        root = self.source["modules"]
        (root / "new.txt").write_text("new revision")
        self.commit(root)
        with self.assertRaisesRegex(SystemExit, "does not match"):
            release.check_sources()

    def test_untracked_files_and_modified_sources_are_rejected(self):
        path = self.source["harness"] / "unexpected.txt"
        path.write_text("uncommitted")
        with self.assertRaisesRegex(SystemExit, "dirty"):
            release.check_sources()
        path.unlink()
        (self.source["harness"] / "LICENSE").write_text("modified")
        with self.assertRaisesRegex(SystemExit, "dirty"):
            release.check_sources()

    def test_mismatched_package_version_and_tag_are_rejected(self):
        with self.assertRaisesRegex(SystemExit, "Release tag must be"):
            release.check_sources("v0.1.0-alpha.3")
        root = self.source["modules"]
        package = root / "components/process-module/Cargo.toml"
        package.write_text(package.read_text().replace("alpha.2", "alpha.3"))
        self.commit(root)
        self.specs["modules"]["rev"] = release.git(root, "rev-parse", "HEAD")
        with self.assertRaisesRegex(SystemExit, "package version"):
            release.check_sources()

    def test_tag_build_cannot_skip_tag_validation(self):
        with patch.dict(os.environ, {"GITHUB_REF_TYPE": "tag"}):
            with self.assertRaisesRegex(SystemExit, "explicitly validate"):
                release.check_sources()

    def test_source_archive_uses_commits_and_excludes_ignored_local_data(self):
        import release_metadata

        expected_roots = {
            "Proteus-desktop": self.desktop,
            "Proteus-core": self.source["harness"],
            "Proteus-modules": self.source["modules"],
            "Proteus-desktop-extensions": self.source["extensions"],
        }
        protocol = self.desktop / "src/declarative/protocol.rs"
        protocol.parent.mkdir(parents=True)
        protocol.write_text('pub const PROTOCOL: u32 = 4;\npub const FEATURES: &[&str] = &["fixture"];\n')
        for name, root in expected_roots.items():
            (root / "LICENSE").write_text(name + " synthetic license")
            content = root / "fixture.bin"
            content.write_bytes(bytes(range(256)) * 1024)
            content.chmod(0o755)
            (root / "fixture-link").symlink_to("fixture.bin")
            self.commit(root)
            content.write_bytes(b"uncommitted bytes")

        command = release_metadata.command
        with patch.object(release_metadata, "command",
                          side_effect=lambda args, cwd: command(args, cwd) if args[0] == "git" else "fixture"):
            record = release_metadata.manifest(self.desktop, *self.source.values())
        self.assertEqual(list(record["sources"]), list(expected_roots))

        for name, root in expected_roots.items():
            self.assertEqual(record["sources"][name]["commit"], release.git(root, "rev-parse", "HEAD"))
        # A checkout advances after manifest validation. Its new content must not
        # be attributed to the old commit in the shipped source archive.
        self.commit(self.source["harness"])

        target = self.desktop / "build/sources.tar.gz"
        target.parent.mkdir()
        release.source_archive(self.source, target, record["sources"])
        with tarfile.open(target) as archive:
            names = archive.getnames()
            for name in expected_roots:
                self.assertEqual(archive.extractfile(f"sources/{name}/LICENSE").read(),
                                 (name + " synthetic license").encode())
                prefix = f"sources/{name}"
                content = archive.getmember(f"{prefix}/fixture.bin")
                self.assertTrue(content.mode & 0o111)
                self.assertEqual(archive.extractfile(content).read(), bytes(range(256)) * 1024)
                link = archive.getmember(f"{prefix}/fixture-link")
                self.assertTrue(link.issym())
                self.assertEqual(link.linkname, "fixture.bin")
            self.assertFalse(any("ignored-secret" in name or "/.git/" in name for name in names))

    def test_source_archive_failure_does_not_replace_previous_archive(self):
        missing_head = self.desktop / "unborn"
        missing_head.mkdir()
        subprocess.run(["git", "init", "--template=", "-q", missing_head], check=True)
        target = self.desktop / "build/sources.tar.gz"
        target.parent.mkdir()
        target.write_bytes(b"existing archive")
        with self.assertRaises(subprocess.CalledProcessError):
            release.source_archive({**self.source, "extensions": missing_head}, target, self.initial_source_records())
        self.assertEqual(target.read_bytes(), b"existing archive")

    def release_assets_fixture(self):
        build = self.desktop / "build"
        (build / "Proteus/share/licenses").mkdir(parents=True)
        record = {"sources": self.initial_source_records(), "version": "0.1.0-alpha.2"}
        (build / "Proteus/share/release-sources.json").write_text(json.dumps(record))
        (build / "Proteus/share/licenses/README.txt").write_text("licenses")
        archive = build / f"Proteus-0.1.0-alpha.2-linux-{os.uname().machine}.tar.gz"
        archive.write_bytes(b"smoked archive")
        symbols = release.debug_file(build / "debug", self.symbol_id)
        symbols.parent.mkdir(parents=True)
        shutil.copy2(self.symbols, symbols)
        (build / "verification").mkdir()
        (build / "verification/release-smoke.json").write_text(json.dumps({
            "status": "passed", "source_manifest": record,
            "archive_sha256": hashlib.sha256(archive.read_bytes()).hexdigest(),
            "elf_build_ids": {"bin/proteus": self.symbol_id, "bin/proteus-native": self.symbol_id},
        }))
        return archive, record

    def test_release_assets_use_the_validated_version_and_smoke_bytes(self):
        archive, record = self.release_assets_fixture()
        stale = release.debug_file(archive.parent / "debug", "0" * 40)
        stale.parent.mkdir(exist_ok=True)
        stale.write_bytes(b"another build")
        with patch.object(release, "manifest", return_value=record), \
             patch.object(release, "version", wraps=release.version) as read_version:
            release.assets()
        read_version.assert_called_once_with(self.desktop)
        distribution = archive.parent / "release"
        source_archive = distribution / f"Proteus-{record['version']}-sources.tar.gz"
        with tarfile.open(source_archive) as sources:
            self.assertIn("sources/Proteus-core/LICENSE", sources.getnames())
        debug_archive = distribution / f"Proteus-{record['version']}-linux-{os.uname().machine}-debug.tar.gz"
        symbol = release.debug_file(Path("."), self.symbol_id).as_posix()
        with tarfile.open(debug_archive) as symbols:
            self.assertEqual(symbols.getnames(), [symbol])
            self.assertEqual(symbols.extractfile(symbol).read(), self.symbols.read_bytes())
        self.assertEqual((distribution / archive.name).read_bytes(), archive.read_bytes())
        self.assertEqual(json.loads((distribution / "release-sources.json").read_text()), record)
        checksums = {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
                     for path in distribution.iterdir() if path.name != "SHA256SUMS"}
        recorded = dict(line.split("  ", 1)[::-1]
                        for line in (distribution / "SHA256SUMS").read_text().splitlines())
        self.assertEqual(recorded, checksums)

    def test_missing_or_mismatched_symbols_leave_the_previous_release_alone(self):
        archive, record = self.release_assets_fixture()
        build = archive.parent
        previous = build / "release/SHA256SUMS"
        previous.parent.mkdir()
        previous.write_bytes(b"previous release checksums")
        symbol = release.debug_file(build / "debug", self.symbol_id)
        symbol.unlink()
        smoke = build / "verification/release-smoke.json"
        proof = json.loads(smoke.read_bytes())
        with patch.object(release, "manifest", return_value=record), \
             patch.object(release, "source_archive") as export:
            with self.assertRaisesRegex(SystemExit, "Missing or mismatched symbols"):
                release.assets()
            other_id = "0" * 40
            mismatched_symbol = release.debug_file(build / "debug", other_id)
            mismatched_symbol.parent.mkdir(exist_ok=True)
            shutil.copy2(self.symbols, mismatched_symbol)
            proof["elf_build_ids"] = {"bin/proteus": other_id}
            smoke.write_text(json.dumps(proof))
            with self.assertRaisesRegex(SystemExit, "Missing or mismatched symbols"):
                release.assets()
            proof["elf_build_ids"] = {}
            smoke.write_text(json.dumps(proof))
            with self.assertRaisesRegex(SystemExit, "no valid ELF build IDs"):
                release.assets()
        export.assert_not_called()
        self.assertEqual(previous.read_bytes(), b"previous release checksums")

    def test_stale_archive_cannot_reuse_smoke_evidence(self):
        archive, record = self.release_assets_fixture()
        archive.write_bytes(b"new archive")
        with patch.object(release, "manifest", return_value=record), \
             patch.object(release, "source_archive") as export:
            with self.assertRaisesRegex(SystemExit, "differs from"):
                release.assets()
        export.assert_not_called()

    def test_missing_smoke_leaves_the_previous_release_alone(self):
        archive, record = self.release_assets_fixture()
        (archive.parent / "verification/release-smoke.json").unlink()
        previous = archive.parent / "release/SHA256SUMS"
        previous.parent.mkdir()
        previous.write_bytes(b"previous release checksums")
        with patch.object(release, "manifest", return_value=record), \
             patch.object(release, "source_archive") as export:
            with self.assertRaisesRegex(SystemExit, "Run scripts/smoke_portable.py"):
                release.assets()
        export.assert_not_called()
        self.assertEqual(previous.read_bytes(), b"previous release checksums")

    def test_release_assets_ship_the_smoke_record_read_for_this_run(self):
        archive, record = self.release_assets_fixture()
        smoke = archive.parent / "verification/release-smoke.json"
        original = smoke.read_bytes()

        def replace_smoke_during_export(_source, target, _records):
            target.write_bytes(b"synthetic source archive")
            smoke.write_bytes(b'{"status":"another run"}')

        with patch.object(release, "manifest", return_value=record), \
             patch.object(release, "source_archive", side_effect=replace_smoke_during_export):
            release.assets()
        self.assertEqual((archive.parent / "release/release-smoke.json").read_bytes(), original)

    def test_corrupt_staged_archive_cannot_reuse_smoke_evidence(self):
        archive, record = self.release_assets_fixture()
        copy2 = release.shutil.copy2

        def corrupt_staged_copy(source, target):
            result = copy2(source, target)
            if source == archive:
                target.write_bytes(b"corrupt copy")
            return result

        with patch.object(release, "manifest", return_value=record), \
             patch.object(release.shutil, "copy2", side_effect=corrupt_staged_copy):
            with self.assertRaisesRegex(SystemExit, "differs from"):
                release.assets()
        self.assertEqual(archive.read_bytes(), b"smoked archive")
        self.assertFalse((archive.parent / "release/release-smoke.json").exists())
        self.assertFalse((archive.parent / "release/SHA256SUMS").exists())


class MetadataTests(unittest.TestCase):
    def test_sdk_gate_builds_locked_starter_and_invokes_real_conformance(self):
        with tempfile.TemporaryDirectory() as temporary:
            core = Path(temporary)
            for configured, expected in (("relative-target", core / "relative-target"),
                                         (str(core / "absolute-target"), core / "absolute-target")):
                with patch.dict(os.environ, {"CARGO_TARGET_DIR": configured}), patch.object(release, "run") as run:
                    release.sdk_gate(core)
                calls = run.call_args_list
                self.assertEqual(len(calls), 3)
                self.assertIn("--locked", calls[0].args[0])
                self.assertIn("examples/modules/rust-tool/Cargo.toml", calls[0].args[0])
                self.assertIn("--locked", calls[1].args[0])
                self.assertEqual(calls[1].args[0][calls[1].args[0].index("--features") + 1], "conformance-cli")
                self.assertEqual(calls[0].kwargs["env"]["CARGO_TARGET_DIR"], str(expected))
                self.assertIn(expected / "debug/proteus-component-conformance", calls[2].args[0])
                self.assertIn(expected / "debug/proteus-rust-tool-example", calls[2].args[0])

    def test_release_version_rejects_malformed_or_path_like_values(self):
        for value in ("0.1.0-alpha.2", "0.0.0-dev", "1.2.3", "1.0.0-rc-1"):
            self.assertIsNotNone(re.fullmatch(VERSION_PATTERN, value))
        for value in ("../0.1.0", "01.0.0", "0.1", "0.1.0-alpha.02", "0.1.0/escape", "v0.1.0"):
            self.assertIsNone(re.fullmatch(VERSION_PATTERN, value))

    def test_packaged_notices_retain_each_repository_and_vendored_notice(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            fixtures = {
                "desktop": ("Proteus-desktop", {
                    "LICENSE", "LICENSE-APACHE", "LICENSE-GPL",
                    *(f"vendor/{crate}/{name}"
                      for crate in ("gpui-fast-linux", "gpui-fast-wgpu", "gpui-component")
                      for name in ("LICENSE.upstream", "README.proteus.md")),
                    "vendor/gpui-kit/LICENSE-APACHE",
                    "vendor/gpui-kit/NOTICE",
                    *(f"vendor/{crate}/{name}" for crate in ("ghostty-vt", "ghostty-vt-sys")
                      for name in ("LICENSE", "LICENSE-APACHE", "LICENSE-GHOSTTY", "PROTEUS.md")),
                    "vendor/ghostty-vt-sys/GHOSTTY.lock",
                    "vendor/ghostty-vt-sys/THIRD_PARTY_NOTICES",
                    "assets/fonts/noto-color-emoji/OFL.txt",
                    "assets/fonts/noto-color-emoji/UPSTREAM.md",
                    "src/ui/theme/palettes/LICENSE-APACHE.upstream",
                    "src/ui/theme/palettes/SOURCES.json",
                }),
                "core": ("Proteus-core", {"LICENSE"}),
                "modules": ("Proteus-modules", {
                    "LICENSE", "tool/codex-patch/LICENSE", "tool/codex-patch/NOTICE",
                    "hook/codex-context-preparation/src/upstream/LICENSE",
                    "hook/codex-context-preparation/src/upstream/NOTICE",
                }),
                "extensions": ("Proteus-desktop-extensions", {"LICENSE"}),
            }
            sources = {component: base / component for component in fixtures}
            expected = {"README.txt": NOTICE_README}
            for component, (repository, files) in fixtures.items():
                for relative in files:
                    source = sources[component] / relative
                    source.parent.mkdir(parents=True, exist_ok=True)
                    contents = f"synthetic notice for {repository}/{relative}\n"
                    source.write_text(contents)
                    expected[f"{repository}/{relative}"] = contents
            stage = base / "portable"
            licenses = stage / "share/licenses"
            stale = licenses / "Proteus-modules/retired.txt"
            stale.parent.mkdir(parents=True)
            stale.write_text("must not survive component replacement")
            with patch.multiple(
                portable, NATIVE=sources["desktop"], install_desktop=DEFAULT,
                install_core=DEFAULT, run=DEFAULT, assemble_modules=DEFAULT,
                write_manifest=DEFAULT,
            ):
                portable.assemble(stage, portable.COMPONENTS, sources, "debug")
            actual = {path.relative_to(licenses).as_posix(): path.read_text()
                      for path in licenses.rglob("*") if path.is_file()}
            self.assertEqual(set(actual), set(expected))
            self.assertEqual(actual, expected)


class SmokeJournalTests(unittest.TestCase):
    journal = (
        br'{"instructions":"SYNTHETIC_RELEASE_INSTRUCTION\u0053"}' + b"\r\n"
        b'{"event":"hook_invoked","hook":"codex_compact"}\n'
        b'{"event":"hook_invoked","hook":"release_script"}\n'
        b'{"result":"RELOCATED_SCRIPT_HOOK"}\n'
    )

    def test_evidence_accepts_markers_in_decoded_records(self):
        smoke_portable.check_journal_evidence(self.journal)

    def test_hook_names_must_be_in_invocation_records(self):
        journal = self.journal.replace(
            b'"event":"hook_invoked","hook":"release_script"',
            b'"event":"metadata","hook":"release_script"',
        )
        with self.assertRaises(AssertionError):
            smoke_portable.check_journal_evidence(journal)

    def test_malformed_tail_fails_after_all_markers_were_seen(self):
        with self.assertRaises(json.JSONDecodeError):
            smoke_portable.check_journal_evidence(self.journal + b"not JSON\n")


class GateScopeTests(unittest.TestCase):
    def test_release_desktop_gate_explicitly_prepares_extensions(self):
        sources = {name: Path('/synthetic') / name for name in ('harness', 'modules', 'extensions')}
        with patch.object(release, 'check_sources', return_value=sources), patch.object(release, 'run') as run:
            release.gates('desktop')
        calls = [list(call.args[0]) for call in run.call_args_list]
        self.assertIn([sys.executable, 'scripts/test.py', '--build-extensions'], calls)
        self.assertFalse(any('cargo' == str(arg) and 'build' in call for call in calls for arg in call))

    def test_partial_portable_is_rejected_by_release_provenance(self):
        with tempfile.TemporaryDirectory() as directory:
            build = Path(directory)
            portable = build / 'Proteus/share'
            portable.mkdir(parents=True)
            expected = {'sources': {'Desktop': {'dirty': False}}}
            (portable / 'release-sources.json').write_text(json.dumps({**expected, 'build_mode': 'partial'}))
            sources = {name: Path('/synthetic') / name for name in ('harness', 'modules', 'extensions')}
            with patch.object(release, 'BUILD', build), patch.object(release, 'check_sources', return_value=sources), \
                 patch.object(release, 'manifest', return_value=expected):
                with self.assertRaisesRegex(SystemExit, 'provenance'):
                    release.assets()


class SmokeInterpreterTests(unittest.TestCase):
    def test_optimized_python_refuses_to_run_smoke_before_opening_input(self):
        scripts = Path(__file__).resolve().parent
        with tempfile.TemporaryDirectory(prefix="optimized-smoke-") as directory:
            for script in ("smoke_portable.py", "test_portable_hooks.py"):
                with self.subTest(script=script):
                    result = subprocess.run(
                        [sys.executable, "-O", scripts / script, Path(directory) / "no-input"],
                        cwd=directory, capture_output=True, text=True, timeout=10,
                    )
                    self.assertEqual(result.returncode, 1)
                    self.assertEqual(result.stderr.strip(),
                                     "Portable smoke checks require Python assertions; unset PYTHONOPTIMIZE and omit -O")


if __name__ == "__main__":
    unittest.main()

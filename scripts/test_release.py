"""Synthetic repositories prove release guards and exact-source export behavior."""
from contextlib import chdir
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
        # These synthetic repos must not inherit a worktree, signing policy or hash format.
        git_env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        git_env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        cls.enterClassContext(patch.dict(os.environ, git_env, clear=True))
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
        cls._debug_fixture = None

    @classmethod
    def debug_fixture(cls):
        """Only the release-assets cases need a real ELF and its debug file."""
        if cls._debug_fixture is None:
            directory = tempfile.TemporaryDirectory(prefix="proteus-release-symbols-")
            cls.addClassCleanup(directory.cleanup)
            elf = Path(directory.name) / "test-elf"
            symbols = elf.with_suffix(".debug")
            subprocess.run(["cc", "-g", "-Wl,--build-id=sha1", "-x", "c", "-o", elf, "-"],
                           input="int main(void) { return 0; }\n", text=True, check=True)
            symbol_id = release.build_id(elf)
            subprocess.run(["objcopy", "--only-keep-debug", elf, symbols], check=True)
            cls._debug_fixture = symbols, symbol_id
        return cls._debug_fixture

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

    def test_prepare_preflights_all_revision_shapes_before_git_or_env_publication(self):
        env_file = self.desktop / "github.env"
        for name, source in self.source.items():
            self.specs[name]["url"] = source.as_uri()
        # A malformed later source must not start work on the earlier ones.
        for revision in ("main", None, 42):
            with self.subTest(revision=revision), \
                 patch.dict(os.environ, {"GITHUB_ENV": str(env_file)}), \
                 patch.object(release, "run", side_effect=AssertionError("Git called")) as git:
                self.specs["extensions"]["rev"] = revision
                with self.assertRaisesRegex(SystemExit, "extensions must pin a full commit SHA"):
                    release.prepare()
                git.assert_not_called()
                self.assertFalse(release.BUILD.exists())
                self.assertFalse(env_file.exists())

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

    def test_explicit_source_home_path_matches_absolute_checkout(self):
        checkout = self.source["harness"].with_name("Core checkout with spaces")
        self.source["harness"].rename(checkout)
        expected = {**self.source, "harness": checkout}
        key = self.specs["harness"]["env"]
        with patch.dict(os.environ, {"HOME": str(checkout.parent)}):
            for override in (str(checkout), f"~/{checkout.name}"):
                with self.subTest(override=override), patch.dict(os.environ, {key: override}):
                    self.assertEqual(release.check_sources("v0.1.0-alpha.2"), expected)

    def test_empty_source_override_rejects_even_with_a_valid_cwd_and_default(self):
        checkout = self.source["harness"]
        default = self.desktop / "build/sources/harness"
        shutil.copytree(checkout, default)
        key = self.specs["harness"]["env"]
        with chdir(checkout), patch.dict(os.environ):
            del os.environ[key]
            self.assertEqual(release.check_sources(), {**self.source, "harness": default})
            os.environ[key] = ""
            with self.assertRaisesRegex(SystemExit, f"{key} is empty"):
                release.check_sources()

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
        for root in expected_roots.values():
            release.git(root, "config", "--local", "tar.umask", "user")

        def export(path, stamp, umask):
            previous = os.umask(umask)
            try:
                with patch("time.time", return_value=stamp):
                    release.source_archive(self.source, path, record["sources"])
            finally:
                os.umask(previous)

        export(target, 123456789, 0o022)
        second = target.with_name("another-sources.tar.gz")
        export(second, 987654321, 0o077)
        self.assertEqual(target.read_bytes(), second.read_bytes())
        with tarfile.open(target) as archive:
            names = archive.getnames()
            self.assertTrue(all((m.mtime, m.uid, m.gid, m.uname, m.gname) ==
                                (0, 0, 0, "", "") for m in archive))
            self.assertEqual(archive.getmember("sources").mode, 0o755)
            for name in expected_roots:
                self.assertEqual(archive.extractfile(f"sources/{name}/LICENSE").read(),
                                 (name + " synthetic license").encode())
                prefix = f"sources/{name}"
                content = archive.getmember(f"{prefix}/fixture.bin")
                self.assertEqual(content.mode, 0o755)
                self.assertEqual(archive.getmember(f"{prefix}/LICENSE").mode, 0o644)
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
        self.symbols, self.symbol_id = self.debug_fixture()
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

    def test_symbol_archive_bytes_ignore_clock_and_symbol_mtime(self):
        reference, identifier = self.debug_fixture()
        debug_root = self.desktop / "debug"
        symbol = release.debug_file(debug_root, identifier)
        symbol.parent.mkdir(parents=True)
        shutil.copyfile(reference, symbol)
        symbol.chmod(0o640)
        archives = []
        for index, stamp in enumerate((123456789, 987654321)):
            target = self.desktop / f"symbols-{index}.tar.gz"
            os.utime(symbol, (stamp, stamp))
            with patch("time.time", return_value=stamp):
                release.symbol_archive(debug_root, target, [symbol])
            archives.append(target)

        self.assertEqual(archives[0].read_bytes(), archives[1].read_bytes())
        name = symbol.relative_to(debug_root).as_posix()
        with tarfile.open(archives[0]) as archive:
            self.assertEqual(archive.getnames(), [name])
            member = archive.getmember(name)
            self.assertEqual(member.mode, 0o640)
            self.assertEqual((member.mtime, member.uid, member.gid, member.uname, member.gname),
                             (0, 0, 0, "", ""))
            self.assertEqual(archive.extractfile(member).read(), reference.read_bytes())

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
    def sdk_gate_fixture(self):
        temporary = tempfile.TemporaryDirectory(prefix="sdk artifact paths ")
        self.addCleanup(temporary.cleanup)
        core = Path(temporary.name)
        return core, "x86_64-unknown-linux-gnu"

    @staticmethod
    def sdk_gate_artifacts(core, output):
        artifacts = []
        for package, binary, manifest in (
            ("proteus-rust-tool-example", "proteus-rust-tool-example", "examples/modules/rust-tool/Cargo.toml"),
            ("proteus-module-protocol", "proteus-component-conformance", "crates/proteus-module-protocol/Cargo.toml"),
        ):
            manifest = core / manifest
            manifest.parent.mkdir(parents=True, exist_ok=True)
            manifest.write_text(f'[package]\nname = "{package}"\n')
            executable = output / binary
            executable.parent.mkdir(parents=True, exist_ok=True)
            executable.write_bytes(b"inert fixture, not executed")
            executable.chmod(0o755)
            artifacts.append({
                "reason": "compiler-artifact", "manifest_path": str(manifest),
                "target": {"name": binary, "kind": ["bin"]}, "profile": {"test": False},
                "executable": str(executable),
            })
        return artifacts

    @staticmethod
    def sdk_cargo_result(*artifacts):
        records = [*artifacts, {"reason": "build-finished", "success": True}]
        return subprocess.CompletedProcess(["cargo"], 0, "\n".join(map(json.dumps, records)) + "\n")

    def test_sdk_gate_uses_locked_emitted_executables(self):
        core, triple = self.sdk_gate_fixture()
        for configured, target in (("relative-target", core / "relative-target"),
                                   (str(core / "absolute-target"), core / "absolute-target")):
            with self.subTest(configured=configured):
                artifacts = self.sdk_gate_artifacts(core, target / triple / "debug")
                for artifact in artifacts:
                    stale = target / "debug" / artifact["target"]["name"]
                    stale.parent.mkdir(parents=True, exist_ok=True)
                    stale.write_bytes(b"stale conventional output")
                    stale.chmod(0o755)
                with patch.dict(os.environ, {"CARGO_TARGET_DIR": configured, "CARGO_BUILD_TARGET": triple}), \
                     patch.object(release.subprocess, "run", side_effect=[
                         *(self.sdk_cargo_result(artifact) for artifact in artifacts),
                         subprocess.CompletedProcess(["smoke.py"], 0),
                     ]) as run:
                    release.sdk_gate(core)
                build_starter, build_cli, smoke = run.call_args_list
                self.assertEqual(smoke.args[0], [
                    sys.executable, "examples/modules/rust-tool/smoke.py",
                    "--conformance", artifacts[1]["executable"], "--module", artifacts[0]["executable"],
                ])
                self.assertEqual(build_starter.args[0], [
                    "cargo", "build", "--locked", "--manifest-path", "examples/modules/rust-tool/Cargo.toml",
                    "-p", "proteus-rust-tool-example", "--bin", "proteus-rust-tool-example",
                    "--message-format=json-render-diagnostics",
                ])
                self.assertEqual(build_cli.args[0], [
                    "cargo", "build", "--locked", "--features", "conformance-cli",
                    "-p", "proteus-module-protocol", "--bin", "proteus-component-conformance",
                    "--message-format=json-render-diagnostics",
                ])
                for call in run.call_args_list:
                    self.assertEqual(call.kwargs["cwd"], core)
                    self.assertEqual(call.kwargs["env"]["CARGO_TARGET_DIR"], str(target))
                    self.assertEqual(call.kwargs["env"]["CARGO_BUILD_TARGET"], triple)

    def test_sdk_gate_rejects_missing_or_wrong_manifest_artifact(self):
        core, triple = self.sdk_gate_fixture()
        target = core / "target"
        starter, cli = self.sdk_gate_artifacts(core, target / triple / "debug")
        for artifact in (starter, cli):
            stale = target / "debug" / artifact["target"]["name"]
            stale.parent.mkdir(parents=True, exist_ok=True)
            stale.write_bytes(b"must not process stale artifact")
            stale.chmod(0o755)
        smoke = subprocess.CompletedProcess(["smoke.py"], 0)
        for count, results in (
            (1, [self.sdk_cargo_result(), self.sdk_cargo_result(cli), smoke]),
            (2, [self.sdk_cargo_result(starter),
                 self.sdk_cargo_result({**cli, "manifest_path": starter["manifest_path"]}), smoke]),
        ):
            with self.subTest(build=count):
                with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(target), "CARGO_BUILD_TARGET": triple}), \
                     patch.object(release.subprocess, "run", side_effect=results) as run, \
                     self.assertRaisesRegex(SystemExit, "exactly one valid executable"):
                    release.sdk_gate(core)
                self.assertEqual(run.call_count, count)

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

    def test_release_serialization_precedes_desktop_builds_once(self):
        sources = {name: Path('/synthetic') / name for name in ('harness', 'modules', 'extensions')}
        serialization = [sys.executable, '-m', 'unittest', 'test_portable_serialization']
        for section in ('desktop', 'all', 'core', 'modules', 'extensions'):
            with self.subTest(section=section):
                with patch.object(release, 'check_sources', return_value=sources) as check, \
                     patch.object(release, 'run') as run, patch.object(release, 'sdk_gate'):
                    def record(command, *_args, **_settings):
                        if command == serialization:
                            self.assertEqual(check.call_count, 1)
                    run.side_effect = record
                    release.gates(section)
                self.assertEqual(check.call_count, 2)
                self.assertEqual(sum(call.args[0] == serialization for call in run.call_args_list),
                                 int(section in ('desktop', 'all')))
                if section in ('desktop', 'all'):
                    first = run.call_args_list[0]
                    self.assertEqual(first.args, (serialization, release.ROOT / 'scripts'))

    def test_failed_release_serialization_stops_before_builds(self):
        sources = {name: Path('/synthetic') / name for name in ('harness', 'modules', 'extensions')}
        serialization = [sys.executable, '-m', 'unittest', 'test_portable_serialization']
        failure = subprocess.CalledProcessError(1, serialization)

        def fail_serialization(command, *_args):
            if command == serialization:
                raise failure

        for section in ('desktop', 'all'):
            with self.subTest(section=section):
                with patch.object(release, 'check_sources', return_value=sources) as check, \
                     patch.object(release, 'run', side_effect=fail_serialization) as run, \
                     patch.object(release, 'sdk_gate') as sdk, self.assertRaises(subprocess.CalledProcessError) as error:
                    release.gates(section)
                self.assertIs(error.exception, failure)
                check.assert_called_once()
                run.assert_called_once_with(serialization, release.ROOT / 'scripts')
                sdk.assert_not_called()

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


class DesktopGateSourceTests(unittest.TestCase):
    def test_desktop_gate_uses_checked_extensions_not_dev_sibling(self):
        with tempfile.TemporaryDirectory(prefix="release checked source ") as directory:
            parent = Path(directory)
            root = parent / "desktop"
            checked = root / "build/sources/extensions"
            sibling = parent / "development-extensions"
            for path in (checked, sibling):
                path.mkdir(parents=True)
                (path / "package.py").write_text("# inert source marker\n")
            env_name = "PROTEUS_EXTENSIONS_SOURCE"
            spec = {"env": env_name, "local": "../development-extensions", "marker": "package.py"}
            (root / "repositories.json").write_text(json.dumps({"extensions": spec}))
            pins = {"harness": parent / "core", "modules": parent / "modules", "extensions": checked}
            resolved = []

            def observe(command, _cwd=None, **settings):
                if list(command[1:]) == ["scripts/test.py", "--build-extensions"]:
                    with patch.dict(os.environ, settings.get("env", os.environ), clear=True):
                        resolved.append(sources.resolve("extensions"))
                else:
                    self.assertNotIn("env", settings)

            with (
                patch.object(release, "ROOT", root),
                patch.object(sources, "ROOT", root),
                patch.object(release, "SPECS", {"extensions": spec}),
                patch.object(release, "check_sources", return_value=pins) as check,
                patch.object(release, "sdk_gate"),
                patch.object(release, "run", side_effect=observe),
                patch.dict(os.environ, {"PROTEUS_RELEASE_TAG": "v0.1.0-test"}, clear=True),
            ):
                self.assertEqual(sources.resolve("extensions"), sibling)
                for section in ("desktop", "all"):
                    release.gates(section)
                self.assertNotIn(env_name, os.environ)
                self.assertEqual(check.call_count, 4)

            self.assertEqual(resolved, [checked, checked])

if __name__ == "__main__":
    unittest.main()

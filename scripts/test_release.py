"""Synthetic repositories prove release guards and exact-source export behavior."""
from contextlib import chdir, redirect_stderr, redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import DEFAULT, MagicMock, patch

from _fixture_source import fixture_git_env, write_advertised_protocol
import portable
import release
from release_symbols import build_id, debug_file
import release_metadata
import smoke_portable
import sources
from release_metadata import NOTICE_README


class ReleaseCommandTests(unittest.TestCase):
    def test_single_pass_arguments_reach_the_subprocess_as_logged(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            script = root / "probe tool.py"
            script.write_text("import json, sys; print(json.dumps(sys.argv[1:]))")
            args = [sys.executable, script, "", "two words", "тест"]
            log = io.StringIO()
            with (redirect_stdout(log),
                  (root / "result.json").open("w") as output):
                release.run(iter(args), root, stdout=output)
            self.assertEqual(log.getvalue(), "+ " + " ".join(map(str, args)) + "\n")
            self.assertEqual(json.loads((root / "result.json").read_text()), args[2:])


class ReleaseSourcesTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.enterClassContext(patch.dict(os.environ, fixture_git_env(), clear=True))
        cls.template = Path(cls.enterClassContext(
            tempfile.TemporaryDirectory(prefix="proteus-release-template-")))
        cls.components = ("harness", "modules", "extensions", "tui")
        roots = {name: cls.template / name for name in ("desktop", *cls.components)}
        for path in roots.values():
            path.mkdir()
            (path / ".gitignore").write_text("build/\nignored-secret.txt\n")
            (path / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.1.0-alpha.2"\n')
            (path / "LICENSE").write_text("synthetic MIT notice\n")
            subprocess.run(["git", "init", "--template=", "-q", path], check=True)
        write_advertised_protocol(roots["desktop"], 4, ("fixture",))
        package = roots["harness"] / "crates/proteus-core"
        package.mkdir(parents=True)
        shutil.copyfile(roots["harness"] / "Cargo.toml", package / "Cargo.toml")
        (roots["modules"] / "Cargo.toml").write_text(
            '[workspace.metadata.proteus]\nrelease-version="0.1.0-alpha.2"\n')
        cls.revisions = {}
        for name, path in roots.items():
            cls.commit(path)
            (path / "ignored-secret.txt").write_text("must never enter source archive")
            cls.revisions[name] = release.command(["git", "rev-parse", "HEAD"], path)
        cls._debug_fixture = None

    @classmethod
    def debug_fixture(cls):
        """Only the release-assets cases need a real ELF and its debug file."""
        if cls._debug_fixture is None:
            directory = cls.enterClassContext(tempfile.TemporaryDirectory(prefix="proteus-release-symbols-"))
            elf = Path(directory) / "test-elf"
            symbols = elf.with_suffix(".debug")
            subprocess.run(["cc", "-g", "-Wl,--build-id=sha1", "-x", "c", "-o", elf, "-"],
                           input="int main(void) { return 0; }\n", text=True, check=True)
            symbol_id = build_id(elf)
            subprocess.run(["objcopy", "--only-keep-debug", elf, symbols], check=True)
            cls._debug_fixture = symbols, symbol_id
        return cls._debug_fixture

    def setUp(self):
        temporary = self.enterContext(tempfile.TemporaryDirectory(prefix="proteus-release-test-"))
        # Each test still owns its worktrees and Git history, including dirty
        # files, branch changes and new commit objects. Never use hard links.
        base = shutil.copytree(self.template, Path(temporary) / "sources", symlinks=True)
        self.desktop = base / "desktop"
        self.source = {name: base / name for name in self.components}
        self.specs = {}
        self.env = {"GITHUB_REF_TYPE": "branch", "PROTEUS_RELEASE_TAG": ""}
        for name, path in self.source.items():
            key = "PROTEUS_TEST_SOURCE_" + name.upper()
            self.env[key] = str(path)
            self.specs[name] = {"env": key, "marker": "Cargo.toml", "rev": self.revisions[name]}
        for target, value in (("ROOT", self.desktop), ("BUILD", self.desktop / "build"), ("SPECS", self.specs)):
            self.enterContext(patch.object(release, target, value))
        self.enterContext(patch.dict(os.environ, self.env))

    @staticmethod
    def commit(root):
        subprocess.run(["git", "add", "."], cwd=root, check=True)
        subprocess.run(["git", "-c", "user.name=Release Test", "-c", "user.email=test@example.invalid",
                        "commit", "-qm", "synthetic fixture"], cwd=root, check=True)

    def test_dirty_late_checkout_keeps_all_prepared_heads_and_env_unchanged(self):
        build = self.desktop / "build"
        env_file = build / "github.env"
        for name, origin in self.source.items():
            self.specs[name]["url"] = origin.as_uri()
        with patch.dict(os.environ, {"GITHUB_ENV": str(env_file)}):
            release.prepare()
            original_env = env_file.read_bytes()
            for name, origin in self.source.items():
                (origin / "new-input").write_text("next pin")
                self.commit(origin)
                self.specs[name]["rev"] = release.command(["git", "rev-parse", "HEAD"], origin)

            last = build / "sources/extensions"
            for filename in ("LICENSE", "local-note"):
                with self.subTest(filename=filename):
                    edit = last / filename
                    old = edit.read_bytes() if edit.exists() else None
                    edit.write_bytes(b"keep local work")
                    with self.assertRaisesRegex(SystemExit, "dirty: extensions"):
                        release.prepare()
                    self.assertEqual(edit.read_bytes(), b"keep local work")
                    self.assertEqual(env_file.read_bytes(), original_env)
                    for name in self.source:
                        checkout = build / "sources" / name
                        self.assertEqual(release.command(["git", "rev-parse", "HEAD"], checkout), self.revisions[name])
                        self.assertEqual(release.command(["git", "rev-parse", "FETCH_HEAD"], checkout), self.revisions[name])
                    if old is None:
                        edit.unlink()
                    else:
                        edit.write_bytes(old)

            (last / "ignored-secret.txt").write_text("ignored build scratch")
            release.prepare()
            for name, spec in self.specs.items():
                self.assertEqual(release.command(["git", "rev-parse", "HEAD"], build / "sources" / name), spec["rev"])

    def stub_tool_versions(self):
        # Exercise real Git provenance, Cargo.toml and protocol reads without requiring Rust or Node.
        run = release_metadata.command

        def command(args, cwd):
            if args[0] == "git":
                return run(args, cwd)
            self.assertIn(args, (["rustc", "--version"], ["cargo", "--version"], ["node", "--version"]))
            return "fixture"

        self.enterContext(patch.object(release_metadata, "command", command))

    def test_prepare_fetches_exact_historical_and_non_default_branch_pins(self):
        build = self.desktop / "build"
        env_file = build / "github.env"
        for index, (name, source) in enumerate(self.source.items()):
            self.specs[name]["url"] = source.as_uri()
            if index == 1:
                release.run(["git", "checkout", "-b", "non-default"], source)
                (source / "branch-only.txt").write_text("pinned branch")
                self.commit(source)
                self.specs[name]["rev"] = release.command(["git", "rev-parse", "HEAD"], source)
                release.run(["git", "checkout", "-"], source)
            (source / "not-in-pin.txt").write_text("unrelated branch tip")
            self.commit(source)
        with patch.dict(os.environ, {"GITHUB_ENV": str(env_file)}):
            release.prepare()
        published = dict(line.split("=", 1) for line in env_file.read_text().splitlines())
        for name, spec in self.specs.items():
            checkout = build / "sources" / name
            self.assertEqual(published[spec["env"]], str(checkout))
            self.assertEqual(release.command(["git", "rev-parse", "HEAD"], checkout), spec["rev"])
            self.assertEqual(release.command(["git", "rev-parse", "HEAD^{tree}"], checkout),
                             release.command(["git", "rev-parse", spec["rev"] + "^{tree}"], self.source[name]))
            self.assertEqual(release.command(["git", "status", "--porcelain"], checkout), "")
            self.assertEqual(release.command(["git", "rev-parse", "--is-shallow-repository"], checkout), "true")
            self.assertFalse((checkout / "not-in-pin.txt").exists())
        with patch.dict(os.environ, published | {"GITHUB_ENV": str(env_file)}):
            self.assertEqual(set(release.check_sources()[0]), set(self.specs))
            release.prepare()
        self.assertEqual({path.name for path in (build / "sources").iterdir()}, set(self.specs) | {f".{name}.checkout.lock" for name in self.specs})

    def test_annotated_tag_object_is_not_a_commit_pin(self):
        name = "harness"
        spec, origin = self.specs[name], self.source[name]
        for key, source in self.source.items():
            self.specs[key].update(url=source.as_uri(), local="absent-development-sibling")
        release.run(["git", "-c", "user.name=test", "-c", "user.email=test@example.invalid",
                     "tag", "-a", "fixture-tag", "-m", "ordinary annotated tag"], origin)
        tag = release.command(["git", "rev-parse", "refs/tags/fixture-tag"], origin)
        self.assertNotEqual(tag, self.revisions[name])
        spec["rev"] = tag
        env_file = self.desktop / "release.env"
        checkout = self.desktop / "build/sources" / name
        (self.desktop / "repositories.json").write_text(json.dumps(self.specs))
        with patch.dict(os.environ, {"GITHUB_ENV": str(env_file)}), patch.object(sources, "ROOT", self.desktop):
            for attempt in (release.prepare, lambda: sources.resolve(name, pinned=True)):
                with self.assertRaisesRegex(SystemExit, "not a commit object"):
                    attempt()
                self.assertFalse(checkout.exists())
                self.assertFalse(env_file.exists())

            # Development mode can still check out the tagged tree. The
            # pinned path must refuse that same tag from its warm object store.
            with patch.dict(os.environ, {spec["env"]: ""}):
                self.assertEqual(sources.resolve(name), checkout)
            self.assertEqual(release.command(["git", "rev-parse", "HEAD"], checkout), self.revisions[name])
            (origin / "new.txt").write_text("later revision")
            self.commit(origin)
            valid = release.command(["git", "rev-parse", "HEAD"], origin)
            spec["rev"] = valid
            (self.desktop / "repositories.json").write_text(json.dumps(self.specs))
            self.assertEqual(sources.resolve(name, pinned=True), checkout)
            self.assertEqual(release.command(["git", "rev-parse", "HEAD"], checkout), valid)
            spec["rev"] = tag
            (self.desktop / "repositories.json").write_text(json.dumps(self.specs))
            for attempt in (release.prepare, lambda: sources.resolve(name, pinned=True)):
                with self.assertRaisesRegex(SystemExit, "not a commit object"):
                    attempt()
                self.assertEqual(release.command(["git", "rev-parse", "HEAD"], checkout), valid)
                self.assertFalse(env_file.exists())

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
            self.assertEqual(list(parent.iterdir()), [parent / f".{name}.checkout.lock"])
            self.assertFalse(env_file.exists())

            spec["rev"] = valid
            checkout = parent / name
            release.run(["git", "init", "--quiet", checkout])
            release.run(["git", "remote", "add", "origin", self.desktop.as_uri()], checkout)
            with self.assertRaisesRegex(SystemExit, "Unexpected source origin"):
                release.prepare()
            self.assertEqual(release.command(["git", "remote", "get-url", "origin"], checkout), self.desktop.as_uri())
            self.assertFalse(env_file.exists())

    def test_local_fallback_stages_only_the_pinned_tree(self):
        source = self.source["extensions"]
        content = source / "tracked.txt"
        content.write_text("historical snapshot")
        self.commit(source)
        pin = release.command(["git", "rev-parse", "HEAD"], source)
        content.write_text("newer snapshot")
        self.commit(source)
        newer = release.command(["git", "rev-parse", "HEAD"], source)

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
            lock = target.parent / ".extensions.checkout.lock"
            self.assertEqual(list(target.parent.iterdir()), [lock])

            select(pin)
            self.assertEqual(sources.resolve("extensions"), target)
            self.assertEqual(release.command(["git", "rev-parse", "HEAD"], target), pin)
            self.assertEqual(release.command(["git", "rev-list", "--all", "--count"], target), "1")
            self.assertEqual((target / "tracked.txt").read_text(), "historical snapshot")

            select(newer)
            self.assertEqual(sources.resolve("extensions"), target)
            self.assertEqual((target / "tracked.txt").read_text(), "newer snapshot")
            reject_missing()
            self.assertEqual(release.command(["git", "rev-parse", "HEAD"], target), newer)
            self.assertEqual(set(target.parent.iterdir()), {target, lock})

    def test_pinned_resolution_ignores_development_overrides(self):
        source = self.source["extensions"]
        pin = release.command(["git", "rev-parse", "HEAD"], source)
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
            self.assertEqual(release.command(["git", "rev-parse", "HEAD"], checkout), pin)

    def test_clean_exact_sources_and_matching_tag_are_accepted(self):
        self.assertEqual(release.check_sources("v0.1.0-alpha.2"), (self.source, "0.1.0-alpha.2"))

    def test_smoke_dispatches_the_version_checked_with_its_sources(self):
        with patch.object(sys, "argv", ["release.py", "smoke"]), \
             patch.object(release, "version", side_effect=["0.1.0-alpha.2", "different"]) as read_version, \
             patch.object(release, "run") as run:
            release.main()
        read_version.assert_called_once_with(self.desktop)
        self.assertEqual(run.call_args.args[0][-3:], [
            release.BUILD / f"Proteus-0.1.0-alpha.2-linux-{os.uname().machine}.tar.gz",
            "--extensions-source", self.source["extensions"],
        ])

    def test_refreshing_missing_release_pin_preserves_the_cached_checkout_depth(self):
        name = "harness"
        origin = self.source[name]
        spec = dict(self.specs[name], local="no-sibling", url=origin.as_uri())
        roots = [self.desktop / name for name in ("shallow", "full")]

        def select(root, rev):
            (root / "repositories.json").write_text(json.dumps({name: dict(spec, rev=rev)}))
            with patch.object(sources, "ROOT", root):
                return sources.resolve(name, pinned=True)

        old = spec["rev"]
        for root in roots:
            root.mkdir()
        select(roots[0], old)
        full = roots[1] / "build/sources" / name
        full.parent.mkdir(parents=True)
        release.run(["git", "clone", "--quiet", origin.as_uri(), full], roots[1])
        revisions = []
        for text in ("intermediate", "new release"):
            (origin / "input.txt").write_text(text)
            self.commit(origin)
            revisions.append(release.command(["git", "rev-parse", "HEAD"], origin))
        intermediate, new = revisions
        for root, expected_count in zip(roots, ("1", "3")):
            checkout = select(root, new)
            self.assertEqual(release.command(["git", "rev-parse", "HEAD"], checkout), new)
            self.assertEqual((checkout / "input.txt").read_text(), "new release")
            self.assertEqual(release.command(["git", "rev-list", "--count", "HEAD"], checkout), expected_count)
            present = subprocess.run(["git", "cat-file", "-e", intermediate], cwd=checkout,
                                     stderr=subprocess.DEVNULL).returncode == 0
            self.assertEqual(present, expected_count == "3")
            with patch.object(sources, "_run_git", side_effect=AssertionError("unexpected fetch")):
                self.assertEqual(select(root, old), checkout)
                self.assertEqual(release.command(["git", "rev-parse", "HEAD"], checkout), old)

    def test_explicit_source_home_path_matches_absolute_checkout(self):
        checkout = self.source["harness"].with_name("Core checkout with spaces")
        self.source["harness"].rename(checkout)
        expected = {**self.source, "harness": checkout}
        key = self.specs["harness"]["env"]
        with patch.dict(os.environ, {"HOME": str(checkout.parent)}):
            for override in (str(checkout), f"~/{checkout.name}"):
                with self.subTest(override=override), patch.dict(os.environ, {key: override}):
                    self.assertEqual(release.check_sources("v0.1.0-alpha.2"), (expected, "0.1.0-alpha.2"))

    def test_empty_source_override_rejects_even_with_a_valid_cwd_and_default(self):
        checkout = self.source["harness"]
        default = self.desktop / "build/sources/harness"
        shutil.copytree(checkout, default)
        key = self.specs["harness"]["env"]
        with chdir(checkout), patch.dict(os.environ):
            del os.environ[key]
            self.assertEqual(release.check_sources(), ({**self.source, "harness": default}, "0.1.0-alpha.2"))
            os.environ[key] = ""
            with self.assertRaisesRegex(SystemExit, f"{key} is empty"):
                release.check_sources()

    def test_gates_reject_desktop_changing_to_another_clean_commit(self):
        old = release.command(["git", "rev-parse", "HEAD"], self.desktop)
        moved = []

        def move_once(*args, **kwargs):
            if not moved:
                (self.desktop / "changed-after-first-check").write_text("different release inputs")
                self.commit(self.desktop)
                moved.append(release.command(["git", "rev-parse", "HEAD"], self.desktop))

        with patch.object(release, "run", side_effect=move_once), \
             self.assertRaisesRegex(SystemExit, f"Release source changed during gates: desktop; started at {old}") as error:
            release.gates("extensions")
        self.assertIn(moved[0], str(error.exception))
        self.assertEqual(release.command(["git", "status", "--porcelain"], self.desktop), "")
        with patch.object(release, "run"):
            release.gates("extensions")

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

    def test_mismatched_suite_version_and_tag_are_rejected(self):
        with self.assertRaisesRegex(SystemExit, "Release tag must be"):
            release.check_sources("v0.1.0-alpha.3")
        root = self.source["modules"]
        package = root / "Cargo.toml"
        package.write_text(package.read_text().replace("alpha.2", "alpha.3"))
        self.commit(root)
        self.specs["modules"]["rev"] = release.command(["git", "rev-parse", "HEAD"], root)
        with self.assertRaisesRegex(SystemExit, "Modules release version"):
            release.check_sources()

    def test_modules_release_never_uses_the_reference_fixture_version(self):
        root = self.source["modules"]
        fixture = root / "components/process-module/Cargo.toml"
        fixture.parent.mkdir(parents=True)
        fixture.write_text('[package]\nname="fixture"\nversion="0.2.0"\n')
        self.assertEqual(release.modules_release_version(root), "0.1.0-alpha.2")
        suite = root / "Cargo.toml"
        for broken in ("[workspace]", "[workspace.metadata.proteus]", "[workspace.metadata.proteus]\nrelease-version=1"):
            suite.write_text(broken)
            with self.assertRaisesRegex(SystemExit, "Missing or invalid Modules"):
                release.modules_release_version(root)

    def test_tag_build_cannot_skip_tag_validation(self):
        with patch.dict(os.environ, {"GITHUB_REF_TYPE": "tag"}):
            with self.assertRaisesRegex(SystemExit, "explicitly validate"):
                release.check_sources()

    def test_source_archive_uses_commits_and_excludes_ignored_local_data(self):
        expected_roots = {
            "Proteus-desktop": self.desktop,
            "Proteus-core": self.source["harness"],
            "Proteus-modules": self.source["modules"],
            "Proteus-desktop-extensions": self.source["extensions"],
            "Proteus-tui": self.source["tui"],
        }
        for name, root in expected_roots.items():
            (root / "LICENSE").write_text(name + " synthetic license")
            (root / ("длинное-имя" * 12)).write_text("preserve PAX names")
            content = root / "fixture.bin"
            content.write_bytes(bytes(range(256)) * 1024)
            content.chmod(0o755)
            (root / "fixture-link").symlink_to("fixture.bin")
            self.commit(root)
            content.write_bytes(b"uncommitted bytes")

        self.stub_tool_versions()
        roots = release.component_roots(self.source)
        record = release.manifest(roots)
        self.assertEqual(list(record["sources"]), list(expected_roots))

        for name, root in expected_roots.items():
            self.assertEqual(record["sources"][name]["commit"], release.command(["git", "rev-parse", "HEAD"], root))
        # A checkout advances after manifest validation. Its new content must not
        # be attributed to the old commit in the shipped source archive.
        self.commit(self.source["harness"])

        target = self.desktop / "build/sources.tar.gz"
        target.parent.mkdir()
        for root in expected_roots.values():
            release.command(["git", "config", "--local", "tar.umask", "user"], root)

        def export(path, stamp, umask):
            previous = os.umask(umask)
            try:
                with patch("time.time", return_value=stamp):
                    release.source_archive(roots, path, record["sources"])
            finally:
                os.umask(previous)

        # The Git stream feeds the final archive, not another on-disk copy of every file.
        with patch.object(tarfile.TarFile, "makefile", side_effect=AssertionError("extracted a file")):
            export(target, 123456789, 0o022)
        second = target.with_name("another-sources.tar.gz")
        export(second, 987654321, 0o077)
        self.assertEqual(target.read_bytes(), second.read_bytes())
        with tarfile.open(target) as archive:
            names = archive.getnames()
            self.assertEqual([name for name in names if name.count("/") == 1],
                             [f"sources/{name}" for name in sorted(expected_roots)])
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
                long_name = f"{prefix}/" + "длинное-имя" * 12
                self.assertEqual(archive.extractfile(long_name).read(), b"preserve PAX names")
                link = archive.getmember(f"{prefix}/fixture-link")
                self.assertTrue(link.issym())
                self.assertEqual(link.linkname, "fixture.bin")
            self.assertFalse(any("ignored-secret" in name or "/.git/" in name for name in names))

    def test_source_archive_rejects_escaping_links_before_publication(self):
        (self.desktop / "outside").symlink_to("../../outside")
        self.commit(self.desktop)
        target = self.desktop / "build/sources.tar.gz"
        target.parent.mkdir()
        target.write_bytes(b"previous")
        with self.assertRaises(tarfile.LinkOutsideDestinationError):
            release.source_archive({"desktop": self.desktop}, target, {"Proteus-desktop": {"commit": "HEAD"}})
        self.assertEqual(target.read_bytes(), b"previous")

    def test_source_archive_failure_does_not_replace_previous_archive(self):
        self.stub_tool_versions()
        records = release.manifest(release.component_roots(self.source))["sources"]
        missing_head = self.desktop / "unborn"
        missing_head.mkdir()
        subprocess.run(["git", "init", "--template=", "-q", missing_head], check=True)
        target = self.desktop / "build/sources.tar.gz"
        target.parent.mkdir()
        target.write_bytes(b"existing archive")
        with self.assertRaises(subprocess.CalledProcessError):
            roots = release.component_roots({**self.source, "extensions": missing_head})
            release.source_archive(roots, target, records)
        self.assertEqual(target.read_bytes(), b"existing archive")
        self.assertEqual(list(target.parent.glob(".source-archive.*")), [])

    def release_assets_fixture(self):
        # This fixture deliberately represents the portable as opaque bytes.
        self.split_release = self.enterContext(patch.object(release, "split_release"))
        self.symbols, self.symbol_id = self.debug_fixture()
        build = self.desktop / "build"
        (build / "Proteus/share/licenses").mkdir(parents=True)
        self.stub_tool_versions()
        record = release_metadata.write_manifest(build / "Proteus", release.component_roots(self.source))
        (build / "Proteus/share/licenses/README.txt").write_text("licenses")
        archive = build / f"Proteus-0.1.0-alpha.2-linux-{os.uname().machine}.tar.gz"
        archive.write_bytes(b"smoked archive")
        symbols = debug_file(build / "debug", self.symbol_id)
        symbols.parent.mkdir(parents=True)
        shutil.copy2(self.symbols, symbols)
        (build / "verification").mkdir()
        (build / "verification/release-smoke.json").write_text(json.dumps({
            "status": "passed", "source_manifest": record,
            "archive_sha256": hashlib.sha256(archive.read_bytes()).hexdigest(),
            "license_summary_sha256": hashlib.sha256(b"licenses").hexdigest(),
            "elf_build_ids": {"bin/proteus": self.symbol_id, "bin/proteus-native": self.symbol_id},
        }))
        return archive, record

    def test_source_edit_while_packaging_preserves_the_previous_release(self):
        archive, _ = self.release_assets_fixture()
        previous = archive.parent / "release/SHA256SUMS"
        previous.parent.mkdir()
        previous.write_text("previous release")
        original = release.source_archive

        def export_then_edit(*args):
            original(*args)
            (self.source["modules"] / "LICENSE").write_text("concurrent edit")

        with patch.object(release, "source_archive", side_effect=export_then_edit), \
             self.assertRaisesRegex(SystemExit, "dirty: modules"):
            release.assets()
        self.assertEqual(previous.read_text(), "previous release")
        self.assertEqual([p for p in archive.parent.glob(".release.*") if p.is_dir()], [])

    def test_release_assets_use_the_validated_version_and_smoke_bytes(self):
        archive, record = self.release_assets_fixture()
        self.assertEqual(record["schema_version"], 1)
        self.assertEqual(record["desktop_protocol"], 4)
        self.assertEqual(record["desktop_features"], ["fixture"])
        stale = debug_file(archive.parent / "debug", "0" * 40)
        stale.parent.mkdir(exist_ok=True)
        stale.write_bytes(b"another build")
        with patch.object(release, "version", wraps=release.version) as read_version:
            release.assets()
        self.assertEqual(read_version.call_count, 2)  # entry and immediately before publish
        self.assertTrue(all(args == (self.desktop,) for args, _ in read_version.call_args_list))
        distribution = archive.parent / "release"
        self.split_release.assert_called_once()
        self.assertEqual(self.split_release.call_args.kwargs, {"modules_source": self.source["modules"]})
        staged, parent, version = self.split_release.call_args.args
        self.assertEqual((staged, version), (parent / archive.name, record["version"]))
        self.assertEqual((distribution / "install.py").read_bytes(),
                         Path(__file__).with_name("install.py").read_bytes())
        source_archive = distribution / f"Proteus-{record['version']}-sources.tar.gz"
        with tarfile.open(source_archive) as sources:
            self.assertIn("sources/Proteus-core/LICENSE", sources.getnames())
        debug_archive = distribution / f"Proteus-{record['version']}-linux-{os.uname().machine}-debug.tar.gz"
        symbol = debug_file(Path("."), self.symbol_id).as_posix()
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
        symbol = debug_file(debug_root, identifier)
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
        archive, _ = self.release_assets_fixture()
        build = archive.parent
        previous = build / "release/SHA256SUMS"
        previous.parent.mkdir()
        previous.write_bytes(b"previous release checksums")
        symbol = debug_file(build / "debug", self.symbol_id)
        symbol.unlink()
        smoke = build / "verification/release-smoke.json"
        proof = json.loads(smoke.read_bytes())
        with patch.object(release, "source_archive") as export:
            with self.assertRaisesRegex(SystemExit, "Missing or mismatched symbols"):
                release.assets()
            shutil.copy2(self.symbols, symbol)
            subprocess.run(["objcopy", "--strip-all", symbol], check=True, capture_output=True)
            self.assertEqual(build_id(symbol), self.symbol_id)
            with self.assertRaisesRegex(SystemExit, "Separate debug file has no symbols"):
                release.assets()
            other_id = "0" * 40
            mismatched_symbol = debug_file(build / "debug", other_id)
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
        archive, _ = self.release_assets_fixture()
        archive.write_bytes(b"new archive")
        with patch.object(release, "source_archive") as export:
            with self.assertRaisesRegex(SystemExit, "differs from"):
                release.assets()
        export.assert_not_called()

    def test_missing_smoke_leaves_the_previous_release_alone(self):
        archive, _ = self.release_assets_fixture()
        (archive.parent / "verification/release-smoke.json").unlink()
        previous = archive.parent / "release/SHA256SUMS"
        previous.parent.mkdir()
        previous.write_bytes(b"previous release checksums")
        with patch.object(release, "source_archive") as export:
            with self.assertRaisesRegex(SystemExit, "Run scripts/smoke_portable.py"):
                release.assets()
        export.assert_not_called()
        self.assertEqual(previous.read_bytes(), b"previous release checksums")

    def test_release_assets_ship_the_smoke_record_read_for_this_run(self):
        archive, _ = self.release_assets_fixture()
        smoke = archive.parent / "verification/release-smoke.json"
        original = smoke.read_bytes()

        def replace_smoke_during_export(_source, target, _records):
            target.write_bytes(b"synthetic source archive")
            smoke.write_bytes(b'{"status":"another run"}')

        with patch.object(release, "source_archive", side_effect=replace_smoke_during_export):
            release.assets()
        self.assertEqual((archive.parent / "release/release-smoke.json").read_bytes(), original)

    def test_corrupt_staged_archive_cannot_reuse_smoke_evidence(self):
        archive, _ = self.release_assets_fixture()
        copy2 = release.shutil.copy2

        def corrupt_staged_copy(source, target):
            result = copy2(source, target)
            if source == archive:
                target.write_bytes(b"corrupt copy")
            return result

        with patch.object(release.shutil, "copy2", side_effect=corrupt_staged_copy):
            with self.assertRaisesRegex(SystemExit, "differs from"):
                release.assets()
        self.assertEqual(archive.read_bytes(), b"smoked archive")
        self.assertFalse((archive.parent / "release/release-smoke.json").exists())
        self.assertFalse((archive.parent / "release/SHA256SUMS").exists())


class MetadataTests(unittest.TestCase):
    def sdk_gate_fixture(self):
        core = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="sdk artifact paths ")))
        return core, "x86_64-unknown-linux-gnu"

    @staticmethod
    def sdk_gate_artifacts(core, output):
        artifacts = []
        for package, binary, manifest in (
            ("proteus-rust-tool-example", "proteus-rust-tool-example", "examples/modules/rust-tool/Cargo.toml"),
            ("proteus-module-sdk", "proteus-component-conformance", "crates/proteus-module-sdk/Cargo.toml"),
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
        child = MagicMock()
        child.__enter__.return_value = child
        child.stdout = io.StringIO("\n".join(map(json.dumps, records)) + "\n")
        child.wait.return_value = 0
        return child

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
                     patch.object(release.subprocess, "Popen", side_effect=[
                         self.sdk_cargo_result(artifact) for artifact in artifacts
                     ]) as builds, patch.object(release.subprocess, "run") as smoke_run:
                    release.sdk_gate(core)
                build_starter, build_cli = builds.call_args_list
                smoke_run.assert_called_once()
                smoke = smoke_run.call_args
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
                    "-p", "proteus-module-sdk", "--bin", "proteus-component-conformance",
                    "--message-format=json-render-diagnostics",
                ])
                for call in (build_starter, build_cli, smoke):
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
        for count, results in (
            (1, [self.sdk_cargo_result(), self.sdk_cargo_result(cli)]),
            (2, [self.sdk_cargo_result(starter),
                 self.sdk_cargo_result({**cli, "manifest_path": starter["manifest_path"]})]),
        ):
            with self.subTest(build=count):
                with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(target), "CARGO_BUILD_TARGET": triple}), \
                     patch.object(release.subprocess, "Popen", side_effect=results) as run, \
                     patch.object(release.subprocess, "run") as smoke, \
                     self.assertRaisesRegex(SystemExit, "exactly one valid executable"):
                    release.sdk_gate(core)
                self.assertEqual(run.call_count, count)
                smoke.assert_not_called()

    def test_release_version_rejects_malformed_or_path_like_values(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))

        def version(value):
            (root / "Cargo.toml").write_text(f'[package]\nversion = "{value}"\n')
            return release_metadata.version(root)

        for value in ("0.1.0-alpha.2", "0.0.0-dev", "1.2.3", "1.0.0-rc-1"):
            self.assertEqual(version(value), value)
        for value in ("../0.1.0", "01.0.0", "0.1", "0.1.0-alpha.02", "0.1.0/escape", "v0.1.0"):
            with self.assertRaises(SystemExit) as error:
                version(value)
            self.assertEqual(str(error.exception), f"Invalid portable version: {value}")

    def test_packaged_notices_retain_each_repository_and_vendored_notice(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            fixtures = {
                "desktop": ("Proteus-desktop", {
                    "LICENSE", "LICENSE-APACHE", "LICENSE-GPL", "LICENSE-JEMALLOC",
                    *(f"vendor/{crate}/{name}"
                      for crate in ("gpui-fast-linux", "gpui-fast-wgpu", "gpui-component")
                      for name in ("LICENSE.upstream", "README.proteus.md")),
                    "vendor/gpui-kit/LICENSE-APACHE",
                    "vendor/gpui-kit/NOTICE",
                    "vendor/proteus-ui/LICENSE-LUCIDE",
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
                "tui": ("Proteus-tui", {"LICENSE", "packages/cli-rs/assets/audio/LICENSE"}),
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
            native = base / "opentui"
            (native / "licenses").mkdir(parents=True)
            from component_names import OPENTUI_NOTICE_NAMES
            for name in OPENTUI_NOTICE_NAMES:
                contents = f"notice {name}"
                (native / "licenses" / name).write_text(contents)
                expected[f"Proteus-tui/opentui/{name}"] = contents
            licenses = stage / "share/licenses"
            stale = licenses / "Proteus-modules/retired.txt"
            stale.parent.mkdir(parents=True)
            stale.write_text("must not survive component replacement")
            with patch.multiple(
                portable, NATIVE=sources["desktop"], install_desktop=DEFAULT,
                install_core=DEFAULT, run=DEFAULT, assemble_modules=DEFAULT,
                write_manifest=DEFAULT,
                prepare_tui=DEFAULT, build_binary=DEFAULT,
            ) as mocks:
                mocks["prepare_tui"].return_value = (sources["tui"] / "packages/cli-rs", {"OPENTUI_LIB_DIR": str(native)})
                mocks["build_binary"].return_value = sources["tui"] / "LICENSE"
                portable.assemble(stage, portable.COMPONENTS, sources, "debug")
            actual = {path.relative_to(licenses).as_posix(): path.read_text()
                      for path in licenses.rglob("*") if path.is_file()}
            self.assertEqual(set(actual), set(expected))
            self.assertEqual(actual, expected)
            smoke_portable.verify_release_notices(licenses)
            (licenses / "Proteus-desktop/assets/fonts/noto-color-emoji/OFL.txt").unlink()
            with self.assertRaisesRegex(AssertionError, r"Missing packaged notice: .*OFL\.txt"):
                smoke_portable.verify_release_notices(licenses)


class SmokeJournalTests(unittest.TestCase):
    @staticmethod
    def hook_row(hook, *, kind="hook_invoked", status="accepted", encoding=None):
        trace = {"steps": [{"module_id": hook, "outcome": {"status": status}}]}
        if encoding is not None:
            trace = {"encoding": encoding, "trace": trace}
        return json.dumps({"kind": kind, "payload": trace}).encode() + b"\n"

    markers = (br'{"instructions":"SYNTHETIC_RELEASE_INSTRUCTION\u0053"}' + b"\r\n"
               b'{"result":"RELOCATED_SCRIPT_HOOK"}\n')

    def check_rows(self, rows, *, full_trace=True):
        smoke_portable.check_journal_evidence(
            (b'{"entry":' + line + b'}' for line in rows.splitlines()),
            full_trace=full_trace,
        )

    def test_only_full_traces_require_an_idle_compactor(self):
        journal = self.markers + self.hook_row("release_script")
        self.check_rows(journal, full_trace=False)
        with self.assertRaisesRegex(AssertionError, 'codex_compact'):
            self.check_rows(journal)
        with self.assertRaisesRegex(AssertionError, 'release_script'):
            self.check_rows(self.markers, full_trace=False)

    def setUp(self):
        self.journal = self.markers + self.hook_row("codex_compact") + self.hook_row("release_script")

    def test_evidence_accepts_markers_in_decoded_records(self):
        for encoding in (None, "shared_hook_messages_v1", "shared_hook_input_v2"):
            with self.subTest(encoding=encoding):
                self.check_rows(self.markers +
                    self.hook_row("codex_compact", encoding=encoding) + self.hook_row("release_script"))

    def test_completed_text_evidence_does_not_reserialize_pending_hook_rows(self):
        journal = self.markers + b'{"ordinary":"row"}\n' * 32 + self.hook_row("release_script") + self.hook_row("codex_compact")
        with patch.object(json, "dumps", wraps=json.dumps) as rendered:
            self.check_rows(journal)
        self.assertEqual(rendered.call_count, 2)

    def test_hook_names_must_be_in_invocation_records(self):
        prefix = self.markers + self.hook_row("codex_compact")
        wrong = (
            self.hook_row("release_script", kind="turn_opened"),
            b'{"kind":"model_message_recorded","text":"hook_invoked release_script"}\n',
            self.hook_row("release_script_extra"),
            self.hook_row("release_script", status="failed"),
            self.hook_row("other").replace(b'"steps":', b'"input":"release_script","steps":'),
        )
        for row in wrong:
            with self.subTest(row=row), self.assertRaises(AssertionError):
                self.check_rows(prefix + row)

    def test_malformed_tail_fails_after_all_markers_were_seen(self):
        with self.assertRaises(json.JSONDecodeError):
            self.check_rows(self.journal + b"not JSON\n")


class ReleaseOptionTests(unittest.TestCase):
    def test_reject_options_unread_by_the_selected_operation(self):
        options = (("--tag", "v9.9.9", "check"), ("--section", "desktop", "gates"))
        for flag, value, owner in options:
            for operation in ("prepare", "check", "gates", "smoke", "assets"):
                if operation == owner:
                    continue
                with self.subTest(operation=operation, flag=flag):
                    with (patch.object(sys, "argv", ["release.py", operation, flag, value]),
                          patch.multiple(release, prepare=DEFAULT, check_sources=DEFAULT, gates=DEFAULT,
                                         assets=DEFAULT, run=DEFAULT, version=DEFAULT) as actions,
                          redirect_stderr(io.StringIO()) as error, self.assertRaises(SystemExit) as caught):
                        release.main()
                    self.assertEqual(caught.exception.code, 2)
                    self.assertIn(f"{flag} is only valid with {owner}", error.getvalue())
                    for action in actions.values():
                        action.assert_not_called()

    def test_release_options_keep_their_working_scope_and_defaults(self):
        for args, action, value in (
            (["gates"], "gates", "all"),
            (["--section", "desktop", "gates"], "gates", "desktop"),
            (["check", "--tag", "v1.0.0"], "check_sources", "v1.0.0"),
            (["check", "--tag", ""], "check_sources", ""),
        ):
            with self.subTest(args=args), patch.object(sys, "argv", ["release.py", *args]), \
                 patch.object(release, action) as run:
                release.main()
                run.assert_called_once_with(value)

class GateScopeTests(unittest.TestCase):
    def test_release_desktop_gate_explicitly_prepares_extensions(self):
        sources = {name: Path('/synthetic') / name for name in ('harness', 'modules', 'extensions')}
        with patch.object(release, 'check_sources', return_value=(sources, '0.1.0')), patch.object(release, 'run') as run:
            release.gates('desktop')
        calls = [list(call.args[0]) for call in run.call_args_list]
        self.assertIn([sys.executable, 'scripts/test.py', '--build-extensions'], calls)
        self.assertFalse(any('cargo' == str(arg) and 'build' in call for call in calls for arg in call))

    def test_release_script_tests_precede_desktop_builds_once(self):
        sources = {name: Path('/synthetic') / name for name in ('harness', 'modules', 'extensions', 'tui')}
        suite = [sys.executable, '-m', 'unittest', 'discover', '-s', 'scripts', '-p', 'test_*.py']
        for section in ('desktop', 'all', 'core', 'modules', 'extensions'):
            with self.subTest(section=section):
                with patch.object(release, 'check_sources', return_value=(sources, '0.1.0')) as check, \
                     patch.object(release, 'run') as run, patch.object(release, 'sdk_gate'), \
                     patch.object(release, 'tui_gate') as tui:
                    def record(command, *_args, **_settings):
                        if command == suite:
                            self.assertEqual(check.call_count, 1)
                    run.side_effect = record
                    release.gates(section)
                    if section in ('core', 'all'):
                        tui.assert_called_once_with(sources['tui'])
                    else:
                        tui.assert_not_called()
                self.assertEqual(check.call_count, 2)
                self.assertEqual(sum(call.args[0] == suite for call in run.call_args_list),
                                 int(section in ('desktop', 'all')))
                if section in ('desktop', 'all'):
                    first = run.call_args_list[0]
                    self.assertEqual(first.args, (suite, release.ROOT))

    def test_failed_release_script_tests_stop_before_builds(self):
        sources = {name: Path('/synthetic') / name for name in ('harness', 'modules', 'extensions')}
        suite = [sys.executable, '-m', 'unittest', 'discover', '-s', 'scripts', '-p', 'test_*.py']
        failure = subprocess.CalledProcessError(1, suite)

        def fail_suite(command, *_args):
            if command == suite:
                raise failure

        for section in ('desktop', 'all'):
            with self.subTest(section=section):
                with patch.object(release, 'check_sources', return_value=(sources, '0.1.0')) as check, \
                     patch.object(release, 'run', side_effect=fail_suite) as run, \
                     patch.object(release, 'sdk_gate') as sdk, self.assertRaises(subprocess.CalledProcessError) as error:
                    release.gates(section)
                self.assertIs(error.exception, failure)
                check.assert_called_once()
                run.assert_called_once_with(suite, release.ROOT)
                sdk.assert_not_called()

    def test_partial_portable_is_rejected_by_release_provenance(self):
        with tempfile.TemporaryDirectory() as directory:
            build = Path(directory)
            portable = build / 'Proteus/share'
            portable.mkdir(parents=True)
            expected = {'sources': {'Desktop': {'dirty': False}}}
            (portable / 'release-sources.json').write_text(json.dumps({**expected, 'build_mode': 'partial'}))
            sources = {name: Path('/synthetic') / name for name in ('harness', 'modules', 'extensions')}
            with patch.object(release, 'BUILD', build), patch.object(release, 'check_sources', return_value=(sources, '0.1.0')), \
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


class GateSourceTests(unittest.TestCase):
    def test_release_runners_use_checked_sources_not_dev_siblings_or_fixtures(self):
        with tempfile.TemporaryDirectory(prefix="release checked source ") as directory:
            parent = Path(directory)
            root = parent / "desktop"
            pins = {"harness": parent / "core", "tui": parent / "tui"}
            specs = {}
            for key in ("extensions", "modules"):
                pins[key] = root / "build/sources" / key
                sibling = parent / f"development-{key}"
                for path in (pins[key], sibling):
                    path.mkdir(parents=True)
                    (path / "package.py").write_text("# inert source marker\n")
                specs[key] = {"env": f"PROTEUS_{key.upper()}_SOURCE",
                              "local": f"../development-{key}", "marker": "package.py"}
            (root / "repositories.json").write_text(json.dumps(specs))
            overrides = dict.fromkeys(("PROTEUS_TEST_MODULE_BINARIES", "PROTEUS_TEST_REFERENCE_MODULE",
                                       "PROTEUS_TEST_SESSION_STORAGE_MODULE"), "local override")
            resolved = []

            def observe(command, cwd=None, **settings):
                if command[1:2] == ["scripts/test.py"] and cwd in (root, pins["harness"]):
                    dependency = "extensions" if cwd == root else "modules"
                    with patch.dict(os.environ, settings["env"], clear=True):
                        resolved.append(sources.resolve(dependency))
                        if dependency == "modules":
                            self.assertFalse(overrides.keys() & os.environ.keys())
                        self.assertEqual(os.environ["CARGO_BUILD_JOBS"], "3")
                else:
                    self.assertNotIn("env", settings)

            caller = {"PROTEUS_RELEASE_TAG": "v0.1.0-test", "CARGO_BUILD_JOBS": "3", **overrides}
            with (
                patch.object(release, "ROOT", root),
                patch.object(sources, "ROOT", root),
                patch.object(release, "SPECS", specs),
                patch.object(release, "check_sources", return_value=(pins, "0.1.0-test")) as check,
                patch.object(release, "sdk_gate"),
                patch.object(release, "tui_gate"),
                patch.object(release, "run", side_effect=observe),
                patch.dict(os.environ, caller, clear=True),
            ):
                for key in specs:
                    self.assertEqual(sources.resolve(key), parent / f"development-{key}")
                for section in ("desktop", "core", "all"):
                    release.gates(section)
                self.assertEqual(dict(os.environ), caller)
                self.assertEqual(check.call_count, 6)

            self.assertEqual(resolved, [pins[k] for k in ("extensions", "modules", "modules", "extensions")])


if __name__ == "__main__":
    unittest.main()

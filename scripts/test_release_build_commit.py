"""Build-commit invalidation using an offline std-only crate, not Core or GPUI."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

if __package__:
    from ._fixture_source import fixture_git_env
else:
    from _fixture_source import fixture_git_env


BUILD_SCRIPT = Path(__file__).resolve().parents[1] / "build.rs"


class BuildCommitIntegrationTests(unittest.TestCase):
    def setUp(self):
        fixtures = BUILD_SCRIPT.parent / "build/verification/build-commit"
        fixtures.mkdir(parents=True, exist_ok=True)
        temporary = tempfile.TemporaryDirectory(prefix="proteus build commit ", dir=fixtures)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.bin_name = "build-commit-fixture"
        self.checkout = self.root / "checkout"
        (self.checkout / "src").mkdir(parents=True)
        (self.checkout / "Cargo.toml").write_text(
            '[package]\nname = "build-commit-fixture"\nversion = "0.1.0"\n'
            'edition = "2024"\n[workspace]\n'
        )
        (self.checkout / "Cargo.lock").write_text(
            'version = 4\n[[package]]\nname = "build-commit-fixture"\nversion = "0.1.0"\n'
        )
        (self.checkout / "src/main.rs").write_text(
            'fn main() { println!("{}", env!("PROTEUS_BUILD_COMMIT")); }\n'
        )
        (self.checkout / ".gitignore").write_text("/target/\n")
        shutil.copyfile(BUILD_SCRIPT, self.checkout / "build.rs")
        self.env = fixture_git_env(self.root)
        self.env["CARGO_TARGET_DIR"] = str(self.root / "target")

    def git(self, *args):
        return subprocess.check_output(
            ["git", *args], cwd=self.checkout, env=self.env,
            text=True, stderr=subprocess.PIPE,
        ).strip()

    def initialize(self, branch="feature/nested/branch", ref_format=None):
        options = [f"--ref-format={ref_format}"] if ref_format else []
        self.git("init", "--template=", "--initial-branch", branch, *options)
        self.git("add", ".")
        self.write_commit("-m", "fixture")

    def write_commit(self, *args):
        self.git("-c", "user.name=Build Fixture",
                 "-c", "user.email=build-fixture@example.invalid",
                 "-c", "commit.gpgsign=false", "commit", *args)

    def commit(self):
        self.write_commit("--allow-empty", "-m", "advance fixture")
        return self.git("rev-parse", "--short=12", "HEAD")

    def build(self, *, fresh, revision=None):
        result = subprocess.run(
            ["cargo", "build", "--offline", "--locked", "--release",
             "--message-format=json-render-diagnostics"],
            cwd=self.checkout, env=self.env, check=True, capture_output=True, text=True,
        )
        records = [json.loads(line) for line in result.stdout.splitlines()
                   if line.startswith("{")]
        artifacts = [record for record in records
                     if record.get("reason") == "compiler-artifact"
                     and record["target"]["kind"] == ["bin"]
                     and record["target"]["name"] == self.bin_name]
        self.assertEqual(len(artifacts), 1, result.stdout)
        self.assertIs(artifacts[0]["fresh"], fresh, result.stderr)
        output = subprocess.check_output(
            [artifacts[0]["executable"]], cwd=self.checkout, env=self.env, text=True,
        ).strip()
        expected = revision if revision is not None else self.git("rev-parse", "--short=12", "HEAD")
        self.assertEqual(output, expected)
        return output

    def rebuild_then_reuse(self, *, revision=None):
        output = self.build(fresh=False, revision=revision)
        self.build(fresh=True, revision=revision)
        return output

    def loose_ref(self):
        name = self.git("symbolic-ref", "-q", "HEAD")
        path = Path(self.git("rev-parse", "--git-path", name))
        return (self.checkout / path).resolve()

    def test_cached_build_script_uses_running_checkout_for_layout(self):
        # A shared target may reuse a build script compiled before moving the tree.
        binary = self.root / "build-script"
        compile_env = dict(self.env, CARGO_PKG_NAME="proteus-native",
                           CARGO_MANIFEST_DIR=str(self.root / "old checkout"))
        subprocess.run(["rustc", "--edition=2024", "build.rs", "-o", binary],
                       cwd=self.checkout, env=compile_env, check=True)
        run_env = dict(compile_env, CARGO_MANIFEST_DIR=str(self.checkout),
                       PROFILE="release", TARGET="x86_64-unknown-linux-gnu")
        lines = subprocess.check_output([binary], cwd=self.checkout, env=run_env,
                                        text=True).splitlines()
        layout = self.checkout / "scripts/text-layout.ld"
        self.assertIn(f"cargo:rerun-if-changed={layout}", lines)
        self.assertIn(f"cargo:rustc-link-arg-bin=proteus-native=-T{layout}", lines)

    def test_linux_native_relinks_when_only_the_text_layout_changes(self):
        host = subprocess.check_output(["rustc", "-vV"], env=self.env, text=True)
        if "host: x86_64-unknown-linux-gnu" not in host:
            self.skipTest("layout is specific to glibc Linux x86_64")
        # Exercise the real release-bin flags, from a path containing spaces
        # and a comma. Other fixtures build without the Desktop linker script.
        self.checkout = self.checkout.rename(self.root / "desktop, native")
        self.bin_name = "proteus-native"
        for name in ("Cargo.toml", "Cargo.lock"):
            path = self.checkout / name
            path.write_text(path.read_text().replace("build-commit-fixture", self.bin_name))
        layout = self.checkout / "scripts/text-layout.ld"
        layout.parent.mkdir()
        shutil.copyfile(BUILD_SCRIPT.parent / "scripts/text-layout.ld", layout)
        self.initialize()
        revision = self.rebuild_then_reuse()
        layout.write_text(layout.read_text() + "\n/* layout updated */\n")
        self.rebuild_then_reuse(revision=revision)

    def test_packed_nested_ref_stays_fresh_then_tracks_new_loose_ref(self):
        self.initialize()
        loose = self.loose_ref()
        self.git("pack-refs", "--all", "--prune")
        self.assertFalse(loose.exists())
        # Cover missing nested directories, not just a missing final ref file.
        refs = (self.checkout / self.git("rev-parse", "--git-path", "refs")).resolve()
        parent = loose.parent
        while parent != refs:
            if parent.exists():
                parent.rmdir()
            parent = parent.parent
        self.rebuild_then_reuse()
        revision = self.commit()
        self.assertTrue(loose.is_file())
        self.rebuild_then_reuse(revision=revision)

    def test_loose_to_packed_and_packed_update_refresh_revision(self):
        self.initialize()
        self.rebuild_then_reuse()
        self.git("pack-refs", "--all", "--prune")
        self.rebuild_then_reuse()
        revision = self.commit()
        # The new loose ref disappears before Cargo can observe it.
        self.git("pack-refs", "--all", "--prune")
        self.assertFalse(self.loose_ref().exists())
        self.rebuild_then_reuse(revision=revision)

    def test_detached_head_tracks_commit_not_tags_or_unrelated_dirty_files(self):
        self.initialize()
        self.git("checkout", "--detach", "HEAD")
        revision = self.rebuild_then_reuse()
        self.git("-c", "tag.gpgsign=false", "tag", "version-only")
        (self.checkout / "README.md").write_text("unrelated dirty documentation\n")
        self.build(fresh=True, revision=revision)
        self.rebuild_then_reuse(revision=self.commit())

    def test_packed_linked_worktree_tracks_common_ref_and_own_head(self):
        self.initialize(branch="main")
        linked = self.root / "linked"
        self.git("worktree", "add", "-b", "worktree/nested/branch", str(linked), "HEAD")
        self.checkout = linked
        self.git("pack-refs", "--all", "--prune")
        self.assertFalse(self.loose_ref().exists())
        self.rebuild_then_reuse()
        self.rebuild_then_reuse(revision=self.commit())
        self.git("checkout", "--detach", "HEAD~1")
        self.rebuild_then_reuse()

    def test_reftable_tracks_shared_refs_and_detached_worktree_head(self):
        help_text = subprocess.run(
            ["git", "init", "-h"], env=self.env, capture_output=True, text=True,
        )
        if "--ref-format" not in help_text.stdout + help_text.stderr:
            self.skipTest("installed Git has no reftable support")
        self.initialize(branch="main", ref_format="reftable")
        self.rebuild_then_reuse()
        self.rebuild_then_reuse(revision=self.commit())
        linked = self.root / "linked"
        self.git("worktree", "add", "--detach", str(linked), "HEAD")
        self.checkout = linked
        self.rebuild_then_reuse()
        self.rebuild_then_reuse(revision=self.commit())

    def test_unpacked_source_does_not_claim_an_unrelated_parent_commit(self):
        outer = self.root / "container"
        outer.mkdir()
        nested = outer / "unpacked"
        self.checkout.rename(nested)
        self.checkout = outer
        self.git("init", "--template=", "--initial-branch", "main")
        (outer / "README").write_text("unrelated repository")
        self.git("add", "README")
        self.write_commit("-m", "parent only")

        self.checkout = nested
        self.git("add", "Cargo.toml", "build.rs")  # still absent from the parent's HEAD
        self.rebuild_then_reuse(revision="unknown")
        self.write_commit("-m", "track vendored crate")
        self.build(fresh=False, revision=self.git("rev-parse", "--short=12", "HEAD"))
        self.build(fresh=True)

    def test_unborn_checkout_notices_its_first_commit(self):
        self.git("init", "--template=", "--initial-branch", "main")
        self.rebuild_then_reuse(revision="unknown")
        self.git("add", ".")
        self.write_commit("-m", "first revision")
        self.rebuild_then_reuse()

    def test_source_without_git_keeps_unknown_revision(self):
        self.rebuild_then_reuse(revision="unknown")


if __name__ == "__main__":
    unittest.main()

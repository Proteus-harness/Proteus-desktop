"""Toolchain preparation tests without network or a native compiler."""
from contextlib import chdir
import hashlib
import io
import json
import os
from pathlib import Path
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import terminal_toolchain as tools


class TerminalToolchainTests(unittest.TestCase):
    def test_primary_archive_loses_one_root_and_preserves_content(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "source.tar.gz"
            output = Path(directory) / "flat.tar.gz"
            with tarfile.open(source, "w:gz") as archive:
                member = tarfile.TarInfo("package/build.zig.zon")
                contents = b".{ .name = .fixture }"
                member.size = len(contents)
                archive.addfile(member, io.BytesIO(contents))
            tools.flatten_archive(source, output)
            with tarfile.open(output) as archive:
                self.assertEqual(archive.getnames(), ["build.zig.zon"])
                self.assertEqual(archive.extractfile("build.zig.zon").read(), contents)

    def test_flatten_rewrites_a_pax_path_and_preserves_other_metadata(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "source.tar.gz"
            output = Path(directory) / "flat.tar.gz"
            paths = ["build.zig.zon", "long-" + "x" * 120 + ".txt", "данные/пакет.txt"]
            with tarfile.open(source, "w:gz", format=tarfile.PAX_FORMAT) as archive:
                for path in paths:
                    member = tarfile.TarInfo("package/" + path)
                    contents = path.encode()
                    member.size = len(contents)
                    member.mode = 0o751
                    member.pax_headers["mtime"] = "123456789.125"
                    member.pax_headers["size"] = str(member.size)
                    archive.addfile(member, io.BytesIO(contents))
            with tarfile.open(source) as archive:
                for path in paths[1:]:
                    self.assertEqual(archive.getmember("package/" + path).pax_headers["path"],
                                     "package/" + path)
            tools.flatten_archive(source, output)
            with tarfile.open(output) as archive:
                self.assertEqual(archive.getnames(), paths)
                for path in paths:
                    member = archive.getmember(path)
                    self.assertEqual(member.mtime, 123456789.125)
                    self.assertEqual(member.mode, 0o751)
                    self.assertEqual(member.size, len(path.encode()))
                    self.assertEqual(member.pax_headers["size"], str(member.size))
                    self.assertEqual(archive.extractfile(member).read(), path.encode())

    def test_flatten_rejects_parent_path(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "source.tar.gz"
            with tarfile.open(source, "w:gz") as archive:
                archive.addfile(tarfile.TarInfo("package/../outside"))
            with self.assertRaisesRegex(RuntimeError, "unsafe source archive"):
                tools.flatten_archive(source, Path(directory) / "flat.tar.gz")

    def test_interrupted_copy_releases_partial_download_and_can_retry(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, target = root / "source", root / "archive"
            source.write_bytes(bytes(range(256)) * 2048)
            expected = hashlib.sha256(source.read_bytes()).hexdigest()

            def interrupted(stream, output):
                output.write(stream.read(256 * 1024))
                raise OSError("interrupted transfer")

            with patch.object(tools.shutil, "copyfileobj", side_effect=interrupted):
                with self.assertRaisesRegex(OSError, "interrupted transfer"):
                    tools.download(source.as_uri(), target, expected)
            self.assertFalse(target.exists())
            self.assertEqual(list(root.iterdir()), [source])
            self.assertEqual(tools.download(source.as_uri(), target, expected), expected)
            self.assertEqual(target.read_bytes(), source.read_bytes())

    def test_failed_normalization_releases_partial_without_removing_source(self):
        with tempfile.TemporaryDirectory() as directory:
            source, target = (Path(directory) / name for name in ("source.tar.gz", "flat.tar.gz"))
            with tarfile.open(source, "w:gz") as archive:
                for name in ("pkg/text", "other/text"):
                    item = tarfile.TarInfo(name)
                    item.size = 4
                    archive.addfile(item, io.BytesIO(b"data"))
            original = source.read_bytes()
            with self.assertRaisesRegex(RuntimeError, "multiple roots"):
                tools.flatten_archive(source, target)
            self.assertFalse(target.exists())
            self.assertEqual(list(source.parent.iterdir()), [source])
            self.assertEqual(source.read_bytes(), original)

    def test_download_hash_failure_never_installs_an_archive(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "source"
            source.write_bytes(b"wrong contents")
            destination = Path(directory) / "downloaded"
            with self.assertRaisesRegex(RuntimeError, "SHA256 mismatch"):
                tools.download(source.as_uri(), destination, hashlib.sha256(b"expected").hexdigest())
            self.assertFalse(destination.exists())
            self.assertEqual(list(source.parent.iterdir()), [source])

    def test_download_returns_actual_archive_digest_on_cold_and_warm_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            content = bytes(range(256)) * 4096
            source.write_bytes(content)
            expected = hashlib.sha256(content).hexdigest()
            url = source.as_uri()
            for pin in (expected, None):
                with self.subTest(pinned=pin is not None):
                    destination = root / f"archive-{pin is not None}"
                    with patch.object(tools, "file_sha256", wraps=tools.file_sha256) as digest:
                        self.assertEqual(tools.download(url, destination, pin), expected)
                    hashed = [call.args[0] for call in digest.call_args_list]
                    if pin:
                        temporary, published = hashed
                        self.assertEqual(temporary.parent.parent, root)
                        self.assertEqual(published, destination)
                    else:
                        self.assertEqual(hashed, [destination])
                    self.assertEqual(destination.read_bytes(), content)
                    self.assertEqual(list(root.glob(".zig-download.*")), [])
                    with patch("urllib.request.urlopen") as open_url:
                        self.assertEqual(tools.download(url, destination, pin), expected)
                    open_url.assert_not_called()

    def test_offline_corrupt_cached_archive_fails_without_fetching_again(self):
        with tempfile.TemporaryDirectory() as directory:
            destination = Path(directory) / "cached"
            content = b"existing unexpected bytes"
            destination.write_bytes(content)
            expected = hashlib.sha256(b"pinned bytes").hexdigest()
            actual = hashlib.sha256(content).hexdigest()
            with patch("urllib.request.urlopen") as open_url:
                with self.assertRaises(RuntimeError) as raised:
                    tools.download("file:///unused", destination, expected, offline=True)
            open_url.assert_not_called()
            self.assertEqual(str(raised.exception), f"{destination}: SHA256 mismatch: {actual}")
            self.assertEqual(destination.read_bytes(), content)

    def test_download_still_verifies_destination_after_rename(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.write_bytes(b"pinned contents")
            destination = root / "archive"
            expected = hashlib.sha256(source.read_bytes()).hexdigest()
            changed = b"synthetic replacement contents"
            actual = hashlib.sha256(changed).hexdigest()
            replace = Path.replace

            def change_destination(path, target):
                self.assertEqual(path.parent.parent, root)
                self.assertNotEqual(path, destination)
                self.assertEqual(target, destination)
                output = replace(path, target)
                output.write_bytes(changed)
                return output

            with patch.object(Path, "replace", change_destination):
                with self.assertRaises(RuntimeError) as raised:
                    tools.download(source.as_uri(), destination, expected)
            self.assertEqual(str(raised.exception), f"{destination}: SHA256 mismatch: {actual}")
            self.assertEqual(sorted(root.iterdir()), sorted([source, destination]))
            self.assertEqual(destination.read_bytes(), changed)

    def test_receipt_invalidates_when_a_verified_cache_file_changes(self):
        with tempfile.TemporaryDirectory() as directory:
            cached = Path(directory) / "cached-package"
            cached.write_bytes(b"verified content")
            specification = {"version": "fixture"}
            receipt = {"specification": specification, "files": {str(cached): tools.fingerprint(cached)}}
            self.assertTrue(tools.receipt_valid(receipt, specification))
            stamp = cached.stat()
            restored = cached.with_name("restored-package")
            restored.write_bytes(b"restored content")
            self.assertEqual(restored.stat().st_size, stamp.st_size)
            os.utime(restored, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            restored.replace(cached)
            self.assertEqual(cached.stat().st_mtime_ns, stamp.st_mtime_ns)
            self.assertFalse(tools.receipt_valid(receipt, specification))
            receipt["files"][str(cached)] = tools.fingerprint(cached)
            self.assertTrue(tools.receipt_valid(receipt, specification))
            cached.write_bytes(b"changed content length")
            self.assertFalse(tools.receipt_valid(receipt, specification))
            cached.unlink()
            self.assertFalse(tools.receipt_valid(receipt, specification))

    def warm_toolchain(self, root, zig, environment):
        zig.parent.mkdir(parents=True, exist_ok=True)
        zig.write_text(f"#!/bin/sh\n[ \"$1\" = version ] || exit 19\nprintf '%s\\n' {tools.ZIG_VERSION!r}\n")
        zig.chmod(0o755)
        report = root / "build/tools/ghostty-toolchain.json"
        report.parent.mkdir(parents=True, exist_ok=True)
        specification = {
            "zig": str(zig), "version": tools.ZIG_VERSION, "packages": tools.PACKAGES,
            "input_layout": "transient-flat-v1",
            "cache_context": {
                key: environment.get(key)
                for key in ("ZIG_GLOBAL_CACHE_DIR", "ZIG_LOCAL_PKG_DIR", "XDG_CACHE_HOME", "HOME")
            },
        }
        report.write_text(json.dumps({
            "specification": specification,
            "files": {str(zig): tools.fingerprint(zig)},
        }))

    def test_failed_receipt_write_keeps_a_reusable_verified_earlier_context(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(tools, "PACKAGES", []):
            root = Path(directory).resolve()
            zig = root / "zig"
            zig.touch()
            environment = {"ZIG": str(zig)}
            report = root / "build/tools/ghostty-toolchain.json"
            write = Path.write_text

            def interrupted(path, data):
                write(path, data[:6])
                raise OSError("receipt interrupted")

            cache = f".global_cache_dir = {json.dumps(str(root / 'cache'))},"
            responses = [tools.ZIG_VERSION, cache, tools.ZIG_VERSION, cache, tools.ZIG_VERSION]
            with patch.object(tools, "_zig_stdout", side_effect=responses):
                tools.prepare(root, environment)
                old = report.read_bytes()
                with patch.object(Path, "write_text", interrupted), self.assertRaisesRegex(OSError, "interrupted"):
                    tools.prepare(root, {**environment, "HOME": str(root / "other")})
                self.assertEqual(report.read_bytes(), old)
                self.assertEqual(tools.prepare(root, environment), environment)

    def test_malformed_receipt_is_rebuilt_then_reused(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(tools, "PACKAGES", []):
            root = Path(directory).resolve()
            zig = root / "bin/zig"
            environment = {"ZIG": str(zig)}
            self.warm_toolchain(root, zig, environment)
            report = root / "build/tools/ghostty-toolchain.json"
            original = json.loads(report.read_text())
            for broken in ([], {**original, "files": ["legacy fingerprint list"]}):
                with self.subTest(broken=broken):
                    report.write_text(json.dumps(broken))
                    replies = [
                        SimpleNamespace(stdout=tools.ZIG_VERSION),
                        SimpleNamespace(stdout=f".global_cache_dir = {json.dumps(str(root / 'cache'))},"),
                        SimpleNamespace(stdout=tools.ZIG_VERSION),
                    ]
                    with patch.object(tools.subprocess, "run", side_effect=replies) as command, \
                         patch.object(tools, "download") as download:
                        self.assertEqual(tools.prepare(root, environment), environment)
                        self.assertEqual(tools.prepare(root, environment), environment)
                    self.assertEqual([call.args[0][1] for call in command.call_args_list],
                                     ["version", "env", "version"])
                    download.assert_not_called()
                    self.assertEqual(json.loads(report.read_text())["files"], original["files"])

    def test_zig_metadata_timeout_releases_prepare_lock_without_fallback(self):
        import fcntl
        import subprocess
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            zig = root / "zig-fixture"
            zig.write_text(
                "#!/usr/bin/env python3\n"
                "import os, sys, time\n"
                "if os.environ.get('ZIG_FIXTURE_DELAY') == sys.argv[1]: time.sleep(1)\n"
                f"print(os.environ.get('ZIG_FIXTURE_VERSION', {tools.ZIG_VERSION!r}))\n"
            )
            zig.chmod(0o755)
            env = {**os.environ, "ZIG": str(zig)}
            env.pop("ZIG_FIXTURE_VERSION", None)
            with patch.object(tools, "_ZIG_METADATA_TIMEOUT", 0.25, create=True), \
                 patch.object(tools, "download", side_effect=AssertionError("unexpected fallback")):
                with self.assertRaisesRegex(RuntimeError, "Zig version timed out") as timed_out:
                    tools.prepare(root, {**env, "ZIG_FIXTURE_DELAY": "version"})
                self.assertIsInstance(timed_out.exception.__cause__, subprocess.TimeoutExpired)
                with self.assertRaisesRegex(RuntimeError, "Zig env timed out"):
                    tools._zig_stdout(str(zig), {**env, "ZIG_FIXTURE_DELAY": "env"}, "env")
            with (root / "build/tools/.ghostty-setup.lock").open("rb") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            env.pop("ZIG_FIXTURE_DELAY", None)
            self.assertEqual(tools._zig_stdout(str(zig), env, "version").strip(), tools.ZIG_VERSION)
            with patch.object(tools, "download", side_effect=AssertionError("unexpected fallback")):
                with self.assertRaisesRegex(RuntimeError, "ZIG must be version"):
                    tools.prepare(root, {**env, "ZIG_FIXTURE_VERSION": "0.16.0"})

    def test_already_absolute_candidate_needs_one_version_process(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            zig = root / "bin/zig"
            environment = {"PATH": str(zig.parent)}
            self.warm_toolchain(root, zig, environment)
            for selection in ({}, {"ZIG": str(zig)}):
                with self.subTest(explicit=bool(selection)), \
                     patch.object(tools, "_zig_stdout", wraps=tools._zig_stdout) as version:
                    prepared = tools.prepare(root, environment | selection)
                    self.assertEqual(prepared["ZIG"], str(zig))
                self.assertEqual([call.args[0] for call in version.call_args_list], [str(zig)])

    def mock_zig_fetch(self, cache, member):
        def run(args, **_):
            if args[1] == "version":
                return SimpleNamespace(stdout=tools.ZIG_VERSION)
            if args[1] == "env":
                return SimpleNamespace(stdout=f".global_cache_dir = {json.dumps(str(cache))},")
            self.assertEqual(args[1], "fetch")
            with tarfile.open(args[2]) as archive:
                payload = archive.extractfile(member).read()
            tag = hashlib.sha256(payload).hexdigest()
            cached = cache / "p" / f"{tag}.tar.gz"
            cached.parent.mkdir(parents=True, exist_ok=True)
            cached.write_bytes(payload)
            return SimpleNamespace(stdout=tag)

        return patch.object(tools.subprocess, "run", side_effect=run)

    def test_restored_raw_archive_cannot_inherit_an_old_flat_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            zig = root / "zig"
            zig.touch()
            env = {"ZIG": str(zig)}
            cache = root / "cache"
            source = root / "fixture.tar.gz"

            def pack(path, payload):
                with tarfile.open(path, "w:gz") as archive:
                    info = tarfile.TarInfo("pkg/input")
                    info.size = len(payload)
                    archive.addfile(info, io.BytesIO(payload))

            pack(source, b"first")
            expected = hashlib.sha256(b"first").hexdigest()

            with (patch.object(tools, "PACKAGES", [("fixture", source.as_uri(), expected)]),
                  self.mock_zig_fetch(cache, "input")):
                tools.prepare(root, env)
                report = root / "build/tools/ghostty-toolchain.json"
                original = report.read_bytes()
                raw, = (root / "build/tools/ghostty-deps").rglob("fixture.tar.gz")
                flat = raw.with_name("fixture-flat.tar.gz")
                self.assertFalse(flat.exists())
                # Simulate a stale normalized file from an older interrupted
                # run, followed by an ordinary raw input replacement.
                tools.flatten_archive(raw, flat)
                pack(raw, b"changed source payload")
                with self.assertRaisesRegex(RuntimeError, "expected Zig hash"):
                    tools.prepare(root, env)
                self.assertEqual(report.read_bytes(), original)
                self.assertFalse(flat.exists())
                self.assertTrue(raw.is_file())
                raw.write_bytes(source.read_bytes())
                tools.prepare(root, env)
                self.assertFalse(flat.exists())
                with patch.object(tools, "flatten_archive", side_effect=AssertionError("unexpected warm work")):
                    tools.prepare(root, env)

    def test_symlink_candidate_still_validates_the_selected_absolute_binary(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            zig = root / "bin/zig"
            alias = root / "configured-zig"
            environment = {"ZIG": str(alias)}
            self.warm_toolchain(root, zig, environment)
            alias.symlink_to(zig.relative_to(root))
            with patch.object(tools, "_zig_stdout", wraps=tools._zig_stdout) as version:
                prepared = tools.prepare(root, environment)
            self.assertEqual(prepared["ZIG"], str(zig))
            self.assertEqual([call.args[0] for call in version.call_args_list], [str(alias), str(zig)])
            with patch.object(tools, "_zig_stdout", side_effect=[tools.ZIG_VERSION, "0.16.0"]):
                with self.assertRaisesRegex(RuntimeError, "Expected Zig 0.17.0"):
                    tools.prepare(root, environment)

    def test_incompatible_path_tool_rechecks_the_download_fallback_version(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            discovered = root / "bin/zig"
            discovered.parent.mkdir()
            discovered.touch(mode=0o755)
            fallback = root / f"build/tools/zig-x86_64-linux-{tools.ZIG_VERSION}/zig"
            environment = {"PATH": str(discovered.parent)}
            self.warm_toolchain(root, fallback, environment)
            with (
                patch.object(tools.platform, "system", return_value="Linux"),
                patch.object(tools.platform, "machine", return_value="x86_64"),
                patch.object(tools, "download") as download,
                patch.object(tools, "_zig_stdout", side_effect=["0.16.0", "0.16.0"]) as version,
            ):
                with self.assertRaisesRegex(RuntimeError, "Expected Zig 0.17.0"):
                    tools.prepare(root, environment)
            download.assert_called_once_with(
                tools.ZIG_URL, fallback.parent.with_name(f"{fallback.parent.name}.tar.xz"), tools.ZIG_SHA256,
            )
            self.assertEqual(
                [call.args[0] for call in version.call_args_list],
                [str(discovered), str(fallback)],
            )

    def test_receipt_tracks_absolute_cache_paths_and_relative_override_context(self):
        for relative in (False, True):
            with self.subTest(relative=relative), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                outside = root / "elsewhere"
                outside.mkdir()
                zig = root / "zig"
                zig.touch()
                source = root / "source.tar.gz"
                with tarfile.open(source, "w:gz") as archive:
                    archive.addfile(tarfile.TarInfo("package/empty"))

                name, tag = "fixture", "fixture-package-hash"
                package = f"{tag}.tar.gz"
                environment = {"ZIG": str(zig), "ZIG_GLOBAL_CACHE_DIR": (
                    "cache" if relative else str(root / "cache")
                )}
                fetches = []

                def zig_command(args, *, env, **_):
                    if args[1] == "version":
                        return SimpleNamespace(stdout=tools.ZIG_VERSION)
                    cache = Path(env["ZIG_GLOBAL_CACHE_DIR"]).absolute()
                    if args[1] == "env":
                        # Real Zig reports the relative spelling when the
                        # absolute cache is inside the command's cwd.
                        spelling = cache.relative_to(Path.cwd()) if cache.is_relative_to(Path.cwd()) else cache
                        return SimpleNamespace(stdout=f".global_cache_dir = {json.dumps(str(spelling))},")
                    self.assertEqual(args[1], "fetch")
                    cached = cache / "p" / package
                    cached.parent.mkdir(parents=True, exist_ok=True)
                    cached.write_bytes(b"verified package")
                    fetches.append(cached)
                    return SimpleNamespace(stdout=tag)

                tool_root = root / "tool-root"
                with (
                    patch.object(tools, "PACKAGES", [(name, source.as_uri(), tag)]),
                    patch.object(tools.subprocess, "run", side_effect=zig_command),
                ):
                    inside = root / "cache/p" / package
                    current = (outside / "cache/p" / package) if relative else inside
                    with chdir(root):
                        tools.prepare(tool_root, environment)
                    self.assertEqual(fetches, [inside])
                    with chdir(outside):
                        tools.prepare(tool_root, environment)
                        expected = [inside, current] if relative else [inside]
                        self.assertEqual(fetches, expected)
                        self.assertEqual(inside.read_bytes(), b"verified package")
                        current.write_bytes(b"modified payload")
                        tools.prepare(tool_root, environment)
                        self.assertEqual(fetches, [*expected, current])
                        self.assertEqual(current.read_bytes(), b"verified package")

    def test_updated_package_pin_does_not_reuse_previous_archive_by_name(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            zig = root / "zig"
            zig.touch()
            env = {"ZIG": str(zig)}
            cache = root / "cache"
            package = "same-name"
            pins = []
            digests = {}
            # The mirror has identical Zig content but different archive metadata.
            for label, version in (("one", b"first"), ("two", b"second"), ("mirror", b"first")):
                source = root / f"{label}.tar.gz"
                with tarfile.open(source, "w:gz") as archive:
                    entry = tarfile.TarInfo("project/file")
                    entry.size = len(version)
                    entry.mtime = len(pins)
                    archive.addfile(entry, io.BytesIO(version))
                digests[source.as_uri()] = hashlib.sha256(source.read_bytes()).hexdigest()
                pins.append((package, source.as_uri(), hashlib.sha256(version).hexdigest()))

            with self.mock_zig_fetch(cache, "file"):
                for pin in [*pins, pins[0]]:
                    with patch.object(tools, "PACKAGES", [pin]):
                        tools.prepare(root, env)
                    report = json.loads((root / "build/tools/ghostty-toolchain.json").read_text())
                    self.assertEqual(report["packages"][0]["zig_hash"], pin[2])
                    self.assertEqual(report["packages"][0]["url"], pin[1])
                    self.assertEqual(report["packages"][0]["sha256"], digests[pin[1]])

    def test_explicit_toolchain_is_authoritative(self):
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(tools, "_zig_stdout", return_value="0.16.0"),
            patch.object(tools, "download") as download,
        ):
            with self.assertRaisesRegex(RuntimeError, "ZIG must be version 0.17.0"):
                tools.prepare(Path(directory), {"ZIG": "/custom/zig"})
            download.assert_not_called()


if __name__ == "__main__":
    unittest.main()

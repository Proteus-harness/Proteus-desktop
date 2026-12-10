"""A partial fallback installation is not a ready Zig distribution."""
import hashlib
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import terminal_toolchain as tools


class ZigExtractionTests(unittest.TestCase):
    def test_retry_finishes_archive_after_executable_already_exists(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            folder = root / "build/tools"
            folder.mkdir(parents=True)
            prefix = f"zig-x86_64-linux-{tools.ZIG_VERSION}"
            archive = folder / f"{prefix}.tar.xz"
            exe = f"{prefix}/zig"
            lib = f"{prefix}/lib/std/std.zig"
            fake = (f'#!/bin/sh\ncase "$1" in\nversion) echo {tools.ZIG_VERSION};;\n'
                    'env) test -f "${0%/*}/lib/std/std.zig" || exit 77\n'
                    'echo \'.global_cache_dir = "fixture-cache",\';;\nesac\n').encode()
            with tarfile.open(archive, "w:xz") as bundle:
                for name, data, mode in ((lib, b"fixture", 0o644), (exe, fake, 0o755)):
                    member = tarfile.TarInfo(name)
                    member.size, member.mode = len(data), mode
                    bundle.addfile(member, io.BytesIO(data))

            extract = tarfile.TarFile.extractall
            def interrupt(bundle, path, *, filter):
                extract(bundle, path, members=[bundle.getmember(lib)], filter=filter)
                # tar initially creates the regular file, then writes its data,
                # then sets its final mode. Interrupt during the write.
                (Path(path) / exe).write_bytes(bundle.extractfile(exe).read(5))
                raise InterruptedError("fixture: incomplete binary")

            with patch.object(tools, "ZIG_SHA256", hashlib.sha256(archive.read_bytes()).hexdigest()), \
                    patch.object(tools, "PACKAGES", []), \
                    patch.object(tools.platform, "system", return_value="Linux"), \
                    patch.object(tools.platform, "machine", return_value="x86_64"):
                env = {"PATH": str(root / "empty")}
                with patch.object(tarfile.TarFile, "extractall", interrupt), self.assertRaises(InterruptedError):
                    tools.prepare(root, env)
                self.assertTrue((folder / exe).is_file())
                self.assertEqual((folder / exe).read_bytes(), fake[:5])
                self.assertEqual(tools.prepare(root, env)["ZIG"], str(folder / exe))
                self.assertEqual((folder / exe).read_bytes(), fake)
                self.assertEqual((folder / lib).read_bytes(), b"fixture")
                with patch.object(tarfile, "open", side_effect=AssertionError("warm extraction repeated")):
                    self.assertEqual(tools.prepare(root, env)["ZIG"], str(folder / exe))

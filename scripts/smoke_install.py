"""Install both release packages without touching the runner's profile or GitHub."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from install import asset_name, reports_version, require


def check(release, version, cli):
    with tempfile.TemporaryDirectory(prefix="Proteus install ") as home:
        env = {"HOME": home, "PATH": os.environ["PATH"], "LANG": "C.UTF-8"}
        prefix = Path(home) / ".local"
        binary = prefix / "bin/proteus"
        current = prefix / "share/proteus/current"
        archive = release / asset_name(version, cli)
        args = ["--archive", archive]
        if cli:
            args.append("--cli")

        def run(*argv):
            return subprocess.check_output(argv, env=env, text=True, timeout=120)

        run(sys.executable, release / "install.py", *args)
        require(reports_version(run(binary, "--version"), version), "Core version mismatch")
        require((current / "share/install.py").read_bytes() == (release / "install.py").read_bytes(),
                "Installed updater differs from the release")
        run(binary, "tui", "--help")
        run(binary, "update", "--version", version, "--check")
        run(binary, "update", "--archive", archive)
        require(len(list((current.parent / "versions").iterdir())) == 1, "Duplicate installation")
        if cli:
            for path in ("bin/proteus-native", "share/extensions", "share/icons"):
                require(not (current / path).exists(), f"Unexpected Desktop files in CLI: {path}")
        else:
            require(reports_version(run(prefix / "bin/proteus-native", "--version"), version),
                    "Desktop version mismatch")
            require((prefix / "share/applications/dev.proteus.native.desktop").is_file(), "No shortcut")
        print(f"PASS: installed {archive.name}")


if __name__ == "__main__":
    release = Path(sys.argv[1]).resolve()
    version = json.loads((release / "release-sources.json").read_text())["version"]
    for cli in (False, True):
        check(release, version, cli)

"""Build one local, model-free process package from the selected Git tree."""
from hashlib import sha256
import json
from pathlib import Path
from zipfile import ZipFile, ZipInfo

entry, = json.loads(Path("proteus-catalog.json").read_bytes())["entries"]
version = entry["version"]
command = "bin/gate"
worker = Path("gated_workflow.py").read_bytes().replace(b"@VERSION@", version.encode())
manifest = {
    "id": entry["id"], "version": version, "command": [command],
    "exports": {"workflow": ["incompatible" if version == "3" else "gate"]},
    "sha256": sha256(worker).hexdigest(),
}
with ZipFile(entry["source"]["artifact"], "w") as package:
    program = ZipInfo(command)
    program.external_attr = 0o100755 << 16
    package.writestr(program, worker)
    package.writestr(f"share/modules/{entry['id']}/module.json", json.dumps(manifest))

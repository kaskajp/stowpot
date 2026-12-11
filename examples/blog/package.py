#!/usr/bin/env python3
"""Build a downloadable blog project with an npm dependency on Stowpot."""

import argparse
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

BLOG = Path(__file__).resolve().parent
ROOT = BLOG.parents[1]


def package(destination, local_sdk):
    destination.parent.mkdir(parents=True, exist_ok=True)
    manifest = json.loads((BLOG / "package.json").read_text())
    with TemporaryDirectory(dir=destination.parent) as temp:
        staging = Path(temp)
        files = {name: (BLOG / name).read_bytes() for name in ("README.md", "server.js", "site.css")}
        files["LICENSE"] = (ROOT / "LICENSE").read_bytes()
        if local_sdk:
            sdk = ROOT / "sdks/typescript"
            subprocess.run(["npm", "pack", "--pack-destination", str(staging)], cwd=sdk, check=True)
            (tarball,) = staging.glob("stowpot-client-*.tgz")
            files[tarball.name] = tarball.read_bytes()
            manifest["dependencies"]["@stowpot/client"] = f"file:./{tarball.name}"
        files["package.json"] = json.dumps(manifest, indent=2) + "\n"
        archive_path = staging / destination.name
        with ZipFile(archive_path, "w") as archive:
            for name, content in sorted(files.items()):
                entry = ZipInfo(name, date_time=(2000, 1, 1, 0, 0, 0))
                entry.external_attr = 0o644 << 16
                entry.compress_type = ZIP_DEFLATED
                archive.writestr(entry, content)
        archive_path.replace(destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--local-sdk", action="store_true", help="bundle a locally packed npm dependency for preview")
    parser.add_argument("destination", type=Path)
    arguments = parser.parse_args()
    package(arguments.destination.resolve(), arguments.local_sdk)

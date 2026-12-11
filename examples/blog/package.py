#!/usr/bin/env python3
"""Build a downloadable blog project with an npm dependency on Stowpot."""

import argparse
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

BLOG = Path(__file__).resolve().parent
ROOT = BLOG.parents[1]


def package(destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    names = ("README.md", "package.json", "server.js", "site.css")
    files = {name: (BLOG / name).read_bytes() for name in names}
    files["LICENSE"] = (ROOT / "LICENSE").read_bytes()
    with TemporaryDirectory(dir=destination.parent) as temp:
        archive_path = Path(temp) / destination.name
        with ZipFile(archive_path, "w") as archive:
            for name, content in sorted(files.items()):
                entry = ZipInfo(name, date_time=(2000, 1, 1, 0, 0, 0))
                entry.external_attr = 0o644 << 16
                entry.compress_type = ZIP_DEFLATED
                archive.writestr(entry, content)
        archive_path.replace(destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    arguments = parser.parse_args()
    package(arguments.destination.resolve())

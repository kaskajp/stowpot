#!/usr/bin/env python3
"""Build the three downloadable SDK and blog ZIPs for the Stowpot website."""

import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

ROOT = Path(__file__).resolve().parents[1]
SDK_FILES = {
    "javascript": ("README.md", "package.json", "src/index.js", "src/index.d.ts"),
    "python": ("README.md", "pyproject.toml", "stowpot/__init__.py"),
}


def write_zip(path, files):
    with ZipFile(path, "w", compression=ZIP_DEFLATED) as archive:
        for name, content in sorted(files.items()):
            entry = ZipInfo(name, date_time=(2000, 1, 1, 0, 0, 0))
            entry.compress_type = ZIP_DEFLATED
            entry.external_attr = 0o644 << 16
            archive.writestr(entry, content)


def sdk_files(language):
    path = ROOT / "sdks" / language
    return {name: (path / name).read_bytes() for name in SDK_FILES[language]}


def package(destination):
    destination.mkdir(parents=True, exist_ok=True)
    license_text = (ROOT / "LICENSE").read_bytes()
    blog = ROOT / "examples/blog"
    manifest = json.loads((blog / "package.json").read_text())
    manifest["dependencies"]["@stowpot/client"] = "file:./sdk"
    blog_files = {name: (blog / name).read_bytes() for name in ("README.md", "server.js", "site.css")}
    blog_files.update({"package.json": json.dumps(manifest, indent=2) + "\n", "LICENSE": license_text})
    blog_files.update({f"sdk/{name}": data for name, data in sdk_files("javascript").items()})
    bundles = {"stowpot-blog-starter.zip": blog_files}
    for language in SDK_FILES:
        bundles[f"stowpot-{language}-sdk.zip"] = {"LICENSE": license_text, **sdk_files(language)}
    with TemporaryDirectory(dir=destination) as staging:
        for name, files in bundles.items():
            path = Path(staging, name)
            write_zip(path, files)
            path.replace(destination / name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    package(parser.parse_args().destination)

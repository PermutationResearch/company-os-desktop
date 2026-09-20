#!/usr/bin/env python3
"""Write a deterministic gzip-compressed tar archive for one macOS app bundle."""

from __future__ import annotations

import argparse
import gzip
import os
from pathlib import Path
import tarfile


def entries(root: Path):
    yield root
    for directory, names, files in os.walk(root, topdown=True, followlinks=False):
        names.sort()
        files.sort()
        base = Path(directory)
        for name in names:
            yield base / name
        for name in files:
            yield base / name


def build(source: Path, output: Path, epoch: int) -> None:
    source = source.resolve()
    if not source.is_dir() or source.is_symlink():
        raise SystemExit(f"source must be a non-symlink app directory: {source}")
    output.parent.mkdir(parents=True, exist_ok=True)
    temporary = output.with_name(f".{output.name}.tmp")
    with temporary.open("wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=epoch, compresslevel=9) as compressed:
            with tarfile.open(fileobj=compressed, mode="w", format=tarfile.GNU_FORMAT, dereference=False) as archive:
                for path in entries(source):
                    arcname = Path(source.name) / path.relative_to(source)
                    info = archive.gettarinfo(str(path), str(arcname))
                    info.uid = 0
                    info.gid = 0
                    info.uname = ""
                    info.gname = ""
                    info.mtime = epoch
                    if info.isfile():
                        with path.open("rb") as payload:
                            archive.addfile(info, payload)
                    else:
                        archive.addfile(info)
    temporary.replace(output)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--epoch", required=True, type=int)
    args = parser.parse_args()
    if args.epoch < 0:
        raise SystemExit("epoch must be non-negative")
    build(args.source, args.output, args.epoch)


if __name__ == "__main__":
    main()

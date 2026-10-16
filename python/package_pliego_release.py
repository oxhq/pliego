#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Canonically archive an already staged Pliego runtime, without building it.

Identical payloads produce identical archives with the same Python/zlib toolchain.
This does not claim reproducible native builds or byte identity across zlib versions.
Failures after output creation leave that exclusive partial file for diagnosis.
"""

import argparse
from collections.abc import Iterator
from contextlib import contextmanager
import gzip
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import sys
import tarfile
from typing import BinaryIO
import zipfile

from check_pliego_release_archive import BUNDLES, COMMON_FILES, MOZANGLE_FILES, ZLIB_FILES


def _stamp(value: os.stat_result) -> tuple[int, ...]:
    # Windows lstat/fstat ctime semantics differ on newer Python; birthtime agrees.
    changed = getattr(value, "st_birthtime_ns", value.st_ctime_ns) if os.name == "nt" else value.st_ctime_ns
    # Windows path stat derives executable bits from the suffix; fd stat cannot.
    mode = value.st_mode & ~0o111 if os.name == "nt" else value.st_mode
    return (
        value.st_dev, value.st_ino, mode, value.st_size, value.st_mtime_ns, changed,
        getattr(value, "st_file_attributes", 0),
    )


def _is_link(value: os.stat_result) -> bool:
    return stat.S_ISLNK(value.st_mode) or bool(
        getattr(value, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    )


def _plain_directory_path(path: Path) -> None:
    for parent in reversed((path, *path.parents)):
        value = parent.lstat()
        if _is_link(value) or not stat.S_ISDIR(value.st_mode):
            raise ValueError(f"symlink, reparse point or non-directory ancestor: {parent}")


def _inventory(source: Path, bundle: str) -> list[tuple[str, os.stat_result]]:
    expected = set(COMMON_FILES)
    expected.add("pliego.exe" if bundle.startswith("windows-") else "pliego")
    if bundle.startswith("windows-"):
        expected.update(("libEGL.dll", "libGLESv2.dll", *MOZANGLE_FILES, *ZLIB_FILES))
    directories = {
        str(parent) for name in expected for parent in PurePosixPath(name).parents if str(parent) != "."
    }
    files: dict[str, os.stat_result] = {}
    folded: set[str] = set()

    def visit(directory: Path) -> None:
        with os.scandir(directory) as entries:
            for entry in entries:
                path = directory / entry.name
                name = path.relative_to(source).as_posix()
                if "\\" in name or ":" in name or name.casefold() in folded:
                    raise ValueError(f"unsafe or colliding source path: {name}")
                folded.add(name.casefold())
                value = path.lstat()
                if _is_link(value):
                    raise ValueError(f"symlink or reparse point: {name}")
                if not path.resolve(strict=True).is_relative_to(source):
                    raise ValueError(f"source path escapes bundle: {name}")
                if stat.S_ISDIR(value.st_mode) and name in directories:
                    visit(path)
                elif stat.S_ISREG(value.st_mode) and name in expected:
                    files[name] = value
                else:
                    raise ValueError(f"unexpected or nonregular source entry: {name}")

    visit(source)
    if missing := expected - files.keys():
        raise ValueError("missing runtime files: " + ", ".join(sorted(missing)))
    return sorted(files.items())


@contextmanager
def _source_stream(path: Path, before: os.stat_result) -> Iterator[BinaryIO]:
    if _stamp(path.lstat()) != _stamp(before):
        raise ValueError(f"source changed before reading: {path}")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0)
    with os.fdopen(os.open(path, flags), "rb") as stream:
        opened = os.fstat(stream.fileno())
        if _stamp(opened) != _stamp(before):
            raise ValueError(f"opened source differs: {path}")
        yield stream
        if _stamp(os.fstat(stream.fileno())) != _stamp(before):
            raise ValueError(f"source changed during reading: {path}")
    if _stamp(path.lstat()) != _stamp(before):
        raise ValueError(f"source changed after reading: {path}")


def _tar_member(name: str, value: os.stat_result, executable: str) -> tarfile.TarInfo:
    member = tarfile.TarInfo(name)
    member.size = value.st_size
    member.mode = 0o755 if PurePosixPath(name).name == executable else 0o644
    member.mtime = member.uid = member.gid = 0
    member.uname = member.gname = ""
    return member


def package_release(source: Path, archive: Path, *, bundle: str, version: str) -> None:
    if bundle not in BUNDLES or not re.fullmatch(r"[0-9A-Za-z][0-9A-Za-z.+-]*", version):
        raise ValueError("unsupported bundle or unsafe release version")
    if ".." in source.parts or ".." in archive.parts:
        raise ValueError("source and output paths must be direct, without '..'")
    source = Path(os.path.abspath(source))
    archive = Path(os.path.abspath(archive))
    root = f"pliego-{version}-{bundle}"
    extension = ".zip" if bundle.startswith("windows-") else ".tar.gz"
    if source.name != root or archive.name != root + extension:
        raise ValueError("source root or archive basename does not match version and bundle")
    _plain_directory_path(source)
    _plain_directory_path(archive.parent)
    if archive.is_relative_to(source):
        raise ValueError("archive output must be outside the source bundle")
    if os.path.lexists(archive):
        raise FileExistsError(f"archive output already exists: {archive}")
    files = _inventory(source, bundle)
    executable = "pliego.exe" if bundle.startswith("windows-") else "pliego"
    if not bundle.startswith("windows-"):
        # Validate USTAR name/size encodability before creating any output.
        for name, value in files:
            _tar_member(f"{root}/{name}", value, executable).tobuf(format=tarfile.USTAR_FORMAT)
    with archive.open("xb") as output:
        if bundle.startswith("windows-"):
            with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as target:
                for name, value in files:
                    member = zipfile.ZipInfo(f"{root}/{name}", date_time=(1980, 1, 1, 0, 0, 0))
                    mode = 0o755 if name == executable else 0o644
                    member.create_system = 3
                    member.external_attr = (stat.S_IFREG | mode) << 16
                    member.compress_type = zipfile.ZIP_DEFLATED
                    member.file_size = value.st_size
                    # ZipInfo exposes this publicly only in Python 3.13; CI also uses 3.11.
                    member._compresslevel = 9
                    with _source_stream(source / name, value) as stream, target.open(member, "w") as sink:
                        shutil.copyfileobj(stream, sink, length=1024 * 1024)
        else:
            with gzip.GzipFile(fileobj=output, mode="wb", filename="", mtime=0, compresslevel=9) as compressed:
                with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as target:
                    for name, value in files:
                        member = _tar_member(f"{root}/{name}", value, executable)
                        with _source_stream(source / name, value) as stream:
                            target.addfile(member, stream)
        for name, value in files:
            if _stamp((source / name).lstat()) != _stamp(value):
                raise ValueError(f"source changed before archive completion: {name}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--bundle", choices=BUNDLES, required=True)
    parser.add_argument("--version", required=True)
    args = parser.parse_args()
    try:
        package_release(args.source, args.archive, bundle=args.bundle, version=args.version)
    except (OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print(f"packaged {args.archive}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

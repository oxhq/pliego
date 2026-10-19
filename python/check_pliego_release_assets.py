#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Check a local release set against explicit pins without extracting or executing it.

The caller supplies the expected manifest digest and VERSION.txt identity through
a separately trusted channel. Matching these inputs proves local byte integrity
and the existing archive contract, not publisher authenticity or build provenance.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
from typing import Any

from check_pliego_release_archive import BUNDLES, COMMON_FILES, MOZANGLE_FILES, ZLIB_FILES, check_archive


MANIFEST_LIMIT = 1024 * 1024
SIDECAR_LIMIT = 4096
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?")


def _is_link(row: os.stat_result) -> bool:
    return stat.S_ISLNK(row.st_mode) or bool(getattr(row, "st_file_attributes", 0) & 0x400)


def _stamp(row: os.stat_result) -> tuple[int, ...]:
    # Match the existing packager's Windows path/fd identity policy: ctime may
    # mean different things, and only path stat derives executable bits by suffix.
    changed = getattr(row, "st_birthtime_ns", row.st_ctime_ns) if os.name == "nt" else row.st_ctime_ns
    mode = row.st_mode & ~0o111 if os.name == "nt" else row.st_mode
    return (row.st_dev, row.st_ino, mode, row.st_nlink, row.st_size, row.st_mtime_ns, changed,
            getattr(row, "st_file_attributes", 0))


def _regular(path: Path) -> os.stat_result:
    row = path.lstat()
    if _is_link(row) or not stat.S_ISREG(row.st_mode):
        raise ValueError(f"release input must be a regular file, not a symlink or reparse point: {path.name}")
    return row


def _unchanged(path: Path, before: os.stat_result) -> None:
    if _stamp(_regular(path)) != _stamp(before):
        raise ValueError(f"release input changed during verification: {path.name}")


def _read(path: Path, limit: int) -> tuple[bytes, os.stat_result]:
    before = _regular(path)
    if before.st_size > limit:
        raise ValueError(f"release metadata exceeds its size bound: {path.name}")
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
    with os.fdopen(os.open(path, flags), "rb") as stream:
        if _stamp(os.fstat(stream.fileno())) != _stamp(before):
            raise ValueError(f"release input changed while opening: {path.name}")
        raw = stream.read(limit + 1)
        if len(raw) != before.st_size or _stamp(os.fstat(stream.fileno())) != _stamp(before):
            raise ValueError(f"release input changed while reading: {path.name}")
    _unchanged(path, before)
    return raw, before


def _archive_digest(path: Path, expected_bytes: int) -> tuple[str, os.stat_result]:
    before = _regular(path)
    if before.st_size != expected_bytes:
        raise ValueError(f"archive size differs from the manifest: {path.name}")
    digest = hashlib.sha256()
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
    with os.fdopen(os.open(path, flags), "rb") as stream:
        if _stamp(os.fstat(stream.fileno())) != _stamp(before):
            raise ValueError(f"archive changed while opening: {path.name}")
        remaining = expected_bytes
        while remaining:
            chunk = stream.read(min(1024 * 1024, remaining))
            if not chunk:
                raise ValueError(f"archive was truncated during verification: {path.name}")
            digest.update(chunk)
            remaining -= len(chunk)
        if stream.read(1) or _stamp(os.fstat(stream.fileno())) != _stamp(before):
            raise ValueError(f"archive changed while hashing: {path.name}")
    _unchanged(path, before)
    return digest.hexdigest(), before


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON member: {key}")
        result[key] = value
    return result


def _files(bundle: str) -> list[str]:
    files = set(COMMON_FILES) | {"pliego.exe" if bundle.startswith("windows-") else "pliego"}
    if bundle.startswith("windows-"):
        files.update(("libEGL.dll", "libGLESv2.dll", *MOZANGLE_FILES, *ZLIB_FILES))
    return sorted(files)


def verify_release_assets(
    root: Path,
    *,
    manifest_sha256: str,
    version: str,
    servo_version: str,
    git_sha: str,
    servo_base_sha: str,
    repository_url: str = "https://github.com/oxhq/pliego",
) -> dict[str, Any]:
    """Read the existing nine-file release contract; write nothing and run no binary."""
    if re.fullmatch(r"[0-9a-f]{64}", manifest_sha256) is None:
        raise ValueError("expected manifest SHA-256 must be 64 lowercase hexadecimal characters")
    if VERSION.fullmatch(version) is None or VERSION.fullmatch(servo_version) is None:
        raise ValueError("expected Pliego and Servo versions must be exact version tokens")
    if re.fullmatch(r"[0-9a-f]{4,40}", git_sha) is None:
        raise ValueError("expected Git revision must be the exact 4-40 character token in VERSION.txt")
    if re.fullmatch(r"[0-9a-f]{40}", servo_base_sha) is None:
        raise ValueError("expected Servo base must be an exact 40-character SHA")
    root = Path(root)
    root_row = root.lstat()
    if _is_link(root_row) or not stat.S_ISDIR(root_row.st_mode):
        raise ValueError("release root must be a directory, not a symlink or reparse point")
    root = root.resolve(strict=True)
    manifest_path = root / "runtimes.json"
    raw, manifest_row = _read(manifest_path, MANIFEST_LIMIT)
    if hashlib.sha256(raw).hexdigest() != manifest_sha256:
        raise ValueError("manifest SHA-256 differs from the caller-supplied pin")
    manifest = json.loads(raw, object_pairs_hook=_unique_object)
    if (not isinstance(manifest, dict)
            or set(manifest) != {"schema", "version", "api", "release_ready", "assets"}
            or type(manifest["schema"]) is not int or manifest["schema"] != 1
            or manifest["version"] != version or type(manifest["api"]) is not int or manifest["api"] != 2
            or type(manifest["release_ready"]) is not bool):
        raise ValueError("runtime manifest does not match the exact release contract and version")
    if not manifest["release_ready"]:
        raise ValueError("runtime manifest is not finalized; this checker cannot promote it")
    assets = manifest["assets"]
    if not isinstance(assets, dict) or tuple(assets) != BUNDLES:
        raise ValueError("runtime manifest must contain the exact ordered four-platform inventory")

    names = {"runtimes.json"}
    for bundle in BUNDLES:
        asset = assets[bundle]
        if (not isinstance(asset, dict) or set(asset) != {"bytes", "sha256", "files"}
                or type(asset["bytes"]) is not int or asset["bytes"] < 1
                or not isinstance(asset["sha256"], str) or re.fullmatch(r"[0-9a-f]{64}", asset["sha256"]) is None):
            raise ValueError(f"invalid release asset pins: {bundle}")
        if asset["files"] != _files(bundle):
            raise ValueError(f"manifest file inventory differs from the canonical archive contract: {bundle}")
        name = f"pliego-{version}-{bundle}" + (".zip" if bundle.startswith("windows-") else ".tar.gz")
        names.update((name, name + ".sha256"))
    if {path.name for path in root.iterdir()} != names:
        raise ValueError("local release asset set differs from four archives, four sidecars and runtimes.json")

    observed = {manifest_path: manifest_row}
    verified: dict[str, Any] = {}
    for bundle in BUNDLES:
        asset = assets[bundle]
        name = f"pliego-{version}-{bundle}" + (".zip" if bundle.startswith("windows-") else ".tar.gz")
        archive = root / name
        digest, observed[archive] = _archive_digest(archive, asset["bytes"])
        if digest != asset["sha256"]:
            raise ValueError(f"archive SHA-256 differs from the manifest: {name}")
        sidecar = root / (name + ".sha256")
        checksum, observed[sidecar] = _read(sidecar, SIDECAR_LIMIT)
        if checksum.decode("ascii").split() != [digest, name]:
            raise ValueError(f"checksum sidecar must contain only the exact archive hash and name: {name}")
        errors = check_archive(archive, version=version, bundle=bundle, repository_url=repository_url,
                               servo_version=servo_version, git_sha=git_sha, servo_base_sha=servo_base_sha)
        if errors:
            raise ValueError(f"{name}: " + "; ".join(errors))
        verified[bundle] = {"archive": name, "bytes": asset["bytes"], "sha256": digest, "files": asset["files"]}
    for path, before in observed.items():
        _unchanged(path, before)
    if {path.name for path in root.iterdir()} != names or _stamp(root.lstat()) != _stamp(root_row):
        raise ValueError("release directory changed during verification")
    return {"schema": "pliego.release-assets-integrity.v1", "status": "passed-integrity", "version": version,
            "api": 2, "manifest_sha256": manifest_sha256, "assets": verified,
            "expected_source": {"git_sha": git_sha, "servo_version": servo_version, "servo_base_sha": servo_base_sha},
            "authenticity_verified": False, "full_source_commit_verified": False,
            "native_executed": False, "publication_authorized": False,
            "boundary": "Local hashes and canonical archive metadata only; signatures, provenance, native behavior "
                        "and release authorization are not established. A short VERSION.txt revision is not a "
                        "verified full source commit."}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release_directory", type=Path)
    parser.add_argument("--manifest-sha256", required=True, help="Expected digest from a separately trusted channel")
    parser.add_argument("--version", required=True)
    parser.add_argument("--servo-version", required=True)
    parser.add_argument("--git-sha", required=True,
                        help="Exact Git revision token recorded in VERSION.txt (may be short)")
    parser.add_argument("--servo-base-sha", required=True)
    parser.add_argument("--repository-url", default="https://github.com/oxhq/pliego")
    arguments = vars(parser.parse_args(argv))
    root = arguments.pop("release_directory")
    try:
        report = verify_release_assets(root, **arguments)
    except (OSError, ValueError, RuntimeError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

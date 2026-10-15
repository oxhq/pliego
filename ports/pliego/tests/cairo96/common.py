# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Closed portable artifact paths and receipt identity checks."""

import hashlib
import json
import stat
import subprocess
from pathlib import Path, PurePosixPath

MAX_INPUT_BYTES = 128 * 1024 * 1024


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def sha(path):
    return digest(path.read_bytes())


def load(path):
    return json.loads(path.read_bytes())


def save(path, value):
    with path.open("x", encoding="utf-8") as handle:
        json.dump(value, handle, indent=2, ensure_ascii=False)
        handle.write("\n")


def closed(root, relative):
    name = PurePosixPath(relative)
    require(
        isinstance(relative, str)
        and relative == name.as_posix()
        and not name.is_absolute()
        and name.parts
        and all(part not in (".", "..") and ":" not in part and "\\" not in part for part in name.parts),
        "artifact path must be canonical relative POSIX syntax",
    )
    path = root
    for part in name.parts:
        path = path / part
        metadata = path.lstat()
        require(
            not stat.S_ISLNK(metadata.st_mode)
            and not getattr(metadata, "st_file_attributes", 0) & 0x400,
            "artifact path contains a symlink/reparse alias",
        )
    return path


def read_file(path, expected=None):
    metadata = path.lstat()
    require(stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1, "single-link regular artifact required")
    require(metadata.st_size <= MAX_INPUT_BYTES, "artifact exceeds bounded input size")
    data = path.read_bytes()
    after = path.lstat()
    require(
        (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns)
        == (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns),
        "artifact changed while reading",
    )
    if expected is not None:
        require(len(data) == expected["bytes"] and digest(data) == expected["sha256"], "artifact descriptor mismatch")
    return data


def descriptor(root, path):
    data = read_file(path)
    return {"path": path.relative_to(root).as_posix(), "bytes": len(data), "sha256": digest(data)}


def verify_pack(root, expected_manifest_sha256):
    require(root.is_dir() and not root.is_symlink(), "plain fixture root required")
    manifest_path = root / "manifest.json"
    require(sha(manifest_path) == expected_manifest_sha256, "fixture manifest identity mismatch")
    manifest = load(manifest_path)
    require(manifest["schema"] == "pliego.cairo96-fixture-pack" and manifest["version"] == 1, "unknown fixture manifest")
    expected = {"manifest.json"}
    expected_directories = set()
    total = 0
    previous = ""
    for entry in manifest["files"]:
        require(entry["path"] > previous, "fixture inventory must be ordered and unique")
        previous = entry["path"]
        read_file(closed(root, entry["path"]), entry)
        expected.add(entry["path"])
        expected_directories.update(parent.as_posix() for parent in PurePosixPath(entry["path"]).parents if parent.as_posix() != ".")
        total += entry["bytes"]
        require(total <= MAX_INPUT_BYTES, "fixture pack exceeds 128 MiB")
    actual = {path.relative_to(root).as_posix() for path in root.rglob("*") if path.is_file()}
    require(actual == expected, "fixture pack contains an unlisted file")
    actual_directories = {path.relative_to(root).as_posix() for path in root.rglob("*") if path.is_dir()}
    require(actual_directories == expected_directories, "fixture pack contains an unlisted directory")
    for path in root.rglob("*"):
        closed(root, path.relative_to(root).as_posix())
    return manifest


def verify_case_closure(root, scene, page_count):
    """Reject even manifest-listed files outside the reduced case authority."""
    addresses = set()
    for page in scene["pages"]:
        for operation in page["operations"]:
            if operation["type"] == "text":
                address = operation["font"]["resource"]
                require(
                    address.startswith("sha256:")
                    and len(address) == 71
                    and all(character in "0123456789abcdef" for character in address[7:]),
                    "font resource must be a canonical digest address",
                )
                addresses.add(address[7:])
            else:
                require(operation["type"] in ("path", "link"), "unsupported paint resource")
    expected = {"scene.json", "document.pdf", "receipt.json"}
    expected.update(f"page-{index:04}.png" for index in range(1, page_count + 1))
    expected.update(f"resources/{address}" for address in addresses)
    actual = {path.relative_to(root).as_posix() for path in root.rglob("*") if path.is_file()}
    require(actual == expected, "case contains an unreferenced resource or extra artifact")
    directories = {path.relative_to(root).as_posix() for path in root.rglob("*") if path.is_dir()}
    require(directories == ({"resources"} if addresses else set()), "case directory closure differs")


def run(command, timeout=120):
    return subprocess.run(
        [str(value) for value in command],
        capture_output=True,
        timeout=timeout,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Prepare separately authored static RGBA8 PNGs for the installed native gate."""

import argparse
import hashlib
import json
import struct
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def encode_rgba(width, height, pixels):
    assert len(pixels) == width * height
    raw = b"".join(
        b"\0" + bytes(channel for pixel in pixels[y * width:(y + 1) * width] for channel in pixel)
        for y in range(height)
    )
    header = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.output.exists() or not args.output.parent.is_dir():
        raise RuntimeError("fixture output must be fresh with an existing parent")
    authored_bytes = (HERE / "fixture.json").read_bytes()
    authored = json.loads(authored_bytes)
    args.output.mkdir()
    (args.output / "assets").mkdir()
    assets = []
    for asset in authored["assets"]:
        data = encode_rgba(asset["width"], asset["height"], asset["rgba_pixels"])
        path = "assets/" + asset["name"]
        (args.output / path).write_bytes(data)
        assets.append({**asset, "path": path, "bytes": len(data), "sha256": digest(data)})
    manifest = {
        **authored, "schema": "pliego.png96-fixture", "assets": assets,
        "authored_fixture_sha256": digest(authored_bytes),
        "generator_sha256": digest(Path(__file__).read_bytes()),
        "encoding": {"bit_depth": 8, "color_type": 6, "interlace": 0, "chunks": ["IHDR", "IDAT", "IEND"]},
    }
    data = (json.dumps(manifest, indent=2) + "\n").encode()
    (args.output / "manifest.json").write_bytes(data)
    print(digest(data))


if __name__ == "__main__":
    main()

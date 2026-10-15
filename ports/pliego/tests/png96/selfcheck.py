# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Arithmetic/oracle unit checks only, not image rendering or characterization."""

import numpy as np

import check_images as check
from prepare_fixture import encode_rgba


def main():
    authored = check.load(check.HERE / "fixture.json")
    assets = {entry["name"]: {**entry, "pixels": np.array(entry["rgba_pixels"], dtype=np.uint8).reshape(entry["height"], entry["width"], 4)} for entry in authored["assets"]}
    expected, paints = check.expected_pixels(authored, assets)
    anchors = {
        (69, 69): [240, 40, 80],
        (68, 69): [244, 94, 124],
        (69, 68): [248, 148, 168],
        (68, 68): [249, 174, 189],
        (132, 72): [26, 88, 190],
        (188, 68): [255, 255, 255],
        (68, 128): [230, 20, 30],
        (144, 128): [10, 200, 40],
        (128, 144): [20, 40, 220],
        (200, 144): [240, 210, 10],
    }
    for (x, y), rgb in anchors.items():
        check.require(expected[y, x].tolist() == rgb, "independent arithmetic anchor differs")
    check.require(check.compare(expected, expected, paints)["passed"], "oracle self-identity failed")
    wrong = expected.copy()
    wrong[72, 132] = 0
    check.require(not check.compare(wrong, expected, paints)["passed"], "oracle mechanism failed to detect wrong alpha/color pixel")
    data = encode_rgba(1, 1, [[255, 0, 255, 0]])
    check.require(check.png_header(data) == (1, 1), "RGBA8 header differs")
    print("PNG96 arithmetic, orientation, alpha, coverage and oracle-mechanism checks passed; no renderer qualification")


if __name__ == "__main__":
    main()

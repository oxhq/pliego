# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Small oracle controls only: this does not execute or qualify a renderer."""

import copy
import subprocess

import numpy as np
from PIL import Image

from analytic import analytic_tile, compare_analytic, dimensions, enlargement_controls, require
from check_frozen import assess_rejection


def rejects(call):
    try:
        call()
    except (RuntimeError, TypeError, ValueError):
        return
    raise RuntimeError("invalid oracle input was accepted")


def main():
    fractional = {"size_app_units": {"width": 601, "height": 319}, "operations": []}
    require(dimensions(fractional, 1) == (11, 6), "base physical ceil differs")
    require(dimensions(fractional, 2) == (21, 11), "multiplication occurred after rounding")
    require(dimensions(fractional, 3) == (31, 16), "3x physical ceil differs")
    require(dimensions(fractional, 4) == (41, 22), "4x physical ceil differs")
    for scale in (0, 5, -1, 1.5, True, "2"):
        rejects(lambda: dimensions(fractional, scale))
    invalid = copy.deepcopy(fractional)
    invalid["size_app_units"]["width"] = 0
    rejects(lambda: dimensions(invalid, 2))
    paints = [{"rect": [-1, -.5, 11, 6], "rgba": [0, 0, 0, 255]}]
    pixels = analytic_tile(fractional, paints, 1, 0, 6)
    require(pixels[0, 0].tolist() == [0, 0, 0], "physical interior differs")
    require(pixels[0, 10].tolist() == [251, 251, 251], "right physical clip differs")
    require(pixels[5, 0].tolist() == [174, 174, 174], "bottom physical clip differs")
    require(pixels[5, 10].tolist() == [254, 254, 254], "corner clip differs")
    for scale in (1, 2, 3, 4):
        width, height = dimensions(fractional, scale)
        whole = analytic_tile(fractional, paints, scale, 0, height)
        tiled = np.concatenate([analytic_tile(fractional, paints, scale, top, min(top + 3, height))
                                for top in range(0, height, 3)])
        require(np.array_equal(whole, tiled), "tile-dependent analytic paint")
        image = Image.fromarray(whole)
        require(compare_analytic(image, fractional, paints, scale)["passed"], "equal analytic image failed")
        mutated = whole.copy()
        mutated[0, 0] = 255
        require(not compare_analytic(Image.fromarray(mutated), fractional, paints, scale)["passed"],
                "missing interior paint evaded oracle")
    # The .5px edge is fully resolved at even scales and stays fractional at 3x.
    page = {"size_app_units": {"width": 32 * 60, "height": 20 * 60}, "operations": []}
    paints = [{"rect": [3.5, 2.5, 24.5, 16.5], "rgba": [0, 0, 0, 255]}]
    base = Image.fromarray(analytic_tile(page, paints, 1, 0, 20))
    count = 0
    for scale in (2, 3, 4):
        native = Image.fromarray(analytic_tile(page, paints, scale, 0, 20 * scale))
        controls = enlargement_controls(base, native, native.copy(), page, paints, scale)
        require(all(control["discrimination_demonstrated"] for control in controls),
                "96 DPI enlargement escaped detail oracle")
        count += len(controls)
    # Source-over order and authored nearest sample are separate physical facts.
    page = {"size_app_units": {"width": 4 * 60, "height": 2 * 60}, "operations": []}
    paints = [{"rect": [0, 0, 4, 2], "rgba": [0, 0, 255, 255]},
              {"rect": [0, 0, 4, 2], "pixels": [[[255, 0, 0, 128], [0, 255, 0, 255]]]}]
    image = analytic_tile(page, paints, 2, 0, 4)
    require(image[0, 0].tolist() == [128, 0, 127], "alpha/source-over order differs")
    require(image[0, 4].tolist() == [0, 255, 0], "authored center nearest image sample differs")
    errors = {
        "scale-4-over-pixel-budget":"preview resolution exceeds per-page pixel admission limit",
        "scale-zero":"preview resolution request is not canonical version 1",
        "scale-five":"preview resolution request is not canonical version 1",
        "page-zero":"preview resolution request is not canonical version 1",
        "page-two":"preview page is outside the retained scene",
        "stale-bundle":"bundle digest mismatch",
        "scale-float":"invalid type: floating point `2.5`, expected u32 at line 1 column 111",
        "scale-boolean":"invalid type: boolean `true`, expected u32 at line 1 column 112",
        "page-boolean":"invalid type: boolean `true`, expected u32 at line 1 column 102",
        "scale-string":'invalid type: string "2", expected u32 at line 1 column 111',
        "scale-null":"invalid type: null, expected u32 at line 1 column 112",
        "unknown-field":"unknown field `unknown`, expected one of `schema`, `version`, `bundle_sha256`, `page`, `scale` at line 1 column 164",
    }
    for name, reason in errors.items():
        valid = subprocess.CompletedProcess(["fake"], 1, b"", ("pliego: PREVIEW_ERROR: " + reason + "\n").encode())
        require(assess_rejection(valid,name) == valid.stderr.decode(), "expected rejection reason failed")
        dacl = subprocess.CompletedProcess(["fake"], 1, b"", b"pliego: PREVIEW_ERROR: private directory DACL is not protected\n")
        rejects(lambda: assess_rejection(dacl,name))
        malformed = subprocess.CompletedProcess(["fake"], 1, b"unexpected", valid.stderr)
        rejects(lambda: assess_rejection(malformed,name))
    oversized = subprocess.CompletedProcess(["fake"],1,b"",b"pliego: PREVIEW_ERROR: "+b"x"*4096+b"\n")
    rejects(lambda: assess_rejection(oversized,"stale-bundle"))
    print(f"oracle selfchecks passed: physical ceil, all scales, clipping, tiles, alpha, nearest samples, {count} enlargement controls, {len(errors)} rejection reasons and unrelated-DACL/stdout controls; no native renderer claim")


if __name__ == "__main__":
    main()

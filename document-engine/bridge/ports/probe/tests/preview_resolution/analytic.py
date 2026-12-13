# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Independent area-coverage and detail controls for bounded zoom fixtures.

Coordinates are authored physical CSS pixels. The output grid is 96*scale DPI;
no production raster code, HTML capture, or resampled PDF reference is used.
This does not change the separate Cairo96 acceptance profile.
"""

import math

import numpy as np
from PIL import Image


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def dimensions(page, scale):
    require(type(scale) is int and 1 <= scale <= 4, "integer scale 1..4 required")
    size = page["size_app_units"]
    require(all(type(size[key]) is int and size[key] > 0 for key in ("width", "height")),
            "positive integer app-unit page size required")
    # Ceil AFTER multiplying the physical extent, not the rounded 96 DPI grid.
    return tuple((size[key] * scale + 59) // 60 for key in ("width", "height"))


def rgba_image(path, expected_size):
    with Image.open(path) as source:
        require(source.size == expected_size, "PNG dimensions differ from physical scaled page")
        require(source.width * source.height <= 64_000_000, "proof pixel budget exceeded")
        image = source.convert("RGBA")
        require(image.getextrema()[3] == (255, 255), "opaque white-paper PNG required")
        return image.convert("RGB")


def rectangle_paints(page):
    """Fail closed: admit only canonical filled rectangles and nonpainting links."""
    paints = []
    for operation in page["operations"]:
        if operation["type"] == "link":
            continue
        require(operation["type"] == "path", "analytic rectangle fixture contains other paint")
        bounds = operation["bounds"]
        x, y, width, height = (bounds[key] for key in ("x", "y", "width", "height"))
        require(width > 0 and height > 0 and operation["fill_rule"] == "non-zero",
                "positive nonzero rectangle required")
        require(operation["data"] == f"M {x} {y} L {x + width} {y} L {x + width} {y + height} L {x} {y + height} Z",
                "path is not the canonical authored rectangle")
        paints.append({"rect": [x / 60, y / 60, (x + width) / 60, (y + height) / 60],
                       "rgba": [operation["fill"][key] for key in ("r", "g", "b", "a")]})
    return paints


def analytic_tile(page, paints, scale, top, bottom):
    """Per-paint clipped area coverage, ordered straight-sRGB source-over.

The caller can use small row tiles to avoid full-page float64 allocations.
An image paint uses separately authored straight RGBA pixels, center nearest
sampling, and authored geometry; the resource decoder is outside this oracle.
"""
    width, height = dimensions(page, scale)
    require(0 <= top < bottom <= height, "invalid analytic row interval")
    physical_width = page["size_app_units"]["width"] / 60 * scale
    physical_height = page["size_app_units"]["height"] / 60 * scale
    image = np.full((bottom - top, width, 3), 255., dtype=np.float64)
    for paint in paints:
        authored = [float(value) * scale for value in paint["rect"]]
        left, upper = max(0., authored[0]), max(0., authored[1])
        right, lower = min(physical_width, authored[2]), min(physical_height, authored[3])
        x0, x1 = max(0, math.floor(left)), min(width, math.ceil(right))
        y0, y1 = max(top, math.floor(upper)), min(bottom, math.ceil(lower))
        if x0 >= x1 or y0 >= y1:
            continue
        xs, ys = np.arange(x0, x1), np.arange(y0, y1)
        horizontal = np.maximum(0, np.minimum(xs + 1, right) - np.maximum(xs, left))
        vertical = np.maximum(0, np.minimum(ys + 1, lower) - np.maximum(ys, upper))
        coverage = vertical[:, None] * horizontal[None, :]
        if "pixels" in paint:
            pixels = np.asarray(paint["pixels"])
            require(pixels.ndim == 3 and pixels.shape[2] == 4, "authored RGBA pixel array required")
            require(authored[2] > authored[0] and authored[3] > authored[1], "positive image extent required")
            sx = np.clip(np.floor((xs + .5 - authored[0]) * pixels.shape[1] / (authored[2] - authored[0])).astype(int), 0, pixels.shape[1] - 1)
            sy = np.clip(np.floor((ys + .5 - authored[1]) * pixels.shape[0] / (authored[3] - authored[1])).astype(int), 0, pixels.shape[0] - 1)
            rgba = pixels[sy[:, None], sx[None, :]].astype(np.float64)
            alpha = coverage * rgba[:, :, 3] / 255
            rgb = rgba[:, :, :3]
        else:
            rgba = np.asarray(paint["rgba"], dtype=np.float64)
            alpha = coverage * rgba[3] / 255
            rgb = rgba[:3]
        region = image[y0 - top:y1 - top, x0:x1]
        region[:] = region * (1 - alpha[:, :, None]) + rgb * alpha[:, :, None]
    return np.floor(image + .5).clip(0, 255).astype(np.uint8)


def compare_analytic(image, page, paints, scale, tile_rows=64):
    require(image.size == dimensions(page, scale), "analytic dimensions differ")
    failed, maximum, total = 0, 0, 0
    for top in range(0, image.height, tile_rows):
        bottom = min(image.height, top + tile_rows)
        expected = analytic_tile(page, paints, scale, top, bottom)
        actual = np.asarray(image.crop((0, top, image.width, bottom)).convert("RGB"))
        residual = np.abs(actual.astype(np.int16) - expected.astype(np.int16))
        failed += int(np.any(residual > 1, axis=2).sum())
        maximum = max(maximum, int(residual.max()))
        total += int(residual.astype(np.uint64).sum())
    return {"passed": failed == 0, "failed_pixels": failed, "maximum_RGB_error": maximum,
            "mean_absolute_channel_error": total / (image.width * image.height * 3),
            "tested_pixels": image.width * image.height,
            "authority": "every pixel; exact clipped physical area; ordered sRGB; <=1 byte"}


def image_metrics(left, right, tile_rows=64):
    require(left.size == right.size, "comparison dimensions differ")
    total, changed, maximum = 0, 0, 0
    for top in range(0, left.height, tile_rows):
        box = (0, top, left.width, min(left.height, top + tile_rows))
        a, b = (np.asarray(image.crop(box).convert("RGB")) for image in (left, right))
        difference = np.abs(a.astype(np.int16) - b.astype(np.int16))
        total += int(difference.astype(np.uint64).sum())
        changed += int(np.any(difference > 1, axis=2).sum())
        maximum = max(maximum, int(difference.max()))
    return {"maximum_RGB_error": maximum, "pixels_exceeding_one_byte": changed,
            "mean_absolute_channel_error": total / (left.width * left.height * 3)}


def enlargement_controls(base, native, reference, page, paints, scale):
    """Deliberately enlarge 96 DPI pixels; never use these as PDF references."""
    require(scale > 1 and base.size == dimensions(page, 1), "96 DPI base and higher scale required")
    native_check = compare_analytic(native, page, paints, scale)
    reader_check = compare_analytic(reference, page, paints, scale)
    controls = []
    for name, method in (("nearest-96DPI-enlargement", Image.Resampling.NEAREST),
                         ("bilinear-96DPI-enlargement", Image.Resampling.BILINEAR)):
        enlarged = base.resize(native.size, method)
        check = compare_analytic(enlarged, page, paints, scale)
        versus_native, versus_reader = image_metrics(enlarged, native), image_metrics(enlarged, reference)
        controls.append({"name": name, "analytic": check,
                         "versus_native": versus_native, "versus_same_DPI_reader": versus_reader,
                         "discrimination_demonstrated": native_check["passed"] and reader_check["passed"]
                         and not check["passed"] and versus_native["pixels_exceeding_one_byte"] > 0
                         and versus_reader["pixels_exceeding_one_byte"] > 0})
    return controls

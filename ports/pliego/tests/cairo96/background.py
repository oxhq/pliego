# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""V2: independent per-paint area coverage, ordered sRGB source-over.

Each rectangle is clipped to exact physical page extent BEFORE its coverage is
computed. Its effective alpha is retained opacity * pixel area coverage. Paints
are composited separately in source order over white, rounded only for output.
The earlier joint-area diagnostic is retained separately.
"""
import math
import numpy as np

def rectangles(page):
    physical_w = page['size_app_units']['width'] / 60
    physical_h = page['size_app_units']['height'] / 60
    result = []
    for index, op in enumerate(page['operations']):
        if op['type'] != 'path':
            continue
        b = op['bounds']
        x0 = max(0, b['x'] / 60)
        y0 = max(0, b['y'] / 60)
        x1 = min(physical_w, (b['x'] + b['width']) / 60)
        y1 = min(physical_h, (b['y'] + b['height']) / 60)
        if x1 <= x0 or y1 <= y0:
            continue
        result.append((index, x0, y0, x1, y1, np.array([op['fill'][k] for k in ('r', 'g', 'b')], dtype=np.float64), op['fill']['a'] / 255))
    return result

def render_background(page):
    width = math.ceil(page['size_app_units']['width'] / 60)
    height = math.ceil(page['size_app_units']['height'] / 60)
    image = np.full((height, width, 3), 255.0, dtype=np.float64)
    rects = rectangles(page)
    fractional_pixels = np.zeros((height, width), dtype=bool)
    for _, x0, y0, x1, y1, fill, opacity in rects:
        left, top, right, bottom = (math.floor(x0), math.floor(y0), math.ceil(x1), math.ceil(y1))
        xs = np.arange(left, right, dtype=np.float64)
        ys = np.arange(top, bottom, dtype=np.float64)
        horizontal = np.maximum(0, np.minimum(xs + 1, x1) - np.maximum(xs, x0))
        vertical = np.maximum(0, np.minimum(ys + 1, y1) - np.maximum(ys, y0))
        coverage = vertical[:, None] * horizontal[None, :]
        alpha = (coverage * opacity)[:, :, None]
        region = image[top:bottom, left:right]
        image[top:bottom, left:right] = region * (1 - alpha) + fill * alpha
        fractional_pixels[top:bottom, left:right] |= (coverage > 0) & (coverage < 1)
    return (np.rint(image).clip(0, 255).astype(np.uint8), {'rectangle_count': len(rects), 'fractional_paint_coverage_pixels': int(fractional_pixels.sum()), 'pixels': width * height, 'model': 'each clipped primitive independently area-antialiased; opacity*coverage; ordered sRGB source-over; final nearest-byte quantization'})

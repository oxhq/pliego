# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Numerical checks and negative controls for the bounded Cairo96 contract.

The acceptance driver supplies identity, facts, inventory and source gates.
This module fails closed on unsupported paint and font outlines.
"""
import hashlib
import math
import numpy as np
from PIL import Image, ImageFilter
import outline

def sha(path):
    return 'sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()

def support_for_glyph(glyph, width, height):
    if glyph['empty']:
        return (None, None)
    b = glyph['css_bbox']
    left = max(0, math.floor(b[0]) - 1)
    top = max(0, math.floor(b[1]) - 1)
    right = min(width, math.ceil(b[2]) + 1)
    bottom = min(height, math.ceil(b[3]) + 1)
    if right <= left or bottom <= top:
        return (None, None)
    yy, xx = np.meshgrid(
        top + (np.arange((bottom - top) * 8) + 0.5) / 8,
        left + (np.arange((right - left) * 8) + 0.5) / 8,
        indexing='ij',
    )
    winding = np.zeros(xx.shape, dtype=np.int16)
    for contour in glyph['contours']:
        for (ax, ay), (bx, by) in zip(contour, contour[1:]):
            cross = (bx - ax) * (yy - ay) - (xx - ax) * (by - ay)
            winding += ((ay <= yy) & (yy < by) & (cross > 0)).astype(np.int16)
            winding -= ((by <= yy) & (yy < ay) & (cross < 0)).astype(np.int16)
    occupied = (winding != 0).reshape(bottom - top, 8, right - left, 8).any(axis=(1, 3))
    fringe = np.asarray(Image.fromarray(occupied.astype(np.uint8) * 255).filter(ImageFilter.MaxFilter(3))) != 0
    return ((left, top, right, bottom), fringe)

def build_support(page, resources, extra_font_paths=()):
    width = math.ceil(page['size_app_units']['width'] / 60)
    height = math.ceil(page['size_app_units']['height'] / 60)
    mask = np.zeros((height, width), dtype=bool)
    fonts = {}
    glyphs = []
    for oi, op in enumerate(page['operations']):
        if op['type'] == 'link':
            continue
        if op['type'] not in ('text', 'path'):
            raise RuntimeError('unsupported paint ' + op['type'])
        if op['type'] != 'text':
            continue
        f = op['font']
        address = f['resource']
        if f['variations'] or f['synthetic_bold']:
            raise RuntimeError('unsupported variation/synthetic font paint')
        key = (address, f['face_index'])
        if key not in fonts:
            path = resources / address.removeprefix('sha256:')
            if not path.is_file():
                matches = [p for p in extra_font_paths if p.is_file() and sha(p) == address]
                if len(matches) != 1:
                    raise RuntimeError('unresolved bound font ' + address)
                path = matches[0]
            if sha(path) != address:
                raise RuntimeError('font byte identity mismatch')
            fonts[key] = outline.TrueTypeFont(path.read_bytes(), f['face_index'])
        for gi, g in enumerate(op['glyphs']):
            shape = outline.glyph_outline(
                fonts[key], g['id'], op['font_size_app_units'] / 60,
                g['x'] / 60, g['y'] / 60,
                face_index=f['face_index'], tolerance=0.125,
            )
            box, support = support_for_glyph(shape, width, height)
            if box:
                x0, y0, x1, y1 = box
                mask[y0:y1, x0:x1] |= support
            glyphs.append({
                'operation': oi,
                'glyph': gi,
                'glyph_id': g['id'],
                'font': address,
                'box': box,
                'shape': shape,
            })
    return (mask, glyphs)

def validate_rectangle(op):
    if op['fill_rule'] != 'non-zero':
        raise RuntimeError('unsupported fill rule')
    b = op['bounds']
    x, y, w, h = (b[k] for k in ('x', 'y', 'width', 'height'))
    expected = f'M {x} {y} L {x + w} {y} L {x + w} {y + h} L {x} {y + h} Z'
    if op['data'] != expected or w <= 0 or h <= 0:
        raise RuntimeError('unsupported noncanonical/nonrectangle SVG')

def evaluate(native, reference, page, mask, background, glyphs, metrics):
    if native.shape != reference.shape or native.shape != background.shape:
        raise RuntimeError('page dimensions mismatch')
    outside = ~mask
    if not outside.any():
        raise RuntimeError('vacuous background admission')
    residual = np.abs(native.astype(np.int16) - background.astype(np.int16)).max(axis=2)
    failures = outside & (residual > 1)
    observed_difference = residual > 1
    intersection = mask & observed_difference
    union = mask | observed_difference
    compared = metrics.compare_page(Image.fromarray(native), Image.fromarray(reference), page, [])
    patches = compared['patches']
    return {
        'passed': not failures.any() and all((p['passed'] for p in patches)),
        'background_failed_pixels': int(failures.sum()),
        'background_max_error': int(residual[outside].max()),
        'foreground_support_pixels': int(mask.sum()),
        'foreground_support_fraction': float(mask.mean()),
        'tested_background_pixels': int(outside.sum()),
        'image_pixels': int(mask.size),
        'patches': patches,
        'observed_native_difference_from_analytic_background_pixels': int(observed_difference.sum()),
        'support_observed_intersection_pixels': int(intersection.sum()),
        'support_observed_union_pixels': int(union.sum()),
        'support_observed_intersection_over_union': float(intersection.sum() / union.sum()) if union.any() else None,
        'support_sanity_authority': 'Observed difference means RGB residual >1 from analytic nontext background; includes any unexplained paint errors, not a fitted glyph detector.',
        'retained_old_whole_metrics': compared['whole'],
        'retained_old_whole_passed': metrics.acceptable(compared['whole']),
    }

def mutation_controls(native, reference, page, mask, background, glyphs, metrics, baseline):
    controls = []

    def record(name, changed, authority):
        count = int(np.any(changed != native, axis=2).sum())
        result = evaluate(changed, reference, page, mask, background, glyphs, metrics)
        controls.append({
            'name': name,
            'authority': authority,
            'changed_pixels': count,
            'baseline_passed': baseline['passed'],
            'mutant_failed': not result['passed'],
            'discrimination_demonstrated': baseline['passed'] and count > 0 and (not result['passed']),
            'background_failed_pixels': result['background_failed_pixels'],
            'failed_local_patches': sum((not p['passed'] for p in result['patches'])),
        })
    selected = next((g for g in glyphs if g['box'] and np.any(mask[g['box'][1]:g['box'][3], g['box'][0]:g['box'][2]])), None)
    if selected:
        x0, y0, x1, y1 = selected['box']
        authority = {'operation': selected['operation'], 'glyph': selected['glyph'], 'box': selected['box']}
        changed = native.copy()
        changed[y0:y1, x0:x1] = background[y0:y1, x0:x1]
        record('omit-actual-glyph-neighborhood', changed, authority)
        changed = native.copy()
        ink = native[y0:y1, x0:x1].copy()
        changed[y0:y1, x0:x1] = background[y0:y1, x0:x1]
        if x1 + 1 <= native.shape[1]:
            changed[y0:y1, x0 + 1:x1 + 1] = ink
            record('shift-actual-glyph-one-pixel', changed, authority)
    found_counter = False
    for g in glyphs:
        if not g['box']:
            continue
        shape = g['shape']
        areas = shape['signed_areas']
        if not areas or not any((a * max(areas, key=abs) < 0 for a in areas)):
            continue
        x0, y0, x1, y1 = g['box']
        for y in range(y0, y1):
            for x in range(x0, x1):
                if mask[y, x] or np.max(background[y, x]) < 100:
                    continue
                if outline.winding_at(shape['contours'], x + 0.5, y + 0.5) != 0:
                    continue
                if not any((area * max(areas, key=abs) < 0 and outline.winding_at([contour], x + 0.5, y + 0.5) != 0 for contour, area in zip(shape['contours'], areas))):
                    continue
                changed = native.copy()
                changed[y, x] = 0
                record('ghost-ink-inside-real-counter', changed, {
                    'operation': g['operation'],
                    'glyph': g['glyph'],
                    'point': [x, y],
                })
                found_counter = True
                break
            if found_counter:
                break
        if found_counter:
            break
    if not found_counter:
        controls.append({
            'name': 'ghost-ink-inside-real-counter',
            'status': 'no-counter-pixel-outside-fixed-AA-fringe-on-this-page',
        })
    selected_types = set()
    ghost_rect = False
    for oi, op in enumerate(page['operations']):
        if op['type'] != 'path':
            continue
        b = op['bounds']
        box = (max(0, math.floor(b['x'] / 60)), max(0, math.floor(b['y'] / 60)), min(native.shape[1], math.ceil((b['x'] + b['width']) / 60)), min(native.shape[0], math.ceil((b['y'] + b['height']) / 60)))
        x0, y0, x1, y1 = box
        if x1 <= x0 or y1 <= y0:
            continue
        kind = 'barcode' if b['width'] <= 90 and b['height'] >= 1200 and all((op['fill'][c] == 0 for c in ('r', 'g', 'b'))) else 'border' if min(b['width'], b['height']) <= 60 and max((op['fill'][c] for c in ('r', 'g', 'b'))) < 230 else None
        if kind and kind not in selected_types:
            selected_types.add(kind)
            authority = {'operation': oi, 'canonical_bounds': b, 'box': box}
            changed = native.copy()
            changed[y0:y1, x0:x1] = 255
            record('omit-actual-' + kind, changed, authority)
            changed = native.copy()
            ink = native[y0:y1, x0:x1].copy()
            changed[y0:y1, x0:x1] = 255
            dx, dy = (1, 0) if b['width'] <= b['height'] else (0, 1)
            if x1 + dx <= native.shape[1] and y1 + dy <= native.shape[0]:
                changed[y0 + dy:y1 + dy, x0 + dx:x1 + dx] = ink
                record('shift-actual-' + kind + '-one-pixel', changed, authority)
            changed = native.copy()
            changed[y0:y1, x0:x1] = (255, 0, 255)
            record('wrong-actual-' + kind + '-color', changed, authority)
        if not ghost_rect and b['width'] > 600 and (b['height'] > 600):
            candidates = np.argwhere(~mask[y0:y1, x0:x1] & (background[y0:y1, x0:x1].max(axis=2) > 100))
            if len(candidates):
                y, x = candidates[len(candidates) // 2]
                y += y0
                x += x0
                changed = native.copy()
                changed[y, x] = 0
                record('ghost-ink-inside-broad-rectangle', changed, {'operation': oi, 'point': [int(x), int(y)]})
                ghost_rect = True
    return controls

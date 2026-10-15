# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Independent static TrueType foreground geometry; never a coverage renderer.

API: glyph_outline(bytes, glyph_id, font_size, x, baseline, face_index=0,
                   variations=(), tolerance=0.125).
Contours are closed CSS-coordinate polylines. Nonzero winding is retained;
counter interiors must not be treated as foreground. Unknown support raises
OutlineUnsupported, never returns an all-page exemption. Empty glyphs have no ink.
"""
import hashlib
import math
import struct

class OutlineError(ValueError):
    pass

class OutlineUnsupported(OutlineError):
    pass

class Reader:

    def __init__(self, data):
        self.data = data
        self.pos = 0

    def take(self, count):
        if count < 0 or self.pos + count > len(self.data):
            raise OutlineError('truncated TrueType structure')
        data = self.data[self.pos:self.pos + count]
        self.pos += count
        return data

    def unpack(self, fmt):
        return struct.unpack(fmt, self.take(struct.calcsize(fmt)))[0]

    def u8(self):
        return self.unpack('>B')

    def u16(self):
        return self.unpack('>H')

    def i16(self):
        return self.unpack('>h')

    def u32(self):
        return self.unpack('>I')

def _slice(data, offset, length):
    if offset < 0 or length < 0 or offset + length > len(data):
        raise OutlineError('TrueType table or glyph outside font bytes')
    return data[offset:offset + length]

class TrueTypeFont:

    def __init__(self, data, face_index=0, variations=()):
        if variations:
            raise OutlineUnsupported('variable font coordinates are unsupported')
        if not isinstance(face_index, int) or face_index < 0:
            raise OutlineError('invalid face index')
        self.data = bytes(data)
        self.sha256 = 'sha256:' + hashlib.sha256(self.data).hexdigest()
        self.face_index = face_index
        offset = 0
        if self.data[:4] == b'ttcf':
            reader = Reader(self.data)
            reader.take(4)
            version = reader.u32()
            if version not in (65536, 131072):
                raise OutlineUnsupported('unknown TTC version')
            count = reader.u32()
            if count > 4096 or face_index >= count:
                raise OutlineError('TTC face index outside collection')
            offsets = [reader.u32() for _ in range(count)]
            offset = offsets[face_index]
        elif face_index != 0:
            raise OutlineError('noncollection font requires face zero')
        reader = Reader(_slice(self.data, offset, len(self.data) - offset))
        if reader.take(4) not in (b'\x00\x01\x00\x00', b'true'):
            raise OutlineUnsupported('only TrueType glyf outlines are supported')
        count = reader.u16()
        reader.take(6)
        if count > 4096:
            raise OutlineError('too many TrueType tables')
        self.tables = {}
        for _ in range(count):
            tag = reader.take(4)
            reader.u32()
            table_offset, length = (reader.u32(), reader.u32())
            if tag in self.tables:
                raise OutlineError('duplicate TrueType table')
            self.tables[tag] = _slice(self.data, table_offset, length)
        if any((tag in self.tables for tag in (b'COLR', b'CBDT', b'sbix', b'SVG '))):
            raise OutlineUnsupported('color font paint is unsupported')
        if b'fvar' in self.tables:
            raise OutlineUnsupported('variable font outlines are unsupported')
        for tag in (b'head', b'maxp', b'loca', b'glyf'):
            if tag not in self.tables:
                raise OutlineUnsupported('font lacks required static glyf tables')
        head = Reader(self.tables[b'head'])
        head.take(18)
        self.units_per_em = head.u16()
        if not 16 <= self.units_per_em <= 16384:
            raise OutlineError('invalid units per em')
        head.take(30)
        loca_format = head.i16()
        if loca_format not in (0, 1):
            raise OutlineError('invalid loca format')
        maxp = Reader(self.tables[b'maxp'])
        if maxp.u32() != 65536:
            raise OutlineUnsupported('unknown TrueType maxp version')
        self.glyph_count = maxp.u16()
        loca = Reader(self.tables[b'loca'])
        self.locations = [loca.u32() if loca_format else loca.u16() * 2 for _ in range(self.glyph_count + 1)]
        if any((a > b for a, b in zip(self.locations, self.locations[1:]))):
            raise OutlineError('nonmonotonic loca offsets')
        if self.locations[-1] > len(self.tables[b'glyf']):
            raise OutlineError('loca exceeds glyf bytes')

    def raw_glyph(self, glyph_id):
        if not isinstance(glyph_id, int) or not 0 <= glyph_id < self.glyph_count:
            raise OutlineError('glyph ID outside maxp range')
        start, end = self.locations[glyph_id:glyph_id + 2]
        if start == end:
            return ([], None)
        reader = Reader(self.tables[b'glyf'][start:end])
        count = reader.i16()
        bbox = tuple((reader.i16() for _ in range(4)))
        if bbox[0] > bbox[2] or bbox[1] > bbox[3]:
            raise OutlineError('invalid glyph header bounds')
        if count < 0:
            raise OutlineUnsupported('composite glyph requires affine component support')
        if count == 0:
            return ([], bbox)
        endpoints = [reader.u16() for _ in range(count)]
        if any((a >= b for a, b in zip(endpoints, endpoints[1:]))):
            raise OutlineError('nonincreasing contour endpoints')
        points_count = endpoints[-1] + 1
        reader.take(reader.u16())
        flags = []
        while len(flags) < points_count:
            flag = reader.u8()
            if flag & 128:
                raise OutlineError('reserved simple glyph flag')
            repeat = reader.u8() + 1 if flag & 8 else 1
            if len(flags) + repeat > points_count:
                raise OutlineError('glyph flag repeat exceeds contour points')
            flags.extend([flag] * repeat)
        xs, ys = ([], [])
        for axis, short_bit, same_bit in ((xs, 2, 16), (ys, 4, 32)):
            value = 0
            for flag in flags:
                if flag & short_bit:
                    delta = reader.u8()
                    if not flag & same_bit:
                        delta = -delta
                else:
                    delta = 0 if flag & same_bit else reader.i16()
                value += delta
                if not -32768 <= value <= 32767:
                    raise OutlineError('glyph coordinate outside signed 16-bit range')
                axis.append(value)
        if min(xs) < bbox[0] or max(xs) > bbox[2] or min(ys) < bbox[1] or (max(ys) > bbox[3]):
            raise OutlineError('glyph points escape retained outline bbox')
        points = [(x, y, bool(flag & 1)) for x, y, flag in zip(xs, ys, flags)]
        contours, start = ([], 0)
        for end in endpoints:
            contours.append(points[start:end + 1])
            start = end + 1
        return (contours, bbox)

def _mid(a, b):
    return ((a[0] + b[0]) / 2, (a[1] + b[1]) / 2)

def _flatten_quad(a, control, b, tolerance, result, depth=0):
    midpoint = _mid(a, b)
    error = math.hypot(control[0] - midpoint[0], control[1] - midpoint[1]) / 2
    if error <= tolerance:
        result.append(b)
        return
    if depth >= 24:
        raise OutlineError('quadratic flattening depth exceeded')
    ac, cb = (_mid(a, control), _mid(control, b))
    center = _mid(ac, cb)
    _flatten_quad(a, ac, center, tolerance, result, depth + 1)
    _flatten_quad(center, cb, b, tolerance, result, depth + 1)

def _polyline(points, scale, x, baseline, tolerance):
    points = [(x + px * scale, baseline - py * scale, on) for px, py, on in points]
    if not points:
        return []
    if points[0][2]:
        start = points[0][:2]
        rest = points[1:]
    elif points[-1][2]:
        start = points[-1][:2]
        rest = points[:-1]
    else:
        start = _mid(points[-1], points[0])
        rest = points
    rest = rest + [(start[0], start[1], True)]
    result, current, i = ([start], start, 0)
    while i < len(rest):
        point = rest[i]
        if point[2]:
            current = point[:2]
            result.append(current)
            i += 1
        else:
            if i + 1 >= len(rest):
                raise OutlineError('unclosed quadratic contour')
            following = rest[i + 1]
            end = following[:2] if following[2] else _mid(point, following)
            _flatten_quad(current, point[:2], end, tolerance, result)
            current = end
            i += 2 if following[2] else 1
    return result

def glyph_outline(font_bytes, glyph_id, font_size, x, baseline, face_index=0, variations=(), tolerance=0.125):
    if not all((math.isfinite(v) for v in (font_size, x, baseline, tolerance))):
        raise OutlineError('nonfinite CSS glyph geometry')
    if font_size <= 0 or not 0 < tolerance <= 0.125:
        raise OutlineError('invalid CSS font size or outline tolerance')
    font = font_bytes if isinstance(font_bytes, TrueTypeFont) else TrueTypeFont(font_bytes, face_index, variations)
    if isinstance(font_bytes, TrueTypeFont) and (face_index != font.face_index or variations):
        raise OutlineUnsupported('cached face or variation binding differs')
    raw, bbox = font.raw_glyph(glyph_id)
    scale = font_size / font.units_per_em
    contours = [_polyline(points, scale, x, baseline, tolerance) for points in raw]
    signed_areas = [sum((a[0] * b[1] - b[0] * a[1] for a, b in zip(poly, poly[1:]))) / 2 for poly in contours]
    css_bbox = None if bbox is None or not raw else (x + bbox[0] * scale, baseline - bbox[3] * scale, x + bbox[2] * scale, baseline - bbox[1] * scale)
    return {'font_sha256': font.sha256, 'face_index': font.face_index, 'glyph_id': glyph_id, 'units_per_em': font.units_per_em, 'font_bbox': bbox, 'css_bbox': css_bbox, 'contours': contours, 'signed_areas': signed_areas, 'fill_rule': 'non-zero', 'flatten_tolerance_css_px': tolerance, 'empty': not raw, 'boundary': 'unhinted outline support only; no pixel coverage guarantee'}

def winding_at(contours, x, y):
    """Nonzero winding membership preserves counters; boundary is separate fringe."""
    winding = 0
    for poly in contours:
        for a, b in zip(poly, poly[1:]):
            cross = (b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1])
            if a[1] <= y < b[1] and cross > 0:
                winding += 1
            elif b[1] <= y < a[1] and cross < 0:
                winding -= 1
    return winding

def self_test(ahem_path, serial_path):
    from pathlib import Path
    ahem = TrueTypeFont(Path(ahem_path).read_bytes())
    outline = glyph_outline(ahem, 52, 16, 68, 82.8)
    assert all((abs(a - b) < 1e-08 for a, b in zip(outline['css_bbox'], (68, 70, 84, 86))))
    assert winding_at(outline['contours'], 76, 78) != 0
    assert winding_at(outline['contours'], 67, 78) == 0
    serial = TrueTypeFont(Path(serial_path).read_bytes())
    s = glyph_outline(serial, 54, 10, 32183 / 60, 7677 / 60)
    assert serial.units_per_em == 2048 and s['font_bbox'] == (135, -29, 1186, 1520)
    assert len(s['contours']) and all((p[0] == p[-1] for p in s['contours']))
    assert abs(s['css_bbox'][1] - 120.528125) < 1e-08
    letter_o = glyph_outline(serial, 50, 10, 0, 0)
    assert len(letter_o['contours']) == 2
    assert letter_o['signed_areas'][0] * letter_o['signed_areas'][1] < 0
    box = letter_o['css_bbox']
    assert winding_at(letter_o['contours'], (box[0] + box[2]) / 2, (box[1] + box[3]) / 2) == 0, 'O counter must not become foreground'
    for action in (lambda: ahem.raw_glyph(ahem.glyph_count), lambda: TrueTypeFont(b'\x00\x01\x00\x00'), lambda: TrueTypeFont(Path(ahem_path).read_bytes()[:-100]), lambda: TrueTypeFont(Path(ahem_path).read_bytes(), variations=[('wght', 400)])):
        try:
            action()
        except OutlineError:
            pass
        else:
            raise AssertionError('malformed/unsupported font accepted')
    poly = _polyline([(0, 0, False), (100, 0, False), (100, 100, False)], 1, 0, 0, 0.125)
    assert poly[0] == poly[-1] and len(poly) > 20
    print('outline oracle: Ahem bounds, Serial S, O counter, winding, quadratic closure, malformed font and unknown glyph controls passed')
if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    parser.add_argument('--ahem', required=True)
    parser.add_argument('--serial', required=True)
    args = parser.parse_args()
    if args.self_test:
        self_test(args.ahem, args.serial)

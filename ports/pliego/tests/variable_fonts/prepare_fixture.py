# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Bounded independent glyf/gvar/avar parser for four pinned rectangular glyphs only."""
import argparse
import hashlib
import copy
import json
from pathlib import Path
import shutil
import struct


def sha(b):
    return "sha256:" + hashlib.sha256(b).hexdigest()


def tables(data):
    result = {}
    for i in range(struct.unpack_from(">H", data, 4)[0]):
        tag, _, start, size = struct.unpack_from(">4sIII", data, 12+16*i)
        assert start + size <= len(data)
        result[tag.decode()] = data[start:start+size]
    return result


def simple_points(t, gid):
    assert struct.unpack_from(">h", t["head"], 50)[0] == 0
    start, end = [struct.unpack_from(">H", t["loca"], 2*i)[0]*2 for i in [gid, gid+1]]
    b = t["glyf"][start:end]
    assert struct.unpack_from(">h", b, 0)[0] == 1
    assert struct.unpack_from(">H", b, 10)[0] == 3
    instructions = struct.unpack_from(">H", b, 12)[0]
    assert instructions == 0
    pos, flags = 14, []
    while len(flags) < 4:
        flag = b[pos]
        pos += 1
        repeat = 1
        if flag & 8:
            repeat += b[pos]
            pos += 1
        flags.extend([flag]*repeat)
    assert len(flags) == 4 and all(flag & 1 for flag in flags)
    coordinates = []
    for short, positive in [(2, 16), (4, 32)]:
        values, value = [], 0
        for flag in flags:
            if flag & short:
                delta = b[pos] * (1 if flag & positive else -1)
                pos += 1
            elif flag & positive:
                delta = 0
            else:
                delta = struct.unpack_from(">h", b, pos)[0]
                pos += 2
            value += delta
            values.append(value)
        coordinates.append(values)
    points = list(map(list, zip(*coordinates)))
    assert len(set(x for x, y in points)) == 2 and len(set(y for x, y in points)) == 2
    assert len(set(map(tuple, points))) == 4
    return points


def packed_points(b, pos):
    count = b[pos]
    pos += 1
    assert 0 < count < 128
    values, point = [], 0
    while len(values) < count:
        control = b[pos]
        pos += 1
        for _ in range((control & 127)+1):
            if control & 128:
                delta = struct.unpack_from(">H", b, pos)[0]
                pos += 2
            else:
                delta = b[pos]
                pos += 1
            point += delta
            values.append(point)
    assert len(values) == count
    return values, pos


def packed_deltas(b, pos, count):
    values = []
    while len(values) < count:
        control = b[pos]
        pos += 1
        for _ in range((control & 63)+1):
            if control & 128:
                value = 0
            elif control & 64:
                value = struct.unpack_from(">h", b, pos)[0]
                pos += 2
            else:
                value = struct.unpack_from(">b", b, pos)[0]
                pos += 1
            values.append(value)
    assert len(values) == count
    return values, pos


def tuples(t, gid, points):
    table = t["gvar"]
    major, minor, axes, shared_count, shared_offset, glyph_count, flags, data_offset = struct.unpack_from(">HHHHIHHI", table)
    assert (major, minor, axes, shared_count, glyph_count, flags) == (1, 0, 4, 0, 46, 0)
    start, end = [2*struct.unpack_from(">H", table, 20+2*i)[0] for i in [gid, gid+1]]
    b = table[data_offset+start:data_offset+end]
    count, serial_offset = struct.unpack_from(">HH", b)
    assert count & 0x8000 and not count & 0x7000
    pos, headers = 4, []
    for _ in range(count & 0xFFF):
        size, index = struct.unpack_from(">HH", b, pos)
        pos += 4
        assert index in [0x8000, 0xA000]  # Embedded peak, optional private points only.
        peak = [v/16384 for v in struct.unpack_from(">hhhh", b, pos)]
        pos += 8
        assert sum(v != 0 for v in peak) == 1 and all(v in [-1, 0, 1] for v in peak)
        headers.append((size, index, peak))
    assert pos == serial_offset
    shared, pos = packed_points(b, serial_offset)
    result = []
    for size, index, peak in headers:
        serial = b[pos:pos+size]
        pos += size
        used, at = packed_points(serial, 0) if index & 0x2000 else (shared, 0)
        assert all(0 <= point < 4 for point in used)
        dx, at = packed_deltas(serial, at, len(used))
        dy, at = packed_deltas(serial, at, len(used))
        assert at == len(serial) and all(y == 0 for y in dy)
        # The only omitted points have the same x coordinate as an explicitly
        # touched point. No general IUP interpolator is implemented or claimed.
        deltas = []
        for point in range(4):
            if point in used:
                delta = dx[used.index(point)]
            else:
                matches = [dx[i] for i, touched in enumerate(used) if points[touched][0] == points[point][0]]
                assert matches and len(set(matches)) == 1
                delta = matches[0]
            deltas.append([delta, 0])
        result.append({"peak": peak, "point_indices": used, "packed_dx": dx, "packed_dy": dy, "all_point_deltas": deltas})
    assert all(v == 0 for v in b[pos:])
    return result


def mapped_normal(value, axis, avar):
    value = max(axis["minimum"], min(axis["maximum"], value))
    default = axis["default"]
    normal = (value-default)/(axis["maximum"]-default) if value > default else ((value-default)/(default-axis["minimum"]) if value < default else 0)
    if not avar:
        return normal
    for (a, b), (c, d) in zip(avar, avar[1:]):
        if a <= normal <= c:
            return b + (normal-a)*(d-b)/(c-a)
    raise ValueError("normal outside avar mapping")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--font', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    if not __debug__:
        raise RuntimeError('run without Python -O; fixture assertions are required')
    root = args.output
    oracle = json.loads(Path(__file__).with_name('fixture.json').read_text())
    source = args.font
    assert sha(source.read_bytes()) == oracle['font']['sha256']
    assert source.stat().st_size == oracle['font']['bytes']
    root.mkdir(exist_ok=False)
    source_tables = tables(source.read_bytes())
    identical = ["fvar", "gvar", "avar", "name", "hhea", "hmtx", "maxp", "OS/2", "STAT", "post", "GDEF", "GSUB", "GPOS", "gasp"]
    facts = {}
    expected_base = {2:[[1000,700],[1000,525],[0,525],[0,700]], 3:[[1000,525],[1000,350],[0,350],[0,525]], 4:[[200,350],[200,175],[0,175],[0,350]], 5:[[800,175],[800,0],[0,0],[0,175]]}
    for gid in range(2, 6):
        points = simple_points(source_tables, gid)
        assert points == expected_base[gid]
        variations = tuples(source_tables, gid, points)
        facts[gid] = {"default_points": points, "tuples": variations}
    for case in oracle["cases"]:
        normalized = [mapped_normal(case["effective_axes"][axis["tag"]], axis, oracle["avar"][i]["map"]) for i,axis in enumerate(oracle["axes"])]
        case["normalized_after_avar"] = normalized
        for glyph in case["glyphs"]:
            fact = facts[glyph["gid"]]
            points = [point[:] for point in fact["default_points"]]
            for variation in fact["tuples"]:
                axis = next(i for i,v in enumerate(variation["peak"]) if v)
                scalar = max(0, normalized[axis]/variation["peak"][axis])
                assert scalar <= 1
                for point, delta in zip(points, variation["all_point_deltas"]):
                    point[0] += scalar*delta[0]
                    point[1] += scalar*delta[1]
            xs, ys = [p[0] for p in points], [p[1] for p in points]
            assert len(set(xs)) == 2 and len(set(ys)) == 2 and max(ys)-min(ys) == 175
            rect = [glyph["x"]+min(xs)/10, glyph["baseline"]-max(ys)/10, glyph["x"]+max(xs)/10, glyph["baseline"]-min(ys)/10]
            glyph["unhinted_rectangle_css"] = rect
            glyph["unhinted_area_css"] = (rect[2]-rect[0])*(rect[3]-rect[1])
    shutil.copyfile(source, root/oracle["font"]["file"])
    html = '<!doctype html><html><head><style>@font-face{font-family:OracleVF;src:url("variabletest_matching.ttf");font-weight:100 900}html,body{margin:0;padding:0;width:900px;height:1820px;background:white}.g{position:absolute;font-family:OracleVF;font-size:100px;line-height:120px;font-weight:400;font-style:normal;font-synthesis:none}</style></head><body>'
    for case in oracle["cases"]:
        settings = case["styles"]["font-variation-settings"]
        weight = case.get("high_level_font_weight", 400)
        for glyph in case["glyphs"]:
            html += f'<span class="g" style=\'left:{glyph["x"]}px;top:{case["top"]}px;font-weight:{weight};font-variation-settings:{settings}\'>{glyph["text"]}</span>'
    html += '</body></html>'
    (root/"document.html").write_text(html)
    oracle.update({"schema":"pliego.independent-variable-font-rectangle-oracle","version":2,
                   "captured_font":oracle["captured_font"],
                   "source_font_provenance":{"source_sha256":oracle["font"]["sha256"],"sanitization_proof":"checker verifies pinned sanitized resource and identical table/point facts"},
                   "parser_scope":"ONLY4pinnedaxisaligned4oncurvepointrectangleglyphs. Embeddedunitaxisgvarpeaks,zeroYdeltas,omittedXpointsrequireexplicitsameXcoordinate. Noarbitrarygvar/IUP/CFF/fontsupport.",
                   "identical_tables":{tag:sha(source_tables[tag]) for tag in identical},"independent_glyph_facts":facts,
                   "predeclared_checks":{"coverage":"EverypageRGBchannel<=1byte from exact analyticrectfractionalarea,blackoverwhite,physicalclip. Noedgeexemptions;roundtonearestbyte,AAcoverageperoperation.","canonical":"52fixedglyphids/positions;actualeffectivecoordinatesmustmatchauthoredrequests;sourceinputhashandsanitizedcapturehashdistinctexplicitpins.","controls":"All11nondefaultcases:passingactualbaseline+wrongdefaultrectmutantchangedpixels>0ANDmaxdifference>1. Unknownaxisno-op/defaultexplicit."},
                   "oracle_limits":"IndependentparsedunhintedrectgeometryONLYpinnedsyntheticfont. Hintedv1masks/failurespreserved;nohinted3percentpassclaim.NoADR0020expansion.",
                   "fixture_spec_sha256":sha(Path(__file__).with_name("fixture.json").read_bytes()),"generator_sha256":sha(Path(__file__).read_bytes())})
    oracle["files"] = {p.name:sha(p.read_bytes()) for p in root.iterdir()}
    (root/"oracle.json").write_text(json.dumps(oracle,indent=2)+"\n")
    print(root/"oracle.json",sha((root/"oracle.json").read_bytes()))


if __name__ == "__main__":
    main()

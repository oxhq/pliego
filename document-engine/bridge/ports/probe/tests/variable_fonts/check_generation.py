# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Pinned four-glyph independent unhinted rectangle coverage, not a font engine."""
import argparse
import json
from pathlib import Path
import struct
import subprocess

import numpy as np
from PIL import Image

from prepare_fixture import sha, tables, simple_points, tuples


def bound(path, descriptor):
    data = path.read_bytes()
    assert len(data) == descriptor['bytes'] and sha(data) == descriptor['sha256'], str(path)
    return data


def paint_rect(image, rect):
    x0, y0, x1, y1 = rect
    height, width = image.shape
    xa, xb = max(0, int(np.floor(x0))), min(width, int(np.ceil(x1)))
    ya, yb = max(0, int(np.floor(y0))), min(height, int(np.ceil(y1)))
    xs, ys = np.arange(xa, xb), np.arange(ya, yb)
    cx = np.maximum(0, np.minimum(xs+1, x1)-np.maximum(xs, x0))
    cy = np.maximum(0, np.minimum(ys+1, y1)-np.maximum(ys, y0))
    coverage = cy[:, None]*cx[None, :]
    image[ya:yb, xa:xb] *= 1-coverage


def expected_page(oracle, wrong_case=None):
    width, height = oracle["page_size"]
    image = np.full((height, width), 255., dtype=np.float64)
    for index, case in enumerate(oracle["cases"]):
        for j, glyph in enumerate(case["glyphs"]):
            rect = glyph["unhinted_rectangle_css"]
            if index == wrong_case:
                default = oracle["cases"][0]["glyphs"][j]["unhinted_rectangle_css"]
                rect = [default[0], default[1]+case["top"], default[2], default[3]+case["top"]]
            paint_rect(image, rect)
    return np.floor(image+.5).astype(np.uint8)


def compare(actual, expected):
    difference = np.abs(actual.astype(np.int16)-expected[:, :, None].astype(np.int16))
    maximum = int(difference.max())
    return {"passed": maximum <= 1, "maximum_rgb_difference": maximum,
            "pixels_exceeding_one_byte": int(np.any(difference > 1, axis=2).sum()),
            "mae_rgb": float(difference.mean())}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("proof", type=Path)
    parser.add_argument("oracle", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--cairo", type=Path, required=True)
    parser.add_argument('--cairo-sha256', required=True, help='Explicit sha256: digest of the reference executable')
    parser.add_argument('--delivery', type=Path, help='Relocated retained delivery directory')
    parser.add_argument('--native-page', type=Path, help='Relocated retained native page PNG')
    parser.add_argument('--source-font', type=Path, help='Original source font, otherwise proof/assets/<font>')
    args = parser.parse_args()
    if not __debug__:
        raise RuntimeError('run without Python -O; checker assertions are required')
    args.output.mkdir(exist_ok=False)
    oracle_bytes = args.oracle.read_bytes()
    oracle = json.loads(oracle_bytes)
    assert oracle["schema"] == "pliego.independent-variable-font-rectangle-oracle" and oracle["version"] == 2
    assert oracle["expected_case_count"] == len(oracle["cases"]) == 13
    assert oracle["expected_glyph_operation_count"] == sum(len(c["glyphs"]) for c in oracle["cases"]) == 52
    generation_bytes = (args.proof/"generation.json").read_bytes()
    generation = json.loads(generation_bytes)
    assert generation["oracle"]["sha256"] == sha(oracle_bytes), "generation bound to another oracle"
    metadata = generation["generation"]["metadata"]
    delivery = args.delivery or Path(generation["generation"]["delivery"])
    assert metadata["status"] == "success"
    assert all(generation["checks"].values()) and generation["checks"]["native_render_count"] == 1
    assert metadata["engine"] == generation["preview"]["receipt"]["engine"]
    original_bytes = bound(args.source_font or args.proof/"assets"/oracle["font"]["file"], oracle["font"])
    captured_font = delivery/"resources"/oracle["captured_font"]["sha256"].split(":")[1]
    captured_bytes = bound(captured_font, oracle["captured_font"])
    original_tables, captured_tables = tables(original_bytes), tables(captured_bytes)
    for tag, digest in oracle['identical_tables'].items():
        assert sha(original_tables[tag]) == digest and original_tables[tag] == captured_tables[tag]
    for gid in range(2, 6):
        points = simple_points(original_tables, gid)
        assert points == simple_points(captured_tables, gid)
        assert tuples(original_tables, gid, points) == tuples(captured_tables, gid, points)
    bundle = json.loads(bound(delivery/"bundle.json", metadata["delivery"]["bundle"]))
    for descriptor in bundle["entries"]:
        bound(delivery/descriptor["path"], descriptor)
    pdf = args.proof/"frozen-export.pdf"
    bound(pdf, metadata["delivery"]["pdf"])
    scene = json.loads(bound(args.proof/"frozen-scene.json", metadata["delivery"]["scene"]))
    assert len(scene["pages"]) == 1
    operations = scene["pages"][0]["operations"]
    width, height = [n*60 for n in oracle["page_size"]]
    white = {"type":"path", "bounds":{"x":0,"y":0,"width":width,"height":height},
             "data":f"M 0 0 L {width} 0 L {width} {height} L 0 {height} Z", "fill":{"r":255,"g":255,"b":255,"a":255},"fill_rule":"non-zero"}
    assert operations[:2] == [white, white]
    operations = operations[2:]
    assert len(operations) == oracle["expected_glyph_operation_count"]
    facts = []
    for index, case in enumerate(oracle["cases"]):
        for j, glyph in enumerate(case["glyphs"]):
            operation = operations[index*4+j]
            assert operation["type"] == "text" and operation["text"] == glyph["text"]
            assert operation["font"]["resource"] == oracle["captured_font"]["sha256"]
            assert operation["font"]["face_index"] == 0 and not operation["font"]["synthetic_bold"]
            assert operation["font_size_app_units"] == 6000 and len(operation["glyphs"]) == 1
            positioned = operation["glyphs"][0]
            assert positioned["id"] == glyph["gid"] and positioned["x"] == glyph["x"]*60 and positioned["y"] == glyph["baseline"]*60
            values = {v["tag"].to_bytes(4,"big").decode("ascii"):struct.unpack(">f",struct.pack(">I",v["value_f32_bits"]))[0] for v in operation["font"]["variations"]}
            for axis in oracle["axes"]:
                value = values.get(axis["tag"], axis["default"])
                assert max(axis["minimum"],min(axis["maximum"],value)) == case["effective_axes"][axis["tag"]], f"missing/wrongnondefaultcoordinates:{case['name']}"
            facts.append({"case":case["name"],"glyph":glyph["text"],"positioned":positioned,"canonical_variations":operation["font"]["variations"],"unhinted_rectangle_css":glyph["unhinted_rectangle_css"]})
    native_path = args.native_page or Path(generation["preview"]["served_page"]["path"])
    bound(native_path, generation["preview"]["receipt"]["pages"][0])
    native_image = Image.open(native_path)
    assert list(native_image.size) == oracle["page_size"]
    native = np.asarray(native_image.convert("RGB"))
    assert sha(args.cairo.read_bytes()) == args.cairo_sha256
    command = [str(args.cairo),"-r","96","-png","-singlefile",str(pdf.resolve()),str((args.output/"cairo").resolve())]
    process = subprocess.run(command,capture_output=True,timeout=30)
    (args.output/"cairo.stderr").write_bytes(process.stderr)
    assert process.returncode == 0
    reference = np.asarray(Image.open(args.output/"cairo.png").convert("RGB"))
    expected = expected_page(oracle)
    Image.fromarray(expected).save(args.output/"analytic-expected.png")
    baselines = {"native":compare(native,expected),"pdf_cairo":compare(reference,expected)}
    controls = []
    for index, case in enumerate(oracle["cases"]):
        if case["name"] in ["default","unknown-axis"]:
            continue
        wrong = expected_page(oracle,wrong_case=index)
        changed = int((wrong != expected).sum())
        maximum = int(np.abs(wrong.astype(np.int16)-expected.astype(np.int16)).max())
        controls.append({"case":case["name"],"changed_pixels":changed,"mutant_max_difference":maximum,
                         "discrimination_demonstrated":all(v["passed"] for v in baselines.values()) and changed>0 and maximum>1})
    passed = all(v["passed"] for v in baselines.values()) and len(controls)==11 and all(c["discrimination_demonstrated"] for c in controls)
    report = {"schema":"pliego.independent-variable-font-rectangle-result","version":2,"passed":passed,
              "engine":metadata["engine"],"source_pdf":metadata["delivery"]["pdf"],"source_scene":metadata["delivery"]["scene"],
              "generation_sha256":sha(generation_bytes),"oracle_sha256":sha(oracle_bytes),"checker_sha256":sha(Path(__file__).read_bytes()),
              "parser_sha256":sha(Path(__file__).with_name("prepare_fixture.py").read_bytes()),
              "control_kind":"Analytic wrong-default oracle mutations, not native rerenders",
              "cairo_sha256":sha(args.cairo.read_bytes()),"cairo_command":command,
              "parser_scope":oracle["parser_scope"],"predeclared_checks":oracle["predeclared_checks"],
              "baselines":baselines,"controls":controls,"canonical_facts":facts}
    (args.output/"result.json").write_text(json.dumps(report,indent=2)+"\n")
    print(json.dumps({"passed":passed,"baselines":baselines,"controls":len(controls)}))
    raise SystemExit(0 if passed else 1)


if __name__ == "__main__":
    main()

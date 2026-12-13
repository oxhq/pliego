# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Independent authored PNG geometry/color/alpha checks at ordinary 96 DPI.

This separate image fixture gate does not enlarge the text/rectangle Cairo96
profile. Every compared image is actually rendered at 96 DPI; no resampling.
"""

import argparse
import json
import math
import struct
import sys
from pathlib import Path

import numpy as np
import PIL
from PIL import Image

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
sys.path.insert(0, str(HERE.parent / "cairo96"))
from common import digest, load, read_file, require, run, save, sha


def png_header(data):
    require(data[:8] == b"\x89PNG\r\n\x1a\n", "PNG signature differs")
    offset, kinds, header = 8, [], None
    while offset < len(data):
        length = struct.unpack(">I", data[offset:offset + 4])[0]
        kind = data[offset + 4:offset + 8]
        require(offset + length + 12 <= len(data), "truncated PNG chunk")
        kinds.append(kind.decode("ascii"))
        if kind == b"IHDR":
            header = struct.unpack(">IIBBBBB", data[offset + 8:offset + 8 + length])
        offset += length + 12
    require(kinds == ["IHDR", "IDAT", "IEND"], "only authored metadata-free static PNG encoding is tested")
    require(header is not None and header[2:] == (8, 6, 0, 0, 0), "only static noninterlaced RGBA8 is tested")
    return header[:2]


def fixture(path, identity):
    require(sha(path) == identity, "fixture manifest identity differs")
    manifest = load(path)
    authored = load(HERE / "fixture.json")
    require(manifest["schema"] == "pliego.png96-fixture" and manifest["version"] == 1, "unknown PNG fixture")
    require(manifest["authored_fixture_sha256"] == sha(HERE / "fixture.json"), "authored fixture identity differs")
    require(manifest["generator_sha256"] == sha(HERE / "prepare_fixture.py"), "fixture generator identity differs")
    for key in ("id", "page", "paints", "scope"):
        require(manifest[key] == authored[key], "fixture authority differs: " + key)
    require(len(manifest["assets"]) == len(authored["assets"]), "asset inventory differs")
    assets = {}
    for observed, expected in zip(manifest["assets"], authored["assets"]):
        for key, value in expected.items():
            require(observed[key] == value, "authored PNG pixels/dimensions differ")
        require(observed["path"] == "assets/" + expected["name"], "noncanonical asset path")
        source = path.parent / observed["path"]
        data = read_file(source, observed)
        require(png_header(data) == (expected["width"], expected["height"]), "PNG header differs")
        with Image.open(source) as decoded:
            pixels = np.array(decoded.convert("RGBA"))
        require(pixels.reshape(-1, 4).tolist() == expected["rgba_pixels"], "independent PNG decode differs from authored pixels")
        assets[expected["name"]] = {**observed, "pixels": pixels}
    expected_paths = {"manifest.json"} | {entry["path"] for entry in manifest["assets"]}
    observed_paths = {item.relative_to(path.parent).as_posix() for item in path.parent.rglob("*") if item.is_file()}
    require(observed_paths == expected_paths, "extra fixture file")
    return manifest, assets


def expected_pixels(manifest, assets):
    """Area coverage, center nearest sample, straight-sRGB source-over on white.

    The fixture has at most one partially transparent image over an opaque solid.
    One byte permits RGBA8 premultiplication/rounding, not spatial displacement.
    """
    page = manifest["page"]
    image = np.full((page["height"], page["width"], 3), 255.0)
    painted = []
    for paint in manifest["paints"]:
        left, top = paint["x"] + page["margin"], paint["y"] + page["margin"]
        right, bottom = left + paint["width"], top + paint["height"]
        x0, y0 = max(0, math.floor(left)), max(0, math.floor(top))
        x1, y1 = min(page["width"], math.ceil(right)), min(page["height"], math.ceil(bottom))
        xs, ys = np.arange(x0, x1), np.arange(y0, y1)
        coverage_x = np.maximum(0, np.minimum(xs + 1, right) - np.maximum(xs, left))
        coverage_y = np.maximum(0, np.minimum(ys + 1, bottom) - np.maximum(ys, top))
        coverage = coverage_y[:, None] * coverage_x[None, :]
        if paint["kind"] == "rectangle":
            rgba = np.broadcast_to(paint["rgba"], (y1 - y0, x1 - x0, 4)).astype(float)
        else:
            asset = assets[paint["asset"]]
            sx = np.clip(np.floor((xs + 0.5 - left) * asset["width"] / paint["width"]).astype(int), 0, asset["width"] - 1)
            sy = np.clip(np.floor((ys + 0.5 - top) * asset["height"] / paint["height"]).astype(int), 0, asset["height"] - 1)
            rgba = asset["pixels"][sy[:, None], sx[None, :]].astype(float)
        alpha = rgba[:, :, 3] / 255 * coverage
        image[y0:y1, x0:x1] = rgba[:, :, :3] * alpha[:, :, None] + image[y0:y1, x0:x1] * (1 - alpha[:, :, None])
        painted.append({"id": paint["id"], "bounds_css_px": [left, top, paint["width"], paint["height"]], "box": [x0, y0, x1, y1]})
    return np.floor(image + 0.5).astype(np.uint8), painted


def decoded(path):
    with Image.open(path) as image:
        rgba = np.array(image.convert("RGBA"))
    require(np.all(rgba[:, :, 3] == 255), "opaque white-paper output required")
    return rgba[:, :, :3]


def compare(observed, expected, paints):
    require(observed.shape == expected.shape, "rendered page dimensions differ")
    residual = np.abs(observed.astype(int) - expected.astype(int)).max(axis=2)
    regions = []
    for paint in paints:
        x0, y0, x1, y1 = paint["box"]
        part = residual[y0:y1, x0:x1]
        regions.append({**paint, "pixels": int(part.size), "maximum_RGB_error": int(part.max()), "failed_pixels": int((part > 1).sum())})
    return {"passed": not np.any(residual > 1), "pixels": int(residual.size), "failed_pixels": int((residual > 1).sum()), "maximum_RGB_error": int(residual.max()), "regions": regions}


def capture_facts(scene, manifest, assets):
    require(len(scene["pages"]) == 1, "one authored image page required")
    page = scene["pages"][0]
    require(page["size_app_units"] == {"width": manifest["page"]["width"] * 60, "height": manifest["page"]["height"] * 60}, "authored page geometry differs")
    require(len(page["operations"]) == len(manifest["paints"]), "authored paint inventory differs")
    for operation, paint in zip(page["operations"], manifest["paints"]):
        expected_bounds = {key: round((paint[key] + (manifest["page"]["margin"] if key in ("x", "y") else 0)) * 60) for key in ("x", "y", "width", "height")}
        require(operation["bounds"] == expected_bounds, "captured geometry differs from authored CSS")
        if paint["kind"] == "image":
            require(operation["type"] == "image" and operation["media_type"] == "image/png", "captured PNG paint differs")
            require(operation["resource"] == assets[paint["asset"]]["sha256"], "captured image body differs from authored asset")
        else:
            require(operation["type"] == "path" and operation["fill"] == dict(zip(("r", "g", "b", "a"), paint["rgba"])), "captured rectangle paint differs")
    return {"passed": True, "image_operations": sum(p["kind"] == "image" for p in manifest["paints"]), "authority": "separately authored CSS boxes, PNG bodies, colors and paint order"}


def score_controls(path, expected, paints, baseline_pixels, binary_sha256):
    report = load(path)
    require(report["status"] == "passed-native-image-controls-oracle-pending", "native image controls did not complete")
    require(report["native"]["sha256"] == binary_sha256 and report["original_source_unchanged"], "native control identity/source differs")
    require(report["harness"]["sha256"] == sha(HERE / "native_controls.php"), "native control harness differs from reviewed source")
    rejected = {"missing-image", "alternate-png-original-binding", "same-size-image-corruption", "malformed-png-consistent-binding"}
    mutations = {"alternate-png-consistent-binding", "image-omitted", "image-x-plus60", "image-width-plus60", "alpha-before-backing"}
    require(set(report["cases"]) == rejected | mutations | {"valid"}, "exact native image control inventory required")
    results = []
    for name, case in report["cases"].items():
        if name in rejected:
            require(case["process"]["exit"] != 0 and not case["outputs"], "image admission control returned output")
            results.append({"case": name, "native_rejected": True})
            continue
        require(case["process"]["exit"] == 0 and len(case["outputs"]) == 1, "native pixel control must actually render one page")
        output = case["outputs"][0]
        png = Path(output["path"])
        require(png.resolve().is_relative_to(path.parent.resolve()), "native control PNG escaped its retained evidence root")
        read_file(png, output)
        pixels = decoded(png)
        assessment = compare(pixels, expected, paints)
        changed = int(np.any(pixels != baseline_pixels, axis=2).sum())
        if name == "valid":
            require(assessment["passed"] and changed == 0, "fresh native control baseline differs")
        else:
            require(not assessment["passed"] and changed > 0, "actual rerendered mutation evaded authored oracle")
        results.append({"case": name, "rendered_png_sha256": sha(png), "changed_pixels": changed, "authored_oracle_passed": assessment["passed"], "failed_pixels": assessment["failed_pixels"], "maximum_RGB_error": assessment["maximum_RGB_error"]})
    return {"passed": True, "report_sha256": sha(path), "cases": results,
            "boundary": "Five scene/resource mutations are actual native rerenders with original PDF held fixed as a negative-control reference; they are not new valid PDF generations."}


def provenance(dirty_patch):
    head = run(["git", "-C", REPO, "rev-parse", "HEAD"])
    status = run(["git", "-C", REPO, "status", "--porcelain"])
    require(head.returncode == status.returncode == 0, "source provenance unavailable")
    require(not any(line.startswith(b"??") for line in status.stdout.splitlines()), "stage intended new source before qualification")
    result = {"head": head.stdout.decode().strip(), "status": status.stdout.decode(), "clean": not status.stdout}
    if status.stdout:
        patch = run(["git", "-C", REPO, "diff", "--binary", "HEAD"])
        require(dirty_patch is not None and patch.returncode == 0 and dirty_patch.read_bytes() == patch.stdout, "exact source patch required")
        result["patch_sha256"] = sha(dirty_patch)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("proof", "fixture", "renderer", "cairo", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    for name in ("fixture-sha256", "renderer-sha256", "renderer-source"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--dirty-patch", type=Path)
    parser.add_argument("--native-controls", type=Path, required=True)
    args = parser.parse_args()
    require(not args.output.exists() and args.output.parent.is_dir(), "fresh output directory required")
    source = provenance(args.dirty_patch)
    require(source["head"] == args.renderer_source, "source HEAD differs from renderer")
    require(sha(args.renderer) == args.renderer_sha256, "native binary differs")
    probe = run([args.renderer, "--preview-contract-probe"])
    require(probe.returncode == 0, "native preview probe failed")
    engine = json.loads(probe.stdout)["engine"]
    require(engine["source_commit"] == args.renderer_source and engine["runtime"]["binary_sha256"] == args.renderer_sha256, "native engine binding differs")
    manifest, assets = fixture(args.fixture, args.fixture_sha256)
    gate = load(args.proof / "gate.json")
    require(gate["status"] == "passed-bounded-functional-gate", "installed native image workflow did not pass")
    require(gate["mode"] == "installed-consumer" and gate["native"]["sha256"] == args.renderer_sha256, "installed/native proof identity differs")
    require(gate["test"]["sha256"] == sha(REPO / "sdk/laravel/tests/production_review_test.php"), "installed workflow test differs from current source")
    require(gate["png_fixture"]["manifest"]["sha256"] == args.fixture_sha256 and sha(args.proof / "png-fixture.json") == args.fixture_sha256, "installed fixture identity differs")
    receipt = gate["preview"]["receipt"]
    require(receipt["engine"] == engine and receipt["renderer"] == "vello-cpu" and receipt["dpi"] == 96 and receipt["scale"] == 1, "preview profile differs")
    scene, pdf, native_path = args.proof / "frozen-scene.json", args.proof / "frozen-export.pdf", args.proof / "review-pages/page-0001.png"
    require(sha(scene) == receipt["source"]["scene"]["sha256"] and sha(pdf) == receipt["source"]["pdf"]["sha256"], "frozen scene/PDF identity differs")
    require(len(receipt["pages"]) == 1 and sha(native_path) == receipt["pages"][0]["sha256"], "native page identity differs")
    facts = capture_facts(load(scene), manifest, assets)
    profile = load(HERE.parent / "cairo96/profile.json")
    dependencies = {"numpy": np.__version__, "Pillow": PIL.__version__}
    require(dependencies == profile["python_dependencies"], "numeric/image dependency versions differ from the pinned environment")
    require(sha(args.cairo) == profile["reader"]["sha256"], "independent Cairo reference differs")
    expected, paints = expected_pixels(manifest, assets)
    native_pixels = decoded(native_path)
    native = compare(native_pixels, expected, paints)
    controls = score_controls(args.native_controls, expected, paints, native_pixels, args.renderer_sha256)
    args.output.mkdir()
    command = [args.cairo, "-r", "96", "-png", pdf, args.output / "reference"]
    reader = run(command)
    (args.output / "reader.stdout").write_bytes(reader.stdout)
    (args.output / "reader.stderr").write_bytes(reader.stderr)
    require(reader.returncode == 0, "independent PDF rasterization failed")
    references = list(args.output.glob("reference-*.png"))
    require(len(references) == 1, "independent PDF page count differs")
    reference = compare(decoded(references[0]), expected, paints)
    Image.fromarray(expected).save(args.output / "authored-expected.png")
    require(provenance(args.dirty_patch) == source and sha(args.renderer) == args.renderer_sha256, "source/native changed during check")
    require(sha(args.cairo) == profile["reader"]["sha256"], "Cairo changed during independent rasterization")
    report = {"schema": "pliego.png96-authored-result", "version": 1, "tested_fixture_passed": native["passed"] and reference["passed"],
              "scope": manifest["scope"], "source": source, "engine": engine, "fixture_sha256": args.fixture_sha256,
              "gate_sha256": sha(args.proof / "gate.json"), "scene_sha256": sha(scene), "pdf_sha256": sha(pdf),
              "native_png_sha256": sha(native_path), "reference_png_sha256": sha(references[0]), "reader_sha256": sha(args.cairo),
              "reader_command": [str(value) for value in command], "module_hashes": {p.name: sha(p) for p in HERE.glob("*.py")},
              "python_dependencies": dependencies, "assets": [{key: value for key, value in asset.items() if key != "pixels"} for asset in assets.values()],
              "authored_fixture_sha256": sha(HERE / "fixture.json"), "shared_common_sha256": sha(HERE.parent / "cairo96/common.py"),
              "native": native, "Cairo_PDF": reference, "authored_capture_facts": facts,
              "original_text_rectangle_profile_unchanged": True, "native_control_oracle": controls}
    save(args.output / "result.json", report)
    print("authored PNG96 baseline passed" if report["tested_fixture_passed"] else "authored PNG96 baseline failed")
    raise SystemExit(0 if report["tested_fixture_passed"] else 1)


if __name__ == "__main__":
    main()

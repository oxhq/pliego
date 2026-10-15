# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Bounded native zoom proof from exact retained deliveries and original PDFs.

The reference is actually rendered by pinned pdftocairo at 96*scale DPI. The
strict analytic variable/PNG checks are separate from raw reader diagnostics;
neither expands or modifies the Cairo96 normal-font acceptance profile.
"""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import struct
import subprocess
import sys

import numpy as np
from PIL import Image

from analytic import (compare_analytic, dimensions, enlargement_controls,
                      image_metrics, require, rgba_image)

HERE = Path(__file__).resolve().parent
PIXEL_LIMIT = 16_000_000
RESULT_KEYS = {"schema", "version", "engine", "source", "renderer", "page", "scale",
               "dpi", "width", "height", "output"}


def sha(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def file_sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return "sha256:" + digest.hexdigest()


def descriptor(path):
    return {"path": str(path.absolute()), "bytes": path.stat().st_size, "sha256": file_sha(path)}


def bound(item):
    path = Path(item["path"])
    require(type(item["bytes"]) is int and 0 <= item["bytes"] <= 128 * 1024 * 1024, "bounded integer descriptor byte count required")
    require(path.is_file() and not path.is_symlink(), "plain retained file required")
    data = path.read_bytes()
    require(len(data) == item["bytes"] and sha(data) == item["sha256"], "retained descriptor mismatch: " + str(path))
    return data


def relative(root, name):
    path = PurePosixPath(name)
    require(name == path.as_posix() and not path.is_absolute() and path.parts
            and all(part not in (".", "..") and ":" not in part and "\\" not in part for part in path.parts),
            "closed relative POSIX artifact path required")
    result = root.joinpath(*path.parts)
    require(not result.is_symlink(), "artifact symlink rejected")
    return result


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()


def save(path, value):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def run(command, cwd=None, stdin=None):
    return subprocess.run([str(arg) for arg in command], cwd=cwd, input=stdin,
                          capture_output=True, timeout=120,
                          creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))


class PrivateJobStager:
    """Create each Windows root with the SDK's protected owner-only DACL."""

    def __init__(self, php=None, autoload=None):
        require(os.name != "nt" or (php is not None and autoload is not None),
                "Windows proof jobs require explicit --php and --autoload")
        self.php, self.autoload = php, autoload
        self.sdk = None
        self.helper = HERE / "create_private_job.php"

    def create(self, job):
        if self.php is None:
            job.mkdir(mode=0o700)
            return
        command = [self.php, self.helper, self.autoload, job.absolute()]
        try:
            process = subprocess.run([str(arg) for arg in command], capture_output=True, timeout=20,
                                     creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        except subprocess.TimeoutExpired as error:
            (job.parent / (job.name + ".staging.stdout")).write_bytes((error.stdout or b"")[:65_536])
            (job.parent / (job.name + ".staging.stderr")).write_bytes((error.stderr or b"")[:65_536])
            raise RuntimeError("private-job stager exceeded 20 seconds; job was not submitted to native") from error
        (job.parent / (job.name + ".staging.stdout")).write_bytes(process.stdout[:65_536])
        (job.parent / (job.name + ".staging.stderr")).write_bytes(process.stderr[:65_536])
        require(len(process.stdout) <= 65_536 and len(process.stderr) <= 65_536,
                "private-job stager exceeded bounded status output")
        require(process.returncode == 0, "private-job stager failed: " + process.stderr.decode("utf-8", errors="replace"))
        status = json.loads(process.stdout)
        require(set(status) == {"schema","version","status","job_path","sdk_file","sdk_sha256"}
                and status["schema"] == "pliego.preview-resolution-private-job"
                and type(status["version"]) is int and status["version"] == 1
                and status["status"] == "success"
                and Path(status["job_path"]).absolute() == job.absolute(), "private-job stager returned another root")
        require(job.is_dir() and not job.is_symlink() and not any(job.iterdir()), "fresh empty protected root required")
        sdk = descriptor(Path(status["sdk_file"]))
        require(sdk["sha256"] == status["sdk_sha256"], "private-job stager SDK bytes differ")
        require(self.sdk is None or self.sdk == sdk, "private-job stager changed SDK implementation between jobs")
        self.sdk = sdk
        save(job.parent / (job.name + ".staging.json"), status)

    def evidence(self):
        if self.sdk is not None:
            require(descriptor(Path(self.sdk["path"])) == self.sdk, "private-job staging SDK changed after use")
        return {"mode":"sdk-private-root" if self.php is not None else "unix-mode-0700",
                "timeout_seconds":20,"php":descriptor(self.php) if self.php else None,
                "autoload":descriptor(self.autoload) if self.autoload else None,
                "helper":descriptor(self.helper) if self.php else None,"sdk_implementation":self.sdk}


def verify_case(case):
    for key in ("metadata", "scene", "pdf", "base_png", "oracle"):
        bound(case[key])
    scene = json.loads(bound(case["scene"]))
    require(len(scene["pages"]) == 1, "this frozen qualification inventory requires one page per case")
    source = case["source"]
    require(case["scene"]["sha256"] == source["scene"]["sha256"]
            and case["pdf"]["sha256"] == source["pdf"]["sha256"], "frozen source differs from retained preview source")
    delivery = Path(case["delivery"])
    manifest_path = relative(delivery, source["bundle"]["path"])
    manifest = json.loads(bound({**source["bundle"], "path": str(manifest_path)}))
    expected = {source["bundle"]["path"]}
    for item in manifest["entries"]:
        bound({**item, "path": str(relative(delivery, item["path"]))})
        require(item["path"] not in expected, "duplicate bundle entry")
        expected.add(item["path"])
    actual = {path.relative_to(delivery).as_posix() for path in delivery.rglob("*") if path.is_file()}
    require(actual == expected, "retained delivery has extra or missing files")
    for key in ("scene", "pdf"):
        require(bound({**source[key], "path": str(relative(delivery, source[key]["path"]))}) == bound(case[key]),
                "frozen and canonical delivery bytes differ")
    return scene["pages"][0], json.loads(bound(case["oracle"]))


def variable_paints(case, page, oracle):
    # Reuse the restricted independent font parser, never the production renderer.
    sys.path.insert(0, str(HERE.parent / "variable_fonts"))
    import prepare_fixture as parser
    require((oracle["schema"], oracle["version"]) == ("pliego.independent-variable-font-rectangle-oracle", 2), "unknown variable oracle")
    require(len(oracle["cases"]) == 13 and sum(len(c["glyphs"]) for c in oracle["cases"]) == 52,
            "full 13-case/52-glyph inventory required")
    original = Path(case["oracle"]["path"]).parent / oracle["font"]["file"]
    captured = Path(case["delivery"]) / "resources" / oracle["captured_font"]["sha256"].split(":")[1]
    source_tables = parser.tables(bound({**oracle["font"], "path": str(original)}))
    captured_tables = parser.tables(bound({**oracle["captured_font"], "path": str(captured)}))
    for tag, expected in oracle["identical_tables"].items():
        require(sha(source_tables[tag]) == expected and source_tables[tag] == captured_tables[tag], "font table binding differs")
    for gid in range(2, 6):
        points = parser.simple_points(source_tables, gid)
        require(points == parser.simple_points(captured_tables, gid)
                and parser.tuples(source_tables, gid, points) == parser.tuples(captured_tables, gid, points), "font glyph facts differ")
    require(dimensions(page, 1) == tuple(oracle["page_size"]), "variable physical page differs")
    width, height = (coordinate * 60 for coordinate in oracle["page_size"])
    white = {"type":"path", "bounds":{"x":0,"y":0,"width":width,"height":height},
             "data":f"M 0 0 L {width} 0 L {width} {height} L 0 {height} Z",
             "fill":{"r":255,"g":255,"b":255,"a":255},"fill_rule":"non-zero"}
    require(len(page["operations"]) == 54 and page["operations"][:2] == [white, white], "variable white background differs")
    paints = []
    for i, authored in enumerate(oracle["cases"]):
        for j, glyph in enumerate(authored["glyphs"]):
            op = page["operations"][2 + 4 * i + j]
            require(op["type"] == "text" and op["text"] == glyph["text"]
                    and op["font"]["resource"] == oracle["captured_font"]["sha256"]
                    and op["font"]["face_index"] == 0 and not op["font"]["synthetic_bold"]
                    and op["font_size_app_units"] == 6000 and op["color"] == {"r":0,"g":0,"b":0,"a":255}
                    and len(op["glyphs"]) == 1
                    and all(op["glyphs"][0][key] == value for key,value in
                            {"id":glyph["gid"], "x":glyph["x"]*60, "y":glyph["baseline"]*60}.items()),
                    "canonical variable glyph facts differ")
            values = {v["tag"].to_bytes(4, "big").decode(): struct.unpack(">f", struct.pack(">I", v["value_f32_bits"]))[0]
                      for v in op["font"]["variations"]}
            for axis in oracle["axes"]:
                value = values.get(axis["tag"], axis["default"])
                require(max(axis["minimum"], min(axis["maximum"], value)) == authored["effective_axes"][axis["tag"]],
                        "variable axis/clamp facts differ")
            paints.append({"rect": glyph["unhinted_rectangle_css"], "rgba": [0, 0, 0, 255]})
    return paints


def png_paints(case, page, oracle):
    authored = json.loads((HERE.parent / "png96" / "fixture.json").read_bytes())
    require(all(oracle[key] == authored[key] for key in ("id", "page", "paints", "scope")), "authored PNG geometry differs")
    assets = {item["name"]: item for item in oracle["assets"]}
    for expected in authored["assets"]:
        require(all(assets[expected["name"]][key] == value for key, value in expected.items()), "authored PNG pixel authority differs")
        item = assets[expected["name"]]
        bound({**item, "path": str(Path(case["delivery"]) / "resources" / item["sha256"].split(":")[1])})
    paints = []
    require(len(page["operations"]) == len(oracle["paints"]), "PNG operation count differs")
    for op, paint in zip(page["operations"], oracle["paints"]):
        x, y = (paint[key] + oracle["page"]["margin"] for key in ("x", "y"))
        rect = [x, y, x + paint["width"], y + paint["height"]]
        require(op["bounds"] == {"x":round(x*60), "y":round(y*60), "width":round(paint["width"]*60), "height":round(paint["height"]*60)},
                "canonical PNG bounds differ from authored bounds")
        if paint["kind"] == "rectangle":
            require(op["type"] == "path" and op["fill"] == dict(zip(("r","g","b","a"), paint["rgba"])), "PNG backing differs")
            paints.append({"rect": rect, "rgba": paint["rgba"]})
        else:
            asset = assets[paint["asset"]]
            require(op["type"] == "image" and op["resource"] == asset["sha256"], "PNG captured resource differs")
            paints.append({"rect": rect, "pixels": np.array(asset["rgba_pixels"], dtype=np.uint8).reshape(asset["height"], asset["width"], 4)})
    return paints


def anchors(case, page, oracle):
    result = []
    for index, authored in enumerate(oracle["cases"]):
        if case["kind"] == "icc":
            require(page["operations"][index]["resource"] == authored["input_sha256"], "ICC resource differs")
            x, y, radius, tolerance = 0, index * 96, 4, 1
        else:
            require(any(op.get("resource") == authored["sha256"] and op.get("bounds") ==
                        {"x":authored["x"]*60,"y":authored["y"]*60,"width":authored["width"]*60,"height":authored["height"]*60}
                        for op in page["operations"]), "JPEG/EXIF operation facts differ")
            x, y = authored["x"], authored["y"]
            radius, tolerance = (2, 2) if case["kind"] == "orientation" else (4, 2)
        for sample in authored.get("samples", authored.get("anchors", [])):
            cx, cy = sample["center"]
            result.append({"case":authored["name"], "center":[x + cx, y + cy], "radius":radius,
                           "far_radius":radius + (1 if case["kind"] == "orientation" else 0),
                           "expected_rgb":sample.get("expected_rgb", sample.get("expected_white_rgba", []))[:3], "tolerance":tolerance})
    return result


def check_anchors(image, samples, scale):
    results = []
    for sample in samples:
        x, y = (int(coordinate * scale) for coordinate in sample["center"])
        radius = sample["radius"] * scale
        far_radius = sample["far_radius"] * scale
        box = (x-radius, y-radius, x+far_radius, y+far_radius)
        require(0 <= box[0] < box[2] <= image.width and 0 <= box[1] < box[3] <= image.height, "authored anchor outside scaled page")
        pixels = np.asarray(image.crop(box).convert("RGB"))
        maximum = int(np.abs(pixels.astype(np.int16) - np.array(sample["expected_rgb"], dtype=np.int16)).max())
        results.append({**sample, "scaled_box":box, "maximum_RGB_error":maximum, "passed":maximum <= sample["tolerance"]})
    require(results, "nonempty authored anchor inventory required")
    return {"passed": all(item["passed"] for item in results), "anchors":results}


def native_call(renderer, delivery, job, request, stager):
    stager.create(job)
    shutil.copytree(delivery, job / "input", copy_function=shutil.copyfile)
    before = {path.relative_to(job / "input").as_posix():sha(path.read_bytes()) for path in (job / "input").rglob("*") if path.is_file()}
    process = run([renderer, "preview-resolution-api2"], cwd=job, stdin=canonical(request))
    after = {path.relative_to(job / "input").as_posix():sha(path.read_bytes()) for path in (job / "input").rglob("*") if path.is_file()}
    require(before == after, "native resolution mutated canonical input")
    return process


def request_for(case, scale):
    return {"schema":"pliego.preview-resolution-request", "version":1,
            "bundle_sha256":case["source"]["bundle"]["sha256"], "page":1, "scale":scale}


def expected_rejection_reason(name):
    if name.endswith("-over-pixel-budget"):
        return re.escape("preview resolution exceeds per-page pixel admission limit")
    reasons = {
        "scale-zero": re.escape("preview resolution request is not canonical version 1"),
        "scale-five": re.escape("preview resolution request is not canonical version 1"),
        "page-zero": re.escape("preview resolution request is not canonical version 1"),
        "page-two": re.escape("preview page is outside the retained scene"),
        "stale-bundle": re.escape("bundle digest mismatch"),
        "scale-float": re.escape("invalid type: floating point `2.5`, expected u32") + r" at line 1 column [1-9][0-9]*",
        "scale-boolean": re.escape("invalid type: boolean `true`, expected u32") + r" at line 1 column [1-9][0-9]*",
        "page-boolean": re.escape("invalid type: boolean `true`, expected u32") + r" at line 1 column [1-9][0-9]*",
        "scale-string": re.escape('invalid type: string "2", expected u32') + r" at line 1 column [1-9][0-9]*",
        "scale-null": re.escape("invalid type: null, expected u32") + r" at line 1 column [1-9][0-9]*",
        "unknown-field": re.escape("unknown field `unknown`, expected one of `schema`, `version`, `bundle_sha256`, `page`, `scale`") + r" at line 1 column [1-9][0-9]*",
    }
    require(name in reasons, "negative case lacks a predeclared error reason")
    return reasons[name]


def assess_rejection(process, name):
    require(process.returncode == 1 and process.stdout == b"" and 0 < len(process.stderr) <= 4096,
            "negative request must return bounded PREVIEW_ERROR and empty stdout: " + name)
    error = process.stderr.decode("utf-8")
    pattern = r"pliego: PREVIEW_ERROR: " + expected_rejection_reason(name) + r"\n"
    require(re.fullmatch(pattern, error) is not None, "negative request rejected for another reason: " + name + ": " + error[:512])
    return error


def rejection_case(renderer, case, root, name, request, stager):
    job = root / name
    process = native_call(renderer, case["delivery"], job, request, stager)
    (root / (name + ".stderr")).write_bytes(process.stderr)
    (root / (name + ".stdout")).write_bytes(process.stdout)
    error = assess_rejection(process, name)
    require({path.name for path in job.iterdir()} == {"input"},
            "invalid/overbudget request published output or succeeded: " + name)
    return {"name":name, "request":request, "exit_code":process.returncode, "no_output":True,
            "expected_reason_matched":True,"stderr":error}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--plan", type=Path, required=True)
    cli.add_argument("--plan-sha256", required=True)
    cli.add_argument("--renderer", type=Path, required=True)
    cli.add_argument("--renderer-sha256", required=True)
    cli.add_argument("--cairo", type=Path, required=True)
    cli.add_argument("--cairo-sha256", required=True)
    cli.add_argument("--php", type=Path, help="Exact PHP executable for protected Windows job staging")
    cli.add_argument("--php-sha256", help="Required hash pin when --php is supplied")
    cli.add_argument("--autoload", type=Path, help="Exact installed SDK vendor autoload for private-root staging")
    cli.add_argument("--autoload-sha256", help="Required hash pin when --autoload is supplied")
    cli.add_argument("--output", type=Path, required=True)
    cli.add_argument("--case", action="append", help="select case ids; default exact plan inventory")
    cli.add_argument("--scales", type=int, nargs="+", choices=(2,3,4), default=[2,3,4])
    args = cli.parse_args()
    args.renderer, args.cairo = args.renderer.absolute(), args.cairo.absolute()
    require(all(value is None for value in (args.php,args.php_sha256,args.autoload,args.autoload_sha256))
            or all(value is not None for value in (args.php,args.php_sha256,args.autoload,args.autoload_sha256)),
            "--php, --php-sha256, --autoload and --autoload-sha256 must be supplied together")
    if args.php is not None:
        args.php, args.autoload = args.php.absolute(), args.autoload.absolute()
        require(file_sha(args.php) == args.php_sha256 and file_sha(args.autoload) == args.autoload_sha256,
                "private-job staging executable/autoload hash pin differs")
    stager = PrivateJobStager(args.php, args.autoload)
    require(sha(args.plan.read_bytes()) == args.plan_sha256, "reviewed plan identity differs")
    require(file_sha(args.renderer) == args.renderer_sha256, "native binary identity differs")
    require(file_sha(args.cairo) == args.cairo_sha256, "same-DPI reader identity differs")
    require(not args.output.exists(), "fresh output required")
    plan = json.loads(args.plan.read_bytes())
    require((plan["schema"], plan["version"]) == ("pliego.preview-resolution-proof-plan", 1), "unknown proof plan")
    cases = plan["cases"]
    require(len(cases) == 5 and {case["kind"] for case in cases} == {"variable","png","icc","jpeg","orientation"}, "exact five-case proof inventory required")
    require(len({case["id"] for case in cases}) == 5, "unique case ids required")
    selected = [case for case in cases if args.case is None or case["id"] in args.case]
    require(selected and (args.case is None or {case["id"] for case in selected} == set(args.case)), "selected case absent")
    args.output.mkdir()
    probe = run([args.renderer, "--preview-resolution-contract-probe"])
    require(probe.returncode == 0, "resolution probe failed")
    (args.output / "contract.json").write_bytes(probe.stdout)
    contract = json.loads(probe.stdout)
    expected_contract = {"schema":"pliego.preview-resolution-contract", "version":1,
                         "request_version":1,"result_version":1,"renderer":"vello-cpu",
                         "scale_min":1,"scale_max":4,"dpi_per_scale":96,
                         "job_root_transport":"cwd-preview-resolution-v1","request_max_bytes":1_048_576,
                         "input_max_bytes":134_217_728,"page_max_count":100,"page_max_pixels":PIXEL_LIMIT,
                         "output_max_bytes":67_108_864,"raster_estimate_max_bytes":536_870_912}
    require(set(contract) == set(expected_contract) | {"engine"}
            and all(contract[key] == value and type(contract[key]) is type(value)
                    for key,value in expected_contract.items()), "resolution probe differs from locked contract")
    engine = contract["engine"]
    require(engine["runtime"]["binary_sha256"] == args.renderer_sha256, "probe binary identity differs")
    results, negatives, errors = [], [], []
    for case in selected:
        page, oracle = verify_case(case)
        paints = variable_paints(case, page, oracle) if case["kind"] == "variable" else png_paints(case, page, oracle) if case["kind"] == "png" else None
        sample_points = None if paints is not None else anchors(case, page, oracle)
        base = rgba_image(Path(case["base_png"]["path"]), dimensions(page, 1))
        if paints is not None:
            require(compare_analytic(base,page,paints,1)["passed"], "retained 96 DPI base fails the same authored geometry")
        root = args.output / case["id"]
        root.mkdir()
        for scale in args.scales:
            name = f"scale-{scale}"
            try:
                width, height = dimensions(page, scale)
                if width * height > PIXEL_LIMIT:
                    negatives.append(rejection_case(args.renderer, case, root, name + "-over-pixel-budget", request_for(case, scale), stager))
                    continue
                job = root / name
                request = request_for(case, scale)
                process = native_call(args.renderer, case["delivery"], job, request, stager)
                (root / (name + ".stderr")).write_bytes(process.stderr)
                (root / (name + ".stdout")).write_bytes(process.stdout)
                require(process.returncode == 0, "native resolution failed: " + process.stderr.decode("utf-8", errors="replace"))
                receipt = json.loads(process.stdout)
                require(process.stdout == canonical(receipt) + b"\n", "resolution result is not one canonical success frame")
                require(set(receipt) == RESULT_KEYS and receipt["schema"] == "pliego.preview-resolution-result" and receipt["version"] == 1,
                        "resolution result schema differs")
                require(all(type(receipt[key]) is int for key in ("version","page","scale","dpi","width","height")),
                        "resolution result numeric fields must be integers")
                require(canonical(receipt["engine"]) == canonical(engine) and canonical(receipt["source"]) == canonical(case["source"]) and receipt["renderer"] == "vello-cpu"
                        and receipt["page"] == 1 and receipt["scale"] == scale and receipt["dpi"] == 96*scale
                        and (receipt["width"],receipt["height"]) == (width,height), "resolution result identity/geometry differs")
                item = receipt["output"]
                require(set(item) == {"path","media_type","bytes","sha256"}
                        and item["path"] == "output/page-0001.png" and item["media_type"] == "image/png"
                        and type(item["bytes"]) is int and 0 < item["bytes"] <= 67_108_864,
                        "resolution PNG descriptor differs")
                png = relative(job, item["path"])
                require({path.name for path in job.iterdir()} == {"input","output"}
                        and {path.name for path in (job/"output").iterdir()} == {"page-0001.png"},
                        "selected-page output contains extra artifacts")
                bound({**item, "path":str(png)})
                native = rgba_image(png, (width,height))
                prefix = root / (name + "-same-DPI-reference")
                command = [args.cairo,"-r",str(96*scale),"-f","1","-l","1","-png","-singlefile",case["pdf"]["path"],prefix]
                reader = run(command)
                (root / (name + "-reader.stderr")).write_bytes(reader.stderr)
                require(reader.returncode == 0, "same-DPI PDF reader failed")
                reference = rgba_image(prefix.with_suffix(".png"), (width,height))
                native_assessment = compare_analytic(native,page,paints,scale) if paints is not None else check_anchors(native,sample_points,scale)
                reader_assessment = compare_analytic(reference,page,paints,scale) if paints is not None else check_anchors(reference,sample_points,scale)
                controls = enlargement_controls(base,native,reference,page,paints,scale) if paints is not None else []
                passed = native_assessment["passed"] and reader_assessment["passed"] and all(control["discrimination_demonstrated"] for control in controls)
                result = {"case":case["id"],"kind":case["kind"],"scale":scale,"dpi":96*scale,"passed":passed,
                          "native_receipt":receipt,"native_png":descriptor(png),"reference_png":descriptor(prefix.with_suffix(".png")),
                          "reader_command":[str(arg) for arg in command],"native":native_assessment,"same_DPI_reader":reader_assessment,
                          "raw_same_DPI_diagnostic":image_metrics(native,reference),"enlargement_controls":controls}
                save(root / (name + "-result.json"), result)
                results.append(result)
                native.close()
                reference.close()
            except Exception as error:
                errors.append({"case":case["id"],"scale":scale,"error":str(error)})
        verify_case(case)  # Recheck the unchanged original scene, resources, PDF and base.
        base.close()
    # Small invalid requests use the retained PNG delivery, with one fresh job each.
    if args.case is None:
        case = next(case for case in cases if case["kind"] == "png")
        root = args.output / "request-negatives"
        root.mkdir()
        request = request_for(case, 2)
        invalid = [(f"scale-{label}", {**request,"scale":value}) for label,value in
                   (("zero",0),("five",5),("float",2.5),("boolean",True),("string","2"),("null",None))]
        invalid += [("page-zero",{**request,"page":0}),("page-two",{**request,"page":2}),
                    ("page-boolean",{**request,"page":True}),("unknown-field",{**request,"unknown":1}),
                    ("stale-bundle",{**request,"bundle_sha256":"sha256:"+"0"*64})]
        for name, changed in invalid:
            try:
                negatives.append(rejection_case(args.renderer,case,root,name,changed,stager))
            except Exception as error:
                errors.append({"case":"request-negatives","name":name,"error":str(error)})
    selected_passed = bool(results) and all(result["passed"] for result in results) and not errors
    complete = args.case is None and set(args.scales) == {2,3,4} and len(args.scales) == 3
    passed = selected_passed and complete and len(results) == 14 and len(negatives) == 12
    report = {"schema":"pliego.preview-resolution-frozen-proof","version":1,"bounded_zoom_passed":passed,
              "selected_checks_passed":selected_passed,"complete_inventory":complete,
              "selected_cases":[case["id"] for case in selected],"selected_scales":args.scales,
              "plan":descriptor(args.plan),"renderer":descriptor(args.renderer),"reader":descriptor(args.cairo),
              "checker":descriptor(Path(__file__)),"analytic_checker":descriptor(HERE/"analytic.py"),
              "private_job_staging":stager.evidence(),
              "contract":contract,"results":results,"negative_requests":negatives,"errors":errors,
              "scope":"Exact retained five-page inventory and admitted scales only. Strict analytic geometry for pinned rectangular variable glyphs and authored PNG pixels; fixed color/orientation interior anchors for ICC/JPEG/EXIF. True same-DPI PDF rasters retained. Raw reader differences are diagnostics, not general text AA parity. No HTML recapture, arbitrary font/reader, universal PDF parity, throughput, hosted or release claim."}
    save(args.output / "result.json",report)
    print(json.dumps({"bounded_zoom_passed":passed,"selected_checks_passed":selected_passed,"complete_inventory":complete,
                      "rendered_cases":len(results),"negative_requests":len(negatives),"errors":errors}))
    raise SystemExit(0 if selected_passed else 1)


if __name__ == "__main__":
    main()

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Run the approved bounded Cairo96 contract against a portable fixture pack.

This accepts the stated reader/content contract only. Original whole-page caps
remain visible in every result; release readiness and other readers are separate.
"""

import argparse
import importlib.util
import json
import math
import re
from pathlib import Path

import numpy as np
import PIL
from PIL import Image

import checker
from background import render_background
from common import closed, load, require, run, save, sha, verify_case_closure, verify_pack

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
REQUIRED_CONTROLS = {
    "omit-actual-glyph-neighborhood": 17,
    "shift-actual-glyph-one-pixel": 17,
    "ghost-ink-inside-real-counter": 15,
    "ghost-ink-inside-broad-rectangle": 17,
    "omit-actual-barcode": 1,
    "shift-actual-barcode-one-pixel": 1,
    "wrong-actual-barcode-color": 1,
    "omit-actual-border": 1,
    "shift-actual-border-one-pixel": 1,
    "wrong-actual-border-color": 1,
    "page-order": 4,
}


def opaque_image(path, expected_size):
    with Image.open(path) as opened:
        require(opened.size == expected_size and opened.width * opened.height <= 4_000_000, "page geometry or pixel budget differs")
        rgba = np.array(opened.convert("RGBA"))
    require(np.all(rgba[:, :, 3] == 255), "opaque white-paper image required")
    return rgba[:, :, :3]


def source_provenance(repo, dirty_patch):
    head = run(["git", "-C", repo, "rev-parse", "HEAD"])
    status = run(["git", "-C", repo, "status", "--porcelain"])
    require(head.returncode == status.returncode == 0, "git provenance unavailable")
    require(not any(line.startswith(b"??") for line in status.stdout.splitlines()), "untracked source cannot be covered by a Git patch")
    result = {"head": head.stdout.decode().strip(), "status": status.stdout.decode(), "clean": not status.stdout}
    if status.stdout:
        require(dirty_patch is not None, "clean source required unless an exact retained patch is supplied")
        patch = run(["git", "-C", repo, "diff", "--binary", "HEAD"])
        require(patch.returncode == 0 and dirty_patch.read_bytes() == patch.stdout, "dirty patch is not the exact current source delta")
        result["patch_sha256"] = sha(dirty_patch)
    return result


def verify_facts(name, text, facts):
    normalized = " ".join(text.split())
    expected = facts[name]
    require(all(value in normalized for value in expected["text"]), f"authored PDF text fact missing: {name}")
    require(all(re.search(pattern, normalized) for pattern in expected.get("regex", [])), "authored numeric fact missing")
    positions = [normalized.find(value) for value in expected.get("ordered", [])]
    require(positions == sorted(positions), "authored component order differs")
    if expected.get("ordered_ledger_markers"):
        observed = re.findall(r"GL300-\d{4}", normalized)
        require(observed == [f"GL300-{index:04}" for index in range(1, 301)], "300 ledger row identities/order differ")
    return {"passed": True, "authority": expected["authority"], "text_characters": len(text)}


def verify_anchors(native, reference, anchors):
    for anchor in anchors:
        x, y = anchor["point"]
        require(0 <= y < native.shape[0] and 0 <= x < native.shape[1], "authored anchor outside page")
        expected = np.array(anchor["rgb"])
        for image in (native, reference):
            require(np.max(np.abs(image[y, x].astype(int) - expected)) <= 8, "authored pixel anchor differs")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixtures", type=Path, required=True)
    parser.add_argument("--manifest-sha256", required=True)
    parser.add_argument("--renderer", type=Path, required=True)
    parser.add_argument("--renderer-sha256", required=True)
    parser.add_argument("--renderer-source", required=True)
    parser.add_argument("--cairo", type=Path, required=True)
    parser.add_argument("--pdftotext", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--dirty-patch", type=Path)
    parser.add_argument("--require-original-whole", action="store_true",
                        help="also require all 17 unchanged original whole-page limits")
    args = parser.parse_args()
    require(not args.output.exists() and args.output.parent.is_dir(), "fresh output required")
    profile = load(HERE / "profile.json")
    facts = load(HERE / "facts.json")
    require((profile["schema"], profile["version"], profile["name"]) == ("pliego.cairo96-acceptance-profile", 1, "normal-unhinted-Cairo96-per-paint-AA"), "unsupported acceptance profile")
    require({"numpy": np.__version__, "Pillow": PIL.__version__} == profile["python_dependencies"], "numeric/image dependency versions differ from the approved profile")
    manifest = verify_pack(args.fixtures, args.manifest_sha256)
    expected_pages = profile["required_case_pages"]
    require({case["id"]: case["pages"] for case in manifest["cases"]} == expected_pages, "exact four-case/17-page inventory required")
    require(len(manifest["cases"]) == 4, "duplicate fixture case")
    provenance = source_provenance(REPO, args.dirty_patch)
    require(provenance["head"] == args.renderer_source, "renderer source must equal recorded source HEAD")
    require(sha(args.renderer) == args.renderer_sha256, "native renderer binary identity mismatch")
    probe = run([args.renderer, "--preview-contract-probe"])
    require(probe.returncode == 0, "native renderer probe failed")
    engine = json.loads(probe.stdout)["engine"]
    require(engine["source_commit"] == args.renderer_source and engine["runtime"]["binary_sha256"] == args.renderer_sha256, "native probe source identity mismatch")
    require(sha(args.cairo) == profile["reader"]["sha256"], "Cairo binary is not the approved reader")
    require(sha(args.pdftotext) == profile["reader"]["text_tool_sha256"], "PDF text tool identity mismatch")
    cairo_version = run([args.cairo, "-v"])
    require(cairo_version.returncode == 0 and cairo_version.stderr.decode().startswith("pdftocairo version 26.07.0"), "Cairo version mismatch")
    comparator = HERE.parent / "check_preview_product.py"
    require(sha(comparator) == profile["unchanged_local_metrics"]["comparator_sha256"], "original comparator changed")
    spec = importlib.util.spec_from_file_location("original_metrics", comparator)
    metrics = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(metrics)
    require((metrics.PATCH_MAE, metrics.PATCH_CHANGED_FRACTION, metrics.CHANNEL_THRESHOLD) == (8.0, 0.2, 24), "local metric constants changed")
    args.output.mkdir()
    results = []
    all_controls = []
    for case in manifest["cases"]:
        name = case["id"]
        root = closed(args.fixtures, case["path"])
        scene_path, pdf = root / "scene.json", root / "document.pdf"
        approved = profile["approved_content"][name]
        require(sha(scene_path) == approved["scene_sha256"] and sha(pdf) == approved["pdf_sha256"], "fixture differs from approved content")
        receipt = load(root / "receipt.json")
        require(receipt["engine"] == engine, "native pages were not generated by the exact candidate renderer")
        require(receipt["renderer"] == "vello-cpu" and receipt["scale"] == 1 and receipt["dpi"] == 96, "unsupported native rendering profile")
        scene = load(scene_path)
        require(len(scene["pages"]) == expected_pages[name] == len(receipt["pages"]), "page descriptor count differs")
        verify_case_closure(root, scene, expected_pages[name])
        require(sha(scene_path) == receipt["source"]["scene"]["sha256"] and sha(pdf) == receipt["source"]["pdf"]["sha256"], "frozen source/receipt binding mismatch")
        directory = args.output / name
        directory.mkdir()
        reader_command = [args.cairo, "-r", "96", "-png", pdf, directory / "reference"]
        reader = run(reader_command)
        (directory / "reader.stdout").write_bytes(reader.stdout)
        (directory / "reader.stderr").write_bytes(reader.stderr)
        require(reader.returncode == 0, "controlled Cairo rasterization failed")
        text = run([args.pdftotext, "-layout", pdf, "-"])
        (directory / "pdf-text.txt").write_bytes(text.stdout)
        require(text.returncode == 0, "independent text extraction failed")
        content_facts = verify_facts(name, text.stdout.decode("utf-8"), facts)
        references = sorted(directory.glob("reference-*.png"), key=lambda path: int(path.stem.rsplit("-", 1)[1]))
        require(len(references) == case["pages"], "independent reader page count differs")
        pages, cache = [], []
        for index, (page, reference_path) in enumerate(zip(scene["pages"], references)):
            for operation in page["operations"]:
                if operation["type"] == "path":
                    checker.validate_rectangle(operation)
            native_path = root / f"page-{index + 1:04}.png"
            require(sha(native_path) == receipt["pages"][index]["sha256"], "native page identity mismatch")
            expected_size = tuple(math.ceil(page["size_app_units"][key] / 60) for key in ("width", "height"))
            native = opaque_image(native_path, expected_size)
            reference = opaque_image(reference_path, expected_size)
            verify_anchors(native, reference, facts[name].get("anchors", {}).get(str(index + 1), []))
            mask, glyphs = checker.build_support(page, root / "resources")
            background, background_info = render_background(page)
            baseline = checker.evaluate(native, reference, page, mask, background, glyphs, metrics)
            controls = checker.mutation_controls(native, reference, page, mask, background, glyphs, metrics, baseline)
            all_controls.extend(control for control in controls if "status" not in control)
            Image.fromarray(mask.astype(np.uint8) * 255).save(directory / f"support-{index + 1:04}.png")
            Image.fromarray(background).save(directory / f"background-{index + 1:04}.png")
            pages.append({"page": index + 1, "native_sha256": sha(native_path), "reference_sha256": sha(reference_path), "background": background_info, "baseline": baseline, "controls": controls})
            cache.append((native, reference, mask, background, glyphs, baseline))
        ordering = []
        if len(cache) > 1:
            for index in (0, len(cache) - 1):
                wrong_index = len(cache) - 1 - index
                native, reference, mask, background, glyphs, baseline = cache[index]
                wrong = cache[wrong_index][0]
                require(native.shape == wrong.shape, "fixed corpus ordering control requires equal page dimensions")
                changed = int(np.any(native != wrong, axis=2).sum())
                mutant = checker.evaluate(wrong, reference, scene["pages"][index], mask, background, glyphs, metrics)
                control = {"name": "page-order", "page": index + 1, "wrong_page": wrong_index + 1, "changed_pixels": changed, "discrimination_demonstrated": baseline["passed"] and changed > 0 and not mutant["passed"]}
                ordering.append(control)
                all_controls.append(control)
        result = {"case": name, "facts": content_facts, "reader_command": [str(value) for value in reader_command], "pages": pages, "ordering": ordering}
        save(directory / "report.json", result)
        results.append(result)
    counts = {name: sum(control["name"] == name for control in all_controls) for name in REQUIRED_CONTROLS}
    baselines_passed = all(page["baseline"]["passed"] for case in results for page in case["pages"])
    controls_passed = all(control["discrimination_demonstrated"] and control["changed_pixels"] > 0 for control in all_controls)
    inventory_passed = counts == REQUIRED_CONTROLS and len(all_controls) == 76
    original_whole_passed = all(page["baseline"]["retained_old_whole_passed"]
                                for case in results for page in case["pages"])
    require(source_provenance(REPO, args.dirty_patch) == provenance, "source changed during acceptance")
    require(sha(args.renderer) == args.renderer_sha256 and sha(args.cairo) == profile["reader"]["sha256"], "tool changed during acceptance")
    passed = baselines_passed and controls_passed and inventory_passed
    requested_passed = passed and (not args.require_original_whole or original_whole_passed)
    report = {"schema": "pliego.cairo96-acceptance-result", "version": 1, "bounded_contract_passed": passed,
              "scope": profile["success_contract"], "source": provenance, "engine": engine,
              "fixture_manifest_sha256": args.manifest_sha256, "profile_sha256": sha(HERE / "profile.json"),
              "module_hashes": {path.name: sha(path) for path in sorted(HERE.glob("*.py"))},
              "data_hashes": {path.name: sha(path) for path in sorted(HERE.glob("*.json"))},
              "python_dependencies": {"numpy": np.__version__, "Pillow": PIL.__version__},
              "comparator_sha256": sha(comparator), "reader_sha256": sha(args.cairo), "text_tool_sha256": sha(args.pdftotext),
              "reader_version_stdout": cairo_version.stdout.decode(), "reader_version_stderr": cairo_version.stderr.decode(),
              "all_baselines_passed": baselines_passed, "all_controls_passed": controls_passed,
              "control_inventory_passed": inventory_passed, "control_inventory": counts, "cases": results}
    report.update({"original_whole_required": args.require_original_whole,
                   "all_original_whole_passed": original_whole_passed,
                   "requested_contract_passed": requested_passed})
    save(args.output / "result.json", report)
    print("requested Cairo96 contract passed" if requested_passed else "requested Cairo96 contract failed")
    raise SystemExit(0 if requested_passed else 1)


if __name__ == "__main__":
    main()

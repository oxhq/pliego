"""Independent frozen-PDF/native-PNG comparison for the bounded product gate.

Requires existing Pillow and Poppler; never installs or rerenders HTML. Metrics
are development admission thresholds, not a general browser-fidelity claim.
"""
import argparse
import hashlib
import json
import math
from pathlib import Path
import subprocess
import tempfile

from PIL import Image, ImageChops, ImageStat

PAGE_MAE = 1.0
PAGE_CHANGED_FRACTION = 0.01
PATCH_MAE = 8.0
PATCH_CHANGED_FRACTION = 0.20
CHANNEL_THRESHOLD = 24


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def sha(path):
    return "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest()


def metrics(left, right):
    require(left.size == right.size, "native/PDF raster dimensions differ")
    delta = ImageChops.difference(left.convert("RGB"), right.convert("RGB"))
    mean = sum(ImageStat.Stat(delta).mean) / 3
    maximum = ImageChops.lighter(ImageChops.lighter(*delta.split()[:2]), delta.split()[2])
    changed = sum(maximum.histogram()[CHANNEL_THRESHOLD + 1:])
    return {"mean_absolute_channel_error": mean,
            "changed_pixel_fraction": changed / (left.width * left.height)}


def acceptable(value, patch=False):
    return (value["mean_absolute_channel_error"] <= (PATCH_MAE if patch else PAGE_MAE)
            and value["changed_pixel_fraction"] <= (PATCH_CHANGED_FRACTION if patch else PAGE_CHANGED_FRACTION))


def boxes(operation):
    bounds = operation.get("bounds")
    if bounds and operation["type"] in ("path", "image"):
        yield (bounds["x"] / 60, bounds["y"] / 60,
               (bounds["x"] + bounds["width"]) / 60,
               (bounds["y"] + bounds["height"]) / 60)
    elif operation["type"] == "text":
        size = operation["font_size_app_units"] / 60
        # Positioned-glyph neighborhoods, not an independent shaping operation.
        # The initial gate uses Ahem; normal fonts need corpus-specific bounds.
        for glyph in operation["glyphs"]:
            x, y = glyph["x"] / 60, glyph["y"] / 60
            yield (x - 1, y - size - 1, x + size + 1, y + size / 4 + 1)


def compare_page(native, independent, page, anchors):
    whole = metrics(native, independent)
    patches = []
    for operation_index, operation in enumerate(page["operations"]):
        for box in boxes(operation):
            clipped = (max(0, math.floor(box[0])), max(0, math.floor(box[1])),
                       min(native.width, math.ceil(box[2])), min(native.height, math.ceil(box[3])))
            if clipped[2] <= clipped[0] or clipped[3] <= clipped[1]:
                continue
            value = metrics(native.crop(clipped), independent.crop(clipped))
            patches.append({"operation": operation_index, "box": clipped, **value,
                            "passed": acceptable(value, True)})
    ink = []
    for anchor in anchors:
        point, color = tuple(anchor["point"]), tuple(anchor["rgb"])
        expected = all(max(abs(actual - required) for actual, required in zip(image.getpixel(point), color)) <= 8
                       for image in (native, independent))
        ink.append({**anchor, "passed": expected})
    return {"whole": whole, "patches": patches, "expected_ink": ink,
            "passed": acceptable(whole) and all(p["passed"] for p in patches) and all(p["passed"] for p in ink)}


def mutations(native):
    # Fixed authored geometry in production_review_test, not measured renderer boxes.
    yield "blank-page", Image.new("RGB", native.size, "white")
    missing = native.copy()
    missing.paste("white", (68, 68, 84, 88))
    yield "missing-first-glyph", missing
    moved = native.copy()
    run = moved.crop((68, 68, 230, 90))
    moved.paste("white", (68, 68, 231, 90))
    moved.paste(run, (69, 68))
    yield "one-pixel-moved-text", moved
    edge = native.copy()
    edge.paste("white", (68, 160, 256, 164))
    yield "missing-top-border-edge", edge
    color = native.copy()
    color.paste((255, 0, 255), (68, 108, 368, 140))
    yield "wrong-solid-color", color


def self_test():
    base = Image.new("RGB", (100, 100), "white")
    require(acceptable(metrics(base, base)), "equal-image control failed")
    removed = base.copy()
    for x in range(20):
        for y in range(20):
            removed.putpixel((x, y), (0, 0, 0))
    require(not acceptable(metrics(base, removed)), "missing-ink control accepted")
    require(not acceptable(metrics(base.crop((0, 0, 20, 20)), removed.crop((0, 0, 20, 20))), True),
            "local missing-ink control accepted")
    print("preview/PDF metric controls passed (no native fixture claim)")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("proof", type=Path, nargs="?")
    parser.add_argument("--pdftoppm", type=Path)
    parser.add_argument("--pdftotext", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--pdf-raster-dpi", type=int, choices=(96, 384), default=96,
                        help="96: qualification reader pixels; 384: asymmetric coverage diagnostic only")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    require(args.proof and args.pdftoppm and args.pdftotext and args.output,
            "proof, --pdftoppm, --pdftotext and fresh --output required")
    require(not args.output.exists() and args.output.parent.is_dir(), "output must be fresh")
    reference_dir = args.output.parent / (args.output.stem + ".rasters")
    require(not reference_dir.exists(), "retained reference directory must be fresh")
    reference_dir.mkdir()
    gate_path = args.proof / "gate.json"
    gate = json.loads(gate_path.read_bytes())
    require(gate["status"] == "passed-bounded-functional-gate", "functional gate did not pass")
    generation = gate["generation"]["metadata"]
    pdf = args.proof / "frozen-export.pdf"
    require(sha(pdf) == generation["delivery"]["pdf"]["sha256"], "frozen PDF identity mismatch")
    scene_path = args.proof / "frozen-scene.json"
    require(sha(scene_path) == generation["delivery"]["scene"]["sha256"], "scene identity mismatch")
    scene = json.loads(scene_path.read_bytes())
    require(gate["preview"]["receipt"]["source"]["pdf"]["sha256"] == sha(pdf)
            and gate["preview"]["receipt"]["source"]["scene"]["sha256"] == sha(scene_path), "preview/export source binding differs")
    results = []
    sensitivity = []
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    text = subprocess.run([str(args.pdftotext), "-layout", str(pdf), "-"], capture_output=True,
                          timeout=30, creationflags=flags)
    require(text.returncode == 0, "independent PDF text extraction failed")
    normalized = " ".join(text.stdout.decode("utf-8").split())
    facts = gate.get("expected_pdf_text", [])
    require(facts and all(fact in normalized for fact in facts), "authored PDF text facts missing")
    with tempfile.TemporaryDirectory(prefix="pliego-export-raster-") as temporary:
        prefix = Path(temporary) / "page"
        command = [str(args.pdftoppm), "-r", str(args.pdf_raster_dpi), "-png", str(pdf), str(prefix)]
        process = subprocess.run(command, capture_output=True, timeout=60, creationflags=flags)
        require(process.returncode == 0, "independent PDF rasterization failed")
        exports = sorted(Path(temporary).glob("page-*.png"))
        require(len(exports) == len(scene["pages"]) == len(gate["preview"]["receipt"]["pages"]), "page count differs")
        for index, (source_page, export) in enumerate(zip(scene["pages"], exports)):
            retained_raw = reference_dir / f"page-{index + 1:04}-raw.png"
            retained_raw.write_bytes(export.read_bytes())
            native_path = args.proof / "review-pages" / f"page-{index + 1:04}.png"
            require(sha(native_path) == gate["preview"]["receipt"]["pages"][index]["sha256"], "native page identity mismatch")
            with Image.open(native_path) as opened, Image.open(export) as rendered:
                require(opened.width * opened.height <= 4_000_000, "page exceeds comparison budget")
                native, independent = opened.convert("RGB"), rendered.convert("RGB")
                if args.pdf_raster_dpi == 384:
                    # A fixed fourfold coverage oracle avoids PDF-reader device-pixel
                    # text snapping. This is a separately labelled profile, never a
                    # replacement for a failed direct-reader result or threshold change.
                    require(independent.size == (native.width * 4, native.height * 4),
                            "supersampled reference geometry differs")
                    independent = independent.resize(native.size, Image.Resampling.BOX)
                retained_reference = reference_dir / f"page-{index + 1:04}-reference.png"
                independent.save(retained_reference)
                box = source_page["size_app_units"]
                require(native.size == ((box["width"] + 59) // 60, (box["height"] + 59) // 60), "page geometry differs")
                anchors = gate["expected_pixel_anchors"][str(index + 1)]
                compared = compare_page(native, independent, source_page, anchors)
                results.append({"page": index + 1, "native_sha256": sha(native_path),
                                "export_raster_sha256": sha(export),
                                "raw_reference": str(retained_raw),
                                "coverage_reference": str(retained_reference),
                                "coverage_reference_sha256": sha(retained_reference), **compared})
                for name, changed in mutations(native):
                    rejected = not compare_page(changed, independent, source_page, anchors)["passed"]
                    sensitivity.append({"page": index + 1, "mutation": name, "rejected": rejected})
                if len(exports) == 2:
                    other = args.proof / "review-pages" / f"page-{2 - index:04}.png"
                    with Image.open(other) as swapped:
                        rejected = not compare_page(swapped.convert("RGB"), independent, source_page, anchors)["passed"]
                    sensitivity.append({"page": index + 1, "mutation": "swapped-pages", "rejected": rejected})
    report = {"schema": "pliego.preview-export-comparison.v1", "gate_sha256": sha(gate_path),
              "pdftoppm_sha256": sha(args.pdftoppm), "dpi": 96,
              "pdf_raster_dpi": args.pdf_raster_dpi,
              "reference_profile": "direct-reader" if args.pdf_raster_dpi == 96 else "fourfold-area-coverage",
              "diagnostic_only": args.pdf_raster_dpi != 96,
              "comparator_sha256": sha(Path(__file__)), "thresholds": {
                  "page_mae": PAGE_MAE, "page_changed_fraction": PAGE_CHANGED_FRACTION,
                  "patch_mae": PATCH_MAE, "patch_changed_fraction": PATCH_CHANGED_FRACTION,
                  "channel_threshold": CHANNEL_THRESHOLD}, "pages": results,
              "sensitivity": sensitivity, "expected_pdf_text": facts,
              "pdftotext_sha256": sha(args.pdftotext),
              "passed": all(page["passed"] for page in results) and all(case["rejected"] for case in sensitivity),
              "boundary": "Pinned bounded Ahem/color fixture only; asymmetric coverage is diagnostic evidence and cannot qualify matching preview or general font/browser parity."}
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    require(report["passed"], "native/export comparison failed; report preserved")
    print("native/frozen-PDF " + ("coverage diagnostic" if args.pdf_raster_dpi != 96 else "direct-reader comparison") + " checks passed")


if __name__ == "__main__":
    main()

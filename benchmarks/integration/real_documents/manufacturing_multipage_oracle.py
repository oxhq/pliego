# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Untimed all-page facts/barcode oracle for the adapted 120-component work order.

The original three barcodes remain on page one. Page breaks may differ between
providers; neither this oracle nor synthetic unit observations prove visual parity.
"""

from __future__ import annotations

import argparse
import copy
from decimal import Decimal
import hashlib
import importlib.metadata
import json
import math
from pathlib import Path
import re
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

from manufacturing_corpus import FONT_SHA256, digest, member, require
from manufacturing_fonts import qualify_pdf_fonts
from manufacturing_multipage_corpus import DEFAULT_CORPUS, MAX_PAGES, ROW_COUNT, load_corpus
from manufacturing_oracle import rows


def validate(observed: dict, expected: dict) -> dict:
    # Calculate the business quantities independently from the stored required
    # and consumed fields. The corpus loader separately pins the full dataset.
    quantity = Decimal(str(expected["quantity"]))
    require(quantity == Decimal("5"), "Production quantity changed")
    require(len(expected["components"]) == ROW_COUNT, "Expected exactly 120 components")
    amounts = []
    for number, item in enumerate(expected["components"], 1):
        require(item["name"] == f"MP{number:04d}", "Expected deterministic component identities/order")
        per_unit = (Decimal("2"), Decimal("1"), Decimal("0.5"))[(number - 1) % 3]
        require(Decimal(item["perUnit"]) == per_unit, "Component recipe changed")
        amount = quantity * per_unit
        require(Decimal(item["required"]) == amount and Decimal(item["consumed"]) == amount, "Component multiplication is inconsistent")
        amounts.append(f"{amount:.2f}")
    pages = observed["pages"]
    require(2 <= len(pages) <= MAX_PAGES, "Expected 2 to 12 pages, without imposing cross-provider equality")
    grouped = []
    for number, page in enumerate(pages, 1):
        require(page["number"] == number, "Physical page sequence changed")
        require(abs(page["width"] - 595.28) < 0.5 and abs(page["height"] - 841.89) < 0.5, "Expected portrait A4 on every page")
        require(page["words"], "Unexpected blank page")
        for word in page["words"]:
            require(isinstance(word["text"], str) and bool(word["text"]), "Invalid extracted word")
            require(all(math.isfinite(word[key]) for key in ("x0", "y0", "x1", "y1")), "Nonfinite text geometry")
            require(0 <= word["x0"] < word["x1"] <= page["width"] and 0 <= word["y0"] < word["y1"] <= page["height"], "Text extends outside page bounds")
        for line in rows(page["words"]):
            grouped.append({"page": number, "words": line, "tokens": [w["text"] for w in line],
                "bounds": [min(w["x0"] for w in line), min(w["y0"] for w in line), max(w["x1"] for w in line), max(w["y1"] for w in line)]})
    all_text = " ".join(" ".join(line["tokens"]) for line in grouped)
    for text in [expected["orderName"], expected["operator"], "Operations Done", "Components"]:
        require(all_text.count(text) == 1, "Missing or duplicated required text: " + text)
    require(all_text.count(expected["company"]) == 2 and all_text.count(expected["printedAt"]) == 2, "Original normal-flow header/footer changed")
    require("1 / 1" not in all_text and "1/1" not in all_text, "Literal one-page label returned")
    labels = [(line["page"], word["y0"]) for line in grouped for word in line["words"] if word["text"] == "Report"]
    require(len(labels) == 2 and labels[0][0] == 1 and labels[-1][0] == len(pages), "Expected neutral first/last-page report labels")

    def exact_row(tokens: list[str]) -> dict:
        matches = [line for line in grouped if line["tokens"] == tokens]
        require(len(matches) == 1, "Expected one complete aligned row: " + " ".join(tokens))
        line = matches[0]
        require(all(a["x1"] <= b["x0"] + 0.1 for a, b in zip(line["words"], line["words"][1:])), "Row cells overlap horizontally")
        return {"page": line["page"], "bounds": line["bounds"], "tokens": tokens}

    production = exact_row(expected["product"].split() + [f"{quantity:.2f}", "Units", f"{quantity:.2f}", "Units"])
    operations = []
    for item in expected["operations"]:
        minutes = Decimal(str(item["seconds"])) / Decimal("60")
        require(minutes == Decimal(item["minutes"]), "Operation duration is inconsistent")
        operations.append(exact_row(item["name"].split() + item["workCenter"].split() + [f"{minutes:.1f}"]))
    components = []
    for item, amount in zip(expected["components"], amounts, strict=True):
        components.append({"name": item["name"], "required": amount, **exact_row([item["name"], amount, amount, "Units"])})
    expected_names = {item["name"] for item in expected["components"]}
    require([word["text"] for line in grouped for word in line["words"] if re.fullmatch(r"MP[0-9]{4}", word["text"])] == [item["name"] for item in expected["components"]], "Component row count or cross-page order changed")
    require(all(word["text"] in expected_names for line in grouped for word in line["words"] if word["text"].startswith("MP")), "Unexpected component identity")
    ordered = [production, *operations, *components]
    for previous, following in zip(ordered, ordered[1:]):
        require(previous["page"] < following["page"] or (previous["page"] == following["page"] and previous["bounds"][3] < following["bounds"][1]), "Business rows overlap or cross-page order changed")
    last_component_page = components[-1]["page"]
    require({line["page"] for line in ordered} == set(range(1, last_component_page + 1)), "Gap between business-row pages")
    require(len(pages) <= last_component_page + 1, "Unexpected pages after the final component")
    if len(pages) > last_component_page:
        # The unchanged normal-flow footer may fall onto one final page. Admit
        # only that exact footer, not arbitrary content or an empty table fragment.
        footer_lines = [line["tokens"] for line in grouped if line["page"] == len(pages)]
        require(footer_lines == [expected["printedAt"].split() + expected["company"].split() + ["Report"]], "Unexpected content on the final footer-only page")
    require((labels[0][0], labels[0][1]) < (production["page"], production["bounds"][1]), "Header follows the production row")
    require((labels[-1][0], labels[-1][1]) > (components[-1]["page"], components[-1]["bounds"][3]), "Footer overlaps/precedes the final component")
    headers = []
    for page_number in sorted({item["page"] for item in components}):
        matches = [line for line in grouped if line["page"] == page_number and line["tokens"] == ["Product:", "Consumed", "To", "Consume"]]
        require(len(matches) == 1, "Missing or duplicated component header on a table fragment")
        first = next(item for item in components if item["page"] == page_number)
        require(matches[0]["bounds"][3] < first["bounds"][1], "Repeated table header overlaps a row")
        headers.append({"page": page_number, "bounds": matches[0]["bounds"]})
    codes = []
    for page in pages:
        require(type(page["imageWidth"]) is int and type(page["imageHeight"]) is int and 0 < page["imageWidth"] * page["imageHeight"] <= 4_000_000, "Barcode raster exceeds the admitted page budget")
        for code in page["barcodes"]:
            require(code["valid"] is True and code["format"] == "BarcodeFormat.Code128", "Invalid Code128 format/checksum")
            require(len(code["points"]) == 4, "Invalid barcode position")
            for x, y in code["points"]:
                require(math.isfinite(x) and math.isfinite(y) and 0 <= x < page["imageWidth"] and 0 <= y < page["imageHeight"], "Barcode bounds outside raster")
            xs, ys = zip(*code["points"])
            require(min(xs) < max(xs) and min(ys) < max(ys), "Empty barcode bounds")
            codes.append({**code, "page": page["number"], "top": min(ys) * page["height"] / page["imageHeight"], "bottom": max(ys) * page["height"] / page["imageHeight"]})
    names = [expected["orderName"], *[item["name"] for item in expected["operations"]]]
    require(len(codes) == 3 and sorted(code["text"] for code in codes) == sorted(names), "Barcode count/content changed")
    require(all(code["page"] == 1 for code in codes), "Original introductory barcodes moved to later pages")
    require([code["text"] for code in sorted(codes, key=lambda item: item["top"])] == names, "Barcode document order changed")
    section = next(line for line in grouped if line["tokens"] == ["Components"])
    require(section["page"] == 1 and all(code["bottom"] < section["bounds"][1] for code in codes), "Barcode overlaps/follows the component section")
    font_names = {re.sub(r"^[A-Z]{6}\+", "", font["name"]) for font in observed["fonts"]}
    require(observed["fonts"] and all(font["embedded"] for font in observed["fonts"]) and font_names == {"DejaVuSans", "DejaVuSans-Bold"}, "Expected the original two embedded DejaVu faces")
    return {"pages": len(pages), "componentRows": len(components), "production": production, "operations": operations, "components": components, "repeatedHeaders": headers, "barcodes": codes}


def corruptions(observed: dict, expected: dict):
    """Controls use actual observed rows, including the final physical page."""
    facts = validate(observed, expected)
    last = facts["components"][-1]

    def last_words(value):
        return [w for w in value["pages"][last["page"] - 1]["words"] if abs(w["y0"] - last["bounds"][1]) <= 0.7]

    value = copy.deepcopy(observed)
    page = value["pages"][last["page"] - 1]
    page["words"] = [w for w in page["words"] if w not in last_words(value)]
    yield "missing-last-page-component", value
    value = copy.deepcopy(observed)
    copied = copy.deepcopy(last_words(value))
    for word in copied:
        word["y0"] += 2
        word["y1"] += 2
    value["pages"][last["page"] - 1]["words"].extend(copied)
    yield "duplicate-last-page-component", value
    value = copy.deepcopy(observed)
    next(w for w in last_words(value) if w["text"] == last["required"])["text"] = "2.51"
    yield "wrong-last-page-quantity", value
    value = copy.deepcopy(observed)
    next(w for w in last_words(value) if w["text"] == last["required"])["y0"] += 2
    yield "split-last-page-row", value
    value = copy.deepcopy(observed)
    last_words(value)[0]["y1"] = value["pages"][-1]["height"] + 1
    yield "clipped-last-page-row", value
    value = copy.deepcopy(observed)
    for page in value["pages"]:
        for word in page["words"]:
            if word["text"] in {"MP0001", "MP0118"}:
                word["text"] = {"MP0001": "MP0118", "MP0118": "MP0001"}[word["text"]]
    yield "cross-page-row-reorder", value
    value = copy.deepcopy(observed)
    header = facts["repeatedHeaders"][-1]
    page = value["pages"][header["page"] - 1]
    page["words"] = [w for w in page["words"] if abs(w["y0"] - header["bounds"][1]) > 0.7]
    yield "missing-last-page-header", value
    value = copy.deepcopy(observed)
    value["pages"].append({**copy.deepcopy(value["pages"][-1]), "number": len(value["pages"]) + 1, "words": [], "barcodes": []})
    yield "unexpected-blank-page", value
    value = copy.deepcopy(observed)
    value["pages"][-1]["words"] = [w for w in value["pages"][-1]["words"] if w["text"] != "Report"]
    yield "missing-footer-label", value
    for name, edit in [
        ("missing-barcode", lambda codes: codes.pop()),
        ("wrong-barcode-content", lambda codes: codes[0].update(text="WRONG")),
        ("barcode-checksum", lambda codes: codes[0].update(valid=False)),
        ("barcode-format", lambda codes: codes[0].update(format="BarcodeFormat.Code39")),
        ("barcode-offpage", lambda codes: codes[0]["points"][0].__setitem__(0, observed["pages"][0]["imageWidth"])),
    ]:
        value = copy.deepcopy(observed)
        edit(value["pages"][0]["barcodes"])
        yield name, value
    value = copy.deepcopy(observed)
    value["fonts"][0]["embedded"] = False
    yield "unembedded-font", value
    value = copy.deepcopy(observed)
    value["fonts"][0]["name"] = "SubstituteFont"
    yield "substituted-font", value


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, default=DEFAULT_CORPUS)
    parser.add_argument("--assets", type=Path)
    parser.add_argument("--pdf", type=Path, required=True)
    parser.add_argument("--provider", choices=("dompdf", "pliego"), required=True)
    parser.add_argument("--scene", type=Path)
    parser.add_argument("--bundle", type=Path)
    parser.add_argument("--poppler-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    corpus, pdf, output = args.corpus.resolve(), args.pdf.resolve(), args.output.resolve()
    manifest, expected = load_corpus(corpus, args.assets)
    require(pdf.is_file() and not pdf.is_symlink() and 0 < pdf.stat().st_size <= 16 * 1024 * 1024, "Expected bounded PDF input")
    require(not output.exists() and not output.is_relative_to(corpus) and not pdf.is_relative_to(output), "Fresh oracle output outside inputs required")
    require((args.scene is not None and args.bundle is not None) if args.provider == "pliego" else (args.scene is None and args.bundle is None), "Provider source/scene boundary changed")
    output.mkdir(parents=True)
    commands = []
    pdf_hash = digest(pdf)

    def run(exe: str, arguments: list[str], label: str) -> str:
        path = args.poppler_dir.resolve() / exe
        if not path.is_file():
            path = path.with_suffix(".exe")
        require(path.is_file(), "Missing explicit Poppler executable: " + exe)
        record = {"path": str(path), "sha256": digest(path), "arguments": arguments, "deadlineSeconds": 30}
        commands.append(record)
        started = time.monotonic()
        result = subprocess.run([str(path), *arguments], capture_output=True, timeout=30)
        (output / (label + ".stdout")).write_bytes(result.stdout)
        (output / (label + ".stderr")).write_bytes(result.stderr)
        record.update(exit=result.returncode, seconds=time.monotonic() - started)
        require(result.returncode == 0, exe + " failed")
        return result.stdout.decode("utf-8")

    try:
        import zxingcpp
        from PIL import Image, _imaging
        for exe in ("pdftotext", "pdftoppm", "pdffonts"):
            run(exe, ["-v"], exe + "-version")
        font_sources = {"DejaVuSans": (member(corpus, "resources/DejaVuSans.ttf"), FONT_SHA256["DejaVuSans.ttf"]),
            "DejaVuSans-Bold": (member(corpus, "resources/DejaVuSans-Bold.ttf"), FONT_SHA256["DejaVuSans-Bold.ttf"])}
        font_proof = qualify_pdf_fonts(corpus, font_sources, pdf, args.provider, args.scene, args.bundle)
        run("pdftotext", ["-bbox-layout", "-enc", "UTF-8", str(pdf), str(output / "document.bbox.xhtml")], "text")
        xml = ET.parse(output / "document.bbox.xhtml")
        pages = []
        for number, element in enumerate(xml.iter("{http://www.w3.org/1999/xhtml}page"), 1):
            pages.append({"number": number, "width": float(element.attrib["width"]), "height": float(element.attrib["height"]), "words": [
                {"text": word.text, "x0": float(word.attrib["xMin"]), "x1": float(word.attrib["xMax"]), "y0": float(word.attrib["yMin"]), "y1": float(word.attrib["yMax"])}
                for word in element.iter("{http://www.w3.org/1999/xhtml}word")
            ]})
        require(2 <= len(pages) <= MAX_PAGES, "PDF is outside the 2..12 page coverage case")
        for page in pages:
            require(abs(page["width"] - 595.28) < 0.5 and abs(page["height"] - 841.89) < 0.5, "Unexpected page geometry before rasterization")
        font_output = run("pdffonts", [str(pdf)], "fonts")
        fonts = []
        for line in font_output.splitlines()[2:]:
            fields = line.split()
            if fields:
                fonts.append({"name": fields[0], "embedded": fields[-5] == "yes", "line": line})
        rasters = []
        for page in pages:
            number = page["number"]
            prefix = output / f"page-{number:04d}"
            run("pdftoppm", ["-r", "200", "-png", "-singlefile", "-f", str(number), "-l", str(number), str(pdf), str(prefix)], f"raster-{number:04d}")
            raster = prefix.with_suffix(".png")
            require(raster.stat().st_size <= 24 * 1024 * 1024, "Encoded page exceeds oracle budget")
            with Image.open(raster) as image:
                require(0 < image.width * image.height <= 4_000_000, "Raster exceeds admitted pixel budget")
                codes = zxingcpp.read_barcodes(image, formats=zxingcpp.BarcodeFormat.Code128, return_errors=True)
                page.update(imageWidth=image.width, imageHeight=image.height, barcodes=[
                    {"text": code.text, "valid": code.valid, "format": str(code.format), "points": [
                        [getattr(code.position, point).x, getattr(code.position, point).y]
                        for point in ("top_left", "top_right", "bottom_right", "bottom_left")
                    ]} for code in codes
                ])
            rasters.append(raster)
        observed = {"pages": pages, "fonts": fonts}
        (output / "observed.json").write_text(json.dumps(observed, indent=2) + "\n", encoding="utf-8")
        facts = validate(observed, expected)
        negatives = []
        for name, damaged in corruptions(observed, expected):
            try:
                validate(damaged, expected)
            except ValueError as error:
                negatives.append({"case": name, "outcome": "rejected", "reason": str(error)})
            else:
                raise ValueError("Corruption was admitted: " + name)
        require(digest(pdf) == pdf_hash, "PDF changed during oracle")
        normalized = {"pages": pages, "fonts": sorted({re.sub(r"^[A-Z]{6}\+", "", x["name"]) for x in fonts})}
        report = {"schema": "pliego.real-document.manufacturing_multipage-oracle.v1", "outcome": "pass", "track": manifest["track"], "provider": args.provider,
            "pdfSha256": pdf_hash, "pdfBytes": pdf.stat().st_size, "inputHtmlSha256": digest(member(corpus, manifest["input"])),
            "corpusManifestSha256": digest(corpus / "manifest.json"), "derivationSha256": digest(corpus / "derivation.json"),
            "syntheticInputSha256": digest(corpus / "synthetic-input.json"), "oracleSha256": digest(Path(__file__)),
            "layoutFingerprint": hashlib.sha256(json.dumps(normalized, sort_keys=True, separators=(",", ":")).encode()).hexdigest(),
            "layoutFingerprintPolicy": "same-environment-extracted-all-page-facts-faces-and-barcode-positions-v1",
            "pages": len(pages), "facts": facts, "fontProof": font_proof, "negativeTests": negatives,
            "zxingVersion": importlib.metadata.version("zxing-cpp"), "zxingBinarySha256": digest(Path(zxingcpp.__file__)),
            "pillowVersion": importlib.metadata.version("Pillow"), "pillowBinarySha256": digest(Path(_imaging.__file__)),
            "python": {"version": sys.version, "executable": sys.executable},
            "retainedArtifacts": [{"path": path.name, "bytes": path.stat().st_size, "sha256": digest(path)} for path in [output / "document.bbox.xhtml", output / "observed.json", *rasters]],
            "benchmarkQualified": False, "visualReview": "Separate all-page visual review required; no cross-provider page-count or pixel-equality requirement.",
            "boundary": "Adapted capture008 long component table. Original three Code128 values remain on page one; no later-page barcode, original action/workflow, independent adoption, matching-preview fidelity or release qualification.",
        }
    except Exception as error:
        report = {"outcome": "fail", "type": type(error).__name__, "reason": str(error), "pdfSha256": pdf_hash}
    report["commands"] = commands
    (output / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({key: report[key] for key in ("outcome", "reason", "pages", "pdfBytes") if key in report}))
    if report["outcome"] != "pass":
        raise SystemExit(1)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Retained API 2 business fixtures: real fonts, table breaks, images and PDF text.

Requires existing pypdf and Pillow for the actual PDF/resource checks. No installs,
preview protocol, PNG sampler, Cairo comparison or PDF/UA qualification is involved.
The standalone self-test uses only the standard library and the pinned font files.
"""
from __future__ import annotations

import argparse
import copy
from collections import Counter
from decimal import Decimal
import io
import json
import math
from pathlib import Path, PurePosixPath
import re
import shutil
import struct
import subprocess
import time
from typing import Any

from check_api2_contract import (
    canonical_json, create_private_job_root, run_probe, sha256_bytes, sha256_file,
    validate_probe, verify_artifact,
)

FIXTURES = Path(__file__).resolve().parent / "fixtures/business-representative"
REPOSITORY = Path(__file__).resolve().parents[3]
PAGE = {"width": 36000, "height": 48000}
MARGINS = dict.fromkeys(("top", "right", "bottom", "left"), 2160)
ROW = re.compile(r"TXN-\d{4}")
HEADERS = ("REFERENCE", "SERVICE", "AMOUNT")
PDF_TOLERANCE_PT = 0.02  # Existing API 2 link writer-rounding criterion.


def require(value: Any, message: str) -> None:
    if not value:
        raise AssertionError(message)


def normalized(text: str) -> str:
    return " ".join(text.split())


def safe_relative(value: str) -> str:
    require(isinstance(value, str) and value and "\\" not in value and ":" not in value
            and not PurePosixPath(value).is_absolute()
            and all(part not in ("", ".", "..") for part in value.split("/")), "unsafe fixture path")
    return value


class Font:
    """Bounded SFNT name/head/loca/glyf reads; no shaping or inferred glyph squares."""

    def __init__(self, raw: bytes):
        require(12 <= len(raw) <= 8 * 1024 * 1024 and raw[:4] == b"\0\1\0\0", "not a bounded TrueType font")
        count = struct.unpack_from(">H", raw, 4)[0]
        require(count <= 256 and 12 + count * 16 <= len(raw), "invalid SFNT directory")
        tables = {}
        for index in range(count):
            tag, _, offset, length = struct.unpack_from(">4sIII", raw, 12 + index * 16)
            require(tag not in tables and offset + length <= len(raw), "invalid SFNT table bounds")
            tables[tag] = raw[offset:offset + length]
        require({b"head", b"name", b"loca", b"glyf", b"maxp"} <= tables.keys(), "required font tables missing")
        head, name, maximum = tables[b"head"], tables[b"name"], tables[b"maxp"]
        require(len(head) >= 54 and len(name) >= 6 and len(maximum) >= 6, "short font metadata")
        self.units = struct.unpack_from(">H", head, 18)[0]
        require(16 <= self.units <= 16384, "invalid units per em")
        names, records, storage = set(), *struct.unpack_from(">HH", name, 2)
        require(6 + records * 12 <= len(name) and storage <= len(name), "invalid name directory")
        for index in range(records):
            platform, _, _, name_id, length, offset = struct.unpack_from(">HHHHHH", name, 6 + index * 12)
            require(storage + offset + length <= len(name), "font name exceeds table")
            if name_id == 6 and platform in (0, 1, 3):
                names.add(name[storage + offset:storage + offset + length].decode(
                    "mac_roman" if platform == 1 else "utf-16-be"))
        require(len(names) == 1, "font PostScript face identity is absent/ambiguous")
        self.name = names.pop()
        glyphs = struct.unpack_from(">H", maximum, 4)[0]
        location_format = struct.unpack_from(">h", head, 50)[0]
        require(location_format in (0, 1), "unsupported loca format")
        width = 2 if location_format == 0 else 4
        require(len(tables[b"loca"]) >= (glyphs + 1) * width, "short loca table")
        locations = struct.unpack_from(">" + ("H" if width == 2 else "I") * (glyphs + 1), tables[b"loca"])
        if width == 2:
            locations = tuple(value * 2 for value in locations)
        require(list(locations) == sorted(locations) and locations[-1] <= len(tables[b"glyf"]), "invalid glyph locations")
        self.bounds = []
        for start, end in zip(locations, locations[1:]):
            require(end == start or end - start >= 10, "short glyph header")
            self.bounds.append(None if start == end else struct.unpack_from(">hhhh", tables[b"glyf"], start + 2))


def text_operations(page: dict[str, Any]) -> list[dict[str, Any]]:
    """Recover physical spans without assuming one scene operation per DOM text.

    Only consecutive text fragments with identical paint/font metadata, one exact
    baseline and exact integer advance continuity may join. Actual text (including
    authored spaces) is concatenated verbatim; gaps never create inferred spaces.
    A painting operation or a cell/line gap terminates the span. Nonpainting
    link metadata may intervene. Every fragment's
    glyphs remain in the span, so font/ink checks cover all joined glyph geometry.
    """
    spans = []
    previous = None
    for op in page["operations"]:
        if op["type"] == "link":
            continue  # Annotation metadata does not interrupt physical text.
        if op["type"] != "text":
            previous = None
            continue
        require(isinstance(op["text"], str) and op["text"] and op["glyphs"], "empty text fragment")
        require(all(all(type(glyph[key]) is int for key in ("id", "x", "y", "advance"))
                    for glyph in op["glyphs"]), "noninteger fragment glyph geometry")
        baseline = op["glyphs"][0]["y"]
        require(all(glyph["y"] == baseline for glyph in op["glyphs"]), "text fragment crosses baselines")
        contiguous = (previous is not None
            and all(previous[key] == op[key] for key in ("font", "font_size_app_units", "color"))
            and previous["glyphs"][0]["y"] == baseline
            and previous["glyphs"][-1]["x"] + previous["glyphs"][-1]["advance"] == op["glyphs"][0]["x"])
        if contiguous:
            joined = dict(previous, text=previous["text"] + op["text"],
                          glyphs=previous["glyphs"] + op["glyphs"])
            spans[-1] = joined
            previous = joined
        else:
            spans.append(op)
            previous = op
    return [op for op in spans if normalized(op["text"])]


def face(op: dict[str, Any], fonts: dict[str, Font]) -> Font:
    font = op["font"]
    require(font["resource"] in fonts and font["face_index"] == 0 and not font["variations"]
            and font["synthetic_bold"] is False, "font fallback, variation or synthetic style was used")
    return fonts[font["resource"]]


def ink_boxes(op: dict[str, Any], fonts: dict[str, Font]) -> list[tuple[float, float, float, float]]:
    font = face(op, fonts)
    size = op["font_size_app_units"]
    require(type(size) is int and size > 0 and op["glyphs"], "missing positioned text")
    boxes = []
    for glyph in op["glyphs"]:
        require(all(type(glyph[key]) is int for key in ("id", "x", "y", "advance")), "noninteger glyph geometry")
        require(0 <= glyph["id"] < len(font.bounds), "glyph ID escaped the retained font")
        bounds = font.bounds[glyph["id"]]
        if bounds is not None:
            x0, y0, x1, y1 = bounds
            require(x0 <= x1 and y0 <= y1, "reversed glyph bounds")
            if x0 == x1 or y0 == y1: continue
            scale = size / font.units
            boxes.append((glyph["x"] + x0 * scale, glyph["y"] - y1 * scale,
                          glyph["x"] + x1 * scale, glyph["y"] - y0 * scale))
    return boxes


def contained(box: tuple[float, ...], boundary: tuple[float, ...]) -> bool:
    return (all(math.isfinite(value) for value in box) and boundary[0] <= box[0] <= box[2] <= boundary[2]
            and boundary[1] <= box[1] <= box[3] <= boundary[3])


def one_text(page: dict[str, Any], token: str) -> dict[str, Any]:
    matches = [op for op in text_operations(page) if normalized(op["text"]) == token]
    require(len(matches) == 1, f"missing, duplicated or noncontiguous text: {token}")
    return matches[0]


def text_in_box(page: dict[str, Any], token: str, name: str, rect: tuple[int, int, int, int],
                fonts: dict[str, Font]) -> None:
    op = one_text(page, token)
    require(face(op, fonts).name == name, f"wrong authored font face: {token}")
    x, y, width, height = rect
    boxes = ink_boxes(op, fonts)
    require(boxes and all(contained(box, (x, y, x + width, y + height)) for box in boxes),
            f"text escaped its independently authored cell/panel band: {token}")


def amount(row: int) -> str:
    return f"${Decimal(row) * Decimal('1.25'):.2f}"


def row_plan() -> list[list[int]]:
    # Authored page728, lead48, header24, rows24; second48-row group forces a page.
    first_capacity = (728 - 48 - 24) // 24
    continuation_capacity = (728 - 24) // 24
    return [list(range(1, first_capacity + 1)), list(range(first_capacity + 1, 49)),
            list(range(49, 49 + continuation_capacity)), list(range(49 + continuation_capacity, 97)), []]


def expected_links(name: str) -> list[list[dict[str, Any]]]:
    if name == "long-statement":
        return [[], [], [], [], [{"target": "mailto:accounts@example.test", "bounds": {
            "x": 2160, "y": 5040, "width": 15600, "height": 1440}}]]
    return [[{"target": target, "bounds": {"x": 2880, "y": 17040, "width": 15600, "height": 1440}}]
            for target in ("https://example.test/operations/041", "mailto:ops@example.test")]


def check_scene(scene: dict[str, Any], case: dict[str, Any], fonts: dict[str, Font]) -> dict[str, Any]:
    require(scene["schema"] == "pliego.document-scene" and scene["version"] == 2
            and scene["app_units_per_css_px"] == 60, "not public DocumentScene v2")
    pages = scene["pages"]
    require(len(pages) == case["expected_pages"], "page count differs from authored geometry")
    used = set()
    for number, page in enumerate(pages, 1):
        require(page["number"] == number and page["size_app_units"] == PAGE
                and page["margins_app_units"] == MARGINS, "page identity/geometry changed")
        allowed = {"text", "link"} | ({"image"} if case["name"] == "operations-report" else set())
        require(all(op["type"] in allowed for op in page["operations"]), "unexpected covering paint/path operation")
        for op in text_operations(page):
            font = face(op, fonts); used.add(font.name)
            link_text = normalized(op["text"]) in {"CONTACT-ACCOUNTS", "OPEN-OPS-2026-041", "CONTACT-OPS-042"}
            expected_color = {"r": 23, "g": 79 if link_text else 32, "b": 152 if link_text else 51, "a": 255}
            require(op["color"] == expected_color, "authored opaque text color/alpha changed")
            boxes = ink_boxes(op, fonts)
            require(boxes and all(contained(box, (2160, 2160, 33840, 45840)) for box in boxes),
                    "real-font glyph ink extends outside the page content area")
        actual_links = [{key: op[key] for key in ("target", "bounds")} for op in page["operations"] if op["type"] == "link"]
        require(actual_links == expected_links(case["name"])[number - 1], "URI count, page or authored link rectangle differs")
    require(used == set(case["expected_fonts"]), "authored font-face set differs")
    if case["name"] == "long-statement":
        plan = row_plan()
        require([len(rows) for rows in plan] == case["expected_rows_per_page"], "fixture row geometry declaration changed")
        require(sum(Decimal(i) * Decimal('1.25') for i in range(1, 97)) == Decimal(case["expected_total"]),
                "independent Decimal total differs from authored statement")
        for index, (page, rows) in enumerate(zip(pages, plan)):
            tokens = ROW.findall(" ".join(op["text"] for op in text_operations(page)))
            require(tokens == [f"TXN-{row:04}" for row in rows], "statement rows lost, duplicated, reordered or on wrong page")
            top = 36 + (48 if index == 0 else 0)
            for column, token in enumerate(HEADERS):
                count = sum(normalized(op["text"]) == token for op in text_operations(page))
                require(count == int(index < 4), "repeated header missing, duplicated or on appendix")
                if index < 4:
                    left, width = ((36, 96), (132, 280), (412, 152))[column]
                    text_in_box(page, token, "DejaVuSans-Bold", (left * 60, top * 60, width * 60, 1440), fonts)
            for offset, row in enumerate(rows):
                y = (top + 24 + offset * 24) * 60
                for token, left, width in ((f"TXN-{row:04}", 36, 96), (f"Service batch {row:04}", 132, 280), (amount(row), 412, 152)):
                    text_in_box(page, token, "DejaVuSans", (left * 60, y, width * 60, 1440), fonts)
        all_text = [normalized(op["text"]) for page in pages for op in text_operations(page)]
        require(all_text.count("PERIOD TOTAL") == all_text.count("$5820.00") == 1, "terminal footer lost/duplicated")
        for token, left, width in (("PERIOD TOTAL", 36, 376), ("$5820.00", 412, 152)):
            text_in_box(pages[3], token, "DejaVuSans-Bold", (left * 60, 30960, width * 60, 1440), fonts)
        one_text(pages[0], "ACCOUNT STATEMENT ST-2026-096")
        one_text(pages[4], "STATEMENT CERTIFICATION")
        one_text(pages[4], "APPROVED-BY-ACCOUNTS-TEAM")
        return {"pages": 5, "rows": 96, "rows_per_page": [len(rows) for rows in plan], "total": "5820.00"}
    for index, page in enumerate(pages):
        suffix = f"{41 + index:03}"
        for token, name, y, height in ((f"OPS-REGULAR-{suffix}", "DejaVuSans", 84, 20),
                                       (f"OPS-BOLD-{suffix}", "DejaVuSans-Bold", 112, 20),
                                       (f"OPS-ITALIC-{suffix}", "DejaVuSerif-Italic", 140, 20)):
            text_in_box(page, token, name, (2880, y * 60, 30000, height * 60), fonts)
        images = [op for op in page["operations"] if op["type"] == "image"]
        media = ["image/png", "image/jpeg"] if index == 0 else ["image/jpeg", "image/png"]
        require([op["media_type"] for op in images] == media, "PNG/JPEG paint order or count differs")
        for op, rect in zip(images, case["image_bounds_css_px"][index]):
            require(op["bounds"] == dict(zip(("x", "y", "width", "height"), [v * 60 for v in rect])),
                    "image bounds differ from authored absolute panel anchors")
    return {"pages": 2, "font_faces": sorted(used), "images_per_page": 2}


def expected_physical_text(case: dict[str, Any]) -> list[str]:
    if case["name"] == "long-statement":
        pages = []
        for index, rows in enumerate(row_plan()):
            facts = (["ACCOUNT STATEMENT ST-2026-096", "Period: October 2026 | Account: RIVER-041"] if index == 0 else [])
            if index < 4: facts += list(HEADERS)
            for row in rows: facts += [f"TXN-{row:04}", f"Service batch {row:04}", amount(row)]
            if index == 3: facts += ["PERIOD TOTAL", "$5820.00"]
            if index == 4: facts += ["STATEMENT CERTIFICATION", "APPROVED-BY-ACCOUNTS-TEAM", "CONTACT-ACCOUNTS"]
            pages.append(" ".join(facts))
        return pages
    return [" ".join((title, f"OPS-REGULAR-{suffix}", f"OPS-BOLD-{suffix}", f"OPS-ITALIC-{suffix}", link, note))
            for title, suffix, link, note in (
                ("OPS-2026-041 QUALITY REVIEW", "041", "OPEN-OPS-2026-041", "Evidence is local and deterministic."),
                ("OPS-2026-042 RELEASE CHECK", "042", "CONTACT-OPS-042", "Inspection tile is synthetic test evidence."))]


def check_pdf_facts(text: list[str], case: dict[str, Any]) -> None:
    require(len(text) == case["expected_pages"], "PDF page count differs")
    require([normalized(page) for page in text] == [normalized(page) for page in expected_physical_text(case)],
            "selectable PDF physical text inventory/order differs from authored facts")
    if case["name"] == "long-statement":
        for page, rows in zip(text, row_plan()):
            require(ROW.findall(page) == [f"TXN-{row:04}" for row in rows], "selectable PDF row order/page differs")
            page = normalized(page)
            for row in rows:
                require(f"TXN-{row:04} Service batch {row:04} {amount(row)}" in page,
                        "selectable PDF row facts/amount association lost")
        require("PERIOD TOTAL" in text[3] and "$5820.00" in text[3]
                and "STATEMENT CERTIFICATION" in text[4]
                and "APPROVED-BY-ACCOUNTS-TEAM" in text[4], "PDF terminal footer or forced appendix lost")
    else:
        for index, page in enumerate(text):
            suffix = f"{41 + index:03}"
            require(all(token in page for token in (f"OPS-REGULAR-{suffix}", f"OPS-BOLD-{suffix}", f"OPS-ITALIC-{suffix}")),
                    "selectable PDF lost mixed-font business facts")


def multiply(left: tuple[float, ...], right: tuple[float, ...]) -> tuple[float, ...]:
    a, b, c, d, e, f = left; g, h, i, j, k, l = right
    return a*g+c*h, b*g+d*h, a*i+c*j, b*i+d*j, a*k+c*l+e, b*k+d*l+f


def painted_images(reader: Any, content: Any, resources: Any, matrix: tuple[float, ...] = (1, 0, 0, 1, 0, 0),
                   depth: int = 0) -> list[dict[str, Any]]:
    from pypdf.generic import ContentStream
    require(depth <= 8, "PDF form nesting exceeds fixture bound")
    stack, result = [], []
    for operands, operator in ContentStream(content, reader).operations:
        if operator == b"q": stack.append(matrix)
        elif operator == b"Q":
            require(bool(stack), "PDF graphics stack underflow"); matrix = stack.pop()
        elif operator == b"cm": matrix = multiply(matrix, tuple(float(v) for v in operands))
        elif operator == b"Do":
            obj = resources["/XObject"][operands[0]].get_object()
            if obj["/Subtype"] == "/Form":
                result.extend(painted_images(reader, obj, obj.get("/Resources", resources),
                                             multiply(matrix, tuple(float(v) for v in obj.get("/Matrix", (1, 0, 0, 1, 0, 0)))), depth + 1))
            elif obj["/Subtype"] == "/Image":
                a, b, c, d, e, f = matrix
                points = [(e, f), (a+e, b+f), (c+e, d+f), (a+c+e, b+d+f)]
                result.append({"rect": [min(p[0] for p in points), min(p[1] for p in points),
                                        max(p[0] for p in points), max(p[1] for p in points)],
                               "sample_dimensions": [int(obj["/Width"]), int(obj["/Height"])]})
    require(not stack, "PDF graphics stack is unbalanced")
    return result


def check_pdf(pdf: Path, scene: dict[str, Any], case: dict[str, Any], output: Path) -> dict[str, Any]:
    from pypdf import PdfReader
    from check_api2_links import check_pdf as check_pdf_links
    reader = PdfReader(pdf, strict=True)
    links = [[{"uri": op["target"], "rect": [op["bounds"]["x"]/80,
               (PAGE["height"]-op["bounds"]["y"]-op["bounds"]["height"])/80,
               (op["bounds"]["x"]+op["bounds"]["width"])/80, (PAGE["height"]-op["bounds"]["y"])/80]}
              for op in page] for page in expected_links(case["name"])]
    annotations = check_pdf_links(reader, scene, links)
    text = [page.extract_text() or "" for page in reader.pages]
    check_pdf_facts(text, case)
    images_by_page = []
    for page, source in zip(reader.pages, scene["pages"]):
        resources = page["/Resources"].get_object()
        fonts = resources.get("/Font")
        require(fonts is not None, "PDF page is raster-only or lost its font resources")
        fonts = fonts.get_object()
        require(bool(fonts), "PDF font dictionary is empty")
        for reference in fonts.values():
            font = reference.get_object()
            require("/ToUnicode" in font, "PDF font lost selectable Unicode mapping")
            descendants = font.get("/DescendantFonts")
            if descendants is not None: descendants = descendants.get_object()
            descriptor = (descendants[0].get_object() if descendants else font).get("/FontDescriptor")
            require(descriptor is not None, "PDF font descriptor missing")
            descriptor = descriptor.get_object()
            require("/FontFile2" in descriptor or "/FontFile3" in descriptor, "PDF font is not embedded")
        painted = painted_images(reader, page.get_contents(), resources)
        expected = []
        for op in source["operations"]:
            if op["type"] == "image":
                x, y, w, h = (op["bounds"][k] for k in ("x", "y", "width", "height"))
                expected.append({"rect": [x/80, (PAGE["height"]-y-h)/80, (x+w)/80, (PAGE["height"]-y)/80],
                                 "sample_dimensions": case["expected_image_sizes"][op["media_type"]]})
        require(len(painted) == len(expected), "PDF image draw count differs from public scene")
        for actual, want in zip(painted, expected):
            require(actual["sample_dimensions"] == want["sample_dimensions"] and all(abs(a-b) <= PDF_TOLERANCE_PT for a,b in zip(actual["rect"], want["rect"])),
                    "PDF image sample dimensions/paint rectangle differs from authored scene anchors")
        images_by_page.append(painted)
    (output / "pdf-text.json").write_bytes(canonical_json(text))
    return {"selectable_text_checked": True, "annotations": annotations, "painted_images": images_by_page}


def verify_delivery(job: Path, result: dict[str, Any], case: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Font], Path]:
    from PIL import Image
    delivery = job / "delivery"
    paths = {kind: verify_artifact(delivery, result["delivery"][kind], name)
             for kind, name in (("pdf", "document.pdf"), ("scene", "scene.json"), ("bundle", "bundle.json"))}
    bundle_raw = paths["bundle"].read_bytes(); bundle = json.loads(bundle_raw)
    require(canonical_json(bundle) == bundle_raw and bundle["schema"] == "pliego.bundle-manifest" and bundle["version"] == 1,
            "noncanonical delivery bundle")
    entries = {row["path"]: row for row in bundle["entries"]}
    require(len(entries) == len(bundle["entries"]) and list(entries) == sorted(entries)
            and {"document.pdf", "scene.json"} <= entries.keys() and "bundle.json" not in entries, "invalid bundle inventory")
    for descriptor in entries.values(): verify_artifact(delivery, descriptor)
    actual = {p.relative_to(delivery).as_posix() for p in delivery.rglob('*') if p.is_file()}
    require(actual == set(entries) | {"bundle.json"}, "delivery has unlisted or missing payloads")
    scene = json.loads(paths["scene"].read_bytes())
    require(scene["request_page"] == result["request"]["page"], "scene lost request-owned page authority")
    fonts = {}
    for page in scene["pages"]:
        for op in page["operations"]:
            resource = op["font"]["resource"] if op["type"] == "text" else op.get("resource")
            if resource is None: continue
            require(re.fullmatch(r"sha256:[0-9a-f]{64}", resource) is not None, "invalid scene resource address")
            path = "resources/" + resource[7:]
            require(path in entries and entries[path]["sha256"] == resource, "scene resource escaped complete bundle")
            resource_path = delivery / path
            if op["type"] == "text" and resource not in fonts:
                fonts[resource] = Font(resource_path.read_bytes())
            elif op["type"] == "image":
                source = FIXTURES / ("assets/local-mark.png" if op["media_type"] == "image/png" else "assets/inspection-tile.jpg")
                with Image.open(resource_path) as captured, Image.open(source) as authored:
                    require(list(captured.size) == case["expected_image_sizes"][op["media_type"]]
                            and captured.convert("RGBA").tobytes() == authored.convert("RGBA").tobytes(),
                            "retained image pixels differ from pinned input")
    return scene, fonts, paths["pdf"]


def load_fixtures() -> dict[str, Any]:
    manifest = json.loads((FIXTURES / "manifest.json").read_bytes())
    require(manifest["schema"] == "pliego.business-representative-fixtures" and manifest["version"] == 1, "wrong fixture manifest")
    require(manifest["page"] == {"width_app_units": 36000, "height_app_units": 48000, "margins_app_units": MARGINS}, "fixture page authority changed")
    for row in manifest["files"]:
        path = FIXTURES / safe_relative(row["path"])
        require(path.is_file() and not path.is_symlink() and path.stat().st_size == row["bytes"]
                and sha256_file(path) == row["sha256"], "authored fixture/asset hash changed")
    return manifest


def run_case(binary: Path, root: Path, case: dict[str, Any], probe: dict[str, Any], timeout: int) -> dict[str, Any]:
    root.mkdir()
    job = root / "job"; create_private_job_root(job); (job / "input").mkdir()
    declared = {row["path"]: row for row in load_fixtures()["files"]}
    entries = []
    for rel in sorted(case["input_files"]):
        safe_relative(rel); target = job / "input" / rel; target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(FIXTURES / rel, target)
        suffix = target.suffix
        media = {".html": "text/html;charset=utf-8", ".css": "text/css;charset=utf-8", ".ttf": "application/octet-stream",
                 ".png": "image/png", ".jpg": "image/jpeg"}[suffix]
        entries.append({"path": rel, "media_type": media, "sha256": declared[rel]["sha256"], "bytes": declared[rel]["bytes"]})
    raw = canonical_json({"schema": "pliego.input-manifest", "version": 1, "url_root": "pliego-input:///", "entries": entries})
    (job / "input-manifest.json").write_bytes(raw)
    request = json.loads((REPOSITORY / "contracts/api2/goldens/accepted/render-request.a4.json").read_bytes())
    request["input"] = {"entrypoint": case["name"] + "/document.html", "manifest": {
        "path": "input-manifest.json", "media_type": "application/vnd.pliego.input-manifest+json", "sha256": sha256_bytes(raw), "bytes": len(raw)}}
    request["page"]["size"] = {"width_app_units": 36000, "height_app_units": 48000}
    request["page"]["margins_app_units"] = MARGINS
    payload = canonical_json(request); (root / "request.json").write_bytes(payload)
    started = time.monotonic()
    try:
        process = subprocess.run([str(binary), "render-api2"], cwd=job, input=payload, capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired as error:
        (root / "stdout.json").write_bytes(error.stdout or b""); (root / "stderr.txt").write_bytes(error.stderr or b"")
        (root / "process.json").write_bytes(canonical_json({"outcome": "host-timeout", "limit_seconds": timeout, "wall_seconds": time.monotonic()-started}))
        raise
    (root / "stdout.json").write_bytes(process.stdout); (root / "stderr.txt").write_bytes(process.stderr)
    (root / "process.json").write_bytes(canonical_json({"exit_code": process.returncode, "limit_seconds": timeout, "wall_seconds": time.monotonic()-started}))
    result = json.loads(process.stdout)
    require(process.returncode == 0 and not process.stderr and canonical_json(result) == process.stdout, "render failed or noncanonical output")
    require(result["schema"] == "pliego.render-result" and result["version"] == 1 and result["api"] == 2
            and result["status"] == "success" and result["error"] is None
            and result["request"] == request and result["engine"] == probe["engine"], "accepted tuple/engine identity changed")
    require(result["conformance"] == {"requested": None, "status": "not-requested", "evidence": None}, "profile-null disposition changed")
    require(result["diagnostics"]["retained"] is True and result["diagnostics"]["artifacts"], "diagnostics not retained")
    for artifact in result["diagnostics"]["artifacts"]: verify_artifact(job, artifact)
    scene, fonts, pdf = verify_delivery(job, result, case)
    evidence = check_scene(scene, case, fonts)
    evidence.update(check_pdf(pdf, scene, case, root), delivery=result["delivery"],
                    retained_font_faces={key: value.name for key, value in fonts.items()})
    return evidence


def self_test() -> None:
    """Negative controls use authored facts/geometry, never a renderer-produced golden."""
    manifest = load_fixtures()
    names = {name: Font((FIXTURES / "assets" / (name + ".ttf")).read_bytes())
             for name in ("DejaVuSans", "DejaVuSans-Bold", "DejaVuSerif-Italic")}
    fonts = {"sha256:" + str(i)*64: font for i, font in enumerate(names.values(), 1)}
    address = {font.name: key for key, font in fonts.items()}
    def text(token: str, name: str, x: int, y: int) -> dict[str, Any]:
        link = token in {"CONTACT-ACCOUNTS", "OPEN-OPS-2026-041", "CONTACT-OPS-042"}
        return {"type": "text", "text": token, "font": {"resource": address[name], "face_index": 0, "variations": [], "synthetic_bold": False},
                "font_size_app_units": 660, "color": {"r":23,"g":79 if link else 32,"b":152 if link else 51,"a":255},
                "glyphs": [{"id": 0, "x": x, "y": y, "advance": 600}]}
    statement = {"schema": "pliego.document-scene", "version": 2, "app_units_per_css_px": 60, "pages": []}
    pdf_text = []
    for index, rows in enumerate(row_plan()):
        ops = []; top = 36 + (48 if index == 0 else 0)
        if index == 0: ops.append(text("ACCOUNT STATEMENT ST-2026-096", "DejaVuSans-Bold", 2520, 3120))
        if index < 4:
            for column, token in enumerate(HEADERS): ops.append(text(token, "DejaVuSans-Bold", (42,138,418)[column]*60, (top+16)*60))
        for offset,row in enumerate(rows):
            for token,x in ((f"TXN-{row:04}",42),(f"Service batch {row:04}",138),(amount(row),418)):
                ops.append(text(token,"DejaVuSans",x*60,(top+40+offset*24)*60))
        if index == 3:
            ops += [text("PERIOD TOTAL","DejaVuSans-Bold",2520,31920),text("$5820.00","DejaVuSans-Bold",25080,31920)]
        if index == 4:
            ops += [text("STATEMENT CERTIFICATION","DejaVuSans-Bold",2520,3120),text("APPROVED-BY-ACCOUNTS-TEAM","DejaVuSans",2520,4560)]
        ops += [{"type":"link",**op} for op in expected_links("long-statement")[index]]
        statement["pages"].append({"number":index+1,"size_app_units":PAGE,"margins_app_units":MARGINS,"operations":ops})
        pdf_text.append(" ".join(op["text"] for op in ops if op["type"]=="text"))
    case = manifest["cases"][0]; check_scene(statement,case,fonts); pdf_text=expected_physical_text(case);check_pdf_facts(pdf_text,case)
    mutations = []
    first = lambda s:one_text(s["pages"][0],"TXN-0001")
    empty_glyph = next(index for index,bounds in enumerate(names["DejaVuSans"].bounds) if bounds is None)
    for label,change in (
        ("lost-row",lambda s:s["pages"][0]["operations"].remove(first(s))),
        ("duplicate-row",lambda s:s["pages"][0]["operations"].append(copy.deepcopy(first(s)))),
        ("clipped-glyph",lambda s:first(s)["glyphs"][0].update(x=0)),
        ("wrong-face",lambda s:first(s)["font"].update(resource=address["DejaVuSans-Bold"])),
        ("empty-glyph-ink",lambda s:first(s)["glyphs"][0].update(id=empty_glyph)),
        ("transparent-text",lambda s:first(s)["color"].update(a=0)),
        ("covering-white-path",lambda s:s["pages"][0]["operations"].append({"type":"path","bounds":{"x":2160,"y":2160,"width":31680,"height":43680},"fill":{"r":255,"g":255,"b":255,"a":255}})),
        ("missing-header",lambda s:s["pages"][1]["operations"].pop(0)),
        ("missing-footer",lambda s:s["pages"][3]["operations"].pop(-2)),
        ("wrong-page-count",lambda s:s["pages"].pop()),
        ("wrong-link",lambda s:s["pages"][4]["operations"][-1].update(target="https://wrong.example.test")),
    ):
        invalid=copy.deepcopy(statement);change(invalid)
        try:check_scene(invalid,case,fonts)
        except (AssertionError,KeyError):mutations.append(label)
        else:raise AssertionError("negative control accepted: "+label)
    invalid_text=list(pdf_text);invalid_text[0]=invalid_text[0].replace("$1.25","$9.99")
    try:check_pdf_facts(invalid_text,case)
    except AssertionError:mutations.append("wrong-selectable-PDF-amount")
    else:raise AssertionError("PDF amount corruption accepted")
    operations={"schema":"pliego.document-scene","version":2,"app_units_per_css_px":60,"pages":[]}
    ops_case=manifest["cases"][1]
    for index in range(2):
        suffix=f"{41+index:03}"
        ops=[text(f"OPS-{kind}-{suffix}",name,3000,y*60) for kind,name,y in (
            ("REGULAR","DejaVuSans",100),("BOLD","DejaVuSans-Bold",128),("ITALIC","DejaVuSerif-Italic",156))]
        media=("image/png","image/jpeg") if index==0 else ("image/jpeg","image/png")
        ops += [{"type":"image","media_type":kind,"bounds":dict(zip(("x","y","width","height"),[v*60 for v in rect]))}
                for kind,rect in zip(media,ops_case["image_bounds_css_px"][index])]
        ops += [{"type":"link",**op} for op in expected_links("operations-report")[index]]
        operations["pages"].append({"number":index+1,"size_app_units":PAGE,"margins_app_units":MARGINS,"operations":ops})
    check_scene(operations,ops_case,fonts);check_pdf_facts(expected_physical_text(ops_case),ops_case)
    for label,change in (
        ("italic-face-fallback",lambda s:s["pages"][0]["operations"][2]["font"].update(resource=address["DejaVuSans"])),
        ("missing-PNG",lambda s:s["pages"][0]["operations"].pop(3)),
        ("moved-image",lambda s:s["pages"][0]["operations"][3]["bounds"].update(x=3000)),
        ("wrong-image-type",lambda s:s["pages"][0]["operations"][3].update(media_type="image/jpeg")),
        ("missing-forced-page",lambda s:s["pages"].pop()),
    ):
        invalid=copy.deepcopy(operations);change(invalid)
        try:check_scene(invalid,ops_case,fonts)
        except (AssertionError,KeyError):mutations.append(label)
        else:raise AssertionError("negative control accepted: "+label)
    # Positive split-token control models legitimate public scene fragmentation.
    # The expected token and authored panel/cell geometry remain unchanged.
    fragmented=copy.deepcopy(operations)
    whole=fragmented["pages"][0]["operations"][0]
    left=copy.deepcopy(whole);left["text"]="OPS-"
    right=copy.deepcopy(whole);right["text"]="REGULAR-041"
    right["glyphs"][0]["x"]=left["glyphs"][-1]["x"]+left["glyphs"][-1]["advance"]
    fragmented["pages"][0]["operations"][0:1]=[left,right]
    check_scene(fragmented,ops_case,fonts)
    for label,change in (
        ("missing-text-fragment",lambda s:s["pages"][0]["operations"].pop(1)),
        ("spurious-fragment-space",lambda s:s["pages"][0]["operations"][1].update(text=" REGULAR-041")),
        ("foreign-fragment-baseline",lambda s:s["pages"][0]["operations"][1]["glyphs"][0].update(y=6001)),
        ("join-across-cell",lambda s:s["pages"][0]["operations"][1]["glyphs"][0].update(x=25080)),
    ):
        invalid=copy.deepcopy(fragmented);change(invalid)
        try:check_scene(invalid,ops_case,fonts)
        except (AssertionError,KeyError):mutations.append(label)
        else:raise AssertionError("negative control accepted: "+label)
    explicit_space={"operations":[text("SERVICE","DejaVuSans",3000,6000),
        text(" ","DejaVuSans",3600,6000),text("BATCH","DejaVuSans",4200,6000)]}
    require(len(one_text(explicit_space,"SERVICE BATCH")["glyphs"])==3,
            "explicit authored space fragment was lost or replaced")
    require(multiply((2,0,0,3,5,7),(1,0,0,1,11,13))==(2,0,0,3,27,46),
            "PDF image transform composition order differs")
    # A real public scene may retain a nonpainting URI annotation between two
    # exactly continuous fragments of the same authored link token. Its target
    # and rectangle remain independently checked by check_scene; all paint,
    # font/size/color, baseline and integer-advance boundaries remain strict.
    linked=copy.deepcopy(statement)
    linked_page=linked["pages"][4]
    annotation=linked_page["operations"].pop()
    require(annotation["type"]=="link", "split-link control lost authored annotation")
    whole=text("CONTACT-ACCOUNTS","DejaVuSans",2160,5989)
    link_left=copy.deepcopy(whole);link_left["text"]="CONTACT-"
    link_right=copy.deepcopy(whole);link_right["text"]="ACCOUNTS"
    link_right["glyphs"][0]["x"]=link_left["glyphs"][-1]["x"]+link_left["glyphs"][-1]["advance"]
    linked_page["operations"] += [link_left,annotation,link_right]
    check_scene(linked,case,fonts)
    require(len(one_text(linked_page,"CONTACT-ACCOUNTS")["glyphs"])==2,
            "nonpainting annotation interrupted exact link text continuity")
    for label,change,must_break in (
        ("split-link-wrong-target",lambda s:s["pages"][4]["operations"][-2].update(target="https://wrong.example.test"),False),
        ("split-link-wrong-bounds",lambda s:s["pages"][4]["operations"][-2]["bounds"].update(x=2161),False),
        ("split-link-fragment-color",lambda s:s["pages"][4]["operations"][-1]["color"].update(g=80),True),
        ("split-link-fragment-font",lambda s:s["pages"][4]["operations"][-1]["font"].update(resource=address["DejaVuSans-Bold"]),True),
        ("split-link-fragment-size",lambda s:s["pages"][4]["operations"][-1].update(font_size_app_units=661),True),
        ("split-link-fragment-baseline",lambda s:s["pages"][4]["operations"][-1]["glyphs"][0].update(y=5990),True),
        ("split-link-fragment-x-gap",lambda s:s["pages"][4]["operations"][-1]["glyphs"][0].update(x=2761),True),
        ("split-link-paint-interruption",lambda s:s["pages"][4]["operations"].insert(-1,{"type":"path","bounds":{"x":2160,"y":5040,"width":15600,"height":1440},"fill":{"r":255,"g":255,"b":255,"a":255}}),True),
    ):
        invalid=copy.deepcopy(linked);change(invalid)
        if must_break:
            try:one_text(invalid["pages"][4],"CONTACT-ACCOUNTS")
            except AssertionError:pass
            else:raise AssertionError("text continuity crossed forbidden boundary: "+label)
        try:check_scene(invalid,case,fonts)
        except (AssertionError,KeyError):mutations.append(label)
        else:raise AssertionError("negative control accepted: "+label)
    print(json.dumps({"self_test":"passed","negative_controls":mutations,
        "positive_controls":["same-line-split-token","explicit-space-fragment","split-link-with-annotation"],
        "boundary":"Synthetic checker controls only; no native document qualification."}))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--binary", type=Path); parser.add_argument("--binary-sha256"); parser.add_argument("--source-commit")
    parser.add_argument("--case", choices=("long-statement", "operations-report"), help="Run only this authored case; default runs both.")
    parser.add_argument("--proof-directory", type=Path); parser.add_argument("--process-timeout-seconds", type=int, default=65)
    args = parser.parse_args()
    if args.self_test: self_test(); return
    require(args.binary and args.binary_sha256 and args.source_commit and args.proof_directory,
            "--binary, --binary-sha256, --source-commit and fresh --proof-directory required")
    require(re.fullmatch(r"[0-9a-f]{40}", args.source_commit) and 1 <= args.process_timeout_seconds <= 180, "invalid source identity/timeout")
    binary=args.binary.resolve(strict=True); require(sha256_file(binary)==args.binary_sha256, "actual native binary pin differs")
    output=args.proof_directory.resolve(); require(output.parent.is_dir() and not output.exists(), "fresh proof directory required")
    output.mkdir(mode=0o700); manifest=load_fixtures(); probe,raw=run_probe(binary);(output/"probe.json").write_bytes(raw)
    engine=probe["engine"]
    validate_probe(probe,binary_sha256=args.binary_sha256,expected_version=engine["version"],expected_source_commit=args.source_commit,
                   expected_target=engine["runtime"]["target"],expected_servo_base=engine["runtime"]["servo_base"])
    selected = [case for case in manifest["cases"] if args.case is None or case["name"] == args.case]
    report={"schema":"pliego.business-representative-proof","version":1,"passed":False,"engine":engine,
            "selected_cases":[case["name"] for case in selected],
            "checker_sha256":sha256_file(Path(__file__)),"fixture_manifest_sha256":sha256_file(FIXTURES/"manifest.json"),"cases":[],
            "boundary":"Two authored fixture facts/geometry/resource/selectable-PDF checks only. PDF images are checked for painted rectangles and sample dimensions, not composited reader pixels/orientation. No preview-policy, Cairo/pixel parity, PDF/UA, broad business-template, release or performance qualification."}
    for case in selected:
        row={"name":case["name"],"passed":False}
        try: row.update(run_case(binary,output/case["name"],case,probe,args.process_timeout_seconds),passed=True)
        except (AssertionError,OSError,ValueError,KeyError,TypeError,subprocess.SubprocessError) as error: row["failure"]=str(error)
        report["cases"].append(row);(output/"report.json").write_bytes(canonical_json(report))
    report["passed"]=all(row["passed"] for row in report["cases"])
    (output/"report.json").write_bytes(canonical_json(report))
    require(report["passed"],f"representative fixture failed; retained proof: {output}")
    print(json.dumps({"passed":True,"proof":str(output),"cases":len(report["cases"])}))


if __name__ == "__main__":
    main()

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Small synthetic observation tests; no PDF, renderer or barcode decoder runs."""

import copy
from decimal import Decimal
import json
from pathlib import Path
import shutil
import tempfile
import unittest

from manufacturing_multipage_corpus import DEFAULT_CORPUS, derive_html, load_corpus, write_corpus
from manufacturing_multipage_oracle import corruptions, validate


def observation(expected: dict) -> dict:
    """Invented coordinates exercise validation only, never a rendered reference."""
    pages = [
        {"number": n, "width": 595.28, "height": 841.89, "words": [],
         "imageWidth": 1654, "imageHeight": 2339, "barcodes": []}
        for n in range(1, 5)
    ]

    def row(page: dict, tokens: list[str], y: float, positions: list[float]) -> None:
        for text, x in zip(tokens, positions, strict=True):
            page["words"].append({"text": text, "x0": x, "x1": x + len(text) * 4, "y0": y, "y1": y + 9})

    first = pages[0]
    for page, y in [(first, 10), (pages[-1], 730)]:
        row(page, ["2026-03-31", "11:30", "Fixture", "Manufacturing", "Report"], y, [40, 90, 240, 275, 500])
    row(first, [expected["orderName"]], 25, [40])
    row(first, ["Fixture", "Operator"], 40, [40, 80])
    row(first, ["V04", "Assembly", "5.00", "Units", "5.00", "Units"], 55, [40, 65, 230, 255, 360, 385])
    row(first, ["Operations", "Done"], 70, [40, 90])
    row(first, ["Cutting", "V04", "Cutting", "12.5"], 90, [40, 150, 175, 320])
    row(first, ["Assembly", "V04", "Assembly", "18.0"], 120, [40, 150, 175, 320])
    row(first, ["Components"], 145, [40])
    for index, page in enumerate(pages):
        y = 165 if index == 0 else 40
        row(page, ["Product:", "Consumed", "To", "Consume"], y, [40, 280, 410, 425])
        for offset, item in enumerate(expected["components"][index * 30:(index + 1) * 30]):
            value = f"{Decimal(item['perUnit']) * Decimal(expected['quantity']):.2f}"
            row(page, [item["name"], value, value, "Units"], y + 20 + offset * 16,
                [40, 330 - len(value) * 4, 425 - len(value) * 4, 435])
    for name, y in [(expected["orderName"], 80), ("Cutting", 260), ("Assembly", 350)]:
        first["barcodes"].append({"text": name, "valid": True, "format": "BarcodeFormat.Code128",
            "points": [[1200, y], [1450, y], [1450, y + 30], [1200, y + 30]]})
    return {"pages": pages, "fonts": [{"name": name, "embedded": True} for name in ["DejaVuSans", "DejaVuSans-Bold"]]}


class ManufacturingMultipageTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.manifest, cls.expected = load_corpus()
        cls.observed = observation(cls.expected)

    def test_deterministic_derivation_and_original_boundary(self) -> None:
        source = DEFAULT_CORPUS / "source/capture008-font-closed.html"
        self.assertEqual(derive_html(source.read_bytes(), self.expected), (DEFAULT_CORPUS / "document.blade.html").read_bytes())
        with tempfile.TemporaryDirectory() as temporary:
            generated = Path(temporary) / "new-corpus"
            write_corpus(generated)
            self.assertEqual(load_corpus(generated), (self.manifest, self.expected))
            self.assertEqual(
                {p.relative_to(generated).as_posix(): p.read_bytes() for p in generated.rglob("*") if p.is_file()},
                {p.relative_to(DEFAULT_CORPUS).as_posix(): p.read_bytes() for p in DEFAULT_CORPUS.rglob("*") if p.is_file()},
            )
            with self.assertRaises(ValueError):
                write_corpus(generated)

    def test_all_rows_pages_barcodes_and_independent_decimal_facts(self) -> None:
        facts = validate(self.observed, self.expected)
        self.assertEqual(facts["componentRows"], 120)
        self.assertEqual(facts["pages"], 4)
        self.assertEqual([x["name"] for x in facts["components"]], [f"MP{i:04d}" for i in range(1, 121)])
        self.assertEqual(len(facts["barcodes"]), 3)
        expected = copy.deepcopy(self.expected)
        expected["components"][-1]["required"] = "2.51"
        with self.assertRaises(ValueError):
            validate(self.observed, expected)

    def test_negative_controls_cover_later_pages_and_barcode_integrity(self) -> None:
        cases = list(corruptions(self.observed, self.expected))
        self.assertGreaterEqual(len(cases), 12)
        for name, damaged in cases:
            with self.subTest(case=name), self.assertRaises(ValueError):
                validate(damaged, self.expected)

    def test_different_valid_pagination_is_permitted(self) -> None:
        changed = copy.deepcopy(self.observed)
        # Transfer the last component row from page 2 to page 3, preserving
        # global order and an existing header. Exact page break equality is not a gate.
        source, destination = changed["pages"][1:3]
        moved = [w for w in source["words"] if w["y0"] == 524]
        source["words"] = [w for w in source["words"] if w not in moved]
        for word in destination["words"]:
            if word["y0"] > 40:
                word["y0"] += 16
                word["y1"] += 16
        for word in moved:
            word["y0"] = 60
            word["y1"] = 69
        destination["words"].extend(moved)
        self.assertEqual(validate(changed, self.expected)["componentRows"], 120)

    def test_original_normal_flow_footer_may_use_a_final_page(self) -> None:
        changed = copy.deepcopy(self.observed)
        last = changed["pages"][-1]
        footer = [word for word in last["words"] if word["y0"] == 730]
        last["words"] = [word for word in last["words"] if word not in footer]
        changed["pages"].append({**copy.deepcopy(last), "number": 5, "words": footer, "barcodes": []})
        self.assertEqual(validate(changed, self.expected)["pages"], 5)
        changed["pages"][-1]["words"].append({"text": "Unexpected", "x0": 40, "x1": 80, "y0": 100, "y1": 109})
        with self.assertRaises(ValueError):
            validate(changed, self.expected)

    def test_corpus_rejects_changed_and_unlisted_inputs(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "corpus"
            shutil.copytree(DEFAULT_CORPUS, root)
            target = root / "synthetic-input.json"
            target.write_bytes(target.read_bytes() + b" ")
            with self.assertRaises(ValueError):
                load_corpus(root)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "corpus"
            shutil.copytree(DEFAULT_CORPUS, root)
            (root / "unexpected.txt").write_text("unlisted")
            with self.assertRaises(ValueError):
                load_corpus(root)

    def test_one_page_original_stays_strict(self) -> None:
        from manufacturing_corpus import DEFAULT_CORPUS as original, load_corpus as load_original
        from manufacturing_oracle import validate as validate_original
        _, expected = load_original()
        observed = json.loads((original / "reference-observation.json").read_text())
        validate_original(observed, expected)
        observed["pages"].append(copy.deepcopy(observed["pages"][0]))
        with self.assertRaises(ValueError):
            validate_original(observed, expected)


if __name__ == "__main__":
    unittest.main()

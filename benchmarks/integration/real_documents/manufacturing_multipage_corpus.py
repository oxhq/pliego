# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Deterministic, explicitly adapted capture008 corpus; no application or render."""

from __future__ import annotations

import argparse
from decimal import Decimal
import hashlib
import json
from pathlib import Path

from manufacturing_corpus import DEFAULT_CORPUS as ORIGINAL_CORPUS
from manufacturing_corpus import FONT_SHA256, digest, load_corpus as load_original, member, require

DEFAULT_CORPUS = Path(__file__).resolve().parent / "fixtures/manufacturing-multipage-120"
TRACK = "aureus-manufacturing-multipage-120"
ORIGINAL_MANIFEST_SHA256 = "c58282ccb1ac1b15d5dbae801c6c94f4a66865890d346779499ab952e7b2a7df"
ROW_COUNT = 120
MAX_PAGES = 12
# Each original asset remains a separately inventoried byte-for-byte snapshot.
COPIES = {
    ".gitattributes": ".gitattributes",
    "delivery-fonts.css": "delivery-fonts.css",
    "dompdf-original-ua.css": "dompdf-original-ua.css",
    "resources/DejaVuSans.ttf": "resources/DejaVuSans.ttf",
    "resources/DejaVuSans-Bold.ttf": "resources/DejaVuSans-Bold.ttf",
    "resources/DejaVu-LICENSE.txt": "resources/DejaVu-LICENSE.txt",
    "licenses/Aureus-MIT.txt": "licenses/Aureus-MIT.txt",
    "licenses/dompdf-LGPL.txt": "licenses/dompdf-LGPL.txt",
    "licenses/milon-barcode-LGPL.txt": "licenses/milon-barcode-LGPL.txt",
    "source/PrintMOAction.php": "source/PrintMOAction.php",
    "source/print-mo.blade.php": "source/print-mo.blade.php",
    "source/capture008-font-closed.html": "document.blade.html",
    "source/original-capture008.html": "original-capture008.html",
    "source/capture008-synthetic-input.json": "synthetic-input.json",
    "source/original-action-facts.json": "source-action-facts.json",
    "source/original-workflow-facts.json": "workflow-facts.json",
    "source/original-manifest.json": "manifest.json",
}


def encoded(value: dict) -> bytes:
    return (json.dumps(value, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def expected_facts() -> dict:
    components = []
    for number in range(1, ROW_COUNT + 1):
        per_unit = ("2", "1", "0.5")[(number - 1) % 3]
        required = f"{Decimal(per_unit) * Decimal('5'):.2f}"
        components.append({"name": f"MP{number:04d}", "perUnit": per_unit, "required": required, "consumed": required})
    return {
        "schema": "aureus.manufacturing-multipage.synthetic.v1",
        "quantity": "5.00", "orderName": "V04/MO/001", "product": "V04 Assembly",
        "company": "Fixture Manufacturing", "operator": "Fixture Operator", "printedAt": "2026-03-31 11:30",
        "operations": [
            {"name": "Cutting", "workCenter": "V04 Cutting", "seconds": 750, "minutes": "12.5"},
            {"name": "Assembly", "workCenter": "V04 Assembly", "seconds": 1080, "minutes": "18.0"},
        ],
        "components": components,
        "pageRange": {"minimum": 2, "maximum": MAX_PAGES},
        "pageLabel": "Report",
        "boundary": "Derived frozen HTML, not a newly executed Aureus action/workflow. Original three barcodes stay on the first page; no later-page barcode coverage or cross-provider page-count equality.",
    }


def component_span(source: bytes) -> tuple[int, int]:
    marker = b'<div class="section-title">Components</div>'
    require(source.count(marker) == 1, "Expected one original Components section")
    section = source.index(marker) + len(marker)
    start = source.index(b"<tbody>", section) + len(b"<tbody>")
    end = source.index(b"</tbody>", start)
    require(source[start:end].count(b"<tr>") == 3, "Original component row count changed")
    require(b"barcode-container" not in source[start:end], "Component replacement would erase barcodes")
    return start, end


def derive_html(source: bytes, expected: dict) -> bytes:
    require(expected == expected_facts(), "Synthetic dataset is not the declared 120-row recipe")
    start, end = component_span(source)
    require(source.count(b"1 / 1") == 2, "Expected exactly two original literal page labels")
    rows = ["\n"]
    for item in expected["components"]:
        rows.append(
            '                        <tr>\n'
            f'                            <td>{item["name"]}</td>\n'
            f'                            <td class="text-right">{item["consumed"]}</td>\n'
            '                            <td class="text-right">\n'
            f'                                {item["required"]}\n'
            '                                Units\n'
            '                            </td>\n'
            '                        </tr>\n'
        )
    rows.append("                                    ")
    return (source[:start] + "".join(rows).encode("ascii") + source[end:]).replace(b"1 / 1", b"Report")


def _files(copied: dict[str, bytes]) -> dict[str, bytes]:
    old_manifest = json.loads(copied["source/original-manifest.json"])
    require(hashlib.sha256(copied["source/original-manifest.json"]).hexdigest() == ORIGINAL_MANIFEST_SHA256, "Original corpus manifest changed")
    original_inventory = {x["path"]: x for x in old_manifest["files"]}
    for target, origin in COPIES.items():
        if origin == "manifest.json":
            continue
        record = original_inventory[origin]
        require(len(copied[target]) == record["bytes"] and hashlib.sha256(copied[target]).hexdigest() == record["sha256"], "Original asset changed: " + origin)
    expected = expected_facts()
    source = copied["source/capture008-font-closed.html"]
    start, end = component_span(source)
    derivation = {
        "schema": "pliego.manufacturing-multipage-derivation.v1", "track": TRACK,
        "sourceRepository": old_manifest["source"]["repository"], "sourceCommit": old_manifest["source"]["commit"],
        "originalCorpusManifestSha256": ORIGINAL_MANIFEST_SHA256,
        "originalHtmlSha256": hashlib.sha256(source).hexdigest(),
        "generatorSha256": digest(Path(__file__)),
        "changes": [
            {"kind": "components-tbody", "originalRows": 3, "rows": ROW_COUNT,
             "originalContentSha256": hashlib.sha256(source[start:end]).hexdigest(),
             "recipe": "MP0001..MP0120 in ascending order; perUnit cycles 2,1,0.5; required=consumed=perUnit*5 using Decimal; two decimal places."},
            {"kind": "literal-page-label", "from": "1 / 1", "to": "Report", "occurrences": 2},
        ],
        "unchanged": ["all CSS and table structure outside the component tbody", "original quantity/product/two operation rows", "three original Code128 HTML bar sequences including zero-width terminal boxes", "normal-flow header/footer", "font/resource/license bytes", "request page geometry and original dompdf options"],
        "applicationActionReexecuted": False, "newWorkflowExecuted": False,
        "independentAdoption": False, "benchmarkQualified": False,
    }
    return {**copied, "document.blade.html": derive_html(source, expected), "synthetic-input.json": encoded(expected), "derivation.json": encoded(derivation)}


def _manifest(files: dict[str, bytes]) -> dict:
    old = json.loads(files["source/original-manifest.json"])
    return {
        "schema": "pliego.real-document.manufacturing-multipage-corpus.v1", "track": TRACK,
        "input": "document.blade.html", "expectedFacts": "synthetic-input.json", "derivation": "derivation.json",
        "source": {"repository": old["source"]["repository"], "commit": old["source"]["commit"], "originalCapture": "008", "originalCorpusManifestSha256": ORIGINAL_MANIFEST_SHA256, "applicationActionReexecuted": False},
        "legacy": old["legacy"], "request": old["request"], "fonts": old["fonts"],
        "qualification": {"candidate": "pending actual candidate-specific render/oracle/visual checks", "legacy": "pending actual render of this adapted input", "benchmarkQualified": False, "independentAdoption": False},
        "files": [{"path": name, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()} for name, data in sorted(files.items())],
    }


def write_corpus(output: Path, original: Path = ORIGINAL_CORPUS) -> dict:
    output, original = output.resolve(), original.resolve()
    require(not output.exists() and not output.is_relative_to(original), "Fresh corpus outside the original fixture required")
    load_original(original)
    copied = {target: (original / origin).read_bytes() for target, origin in COPIES.items()}
    files = _files(copied)
    manifest = _manifest(files)
    output.mkdir(parents=True)
    for name, data in {**files, "manifest.json": encoded(manifest)}.items():
        path = output / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as stream:
            stream.write(data)
    return manifest


def load_corpus(root: Path = DEFAULT_CORPUS, assets: Path | None = None) -> tuple[dict, dict]:
    root = root.resolve()
    manifest = json.loads(member(root, "manifest.json").read_text(encoding="utf-8"))
    require(manifest.get("schema") == "pliego.real-document.manufacturing-multipage-corpus.v1" and manifest.get("track") == TRACK, "Unexpected multipage corpus")
    paths = [x["path"] for x in manifest["files"]]
    require(len(paths) == len(set(paths)), "Duplicate corpus member")
    actual = {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()}
    require(actual == set(paths) | {"manifest.json"}, "Unlisted or missing multipage corpus member")
    for record in manifest["files"]:
        path = member(root, record["path"])
        require(path.stat().st_size == record["bytes"] and digest(path) == record["sha256"], "Corpus bytes changed: " + record["path"])
    copied = {target: member(root, target).read_bytes() for target in COPIES}
    files = _files(copied)
    require(manifest == _manifest(files), "Declared derivation, source or options changed")
    for name, data in files.items():
        require(member(root, name).read_bytes() == data, "Input differs from the exact declared derivation: " + name)
    if assets is not None:
        for name, expected in FONT_SHA256.items():
            require(digest(member(assets.resolve(), name)) == expected, "Supplied original font changed")
    return manifest, expected_facts()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, help="Create a fresh deterministic derived fixture; never renders")
    args = parser.parse_args()
    if args.output is not None:
        write_corpus(args.output)
        print("Created deterministic 120-row derivative; no render or qualification performed.")
    else:
        load_corpus()
        print("Multipage corpus identity and declared derivation passed; no render.")

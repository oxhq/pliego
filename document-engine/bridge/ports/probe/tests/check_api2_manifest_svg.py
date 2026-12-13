#!/usr/bin/env python3
"""Offline vector manifest round trip; requires Pillow, Poppler and zxing-cpp."""
import argparse
from io import BytesIO
import json
from pathlib import Path
import subprocess
import tempfile

import zxingcpp
from PIL import Image
from check_api2_manifest_images import execute, metadata, pixels


def capture(binary, path, xml, css):
    return execute(binary, path, '<img src="mark.svg" alt="mark">', "img{display:block;" + css + "}",
                   {"mark.svg": ("image/svg+xml", xml.encode())})


def verify(binary, root):
    mark = Path(__file__).resolve().parents[3] / "contracts/api2/fixtures/input/assets/mark.svg"
    scene = capture(binary, root / "viewbox", mark.read_text(), "width:64px;height:64px")
    assert "pages" in scene, scene
    ops = scene["pages"][0]["operations"]
    assert len(ops) == 1 and ops[0]["type"] == "path"
    assert ops[0]["fill"] == dict(r=26, g=102, b=204, a=255)
    assert ops[0]["bounds"] == dict(x=480, y=480, width=2880, height=2880)
    print("repository SVG fixture: exact viewBox-only 64px mark")
    sample = "PLIEGO047"
    for name in ["QRCode", "Code128"]:
        barcode = zxingcpp.create_barcode(sample, getattr(zxingcpp.BarcodeFormat, name))
        data = zxingcpp.write_barcode_to_svg(barcode)
        folder = root / name
        scene = capture(binary, folder, data, "width:320px;height:auto")
        assert "pages" in scene, (name, scene)
        ops = scene["pages"][0]["operations"]
        assert len(ops) > 10 and {op["type"] for op in ops} == {"path"}
        assert len(json.loads((folder / "delivery/bundle.json").read_bytes())["entries"]) == 2
        raster = subprocess.check_output(["pdftoppm", "-singlefile", "-r", "200", folder / "delivery/document.pdf"], timeout=30)
        with Image.open(BytesIO(raster)) as pix:
            results = zxingcpp.read_barcodes(pix)
        assert [(r.text, r.format) for r in results] == [(sample, getattr(zxingcpp.BarcodeFormat, name))], [(r.text, str(r.format)) for r in results]
        print(f"{name}: {len(ops)} vector paths, original payload independently decoded from PDF")
    start = '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50">'
    first = '<rect x="3.5" y="4" width="21" height="16" fill="#1a66cc"/>'
    second = '<g fill="#cc1a33" transform="translate(4 3)"><path d="M10 10h20v10H10z"/></g>'
    scene = capture(binary, root / "fractions", start + first + second + "</svg>", "width:200px;height:100px")
    assert "pages" in scene, scene
    ops = scene["pages"][0]["operations"]
    assert [o["bounds"] for o in ops] == [
        dict(x=420, y=480, width=2520, height=1920), dict(x=1680, y=1560, width=2400, height=1200)
    ], ops
    assert [o["fill"] for o in ops] == [dict(r=26, g=102, b=204, a=255), dict(r=204, g=26, b=51, a=255)], ops
    print("ordered colored SVG fills, exact scaled geometry")
    # Mixed manifest: SVG becomes existing path ops, never a raster resource.
    png = pixels("PNG", "#123456", (8, 5))
    svg = (start + first + second + "</svg>").encode()
    mixed = root / "mixed"
    scene = execute(binary, mixed,
                    '<img src="pre.png"><img src="mark.svg"><img src="pre.png">',
                    "img{display:block}",
                    {"pre.png": ("image/png", png), "mark.svg": ("image/svg+xml", svg)})
    assert "pages" in scene, scene
    ops = scene["pages"][0]["operations"]
    assert [x["type"] for x in ops] == ["image", "path", "path", "image"], ops
    assert [x["bounds"]["y"] for x in ops] == [0, 540, 1080, 3300], ops
    digest = metadata(png)["sha256"]
    assert ops[0]["resource"] == ops[-1]["resource"] == digest
    resources = mixed / "delivery/resources"
    assert [x.name for x in resources.iterdir()] == [digest[7:]]
    assert (resources / digest[7:]).read_bytes() == png
    print("mixed PNG/SVG/PNG: exact geometry, ordering and single byte-identical resource")
    controls = {
        "unrepresented-triangle": '<path d="M1 1L3 1L2 3Z"/>',
        "rounded": '<rect width="5" height="4" rx="1"/>',
        "unrepresented-hole": '<path d="M1 1h20v20h-20ZM5 5v5h5v-5Z"/>',
        "clipped": '<rect x="95" width="10" height="20"/>',
        "animated": '<animate attributeName="opacity" dur="1s" values="1;0.5;1"/>',
        "stroke": '<path d="M1 1h3v2h-3Z" stroke="#fff"/>',
        "external": '<image href="https://example.invalid/p.png" width="5" height="5"/>',
        "text": '<text x="12" y="12">text</text>',
        "unsupported-group": '<g filter="url(#blur)">' + first + "</g>",
        "active": "<script>0</script>",
        "unsupported-opacity": '<rect width="8" height="6" fill="#0008"/>',
        "foreign-namespace": '<rect xmlns="urn:other" width="5" height="5"/>',
        "open-path": '<path d="M1 1h1v1h-1"/>',
        "rotate": '<g transform="rotate(25)">' + first + "</g>",
        "oversized-path": '<path d="' + "M1 1h2v2h-2Z" * 4097 + '"/>',
        "too-deep": "<g>" * 34 + first + "</g>" * 34,
        "unknown": '<g><unsupported/></g>',
    }
    for name, markup in controls.items():
        failure = capture(binary, root / name, start + first + markup + "</svg>", "width:200px;height:100px")
        assert failure.get("code") == "CAPTURE_FAILED" and "example.invalid" not in str(failure), (name, failure)
    prefixes = {
        "system": '<!DOCTYPE svg SYSTEM "https://example.invalid/style.dtd">',
        "entity": '<!DOCTYPE svg [<!ENTITY r "20">]>',
        "pi": '<?xml-stylesheet href="https://example.invalid/theme.css"?>',
    }
    for name, prefix in prefixes.items():
        failure = capture(binary, root / name, prefix + start + first + "</svg>", "width:200px;height:100px")
        assert failure.get("code") == "CAPTURE_FAILED" and "example.invalid" not in str(failure), (name, failure)
    print(f"{len(controls) + len(prefixes)} exclusions, no partial paint or publication")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Python assertions required")
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        verify(args.binary.resolve(strict=True), Path(temp))

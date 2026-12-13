#!/usr/bin/env python3
"""Offline PNG/JPEG retention, fixed-point order and fail-closed controls.

Requires Pillow, Poppler's pdftoppm, and the repository's pinned Ahem font.
Run with: python3 -B tests/check_api2_manifest_images.py --binary <pliego>
"""

import argparse
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import subprocess
import tempfile

from PIL import Image


def compact(value):
    return (json.dumps(value, separators=(",", ":")) + "\n").encode()


def metadata(data):
    return {"sha256": "sha256:" + sha256(data).hexdigest(), "bytes": len(data)}


def pixels(fmt, color, size, **kwargs):
    buf = BytesIO()
    Image.new("RGB", size, color).save(buf, format=fmt, **kwargs)
    return buf.getvalue()


def execute(binary, job, markup, css, files):
    tests = Path(__file__).resolve().parent
    golden = tests.parents[2] / "contracts/api2/goldens/accepted/render-request.a4.json"
    request = json.loads(golden.read_bytes())
    request["page"]["margins_app_units"] = dict(top=0, right=0, bottom=0, left=0)
    request["diagnostics"] = {"retention": "always"}
    html = (
        '<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Images</title>'
        '<style>@font-face{font-family:Evidence;src:url("font.ttf") format("truetype")}'
        "body{font:16px Evidence;margin:0}" + css + "</style></head><body>" + markup + "</body></html>"
    )
    files = {
        **files,
        "document.html": ("text/html;charset=utf-8", html.encode()),
        "font.ttf": ("application/octet-stream", (tests / "fixtures/text-scene/Ahem.ttf").read_bytes()),
    }
    source = job / "input"
    job.mkdir(mode=0o700)
    source.mkdir(mode=0o700)
    entries = []
    for name, (mime, data) in sorted(files.items()):
        (source / name).write_bytes(data)
        entries.append(dict(path=name, media_type=mime, **metadata(data)))
    manifest = compact(dict(schema="pliego.input-manifest", version=1, url_root="pliego-input:///", entries=entries))
    (job / "input-manifest.json").write_bytes(manifest)
    request["input"]["manifest"].update(metadata(manifest))
    proc = subprocess.run(
        [binary, "render-api2"], cwd=job, input=compact(request), capture_output=True, timeout=70
    )
    assert proc.stdout and not proc.stderr, proc.stderr
    response = json.loads(proc.stdout)
    assert response["request"] == request
    delivery = job / "delivery"
    if response["status"] == "failed":
        assert proc.returncode == 1 and response["delivery"] is None and not delivery.exists()
        return json.loads((job / "diagnostics/failure.json").read_bytes())
    assert proc.returncode == 0 and response["status"] == "success"
    for entry in json.loads((delivery / "bundle.json").read_bytes())["entries"]:
        data = (delivery / entry["path"]).read_bytes()
        assert entry["bytes"] == len(data) and entry["sha256"] == metadata(data)["sha256"]
    return json.loads((delivery / "scene.json").read_bytes())


def verify(binary, root):
    png = pixels("PNG", "#0080FF", (41, 32))
    jpeg = pixels("JPEG", "#FF3300", (19, 28))
    files = {"p.png": ("image/png", png), "q.jpg": ("image/jpeg", jpeg)}
    first = '<img alt="blue" src="p.png">'
    second = '<img alt="orange" src="q.jpg">'
    path = root / "intrinsic"
    scene = execute(binary, path, first + second + '<img alt="" src="p.png">', "img{display:block}", files)
    assert len(scene["pages"]) == 1
    ops = scene["pages"][0]["operations"]
    assert [op["type"] for op in ops] == ["image"] * 3
    assert [op["media_type"] for op in ops] == ["image/png", "image/jpeg", "image/png"]
    assert [[op["bounds"][a] for a in ("x", "y", "width", "height")] for op in ops] == [
        [0, 0, 2460, 1920], [0, 1920, 1140, 1680], [0, 3600, 2460, 1920],
    ]
    for op, data in zip(ops, [png, jpeg, png], strict=True):
        assert op["resource"] == metadata(data)["sha256"]
        assert (path / "delivery/resources" / op["resource"][7:]).read_bytes() == data
    assert len(list((path / "delivery/resources").iterdir())) == 2
    ppm = subprocess.check_output(
        ["pdftoppm", "-r", "96", "-singlefile", path / "delivery/document.pdf"], timeout=20
    )
    with Image.open(BytesIO(ppm)) as pix:
        for x, y, expected in [
            (12, 10, (0, 128, 255)), (13, 45, (255, 51, 0)),
            (12, 75, (0, 128, 255)), (60, 12, (255, 255, 255)),
        ]:
            assert max(abs(a - b) for a, b in zip(pix.getpixel((x, y)), expected, strict=True)) <= 5
    print("intrinsic: 3 operations, 2 byte-identical resources, 4 PDF pixel controls")
    scene = execute(
        binary, root / "frame", first + "<p>Caption</p>",
        "img{display:block;width:40.5px;height:20.5px;background:#f00;padding:3.25px 2px;border:solid 2px #000}",
        files,
    )
    ops = scene["pages"][0]["operations"]
    assert [o["type"] for o in ops] == ["path"] * 5 + ["image", "text"]
    assert ops[5]["bounds"] == dict(x=240, y=315, width=2430, height=1230)
    print("frame: fractional image content-box above background/border, before caption")
    scene = execute(binary, root / "flow", first + second, "img{display:block;height:600px;width:200px}", files)
    assert len(scene["pages"]) == 2
    for page in scene["pages"]:
        assert page["operations"][0]["bounds"] == dict(x=0, y=0, width=12000, height=36000)
    print("flow: two image-only pages with unsplit content")
    rotated = Image.Exif()
    rotated[274] = 6
    cases = [
        ("undeclared", '<img src="missing.png">', "", files),
        ("remote", '<img src="https://example.invalid/p.png">', "", files),
        ("mime", first, "", {"p.png": ("image/jpeg", png)}),
        ("bytes", first, "", {"p.png": ("image/png", b"not-an-image")}),
        ("srcset", '<img src="p.png" srcset="q.jpg 2x">', "", files),
        ("clip", first, "img{border-radius:2px}", files),
        ("fit", first, "img{object-fit:cover;width:100px;height:20px}", files),
        ("gif", first, "", {"p.png": ("image/gif", pixels("GIF", "red", (10, 8)))}),
        ("dimensions", first, "", {"p.png": ("image/png", pixels("PNG", "red", (16385, 1)))}),
        ("orientation", second, "", {"q.jpg": ("image/jpeg", pixels("JPEG", "red", (10, 8), exif=rotated))}),
    ]
    for name, markup, css, resources in cases:
        reason = execute(binary, root / name, "<p>Control</p>" + markup, css, resources)
        expected = "RESOURCE_DENIED" if name in ("undeclared", "remote") else "CAPTURE_FAILED"
        assert reason.get("code") == expected and "example.invalid" not in str(reason), (name, reason)
    print(f"{len(cases)} typed exclusions, no partial delivery")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Checks must run with Python assertions enabled")
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as scratch:
        verify(args.binary.resolve(strict=True), Path(scratch))

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Fast acceptance-mechanism checks; no production renderer or corpus claim."""

import tempfile
from pathlib import Path

import accept
import checker
from background import render_background
from common import closed, descriptor, digest, load, require, save, sha, verify_case_closure, verify_pack

HERE = Path(__file__).resolve().parent


def rejected(action):
    try:
        action()
    except (RuntimeError, ValueError, OSError, KeyError):
        return
    raise AssertionError("negative control was accepted")


def main():
    profile = load(HERE / "profile.json")
    require(sum(accept.REQUIRED_CONTROLS.values()) == 76, "exact control inventory changed")
    require(sum(profile["required_case_pages"].values()) == 17, "page inventory changed")
    cases = load(HERE / "model_cases.json")
    for case in cases["cases"]:
        result, _ = render_background({"size_app_units": cases["page"]["size_app_units"], "operations": case["operations"]})
        require(result[0, 0].tolist() == case["per_operation_coverage_rounded_RGB"], "independent per-paint coverage expectation differs")
    with tempfile.TemporaryDirectory(prefix="pliego-cairo96-selfcheck-") as temporary:
        root = Path(temporary)
        (root / "artifact").write_bytes(b"bound")
        manifest = {"schema": "pliego.cairo96-fixture-pack", "version": 1, "cases": [], "files": [descriptor(root, root / "artifact")]}
        save(root / "manifest.json", manifest)
        identity = sha(root / "manifest.json")
        verify_pack(root, identity)
        rejected(lambda: closed(root, "../artifact"))
        rejected(lambda: closed(root, "C:/artifact"))
        rejected(lambda: closed(root, "a\\artifact"))
        (root / "artifact").write_bytes(b"wrong")
        rejected(lambda: verify_pack(root, identity))
        (root / "artifact").write_bytes(b"bound")
        (root / "extra").write_bytes(b"unlisted")
        rejected(lambda: verify_pack(root, identity))
    with tempfile.TemporaryDirectory(prefix="pliego-cairo96-closure-") as temporary:
        root = Path(temporary)
        case = root / "case"
        case.mkdir()
        address = "a" * 64
        scene = {"pages": [{"operations": [{"type": "text", "font": {"resource": "sha256:" + address}}]}]}
        for name in ("scene.json", "document.pdf", "receipt.json", "page-0001.png"):
            (case / name).write_bytes(b"fixture")
        (case / "resources").mkdir()
        (case / "resources" / address).write_bytes(b"font")
        verify_case_closure(case, scene, 1)
        (case / "resources" / ("b" * 64)).write_bytes(b"unreferenced")
        entries = sorted(
            (descriptor(root, path) for path in root.rglob("*") if path.is_file()),
            key=lambda entry: entry["path"],
        )
        save(root / "manifest.json", {"schema": "pliego.cairo96-fixture-pack", "version": 1, "cases": [], "files": entries})
        verify_pack(root, sha(root / "manifest.json"))
        rejected(lambda: verify_case_closure(case, scene, 1))
    require(digest(b"fixture") != digest(b"mutated"), "hash control vacuous")
    rejected(lambda: accept.verify_facts("ahem", "wrong text", load(HERE / "facts.json")))
    rejected(lambda: checker.validate_rectangle({"type": "path", "bounds": {"x": 0, "y": 0, "width": 60, "height": 60}, "fill_rule": "non-zero", "data": "M 0 0 Q 1 1 2 2 Z"}))
    print("Cairo96 model, inventory, portable closure, tamper, fact and unsupported-SVG selfchecks passed")


if __name__ == "__main__":
    main()

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Export exact receipt-bound inputs to a portable, hash-pinned fixture pack."""

import argparse
import json
from pathlib import Path

from common import closed, descriptor, digest, load, read_file, require, save, sha


def export_case(output, name, scene, pdf, native, receipt, resource_roots, anchors):
    target = output / "cases" / name
    target.mkdir(parents=True)
    require(sha(scene) == receipt["source"]["scene"]["sha256"], "source scene binding mismatch")
    require(sha(pdf) == receipt["source"]["pdf"]["sha256"], "source PDF binding mismatch")
    (target / "scene.json").write_bytes(read_file(scene))
    (target / "document.pdf").write_bytes(read_file(pdf))
    content = load(scene)
    addresses = set()
    for page in content["pages"]:
        for operation in page["operations"]:
            if operation["type"] == "text":
                addresses.add(operation["font"]["resource"])
    (target / "resources").mkdir()
    for address in sorted(addresses):
        relative = address.removeprefix("sha256:")
        require(len(relative) == 64 and all(c in "0123456789abcdef" for c in relative), "invalid font address")
        candidates = [root / relative for root in resource_roots if (root / relative).is_file()]
        require(candidates, "missing retained scene font resource")
        data = read_file(candidates[0])
        require(digest(data) == address, "font resource hash mismatch")
        (target / "resources" / relative).write_bytes(data)
    for index, entry in enumerate(receipt["pages"], 1):
        name = f"page-{index:04}.png"
        (target / name).write_bytes(read_file(native / name, entry))
    save(target / "receipt.json", receipt)
    return {"id": target.name, "path": target.relative_to(output).as_posix(), "pages": len(content["pages"]), "anchors": anchors}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ahem-proof", type=Path, required=True)
    parser.add_argument("--corpus-proof", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    require(not args.output.exists() and args.output.parent.is_dir(), "fixture output must be fresh")
    gate = load(args.ahem_proof / "gate.json")
    corpus = load(args.corpus_proof / "corpus.json")
    require(gate["status"] == "passed-bounded-functional-gate", "Ahem workflow gate did not pass")
    require(corpus["status"] == "passed-replay-identity-only", "business replay binding gate did not pass")
    args.output.mkdir()
    ahem_resources = list((args.ahem_proof / "previews").glob("*/input/resources"))
    cases = [export_case(
        args.output, "ahem", args.ahem_proof / "frozen-scene.json", args.ahem_proof / "frozen-export.pdf",
        args.ahem_proof / "review-pages", gate["preview"]["receipt"], ahem_resources, gate["expected_pixel_anchors"],
    )]
    for track in corpus["tracks"]:
        job = Path(track["job"])
        cases.append(export_case(
            args.output, track["track"], job / "input/scene.json", job / "input/document.pdf",
            job / "output", track["receipt"], [job / "input/resources"], {},
        ))
    files = [descriptor(args.output, path) for path in args.output.rglob("*") if path.is_file()]
    files.sort(key=lambda entry: entry["path"])
    manifest = {"schema": "pliego.cairo96-fixture-pack", "version": 1, "cases": cases, "files": files}
    save(args.output / "manifest.json", manifest)
    print(sha(args.output / "manifest.json"))


if __name__ == "__main__":
    main()

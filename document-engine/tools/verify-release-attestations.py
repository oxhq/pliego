#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Verify exact GitHub build provenance for both scoped Obscura RC archives."""

import argparse
import hashlib
import json
import re
import subprocess
from pathlib import Path

VERSION = "0.4.0-rc.1"
REPO = "oxhq/pliego"
WORKFLOW = REPO + "/.github/workflows/pliego-document-engine.yml"
TARGETS = {
    "linux-x86_64": ".tar.gz",
    "windows-x86_64": ".zip",
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, help="exact protected main source commit")
    parser.add_argument("--artifacts", type=Path, required=True, help="directory with both archive bytes")
    parser.add_argument("--out", type=Path, required=True, help="new path for verified summary")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9a-f]{40}", args.source):
        parser.error("--source must be exactly 40 lowercase hexadecimal characters")
    if args.out.exists():
        parser.error("--out must not exist")

    archives = [args.artifacts / f"pliego-{VERSION}-{target}{ext}" for target, ext in TARGETS.items()]
    if any(not p.is_file() or p.is_symlink() for p in archives):
        parser.error("both exact regular archives must be present")
    verified = []
    for archive in archives:
        with archive.open("rb") as handle:
            checksum = hashlib.file_digest(handle, "sha256").hexdigest()
        result = subprocess.run(
            [
                "gh", "attestation", "verify", str(archive.resolve()),
                "--repo", REPO, "--source-ref", "refs/heads/main",
                "--source-digest", args.source, "--signer-workflow", WORKFLOW,
                "--deny-self-hosted-runners", "--format", "json",
            ],
            check=True, capture_output=True, timeout=90,
        )
        matches = json.loads(result.stdout)
        if not isinstance(matches, list) or not matches:
            raise ValueError("verification did not return attestation matches")
        with archive.open("rb") as handle:
            if hashlib.file_digest(handle, "sha256").hexdigest() != checksum:
                raise ValueError("archive changed during verification")
        verified.append({"name": archive.name, "sha256": checksum, "matches": len(matches)})

    with args.out.open("x", encoding="utf-8") as handle:
        json.dump({"source_commit": args.source, "signer_workflow": WORKFLOW,
                   "archives": verified, "published": False}, handle, indent=2)
        handle.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

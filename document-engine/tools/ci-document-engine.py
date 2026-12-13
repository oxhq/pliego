#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Build, package, and test the extracted Obscura engine on a native CI host."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import platform
import re
import stat
import subprocess
import sys
import tarfile
import tomllib
import urllib.request
import zipfile

SOURCE = Path(__file__).resolve().parents[1]
V8_URL = "https://github.com/denoland/rusty_v8/releases/download/"
# A Cargo.lock update never selects an unverified native library. Add
# references for both hosts after checking the upstream release asset digests.
V8_PINS = {
    "158.1.0": {
        "x86_64-unknown-linux-gnu": (
            "librusty_v8_release_x86_64-unknown-linux-gnu.a.gz",
            "c5182b69b5530da17d086a99deb595509af439cc26cc3612713087ebd75b7894",
            "src_binding_release_x86_64-unknown-linux-gnu.rs",
            "b983a214c4ae807bb3cf733ac77f252c2c21f00ec32fd145036dc429db21021f",
        ),
        "x86_64-pc-windows-msvc": (
            "rusty_v8_release_x86_64-pc-windows-msvc.lib.gz",
            "6eda664328789d105601de0388a136ab603c291a1ae2b77e6be99faae0b71745",
            "src_binding_release_x86_64-pc-windows-msvc.rs",
            "ec958ad68647b06165accd18020b589042d79deebd35a729d5f3410ef6b2d320",
        ),
    },
}
TARGETS = {
    "x86_64-unknown-linux-gnu": ("Linux", "linux-x86_64", "pliego", ".tar.gz"),
    "x86_64-pc-windows-msvc": ("Windows", "windows-x86_64", "pliego.exe", ".zip"),
}


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(*args, env=None, capture=False):
    proc = subprocess.run(
        [str(arg) for arg in args], env=env, cwd=SOURCE, check=True,
        stdout=subprocess.PIPE if capture else None, timeout=2400,
    )
    return proc.stdout


def pinned_v8(work, version, name, expected_sha):
    dest = work / name
    digest = hashlib.sha256()
    remaining = 64 * 1024 * 1024
    with urllib.request.urlopen(f"{V8_URL}v{version}/{name}", timeout=90) as response, dest.open("xb") as out:
        require(response.geturl().startswith("https://"), "V8 archive left HTTPS")
        while part := response.read(1024 * 1024):
            remaining -= len(part)
            require(remaining >= 0, "oversized V8 archive")
            digest.update(part)
            out.write(part)
    require(digest.hexdigest() == expected_sha, "official V8 archive checksum mismatch")
    return dest


def readback(archive, root, exe, extracted, expected, commit, package_target, receipt_out=None):
    """Verify the whole archive; materialize only its verified executable."""
    files = {}
    receipt = None

    def member(name, stream):
        nonlocal receipt
        path = PurePosixPath(name)
        parts = path.parts
        require(
            len(parts) >= 2 and parts[0] == root and name == path.as_posix()
            and all(re.fullmatch(r"[A-Za-z0-9_.+-]+", part) and part not in (".", "..")
                    for part in parts[1:]),
            "unexpected package member path",
        )
        relative = "/".join(parts[1:])
        require(relative not in files, "duplicate package member")
        if relative == "RECEIPT.json":
            require(receipt is None, "duplicate package receipt")
            receipt = json.load(stream)
        elif relative == exe:
            require(not extracted.exists(), "candidate executable already exists")
            digest = hashlib.sha256()
            with extracted.open("xb") as out:
                while part := stream.read(1024 * 1024):
                    digest.update(part)
                    out.write(part)
            files[relative] = digest.hexdigest()
        else:
            files[relative] = hashlib.file_digest(stream, "sha256").hexdigest()

    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as zipped:
            for entry in zipped.infolist():
                require(stat.S_ISREG(entry.external_attr >> 16), "non-file in ZIP")
                with zipped.open(entry) as stream:
                    member(entry.filename, stream)
    else:
        with tarfile.open(archive, "r|gz") as tar:
            for entry in tar:
                require(entry.isfile(), "non-file in TAR")
                with tar.extractfile(entry) as stream:
                    member(entry.name, stream)

    require(isinstance(receipt, dict), "no package receipt")
    require(len({path.lower() for path in files}) == len(files), "archive case collision")
    require(
        receipt["schema"] == "pliego.local-document-candidate"
        and receipt["version"] == 1 and receipt["status"] == "unsigned-local"
        and receipt["public_release_ready"] is False
        and receipt["target"] == package_target and receipt["source_commit"] == commit
        and receipt["runtime"] == exe and receipt["files"] == files and files[exe] == expected
        and sha(extracted) == expected,
        "package receipt does not bind the exact compiled executable and all files",
    )
    if os.name != "nt":
        extracted.chmod(0o700)
    if receipt_out is not None:
        receipt_out.write_text(json.dumps(receipt, sort_keys=True, indent=2) + "\n", encoding="utf-8")
    return len(files)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=tuple(TARGETS), required=True)
    parser.add_argument("--work", type=Path, required=True)
    args = parser.parse_args()
    host, package_target, exe, extension = TARGETS[args.target]
    require(platform.system() == host and platform.machine().lower() in ("x86_64", "amd64"),
            "CI must run on the native x64 host")
    work = args.work.resolve()
    checkout = Path(run("git", "rev-parse", "--show-toplevel", capture=True).decode().strip()).resolve()
    require(not work.is_relative_to(checkout), "CI outputs must be outside the checkout")
    work.mkdir(mode=0o700)
    commit = run("git", "rev-parse", "--verify", "HEAD", capture=True).decode().strip()
    require(re.fullmatch(r"[a-f0-9]{40}", commit), "not an exact source revision")

    target_dir = work / "target"
    bridge = SOURCE / "bridge/ports/probe"
    with (bridge / "Cargo.lock").open("rb") as stream:
        locked = [p["version"] for p in tomllib.load(stream)["package"] if p["name"] == "v8"]
    require(len(locked) == 1 and locked[0] in V8_PINS
            and args.target in V8_PINS[locked[0]], "no official V8 digest for this lockfile and target")
    v8, v8_sha, binding, binding_sha = V8_PINS[locked[0]][args.target]
    cargo = ("cargo", "+1.100.1")
    flags = ("--locked", "--offline", "--target", args.target)
    env = {
        **os.environ, "RUSTY_V8_ARCHIVE": str(pinned_v8(work, locked[0], v8, v8_sha)),
        "RUSTY_V8_SRC_BINDING_PATH": str(pinned_v8(work, locked[0], binding, binding_sha)),
        "CARGO_TARGET_DIR": str(target_dir), "CARGO_INCREMENTAL": "0", "PLIEGO_SOURCE_COMMIT": commit,
        "RUSTUP_TOOLCHAIN": "1.100.1", "V8_FROM_SOURCE": "0",
    }
    for key in ("RUSTY_V8_MIRROR", "V8_FORCE_DEBUG"):
        env.pop(key, None)
    manifest = ("--manifest-path", bridge / "Cargo.toml")
    run(*cargo, "fetch", "--locked", "--target", args.target, *manifest, env=env)
    run(*cargo, "build", "--release", *flags, *manifest, env=env)
    run(*cargo, "test", "--release", *flags, *manifest, "--lib", "--bins",
        "--", "--test-threads=1", env=env)

    built = target_dir / args.target / "release" / exe
    initial_sha = sha(built)
    provenance = json.loads(run(built, "--engine-provenance", capture=True))
    engine = provenance["engine"]
    require(engine["source_commit"] == commit and engine["runtime"]["target"] == args.target
            and engine["runtime"]["binary_sha256"] == "sha256:" + initial_sha
            and provenance["renderer"]["name"] == "obscura" and provenance["servo_runtime"] is False,
            "compiled executable does not match this source, renderer, or native target")
    version = engine["version"]
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-[A-Za-z0-9.]+", version), "not a candidate version")
    root = f"pliego-{version}-{package_target}"
    archive = work / (root + extension)
    py = (sys.executable, "-B")
    result = json.loads(run(*py, SOURCE / "tools/package-document-candidate.py",
                            "--source", SOURCE, "--binary", built, "--output", archive,
                            env=env, capture=True))
    require(result["sha256"] == sha(archive), "archive digest mismatch")
    extracted = work / exe
    count = readback(archive, root, exe, extracted, initial_sha, commit, package_target,
                     receipt_out=work / "ci-receipt.json")
    require(result["files_verified"] == count + 1 and sha(built) == sha(extracted),
            "archive verification differs from the compiled executable")

    report = dict(binary_sha256=initial_sha, v8_version=locked[0], v8_archive_sha256=v8_sha,
                  v8_binding_sha256=binding_sha, **result)
    (work / "ci-archive.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    # Always run against the extracted executable, not the easier-to-reach build output.
    reference = SOURCE / "verification/reference"
    if host == "Linux":
        run(*py, SOURCE / "tools/verify-document-candidate.py", "--binary", extracted,
            "--out", work / "reference", "--source-commit", commit)
        run(*py, checkout / "ports/pliego/tests/check_controlled_capture.py",
            extracted, work / "legacy-controlled")
    else:
        wire = reference / "ports/pliego/tests/check_api2_contract.py"
        run(*py, reference / "contracts/api2/test_contract.py")
        run(*py, wire, "--self-test")
        run(*py, wire, "--binary", extracted, "--expected-version", version,
            "--expected-source-commit", commit, "--expected-target", args.target,
            "--expected-servo-base", engine["runtime"]["servo_base"],
            "--valid-request", reference / "contracts/api2/goldens/accepted/render-request.a4.json",
            "--proof-output", work / "wire.json")
    print(json.dumps(report))


if __name__ == "__main__":
    main()

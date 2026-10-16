#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Verify the exact runtime inventory and source pointer in a Pliego archive.

Source-only benchmark corpora are not runtime contents. This inventory contract
does not determine the licensing of arbitrary file contents or source archives.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable
import hashlib
import io
from pathlib import Path, PurePosixPath
import stat
import sys
import tarfile
import tempfile
import tomllib
from typing import TypeVar
import zipfile

from check_pliego_version import check_version_payload, expected_version_payload


KRILLA_FILES = (
    "licenses/krilla-0.8.2/ICC_CC0-1.0.txt",
    "licenses/krilla-0.8.2/LICENSE_APACHE",
    "licenses/krilla-0.8.2/LICENSE_MIT",
    "licenses/krilla-0.8.2/NOTICE.md",
)
MOZANGLE_FILES = (
    "licenses/mozangle-0.6.0/ANGLE_LICENSE",
    "licenses/mozangle-0.6.0/LICENSE",
    "licenses/mozangle-0.6.0/THIRD_PARTY_NOTICES.md",
)

ArchiveMember = TypeVar("ArchiveMember")
ZLIB_FILES = ("licenses/zlib-1.3.2/LICENSE",)
SOURCE_ASSETS = (
    "LICENSE",
    "LICENSE_WHATWG_SPECS",
    "docs/pliego/third-party-notices.md",
    "resources/resource_protocol/license.html",
    *KRILLA_FILES,
    *MOZANGLE_FILES,
    *ZLIB_FILES,
)
COMMON_FILES = (
    "INSTALL.txt",
    "LICENSE",
    "LICENSE_WHATWG_SPECS",
    "NATIVE-LIBRARIES.txt",
    "SOURCE.txt",
    "THIRD_PARTY_LICENSES.html",
    "THIRD_PARTY_NOTICES.md",
    "VERSION.txt",
    *KRILLA_FILES,
)
REPORT_COMPONENTS = (b"krilla 0.8.2", b"mozangle 0.6.0")
SOURCE_IDENTIFIERS = {
    "docs/pliego/third-party-notices.md": (
        b"`krilla` 0.8.2",
        b"3ffdf0588cf98050aad6edba51ca70162e1fb5b5",
    ),
    "resources/resource_protocol/license.html": REPORT_COMPONENTS,
    "licenses/krilla-0.8.2/LICENSE_MIT": (b"Copyright (c) 2024 Laurenz Stampfl",),
    "licenses/krilla-0.8.2/LICENSE_APACHE": (b"Apache License", b"Version 2.0"),
    "licenses/krilla-0.8.2/NOTICE.md": (b"`resvg`", b"`typst`", b"`svg2pdf`", b"`vello`"),
    "licenses/krilla-0.8.2/ICC_CC0-1.0.txt": (b"CC0 1.0 Universal",),
    "licenses/mozangle-0.6.0/LICENSE": (b"2002-2013 The ANGLE Project Authors",),
    "licenses/mozangle-0.6.0/ANGLE_LICENSE": (b"2018 The ANGLE Project Authors",),
    "licenses/mozangle-0.6.0/THIRD_PARTY_NOTICES.md": (
        b"mozangle 0.6.0",
        b"60b428c032f0af701a3ca440c92e7b552c25b2a5af2b08a85077ee8e9d2ae699",
        b"7be30d4be68583169ced927e7b5dab7cca6f185f",
        b"libEGL.dll",
        b"libGLESv2.dll",
        b"Neither the name of Google LLC",
        b"Copyright 2015-2022 The Khronos Group Inc.",
        b"1984, 1989-1990, 2000-2015, 2018-2021 Free Software Foundation",
    ),
    "licenses/zlib-1.3.2/LICENSE": (b"(C) 1995-2026 Jean-loup Gailly and Mark Adler",),
}
SOURCE_SHA256 = {
    "licenses/krilla-0.8.2/ICC_CC0-1.0.txt": "286e4fd7b447330b2c88e23890e3cd0a9d38cb398d4a59cb247f578ccbda3213",
    "licenses/krilla-0.8.2/LICENSE_APACHE": "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
    "licenses/krilla-0.8.2/LICENSE_MIT": "6ca55b1b7779b1a54f04266e87673d5280327bcca5754dde7e9f3a731616e7ff",
    "licenses/krilla-0.8.2/NOTICE.md": "6c9b0669daae2d456ebae577b51c463ad1fd999cb4a8d37174e5851224d56785",
    "licenses/mozangle-0.6.0/ANGLE_LICENSE": "bf4da21bd20bcfb5b60b7ecc67fa864a79be049e21d6178076887f178dd6c71a",
    "licenses/mozangle-0.6.0/LICENSE": "cdd845b47d44ef3f82e459c09e284ecab34d3c2a40ac7607220a3bffb0d908d2",
    "licenses/mozangle-0.6.0/THIRD_PARTY_NOTICES.md": "da591334f3aa73a8d37da3c20688cd693a151befdf332fa590fb15c2256990e8",
    "licenses/zlib-1.3.2/LICENSE": "e32ff4e00d9d94930537635291da39e7e612703334bf6fde8c7f1686fe8a45a2",
}
MAX_NOTICE_SIZE = 16 * 1024 * 1024
BUNDLES = ("linux-x86_64", "windows-x86_64", "macos-x86_64", "macos-aarch64")


def _source_text(repository_url: str, version: str) -> str:
    repository_url = repository_url.rstrip("/")
    return f"Repository: {repository_url}\nSource: {repository_url}/tree/v{version}\n"


def _native_libraries_text(bundle: str) -> str:
    if bundle.startswith("windows-"):
        notice = "ANGLE via mozangle 0.6.0 with zlib 1.3.2; notices: licenses/mozangle-0.6.0/, licenses/zlib-1.3.2/"
        libraries = f"- libEGL.dll ({notice})\n- libGLESv2.dll ({notice})\n"
    else:
        libraries = "none\n"
    separator = "\n" if bundle.startswith("windows-") else " "
    return f"Artifact: {bundle}\nBundled native libraries:{separator}{libraries}"


def _requires_platform_install(version: str) -> bool:
    components = version.split(".", 2)
    if len(components) != 3 or not all(part.isdecimal() for part in components[:2]):
        raise ValueError(f"invalid version for INSTALL.txt contract: {version}")
    return tuple(map(int, components[:2])) >= (0, 4)


def _install_text(bundle: str, version: str) -> str:
    binary = "pliego.exe" if bundle.startswith("windows-") else "pliego"
    if not _requires_platform_install(version):
        # Published 0.3.x archives are immutable and use these exact three lines.
        return (
            "1. Verify the adjacent SHA-256 file.\n"
            f"2. Put {binary} on PATH or set PLIEGO_BINARY.\n"
            f"3. Run {binary} --version.\n"
        )
    common = (
        f"Pliego native runtime: {bundle}\n\n"
        "1. Verify the adjacent SHA-256 file before unpacking.\n"
        "2. Install the platform prerequisites below.\n"
        f"3. Put {binary} on PATH or set PLIEGO_BINARY to its absolute path.\n"
        "4. Invoke the installed executable with --version, then --contract-probe.\n\n"
    )
    if bundle == "linux-x86_64":
        return common + (
            "Linux x86_64 baseline: Ubuntu 22.04.\n"
            "Install the runtime dependencies with the system package manager:\n"
            "  sudo apt-get update\n"
            "  sudo apt-get install --yes --no-install-recommends "
            "ca-certificates libfontconfig1 libegl1 libgl1-mesa-dri\n"
            "Keep the system CA certificate store populated, including for offline documents.\n\n"
            "For headless use, set XDG_RUNTIME_DIR to a writable, short private directory\n"
            "owned by the rendering user with mode 0700. For example, as that user:\n"
            '  export XDG_RUNTIME_DIR="$(mktemp -d /tmp/pliego-xdg.XXXXXX)"\n'
            '  chmod 0700 "$XDG_RUNTIME_DIR"\n'
            "Keep that directory for the rendering process lifetime and remove it after use.\n"
            "Avoid long application/storage paths: local Unix socket paths have a length limit.\n"
            "No display server or Xvfb is required.\n"
        )
    if bundle == "windows-x86_64":
        return common + (
            "Windows x64 requires the latest Microsoft Visual C++ v14 Redistributable:\n"
            "https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist\n"
            "Keep the bundled libEGL.dll and libGLESv2.dll beside pliego.exe.\n"
        )
    if bundle in ("macos-x86_64", "macos-aarch64"):
        signing = (
            "The Intel binary is unsigned."
            if bundle == "macos-x86_64" else "The Apple Silicon binary is ad-hoc signed."
        )
        return common + (
            "macOS 13 or newer is required.\n"
            f"{signing}\n"
            "This bundle is not Developer ID signed or notarized.\n"
        )
    raise ValueError(f"unsupported runtime bundle: {bundle}")


def _member_parts(name: str) -> tuple[str, ...]:
    path = PurePosixPath(name.replace("\\", "/"))
    if path.is_absolute() or ".." in path.parts:
        raise ValueError(f"unsafe archive member: {name}")
    return tuple(part for part in path.parts if part not in ("", "."))


def _read_archive(archive: Path) -> tuple[str, dict[str, int], dict[str, bytes]]:
    roots: set[str] = set()
    if archive.name.endswith(".tar.gz"):
        tar_entries: list[tuple[str, int, tarfile.TarInfo]] = []
        with tarfile.open(archive, "r:gz") as source:
            for member in source.getmembers():
                parts = _member_parts(member.name)
                if not parts:
                    raise ValueError(f"archive member has no bundle root: {member.name}")
                roots.add(parts[0])
                if member.isdir():
                    continue
                if not member.isfile():
                    raise ValueError(f"unsupported archive member: {member.name}")
                tar_entries.append((member.name, member.size, member))
            return _collect_entries(
                tar_entries,
                lambda member: source.extractfile(member).read(),  # type: ignore[union-attr]
                roots,
            )
    if archive.suffix == ".zip":
        zip_entries: list[tuple[str, int, zipfile.ZipInfo]] = []
        with zipfile.ZipFile(archive) as source:
            for member in source.infolist():
                parts = _member_parts(member.filename)
                if not parts:
                    raise ValueError(f"archive member has no bundle root: {member.filename}")
                roots.add(parts[0])
                kind = stat.S_IFMT(member.external_attr >> 16)
                if kind not in (0, stat.S_IFDIR, stat.S_IFREG):
                    raise ValueError(f"unsupported archive member: {member.filename}")
                if member.is_dir():
                    continue
                if kind == stat.S_IFDIR:
                    raise ValueError(f"unsupported archive member: {member.filename}")
                zip_entries.append((member.filename, member.file_size, member))
            return _collect_entries(zip_entries, source.read, roots)
    raise ValueError("archive must end in .tar.gz or .zip")


def _collect_entries(
    entries: list[tuple[str, int, ArchiveMember]],
    read: Callable[[ArchiveMember], bytes],
    roots: set[str],
) -> tuple[str, dict[str, int], dict[str, bytes]]:
    sizes: dict[str, int] = {}
    payloads: dict[str, bytes] = {}
    prepared: list[tuple[str, int, ArchiveMember]] = []

    for name, size, member in entries:
        parts = _member_parts(name)
        if len(parts) < 2:
            raise ValueError(f"archive member must be inside one bundle directory: {name}")
        relative = "/".join(parts[1:])
        if relative in sizes:
            raise ValueError(f"duplicate archive member: {relative}")
        sizes[relative] = size
        prepared.append((relative, size, member))

    if len(roots) != 1:
        raise ValueError("archive must contain exactly one top-level bundle directory")

    wanted_payloads = set(COMMON_FILES) | set(MOZANGLE_FILES) | set(ZLIB_FILES)
    for relative, size, member in prepared:
        if relative not in wanted_payloads:
            continue
        if size > MAX_NOTICE_SIZE:
            raise ValueError(f"notice file is unexpectedly large: {relative}")
        payloads[relative] = read(member)

    return roots.pop(), sizes, payloads


def check_archive(
    archive: Path,
    *,
    version: str,
    bundle: str,
    repository_url: str,
    servo_version: str,
    git_sha: str,
    servo_base_sha: str,
) -> list[str]:
    errors: list[str] = []
    if bundle not in BUNDLES:
        return [f"unsupported runtime bundle: {bundle}"]
    try:
        require_platform_install = _requires_platform_install(version)
    except ValueError as error:
        return [str(error)]
    expected_root = f"pliego-{version}-{bundle}"
    extension = ".zip" if bundle.startswith("windows-") else ".tar.gz"
    if archive.name != f"{expected_root}{extension}":
        errors.append(f"archive name must be {expected_root}{extension}")

    try:
        root, sizes, payloads = _read_archive(archive)
    except (OSError, tarfile.TarError, zipfile.BadZipFile, ValueError) as error:
        return [str(error)]

    if root != expected_root:
        errors.append(f"archive root must be {expected_root}, got {root}")

    required = set(COMMON_FILES)
    required.add("pliego.exe" if bundle.startswith("windows-") else "pliego")
    if bundle.startswith("windows-"):
        required.update(("libEGL.dll", "libGLESv2.dll", *MOZANGLE_FILES, *ZLIB_FILES))

    for relative in sorted(required - sizes.keys()):
        errors.append(f"missing required file: {relative}")
    for relative in sorted(required & sizes.keys()):
        if sizes[relative] == 0:
            errors.append(f"required file is empty: {relative}")
    for relative in sorted(sizes.keys() - required):
        errors.append(f"unexpected runtime file: {relative}")

    expected_text = {
        "SOURCE.txt": _source_text(repository_url, version),
        "NATIVE-LIBRARIES.txt": _native_libraries_text(bundle),
    }
    if require_platform_install:
        expected_text["INSTALL.txt"] = _install_text(bundle, version)
    for relative, expected in expected_text.items():
        payload = payloads.get(relative)
        if payload is None:
            continue
        try:
            actual = payload.decode("utf-8").replace("\r\n", "\n")
        except UnicodeDecodeError:
            errors.append(f"{relative} must be UTF-8")
            continue
        if actual != expected:
            errors.append(f"{relative} does not match the release contract")

    version_payload = payloads.get("VERSION.txt")
    if version_payload is not None:
        errors.extend(
            check_version_payload(
                version_payload,
                pliego_version=version,
                servo_version=servo_version,
                git_sha=git_sha,
                servo_base_sha=servo_base_sha,
                source="VERSION.txt",
            )
        )

    report = payloads.get("THIRD_PARTY_LICENSES.html")
    if report is not None:
        for component in REPORT_COMPONENTS:
            if component not in report:
                errors.append(f"THIRD_PARTY_LICENSES.html does not identify {component.decode()}")

    return errors


def check_source_assets(source_root: Path) -> list[str]:
    errors = []
    for relative in SOURCE_ASSETS:
        path = source_root / relative
        if not path.is_file():
            errors.append(f"missing source asset: {relative}")
        elif path.stat().st_size == 0:
            errors.append(f"source asset is empty: {relative}")
    for relative, identifiers in SOURCE_IDENTIFIERS.items():
        path = source_root / relative
        if not path.is_file():
            continue
        payload = path.read_bytes()
        for identifier in identifiers:
            if identifier not in payload:
                errors.append(f"{relative} does not identify {identifier.decode()}")
    for relative, expected in SOURCE_SHA256.items():
        path = source_root / relative
        if not path.is_file():
            continue
        payload = path.read_bytes().replace(b"\r\n", b"\n")
        if hashlib.sha256(payload).hexdigest() != expected:
            errors.append(f"pinned source asset changed: {relative}")

    report_path = source_root / "resources/resource_protocol/license.html"
    if report_path.is_file():
        report = report_path.read_bytes()
        for package in ("pliego", "pliego-core-benchmark"):
            cargo_path = source_root / "ports" / package / "Cargo.toml"
            if cargo_path.is_file():
                version = tomllib.loads(cargo_path.read_text(encoding="utf-8"))["package"]["version"]
                if f">{package} {version}<".encode() not in report:
                    errors.append(f"Cargo license report does not identify {package} {version}")
    return errors


def _fixture_files(
    version: str,
    bundle: str,
    repository_url: str,
    *,
    servo_version: str,
    git_sha: str,
    servo_base_sha: str,
) -> dict[str, bytes]:
    files = {relative: b"fixture\n" for relative in COMMON_FILES}
    files["INSTALL.txt"] = _install_text(bundle, version).encode()
    files["SOURCE.txt"] = _source_text(repository_url, version).encode()
    files["NATIVE-LIBRARIES.txt"] = _native_libraries_text(bundle).encode()
    files["VERSION.txt"] = expected_version_payload(
        pliego_version=version,
        servo_version=servo_version,
        git_sha=git_sha,
        servo_base_sha=servo_base_sha,
    )
    files["THIRD_PARTY_LICENSES.html"] = b"\n".join(REPORT_COMPONENTS)
    files["pliego.exe" if bundle.startswith("windows-") else "pliego"] = b"binary"
    if bundle.startswith("windows-"):
        files.update({relative: b"fixture\n" for relative in MOZANGLE_FILES})
        files.update({relative: b"fixture\n" for relative in ZLIB_FILES})
        files["libEGL.dll"] = b"binary"
        files["libGLESv2.dll"] = b"binary"
    return files


def _write_fixture(archive: Path, root: str, files: dict[str, bytes]) -> None:
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive, "w") as target:
            for relative, payload in files.items():
                target.writestr(f"{root}/{relative}", payload)
        return
    with tarfile.open(archive, "w:gz") as target:
        for relative, payload in files.items():
            member = tarfile.TarInfo(f"{root}/{relative}")
            member.size = len(payload)
            target.addfile(member, io.BytesIO(payload))


def self_test() -> None:
    version = "0.4.0-test"
    repository_url = "https://github.com/oxhq/pliego"
    identity = {
        "servo_version": "0.4.0-test",
        "git_sha": "0123456789",
        "servo_base_sha": "a" * 40,
    }
    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary)
        # Isolate the two local report-version checks; other intentionally absent
        # notice files must retain their exact errors, not become accepted assets.
        source = directory / "source"
        report_path = source / "resources/resource_protocol/license.html"
        report_path.parent.mkdir(parents=True)
        for package in ("pliego", "pliego-core-benchmark"):
            cargo_path = source / "ports" / package / "Cargo.toml"
            cargo_path.parent.mkdir(parents=True)
            cargo_path.write_text('[package]\nversion = "0.4.0"\n', encoding="utf-8")
        missing_assets = [
            f"missing source asset: {relative}"
            for relative in SOURCE_ASSETS
            if relative != "resources/resource_protocol/license.html"
        ]
        for engine_version, benchmark_version, stale in (
            ("0.4.0", "0.4.0", []),
            ("0.3.3", "0.4.0", ["pliego"]),
            ("0.4.0", "0.3.3", ["pliego-core-benchmark"]),
            ("0.3.3", "0.3.3", ["pliego", "pliego-core-benchmark"]),
        ):
            report_path.write_bytes(
                b" ".join(REPORT_COMPONENTS)
                + f">pliego {engine_version}<>pliego-core-benchmark {benchmark_version}<".encode()
            )
            assert check_source_assets(source) == missing_assets + [
                f"Cargo license report does not identify {package} 0.4.0" for package in stale
            ]
        for bundle, extension in (
            ("linux-x86_64", ".tar.gz"),
            ("windows-x86_64", ".zip"),
            ("macos-x86_64", ".tar.gz"),
            ("macos-aarch64", ".tar.gz"),
        ):
            root = f"pliego-{version}-{bundle}"
            archive = directory / f"{root}{extension}"
            files = _fixture_files(version, bundle, repository_url, **identity)
            _write_fixture(archive, root, files)
            assert not check_archive(
                archive,
                version=version,
                bundle=bundle,
                repository_url=repository_url,
                **identity,
            )
            install = files["INSTALL.txt"]
            assert f"Pliego native runtime: {bundle}\n".encode() in install
            assert b"--contract-probe" in install
            if bundle == "linux-x86_64":
                for prerequisite in (
                    b"Ubuntu 22.04", b"ca-certificates", b"libfontconfig1", b"libegl1", b"libgl1-mesa-dri",
                    b"offline documents", b"XDG_RUNTIME_DIR", b"0700", b"mktemp -d /tmp/", b"No display server or Xvfb",
                ):
                    assert prerequisite in install
            elif bundle == "windows-x86_64":
                assert b"Microsoft Visual C++ v14 Redistributable" in install
                assert b"libEGL.dll and libGLESv2.dll beside pliego.exe" in install
            else:
                assert b"macOS 13 or newer" in install
                assert b"not Developer ID signed or notarized" in install
                expected_signing = (
                    b"Intel binary is unsigned"
                    if bundle == "macos-x86_64" else b"Apple Silicon binary is ad-hoc signed"
                )
                assert expected_signing in install
            invalid_installs = [
                b"1. Verify the adjacent SHA-256 file.\n2. Put pliego on PATH.\n3. Run pliego --version.\n",
                *(_install_text(other, version).encode() for other in BUNDLES if other != bundle),
                install.replace(b"--contract-probe", b"--help"),
                b"\xff\n",
            ]
            for replacement in invalid_installs:
                _write_fixture(archive, root, {**files, "INSTALL.txt": replacement})
                expected_error = (
                    "INSTALL.txt must be UTF-8" if replacement == b"\xff\n"
                    else "INSTALL.txt does not match the release contract"
                )
                assert check_archive(
                    archive,
                    version=version,
                    bundle=bundle,
                    repository_url=repository_url,
                    **identity,
                ) == [expected_error]
            _write_fixture(archive, root, {**files, "INSTALL.txt": install.replace(b"\n", b"\r\n")})
            assert not check_archive(
                archive, version=version, bundle=bundle, repository_url=repository_url, **identity,
            )
            for extra in (
                "benchmarks/integration/real_documents/fixtures/invobook/input.html",
                "source/simple.repaired.blade.php",
                "fonts/DejaVuSans.ttf",
                "runtime.json",
            ):
                _write_fixture(archive, root, {**files, extra: b"source-only fixture\n"})
                assert check_archive(
                    archive,
                    version=version,
                    bundle=bundle,
                    repository_url=repository_url,
                    **identity,
                ) == [f"unexpected runtime file: {extra}"]

        for bundle in BUNDLES:
            historical_version = "0.3.3"
            root = f"pliego-{historical_version}-{bundle}"
            extension = ".zip" if bundle.startswith("windows-") else ".tar.gz"
            archive = directory / f"{root}{extension}"
            files = _fixture_files(historical_version, bundle, repository_url, **identity)
            binary = "pliego.exe" if bundle.startswith("windows-") else "pliego"
            files["INSTALL.txt"] = (
                "1. Verify the adjacent SHA-256 file.\n"
                f"2. Put {binary} on PATH or set PLIEGO_BINARY.\n"
                f"3. Run {binary} --version.\n"
            ).encode()
            historical_install = files["INSTALL.txt"]
            for payload in (
                historical_install,
                historical_install.replace(b"\n", b"\r\n"),
                b"Historical release installation instructions.\n",
            ):
                _write_fixture(archive, root, {**files, "INSTALL.txt": payload})
                assert not check_archive(
                    archive, version=historical_version, bundle=bundle, repository_url=repository_url, **identity,
                )
            for payload, expected_error in (
                (None, "missing required file: INSTALL.txt"),
                (b"", "required file is empty: INSTALL.txt"),
            ):
                historical_files = dict(files)
                if payload is None:
                    del historical_files["INSTALL.txt"]
                else:
                    historical_files["INSTALL.txt"] = payload
                _write_fixture(archive, root, historical_files)
                assert check_archive(
                    archive, version=historical_version, bundle=bundle, repository_url=repository_url, **identity,
                ) == [expected_error]
            for candidate in ("0.4.0", "0.4.0-rc.1", "0.4.1", "1.0.0"):
                assert _install_text(bundle, candidate) == _install_text(bundle, version)

        root = f"pliego-{version}-windows-x86_64"
        archive = directory / f"{root}.zip"
        version_lines = expected_version_payload(pliego_version=version, **identity).splitlines(keepends=True)
        version_error = "VERSION.txt must match the exact ordered four-line Pliego version contract"
        cases = (
            (
                "licenses/mozangle-0.6.0/ANGLE_LICENSE",
                None,
                "missing required file: licenses/mozangle-0.6.0/ANGLE_LICENSE",
            ),
            ("INSTALL.txt", None, "missing required file: INSTALL.txt"),
            ("VERSION.txt", None, "missing required file: VERSION.txt"),
            (
                "SOURCE.txt",
                b"https://example.invalid/source\n",
                "SOURCE.txt does not match the release contract",
            ),
            (
                "THIRD_PARTY_LICENSES.html",
                b"krilla 0.8.2\n",
                "THIRD_PARTY_LICENSES.html does not identify mozangle 0.6.0",
            ),
            ("VERSION.txt", b"".join(version_lines[:-1]), version_error),
            (
                "VERSION.txt",
                b"".join(version_lines) + b"unexpected\n",
                version_error,
            ),
            (
                "VERSION.txt",
                b"".join((version_lines[1], version_lines[0], *version_lines[2:])),
                version_error,
            ),
            (
                "VERSION.txt",
                b"pliego 9.9.9\n" + b"".join(version_lines[1:]),
                version_error,
            ),
            (
                "VERSION.txt",
                version_lines[0] + b"pliego-api 1\n" + b"".join(version_lines[2:]),
                version_error,
            ),
            (
                "VERSION.txt",
                b"".join(version_lines[:2]) + b"Servo 0.4.0-test-deadbeef\n" + version_lines[3],
                version_error,
            ),
            (
                "VERSION.txt",
                b"".join(version_lines[:3]) + b"Servo base deadbeef\n",
                version_error,
            ),
        )
        for relative, replacement, expected in cases:
            files = _fixture_files(version, "windows-x86_64", repository_url, **identity)
            if replacement is None:
                del files[relative]
            else:
                files[relative] = replacement
            _write_fixture(archive, root, files)
            errors = check_archive(
                archive,
                version=version,
                bundle="windows-x86_64",
                repository_url=repository_url,
                **identity,
            )
            assert errors == [expected]

        files = _fixture_files(version, "windows-x86_64", repository_url, **identity)
        _write_fixture(archive, root, files)
        with zipfile.ZipFile(archive, "a") as target:
            target.writestr("another-root/file.txt", b"fixture")
        assert check_archive(
            archive,
            version=version,
            bundle="windows-x86_64",
            repository_url=repository_url,
            **identity,
        ) == ["archive must contain exactly one top-level bundle directory"]

        _write_fixture(archive, root, files)
        with zipfile.ZipFile(archive, "a") as target:
            target.writestr("../escape.txt", b"fixture")
        assert check_archive(
            archive,
            version=version,
            bundle="windows-x86_64",
            repository_url=repository_url,
            **identity,
        ) == ["unsafe archive member: ../escape.txt"]

        _write_fixture(archive, root, files)
        with zipfile.ZipFile(archive, "a") as target:
            link = zipfile.ZipInfo(f"{root}/pliego-link")
            link.create_system = 3
            link.external_attr = (stat.S_IFLNK | 0o777) << 16
            target.writestr(link, b"pliego.exe")
        assert check_archive(
            archive,
            version=version,
            bundle="windows-x86_64",
            repository_url=repository_url,
            **identity,
        ) == [f"unsupported archive member: {root}/pliego-link"]

        tar_bundle = "linux-x86_64"
        tar_root = f"pliego-{version}-{tar_bundle}"
        tar_files = _fixture_files(version, tar_bundle, repository_url, **identity)
        tar_archive = directory / f"{tar_root}.tar.gz"
        with tarfile.open(tar_archive, "w:gz") as target:
            for relative, payload in tar_files.items():
                member = tarfile.TarInfo(f"{tar_root}/{relative}")
                member.size = len(payload)
                target.addfile(member, io.BytesIO(payload))
            link = tarfile.TarInfo(f"{tar_root}/pliego-link")
            link.type = tarfile.SYMTYPE
            link.linkname = "pliego"
            target.addfile(link)
        assert check_archive(
            tar_archive,
            version=version,
            bundle=tar_bundle,
            repository_url=repository_url,
            **identity,
        ) == [f"unsupported archive member: {tar_root}/pliego-link"]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", nargs="?", type=Path)
    parser.add_argument("--bundle")
    parser.add_argument("--version")
    parser.add_argument("--repository-url")
    parser.add_argument("--servo-version")
    parser.add_argument("--git-sha")
    parser.add_argument("--servo-base-sha")
    parser.add_argument("--check-source-assets", type=Path)
    generated_text = parser.add_mutually_exclusive_group()
    generated_text.add_argument(
        "--native-inventory",
        choices=BUNDLES,
    )
    generated_text.add_argument(
        "--install-instructions",
        choices=BUNDLES,
    )
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()

    if args.native_inventory is not None or args.install_instructions is not None:
        if (
            any(
                value is not None
                for value in (
                    args.archive,
                    args.bundle,
                    args.repository_url,
                    args.servo_version,
                    args.git_sha,
                    args.servo_base_sha,
                    args.check_source_assets,
                )
            )
            or args.self_test
            or (args.native_inventory is not None and args.version is not None)
        ):
            parser.error("text generation cannot be combined with validation inputs")
        if args.install_instructions is not None and args.version is None:
            parser.error("--install-instructions requires --version")
        try:
            sys.stdout.write(
                _native_libraries_text(args.native_inventory)
                if args.native_inventory is not None else _install_text(args.install_instructions, args.version)
            )
        except ValueError as error:
            parser.error(str(error))
        return 0
    if (args.self_test or args.check_source_assets is not None) and any(
        value is not None
        for value in (
            args.archive,
            args.bundle,
            args.version,
            args.repository_url,
            args.servo_version,
            args.git_sha,
            args.servo_base_sha,
        )
    ):
        parser.error("self-test and source checks cannot be combined with archive inputs")
    if args.self_test:
        self_test()
        print("release archive checker self-test: ok")
    if args.check_source_assets is not None:
        errors = check_source_assets(args.check_source_assets)
        for error in errors:
            print(f"error: {error}", file=sys.stderr)
        if errors:
            return 1
        print("release archive source assets: ok")
    if args.self_test or args.check_source_assets is not None:
        return 0
    required = {
        "archive": args.archive,
        "--bundle": args.bundle,
        "--version": args.version,
        "--servo-version": args.servo_version,
        "--git-sha": args.git_sha,
        "--servo-base-sha": args.servo_base_sha,
    }
    missing = [name for name, value in required.items() if value is None]
    if missing:
        parser.error("missing required arguments: " + ", ".join(missing))

    errors = check_archive(
        args.archive,
        version=args.version,
        bundle=args.bundle,
        repository_url=args.repository_url or "https://github.com/oxhq/pliego",
        servo_version=args.servo_version,
        git_sha=args.git_sha,
        servo_base_sha=args.servo_base_sha,
    )
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"release archive verified: {args.archive}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Offline release-set checks using tiny archives and inert executable bytes."""

from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import json
from pathlib import Path
from types import SimpleNamespace
import tempfile
from typing import Any
import unittest
from unittest import mock

from check_pliego_release_archive import BUNDLES, _fixture_files, _write_fixture
import check_pliego_release_assets as checker


VERSION = "0.4.0"
REPOSITORY = "https://github.com/oxhq/pliego"
IDENTITY = {"servo_version": "0.4.0", "git_sha": "1" * 40, "servo_base_sha": "2" * 40}


class ReleaseAssetsTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory(prefix="pliego-release-assets-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.manifest: dict[str, Any] = {
            "schema": 1, "version": VERSION, "api": 2, "release_ready": True, "assets": {},
        }
        for bundle in BUNDLES:
            self.archive(bundle)
        self.seal()

    def archive(
        self, bundle: str, changes: dict[str, bytes] | None = None, *, git_sha: str = IDENTITY["git_sha"],
    ) -> Path:
        files = _fixture_files(VERSION, bundle, REPOSITORY, **dict(IDENTITY, git_sha=git_sha))
        files.update(changes or {})
        name = f"pliego-{VERSION}-{bundle}" + (".zip" if bundle.startswith("windows-") else ".tar.gz")
        path = self.root / name
        _write_fixture(path, f"pliego-{VERSION}-{bundle}", files)
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        (self.root / (name + ".sha256")).write_text(f"{digest}  {name}\n", encoding="ascii")
        self.manifest["assets"][bundle] = {"bytes": path.stat().st_size, "sha256": digest, "files": sorted(files)}
        return path

    def seal(self) -> str:
        raw = (json.dumps(self.manifest, indent=4) + "\n").encode()
        (self.root / "runtimes.json").write_bytes(raw)
        self.manifest_sha256 = hashlib.sha256(raw).hexdigest()
        return self.manifest_sha256

    def verify(self, **changes: str) -> dict[str, Any]:
        arguments = dict(manifest_sha256=self.manifest_sha256, version=VERSION, **IDENTITY)
        arguments.update(changes)
        return checker.verify_release_assets(self.root, **arguments)

    def test_exact_four_platform_set_passes_without_writes_execution_or_network(self) -> None:
        def snapshot() -> dict[str, tuple[bytes, int, int]]:
            return {path.name: (path.read_bytes(), path.stat().st_mtime_ns, path.stat().st_mode)
                    for path in self.root.iterdir()}
        before = snapshot()
        with mock.patch("subprocess.Popen", side_effect=AssertionError("child process")), \
             mock.patch("socket.create_connection", side_effect=AssertionError("network")):
            result = self.verify()
        self.assertEqual(result["status"], "passed-integrity")
        self.assertEqual(list(result["assets"]), list(BUNDLES))
        self.assertFalse(result["authenticity_verified"])
        self.assertFalse(result["native_executed"])
        self.assertFalse(result["publication_authorized"])
        self.assertEqual(snapshot(), before)

    def test_manifest_requires_an_independent_exact_pin(self) -> None:
        with self.assertRaisesRegex(ValueError, "manifest SHA-256"):
            self.verify(manifest_sha256="0" * 64)

    def test_same_length_archive_tampering_fails(self) -> None:
        path = self.root / f"pliego-{VERSION}-linux-x86_64.tar.gz"
        raw = path.read_bytes()
        path.write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
        with self.assertRaisesRegex(ValueError, "archive SHA-256"):
            self.verify()

    def test_sidecar_must_name_only_the_exact_archive_and_hash(self) -> None:
        path = self.root / f"pliego-{VERSION}-linux-x86_64.tar.gz.sha256"
        original = path.read_text()
        for changed in (original.replace("linux", "wrong"), "0" * 64 + original[64:], original * 2):
            with self.subTest(sidecar=changed):
                path.write_text(changed)
                with self.assertRaisesRegex(ValueError, "checksum sidecar"):
                    self.verify()

    def test_missing_or_extra_release_assets_fail(self) -> None:
        path = self.root / f"pliego-{VERSION}-windows-x86_64.zip.sha256"
        raw = path.read_bytes()
        path.unlink()
        with self.assertRaisesRegex(ValueError, "release asset set"):
            self.verify()
        path.write_bytes(raw)
        (self.root / "unexpected.txt").write_text("not a release artifact")
        with self.assertRaisesRegex(ValueError, "release asset set"):
            self.verify()

    def test_pending_metadata_cannot_be_verified_or_promoted(self) -> None:
        self.manifest["release_ready"] = False
        self.seal()
        with self.assertRaisesRegex(ValueError, "not finalized"):
            self.verify()
        self.assertFalse(json.loads((self.root / "runtimes.json").read_bytes())["release_ready"])

    def test_exact_source_and_version_are_checked_inside_archives(self) -> None:
        for changes in ({"git_sha": "3" * 40}, {"servo_base_sha": "4" * 40},
                        {"servo_version": "0.5.0"}, {"version": "0.4.1"}):
            with self.subTest(identity=changes), self.assertRaises(ValueError):
                self.verify(**changes)

    def test_exact_short_revision_from_the_package_workflow_is_accepted(self) -> None:
        # pliego-package.yml and build.rs use git rev-parse --short HEAD.
        for bundle in BUNDLES:
            self.archive(bundle, git_sha="1234abc")
        self.seal()
        result = self.verify(git_sha="1234abc")
        self.assertEqual(result["expected_source"]["git_sha"], "1234abc")
        self.assertFalse(result["full_source_commit_verified"])
        with self.assertRaisesRegex(ValueError, "VERSION.txt"):
            self.verify(git_sha="1234abc" + "0" * 33)

    def test_resealed_bad_version_payload_is_not_accepted(self) -> None:
        self.archive("linux-x86_64", {"VERSION.txt": b"wrong version\n"})
        self.seal()
        with self.assertRaisesRegex(ValueError, "VERSION.txt"):
            self.verify()

    def test_resealed_archive_with_an_escaping_member_is_rejected(self) -> None:
        self.archive("linux-x86_64", {"../escape": b"not extracted"})
        self.manifest["assets"]["linux-x86_64"]["files"].remove("../escape")
        self.seal()
        with self.assertRaisesRegex(ValueError, "unsafe|traversal"):
            self.verify()
        self.assertFalse((self.root / "escape").exists())

    def test_archive_change_after_canonical_validation_is_rejected(self) -> None:
        original = checker.check_archive
        def changed(path: Path, **arguments: str) -> list[str]:
            errors = original(path, **arguments)
            if path.name.endswith("linux-x86_64.tar.gz"):
                path.write_bytes(path.read_bytes() + b"changed after validation")
            return errors
        with mock.patch.object(checker, "check_archive", changed), self.assertRaisesRegex(ValueError, "changed"):
            self.verify()

    def test_oversized_metadata_is_rejected_before_json_parsing(self) -> None:
        raw = b" " * (checker.MANIFEST_LIMIT + 1)
        (self.root / "runtimes.json").write_bytes(raw)
        with self.assertRaisesRegex(ValueError, "size bound"):
            self.verify(manifest_sha256=hashlib.sha256(raw).hexdigest())

    def test_manifest_inventory_must_match_the_canonical_archive_contract(self) -> None:
        for files in (["pliego"], ["pliego", "pliego"], ["../escape"], [".pliego-runtime-install.json"]):
            self.manifest["assets"]["linux-x86_64"]["files"] = files
            self.seal()
            with self.subTest(files=files), self.assertRaisesRegex(ValueError, "file inventory"):
                self.verify()

    def test_duplicate_json_members_and_boolean_sizes_fail(self) -> None:
        path = self.root / "runtimes.json"
        raw = path.read_bytes().replace(b'"api": 2', b'"api": 2, "api": 2', 1)
        path.write_bytes(raw)
        with self.assertRaisesRegex(ValueError, "duplicate JSON"):
            self.verify(manifest_sha256=hashlib.sha256(raw).hexdigest())
        self.manifest["assets"]["linux-x86_64"]["bytes"] = True
        self.seal()
        with self.assertRaisesRegex(ValueError, "asset pins"):
            self.verify()

    def test_reparse_metadata_is_rejected_before_reading(self) -> None:
        original = Path.lstat
        manifest = self.root / "runtimes.json"
        def lstat(path: Path) -> object:
            row = original(path)
            if path == manifest:
                return SimpleNamespace(st_mode=row.st_mode, st_file_attributes=0x400)
            return row
        with mock.patch.object(Path, "lstat", lstat), self.assertRaisesRegex(ValueError, "regular file"):
            self.verify()

    def test_windows_path_and_fd_identity_use_the_existing_packager_policy(self) -> None:
        common = dict(st_dev=1, st_ino=2, st_nlink=1, st_size=5, st_mtime_ns=300,
                      st_birthtime_ns=100, st_file_attributes=32)
        named = SimpleNamespace(**common, st_mode=0o100777, st_ctime_ns=200)
        opened = SimpleNamespace(**common, st_mode=0o100666, st_ctime_ns=100)
        with mock.patch.object(checker.os, "name", "nt"):
            self.assertEqual(checker._stamp(named), checker._stamp(opened))
        with mock.patch.object(checker.os, "name", "posix"):
            self.assertNotEqual(checker._stamp(named), checker._stamp(opened))

    def test_cli_emits_integrity_only_and_failure_is_nonzero(self) -> None:
        arguments = [str(self.root), "--manifest-sha256", self.manifest_sha256, "--version", VERSION,
                     "--servo-version", IDENTITY["servo_version"], "--git-sha", IDENTITY["git_sha"],
                     "--servo-base-sha", IDENTITY["servo_base_sha"]]
        output, error = io.StringIO(), io.StringIO()
        with redirect_stdout(output), redirect_stderr(error):
            self.assertEqual(checker.main(arguments), 0)
        self.assertEqual(json.loads(output.getvalue())["status"], "passed-integrity")
        self.assertEqual(error.getvalue(), "")
        arguments[2] = "0" * 64
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            self.assertEqual(checker.main(arguments), 1)


if __name__ == "__main__":
    unittest.main()

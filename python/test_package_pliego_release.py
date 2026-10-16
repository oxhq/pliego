#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Small stdlib tests; fixture executables are inert bytes."""

from contextlib import nullcontext, redirect_stderr, redirect_stdout
import io
import os
from pathlib import Path
import stat
import sys
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock
import zipfile

from check_pliego_release_archive import BUNDLES, _fixture_files, check_archive
import package_pliego_release as packager


VERSION = "0.4.0"
REPOSITORY = "https://github.com/oxhq/pliego"
IDENTITY = {"servo_version": "0.4.0", "git_sha": "0123456789", "servo_base_sha": "a" * 40}


class PackageReleaseTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name).resolve()

    def stage(
        self, label: str, bundle: str = "linux-x86_64", variant: int = 0,
    ) -> tuple[Path, Path, dict[str, bytes]]:
        source = self.base / label / f"pliego-{VERSION}-{bundle}"
        files = _fixture_files(VERSION, bundle, REPOSITORY, **IDENTITY)
        entries = list(files.items())
        for name, payload in (entries if variant == 0 else reversed(entries)):
            path = source / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(payload)
            os.chmod(path, 0o600 if variant == 0 else 0o755)
            stamp = 1600000000000000000 + variant * 100000000000000000
            os.utime(path, ns=(stamp, stamp))
        extension = ".zip" if bundle.startswith("windows-") else ".tar.gz"
        return source, source.parent / f"{source.name}{extension}", files

    def check_contents(self, source: Path, archive: Path, files: dict[str, bytes], bundle: str) -> None:
        names = [f"{source.name}/{name}" for name in sorted(files)]
        self.assertEqual(len(names), 19 if bundle.startswith("windows-") else 13)
        executable = "pliego.exe" if bundle.startswith("windows-") else "pliego"
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive) as result:
                self.assertEqual(result.namelist(), names)
                self.assertEqual(result.comment, b"")
                for member in result.infolist():
                    relative = member.filename.removeprefix(source.name + "/")
                    mode = 0o755 if relative == executable else 0o644
                    self.assertEqual(member.date_time, (1980, 1, 1, 0, 0, 0))
                    self.assertEqual(member.create_system, 3)
                    self.assertEqual(member.external_attr >> 16, stat.S_IFREG | mode)
                    self.assertEqual(member.compress_type, zipfile.ZIP_DEFLATED)
                    self.assertEqual((member.extra, member.comment), (b"", b""))
                    self.assertEqual(result.read(member), files[relative])
        else:
            # Fixed mtime, no FNAME, maximum-compression XFL and portable OS byte.
            self.assertEqual(archive.read_bytes()[:10], b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff")
            with tarfile.open(archive, "r:gz") as result:
                self.assertEqual(result.getnames(), names)
                for member in result.getmembers():
                    relative = member.name.removeprefix(source.name + "/")
                    self.assertTrue(member.isfile())
                    self.assertEqual(member.mode, 0o755 if relative == executable else 0o644)
                    self.assertEqual((member.mtime, member.uid, member.gid), (0, 0, 0))
                    self.assertEqual((member.uname, member.gname, member.pax_headers), ("", "", {}))
                    with result.extractfile(member) as payload:
                        self.assertEqual(payload.read(), files[relative])
        self.assertEqual(check_archive(
            archive, version=VERSION, bundle=bundle, repository_url=REPOSITORY, **IDENTITY,
        ), [])

    def test_identical_payloads_ignore_creation_order_mtime_and_mode(self) -> None:
        for bundle in BUNDLES:
            with self.subTest(bundle=bundle):
                archives = []
                for index in (0, 1):
                    source, archive, files = self.stage(f"{bundle}-{index}", bundle, index)
                    packager.package_release(source, archive, bundle=bundle, version=VERSION)
                    self.check_contents(source, archive, files, bundle)
                    archives.append(archive.read_bytes())
                self.assertEqual(archives[0], archives[1])

    def test_existing_output_is_not_overwritten(self) -> None:
        source, archive, _ = self.stage("existing")
        archive.write_bytes(b"caller-owned output")
        with self.assertRaises(FileExistsError):
            packager.package_release(source, archive, bundle="linux-x86_64", version=VERSION)
        self.assertEqual(archive.read_bytes(), b"caller-owned output")

    def test_missing_extra_and_nonregular_entries_fail_before_output(self) -> None:
        for kind in ("missing", "extra", "directory"):
            with self.subTest(kind=kind):
                source, archive, _ = self.stage(kind)
                if kind == "missing":
                    (source / "LICENSE").unlink()
                elif kind == "extra":
                    (source / "unexpected.txt").write_bytes(b"not a runtime asset")
                else:
                    (source / "unexpected-directory").mkdir()
                with self.assertRaises(ValueError):
                    packager.package_release(source, archive, bundle="linux-x86_64", version=VERSION)
                self.assertFalse(archive.exists())

    def test_case_collision_fails_before_output(self) -> None:
        source, archive, _ = self.stage("collision")
        # Simulate a case-sensitive producer even when this test runs on NTFS.
        entries = [SimpleNamespace(name="LICENSE"), SimpleNamespace(name="license")]
        with mock.patch.object(packager.os, "scandir", return_value=nullcontext(entries)):
            with self.assertRaisesRegex(ValueError, "colliding"):
                packager.package_release(source, archive, bundle="linux-x86_64", version=VERSION)
        self.assertFalse(archive.exists())

    def test_reparse_attribute_fails_before_output(self) -> None:
        source, archive, _ = self.stage("reparse")
        original = Path.lstat

        def lstat(path: Path) -> object:
            value = original(path)
            if path == source / "LICENSE":
                return SimpleNamespace(st_mode=value.st_mode, st_file_attributes=0x400)
            return value

        with mock.patch.object(Path, "lstat", lstat), self.assertRaisesRegex(ValueError, "reparse"):
            packager.package_release(source, archive, bundle="linux-x86_64", version=VERSION)
        self.assertFalse(archive.exists())

    def symlink(self, target: Path, link: Path, directory: bool = False) -> None:
        try:
            os.symlink(target, link, target_is_directory=directory)
        except OSError as error:
            if isinstance(error, PermissionError) or error.errno == 1:
                self.skipTest(f"symlink creation unavailable: {error}")
            raise

    def test_file_symlinks_inside_and_outside_source_fail_before_output(self) -> None:
        for outside in (False, True):
            with self.subTest(outside=outside):
                source, archive, _ = self.stage(f"link-{outside}")
                target = self.base / "outside.txt" if outside else source / "VERSION.txt"
                if outside:
                    target.write_bytes(b"outside payload")
                (source / "LICENSE").unlink()
                self.symlink(target, source / "LICENSE")
                with self.assertRaisesRegex(ValueError, "symlink"):
                    packager.package_release(source, archive, bundle="linux-x86_64", version=VERSION)
                self.assertFalse(archive.exists())

    def test_source_root_and_ancestor_links_fail_before_output(self) -> None:
        source, archive, _ = self.stage("root-link")
        alias_parent = self.base / "aliases"
        alias_parent.mkdir()
        alias = alias_parent / source.name
        self.symlink(source, alias, directory=True)
        with self.assertRaisesRegex(ValueError, "ancestor"):
            packager.package_release(alias, archive, bundle="linux-x86_64", version=VERSION)
        ancestor = self.base / "ancestor"
        self.symlink(source.parent, ancestor, directory=True)
        with self.assertRaisesRegex(ValueError, "ancestor"):
            packager.package_release(ancestor / source.name, archive, bundle="linux-x86_64", version=VERSION)
        self.assertFalse(archive.exists())

    @unittest.skipUnless(hasattr(os, "mkfifo"), "FIFO creation is unavailable on this platform")
    def test_fifo_is_rejected_without_opening_it(self) -> None:
        source, archive, _ = self.stage("fifo")
        (source / "LICENSE").unlink()
        os.mkfifo(source / "LICENSE")
        with self.assertRaisesRegex(ValueError, "nonregular"):
            packager.package_release(source, archive, bundle="linux-x86_64", version=VERSION)
        self.assertFalse(archive.exists())

    def test_wrong_basename_and_output_inside_source_fail_before_output(self) -> None:
        source, archive, _ = self.stage("names")
        wrong = archive.with_name("wrong.tar.gz")
        for output in (wrong, source / archive.name):
            with self.subTest(output=output):
                with self.assertRaises(ValueError):
                    packager.package_release(source, output, bundle="linux-x86_64", version=VERSION)
                self.assertFalse(output.exists())

    def test_source_change_is_not_reported_as_success(self) -> None:
        source, archive, _ = self.stage("change")
        original = packager._inventory

        def inventory(path: Path, bundle: str) -> list[tuple[str, os.stat_result]]:
            files = original(path, bundle)
            (path / "LICENSE").write_bytes(b"changed after inventory")
            return files

        with mock.patch.object(packager, "_inventory", inventory), self.assertRaisesRegex(ValueError, "changed"):
            packager.package_release(source, archive, bundle="linux-x86_64", version=VERSION)
        self.assertTrue(archive.exists())  # A failed exclusive partial is retained, never reused.

    def test_cli_success_and_refusal_to_overwrite(self) -> None:
        source, archive, _ = self.stage("cli")
        argv = ["packager", str(source), str(archive), "--bundle", "linux-x86_64", "--version", VERSION]
        with mock.patch.object(sys, "argv", argv), redirect_stdout(io.StringIO()):
            self.assertEqual(packager.main(), 0)
        original = archive.read_bytes()
        error = io.StringIO()
        with mock.patch.object(sys, "argv", argv), redirect_stderr(error):
            self.assertEqual(packager.main(), 1)
        self.assertIn("already exists", error.getvalue())
        self.assertEqual(archive.read_bytes(), original)


if __name__ == "__main__":
    unittest.main()

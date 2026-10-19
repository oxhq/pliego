#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

import json
import os
from pathlib import Path
import shutil
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from check_pliego_consumer_install import CLASSES, PACKAGES, verify_classes, verify_packages


class InstalledSdkTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="pliego-installed-sdk-")
        self.addCleanup(temporary.cleanup)
        self.source = Path(temporary.name) / "source"
        self.consumer = Path(temporary.name) / "consumer"
        repositories, packages = [], []
        for name, (directory, namespace) in PACKAGES.items():
            source = self.source / "sdk" / directory
            (source / "src").mkdir(parents=True)
            (source / "src/Client.php").write_text("<?php // approved runtime\n")
            (source / "composer.json").write_text(json.dumps({"name": "oxhq/" + name, "autoload": {"psr-4": {namespace: "src/"}}}))
            target = self.consumer / "vendor/oxhq" / name
            shutil.copytree(source, target)
            repositories.append({"options": {"symlink": False, "versions": {"oxhq/" + name: "0.4.0"}}})
            packages.append({"name": "oxhq/" + name, "version": "0.4.0", "dist": {"type": "path", "reference": name}, "transport-options": {"symlink": False}})
        (self.consumer / "vendor/composer").mkdir()
        (self.consumer / "composer.json").write_text(json.dumps({"repositories": repositories}))
        self.package_metadata = {"packages": packages}
        self.metadata_path = self.consumer / "vendor/composer/installed.json"
        self.metadata_path.write_text(json.dumps(self.package_metadata))
        (self.consumer / "composer.lock").write_text(json.dumps(self.package_metadata))
        self.env = mock.patch.dict(os.environ, {"PLIEGO_TEST_SOURCE_ROOT": ""})
        self.env.start()
        self.addCleanup(self.env.stop)

    def test_physical_matching_runtime_is_accepted(self):
        report = verify_packages(self.consumer, self.source)
        self.assertEqual(report["status"], "passed")
        self.assertEqual(len(report["packages"]), 2)

    def test_modified_or_extra_runtime_file_is_rejected(self):
        package = self.consumer / "vendor/oxhq/pliego-php"
        for relative in ("src/Client.php", "src/Unexpected.php"):
            with self.subTest(relative=relative):
                path = package / relative
                old = path.read_bytes() if path.exists() else None
                path.write_text("<?php // not the approved runtime\n")
                with self.assertRaisesRegex(ValueError, "runtime files differ"):
                    verify_packages(self.consumer, self.source)
                if old is None:
                    path.unlink()
                else:
                    path.write_bytes(old)

    def test_installed_version_reference_and_namespace_are_checked(self):
        for field in ("version", "reference"):
            with self.subTest(field=field):
                changed = json.loads(json.dumps(self.package_metadata))
                target = changed["packages"][0] if field == "version" else changed["packages"][0]["dist"]
                target[field] = "unexpected"
                self.metadata_path.write_text(json.dumps(changed))
                with self.assertRaises(ValueError):
                    verify_packages(self.consumer, self.source)
        self.metadata_path.write_text(json.dumps(self.package_metadata))
        manifest = self.consumer / "vendor/oxhq/pliego-php/composer.json"
        value = json.loads(manifest.read_text())
        value["autoload"]["psr-4"] = {"Unexpected\\": "src/"}
        manifest.write_text(json.dumps(value))
        with self.assertRaisesRegex(ValueError, "namespace differs"):
            verify_packages(self.consumer, self.source)

    def test_hardlinked_runtime_is_rejected(self):
        target = self.consumer / "vendor/oxhq/pliego-php/src/Client.php"
        target.unlink()
        os.link(self.source / "sdk/php/src/Client.php", target)
        with self.assertRaisesRegex(ValueError, "single-link"):
            verify_packages(self.consumer, self.source)

    def test_symlinked_runtime_is_rejected(self):
        target = self.consumer / "vendor/oxhq/pliego-php/src/Client.php"
        target.unlink()
        try:
            target.symlink_to(self.source / "sdk/php/src/Client.php")
        except OSError as error:
            self.skipTest("Host cannot create an unprivileged symlink: " + str(error))
        with self.assertRaisesRegex(ValueError, "symlink or reparse"):
            verify_packages(self.consumer, self.source)

    def test_development_source_mapping_is_rejected(self):
        with mock.patch.dict(os.environ, {"PLIEGO_TEST_SOURCE_ROOT": str(self.source)}):
            with self.assertRaisesRegex(ValueError, "source mapping"):
                verify_packages(self.consumer, self.source)

    def test_consumer_ancestor_symlink_is_rejected(self):
        alias = self.consumer.parent / "consumer-alias"
        try:
            alias.symlink_to(self.consumer, target_is_directory=True)
        except OSError as error:
            self.skipTest("Host cannot create an unprivileged symlink: " + str(error))
        with self.assertRaisesRegex(ValueError, "symlink or reparse"):
            verify_packages(alias, self.source)

    def test_composer_runtime_identity_and_reflected_package_paths_are_checked(self):
        report = verify_packages(self.consumer, self.source)
        runtime = {"packages": {name: {key: value[key] for key in ("version", "reference", "path")}
                                for name, value in report["packages"].items()}, "classes": {}}
        for name in CLASSES:
            package = "oxhq/pliego-laravel" if name.startswith("Pliego\\Laravel\\") else "oxhq/pliego-php"
            runtime["classes"][name] = str(Path(report["packages"][package]["path"]) / "src/Client.php")
        with mock.patch("check_pliego_consumer_install.subprocess.run", return_value=SimpleNamespace(stdout=json.dumps(runtime))):
            self.assertEqual(verify_classes(report, "php")["runtime"], runtime)
        for field in ("version", "reference", "path", "class-package", "missing-class", "managed-runtime-package", "install-command-package"):
            with self.subTest(field=field):
                changed = json.loads(json.dumps(runtime))
                if field == "class-package":
                    changed["classes"]["Pliego\\Php\\RenderResult"] = str(self.consumer / "vendor/oxhq/pliego-laravel/src/Client.php")
                elif field == "missing-class":
                    del changed["classes"]["Pliego\\Php\\RenderResult"]
                elif field in ("managed-runtime-package", "install-command-package"):
                    name = "Pliego\\Laravel\\ManagedRuntime" if field == "managed-runtime-package" else "Pliego\\Laravel\\Console\\InstallCommand"
                    changed["classes"][name] = str(self.consumer / "vendor/oxhq/pliego-php/src/Client.php")
                else:
                    changed["packages"]["oxhq/pliego-php"][field] = str(self.consumer) if field == "path" else "unexpected"
                with mock.patch("check_pliego_consumer_install.subprocess.run", return_value=SimpleNamespace(stdout=json.dumps(changed))):
                    with self.assertRaises(ValueError):
                        verify_classes(report, "php")

    def test_managed_runtime_and_installer_are_in_the_physical_consumer_reflection_contract(self):
        self.assertIn("Pliego\\Laravel\\ManagedRuntime", CLASSES)
        self.assertIn("Pliego\\Laravel\\Console\\InstallCommand", CLASSES)


if __name__ == "__main__":
    unittest.main()

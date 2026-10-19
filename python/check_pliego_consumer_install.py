#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Check physical, locked SDK runtime copies before native consumer tests."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys


PACKAGES = {"pliego-php": ("php", "Pliego\\Php\\"), "pliego-laravel": ("laravel", "Pliego\\Laravel\\")}
CLASSES = ("Pliego\\Laravel\\DocumentFactory", "Pliego\\Laravel\\PendingDocument",
           "Pliego\\Laravel\\ManagedRuntime", "Pliego\\Laravel\\Console\\InstallCommand",
           "Pliego\\Php\\DocumentEngine", "Pliego\\Php\\PreviewEngine", "Pliego\\Php\\PreviewResult",
           "Pliego\\Php\\ReviewedDocument", "Pliego\\Php\\RenderResult", "Pliego\\Php\\PreviewViewer")
PHP_IDENTITY = r'''
require $argv[1];
$out = ['packages' => [], 'classes' => []];
foreach (['oxhq/pliego-php', 'oxhq/pliego-laravel'] as $name) {
    $out['packages'][$name] = [
        'version' => Composer\InstalledVersions::getPrettyVersion($name),
        'reference' => Composer\InstalledVersions::getReference($name),
        'path' => Composer\InstalledVersions::getInstallPath($name),
    ];
}
foreach (json_decode($argv[2], true, flags: JSON_THROW_ON_ERROR) as $class) {
    $out['classes'][$class] = (new ReflectionClass($class))->getFileName();
}
echo json_encode($out, JSON_THROW_ON_ERROR);
'''


def need(condition, message):
    if not condition:
        raise ValueError(message)


def physical(path, root, *, regular=False):
    need(path.is_relative_to(root), "SDK path escaped consumer vendor")
    for ancestor in (path, *path.parents):
        info = ancestor.lstat()
        need(not stat.S_ISLNK(info.st_mode) and not (getattr(info, "st_file_attributes", 0) & 0x400),
             "SDK path contains a symlink or reparse point: " + str(ancestor))
    need(path.resolve(strict=True).is_relative_to(root.resolve(strict=True)), "SDK resolved outside consumer vendor")
    if regular:
        info = path.lstat()
        need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "SDK must contain single-link regular files")


def inventory(package):
    paths = [package / name for name in ("composer.json", "VERSION", "LICENSE", "README.md") if (package / name).exists()]
    for name in ("src", "config", "resources"):
        directory = package / name
        if directory.exists():
            physical(directory, package)
            for parent, directories, files in os.walk(directory, followlinks=False):
                for child in directories + files:
                    path = Path(parent) / child
                    physical(path, package, regular=child in files)
                paths.extend(Path(parent) / child for child in files)
    result = {}
    for path in paths:
        physical(path, package, regular=True)
        data = path.read_bytes()
        result[path.relative_to(package).as_posix()] = {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    need("composer.json" in result and any(name.startswith("src/") for name in result), "SDK runtime inventory is empty")
    return result


def verify_packages(consumer, source):
    need(not os.environ.get("PLIEGO_TEST_SOURCE_ROOT"), "Development source mapping is forbidden for this check")
    consumer, source = consumer.absolute(), source.absolute()
    vendor = consumer / "vendor"
    physical(vendor, vendor)
    manifest = json.loads((consumer / "composer.json").read_text(encoding="utf-8"))
    locked = {p["name"]: p for p in json.loads((consumer / "composer.lock").read_text(encoding="utf-8"))["packages"]}
    installed = {p["name"]: p for p in json.loads((vendor / "composer/installed.json").read_text(encoding="utf-8"))["packages"]}
    result = {}
    for name, (directory, namespace) in PACKAGES.items():
        package_name = "oxhq/" + name
        approved = source / "sdk" / directory
        package = vendor / "oxhq" / name
        physical(package, vendor)
        repo = [r for r in manifest["repositories"] if r.get("options", {}).get("versions", {}).get(package_name) == "0.4.0"]
        need(len(repo) == 1 and repo[0]["options"].get("symlink") is False, "Fixture must explicitly require physical SDK mirrors")
        lock, actual = locked[package_name], installed[package_name]
        need(lock["version"] == actual["version"] == "0.4.0", "Installed SDK version differs")
        need(lock["dist"]["type"] == actual["dist"]["type"] == "path"
             and lock["dist"]["reference"] == actual["dist"]["reference"], "Installed SDK reference differs from lock")
        need(lock.get("transport-options", {}).get("symlink") is False, "SDK lock must require a physical mirror")
        descriptor = json.loads((package / "composer.json").read_text(encoding="utf-8"))
        need(descriptor["name"] == package_name and descriptor["autoload"]["psr-4"] == {namespace: "src/"}, "SDK package namespace differs")
        expected, copied = inventory(approved), inventory(package)
        need(copied == expected, "Installed SDK runtime files differ from approved source: " + package_name)
        result[package_name] = {"version": actual["version"], "reference": actual["dist"]["reference"],
                                "path": str(package.resolve()), "runtime_files": copied}
    return {"schema": "pliego.installed-sdk-mirror.v1", "status": "passed", "source_mapping": False,
            "consumer": str(consumer), "packages": result}


def verify_classes(report, php):
    consumer = Path(report["consumer"])
    command = [php, "-r", PHP_IDENTITY, str(consumer / "vendor/autoload.php"), json.dumps(CLASSES)]
    run = subprocess.run(command, check=True, capture_output=True, text=True, timeout=30)
    runtime = json.loads(run.stdout)
    for name, package in report["packages"].items():
        actual = runtime["packages"][name]
        need(actual["version"] == package["version"] and actual["reference"] == package["reference"], "Composer runtime identity differs")
        need(Path(actual["path"]).resolve(strict=True) == Path(package["path"]), "Composer runtime install path differs")
    need(set(runtime["classes"]) == set(CLASSES), "Missing reflected SDK classes")
    for name, path in runtime["classes"].items():
        physical(Path(path).absolute(), consumer / "vendor", regular=True)
        package_name = "oxhq/pliego-laravel" if name.startswith("Pliego\\Laravel\\") else "oxhq/pliego-php"
        need(Path(path).resolve().is_relative_to(Path(report["packages"][package_name]["path"]) / "src"), "SDK class came from another package")
    report["runtime"] = runtime
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--consumer", type=Path, required=True)
    parser.add_argument("--source-root", type=Path, required=True)
    parser.add_argument("--php", default="php")
    args = parser.parse_args()
    try:
        report = verify_classes(verify_packages(args.consumer, args.source_root), args.php)
    except (ValueError, OSError, KeyError, subprocess.SubprocessError) as error:
        print(str(error), file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Exercise the package workflow's selection and failure handling without Servo."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/pliego-package.yml"
GROUPS = ("session::tests::", "api2::artifacts::tests::", "render_supervisor::tests::")
FIXTURE = r'''
import json, os, pathlib, sys
args = sys.argv[1:]
base = pathlib.Path(os.environ["PUBLICATION_FIXTURE"])
with (base / "calls.jsonl").open("a", encoding="utf-8") as log:
    log.write(json.dumps(args) + "\n")
listing = "--list" in args
failure = os.environ.get("PUBLICATION_FAILURE")
if failure == ("list" if listing else "run"):
    sys.exit(23 if listing else 29)
harness = args[args.index("--") + 1:] if "--" in args else []
skips = [harness[i + 1] for i, arg in enumerate(harness) if arg == "--skip"]
filters = [arg for i, arg in enumerate(harness)
           if not arg.startswith("-") and (i == 0 or harness[i - 1] not in ("--skip", "--test-threads"))]
# Cargo forwards an optional positional filter before -- to libtest too.
positional = args[:args.index("--")] if "--" in args else args
if positional[-1].endswith("::"):
    filters.append(positional[-1])
names = json.loads((base / "names.json").read_text(encoding="utf-8"))
selected = [name for name in names if any(f in name for f in filters)
            and not any(skip in name for skip in skips)]
if listing:
    print("\n".join(name + ": test" for name in selected))
else:
    (base / "executed.json").write_text(json.dumps(selected), encoding="utf-8")
'''


def publication_step() -> str:
    text = WORKFLOW.read_text(encoding="utf-8")
    step = text.split("      - name: Test native PDF publication primitives\n", 1)[1]
    body = step.split("        run: |\n", 1)[1].split("\n      - name:", 1)[0]
    return "\n".join(line[10:] if line.startswith("          ") else line for line in body.splitlines())


class PublicationWorkflowTests(unittest.TestCase):
    def run_step(self, *, missing=None, unexpected=False, failure=None):
        with tempfile.TemporaryDirectory(prefix="pliego-publication-") as temporary:
            base = Path(temporary)
            names = [group + "publishes" for group in GROUPS if group != missing]
            names += ["document_session::tests::session::tests::excluded", "unrelated::excluded"]
            if unexpected:
                names.append("unrelated::session::tests::unexpected")
            (base / "names.json").write_text(json.dumps(names), encoding="utf-8")
            fixture = base / "cargo_fixture.py"
            fixture.write_text(FIXTURE, encoding="utf-8")
            script = base / "step.sh"
            script.write_text('cargo() { "$PUBLICATION_PYTHON" "$PUBLICATION_CARGO" "$@"; }\n'
                              + publication_step(), encoding="utf-8")
            env = dict(os.environ, PUBLICATION_FIXTURE=str(base),
                       PUBLICATION_PYTHON=Path(sys.executable).as_posix(),
                       PUBLICATION_CARGO=fixture.as_posix(), PUBLICATION_FAILURE=failure or "")
            result = subprocess.run([shutil.which("bash") or "bash", str(script)],
                                    env=env, capture_output=True, text=True)
            calls_file = base / "calls.jsonl"
            calls = [json.loads(line) for line in calls_file.read_text().splitlines()] if calls_file.exists() else []
            executed_file = base / "executed.json"
            executed = json.loads(executed_file.read_text()) if executed_file.exists() else None
            return result, calls, executed

    def test_one_inventory_and_one_execution_preserve_all_groups_and_skip(self):
        result, calls, executed = self.run_step()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(calls), 2)
        for args in calls:
            self.assertEqual(args[:8], ["test", "-p", "pliego", "--bin", "pliego", "--locked",
                                       "--profile", "checked-release"])
            self.assertEqual(set(arg for arg in args if arg.endswith("::")), set(GROUPS) | {"document_session::tests::"})
        self.assertEqual([arg for arg in calls[0] if arg != "--list"], calls[1])
        self.assertEqual(set(executed), {group + "publishes" for group in GROUPS})

    def test_each_required_group_must_be_nonempty_before_execution(self):
        for group in GROUPS:
            with self.subTest(group=group):
                result, calls, executed = self.run_step(missing=group)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(len(calls), 1)
                self.assertIsNone(executed)

    def test_substring_contamination_is_rejected_before_execution(self):
        result, calls, executed = self.run_step(unexpected=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(calls), 1)
        self.assertIsNone(executed)

    def test_cargo_inventory_and_execution_failures_are_not_hidden(self):
        for phase, code, count in (("list", 23, 1), ("run", 29, 2)):
            with self.subTest(phase=phase):
                result, calls, executed = self.run_step(failure=phase)
                self.assertEqual(result.returncode, code, result.stdout + result.stderr)
                self.assertEqual(len(calls), count)
                self.assertIsNone(executed)


if __name__ == "__main__":
    unittest.main()

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Run source-extracted fragment identity tests with debug assertions disabled.

Usage: python check_fragment_identity_release.py --output <fresh-directory>
Optional --source <lib.rs> selects an explicit snapshot. Requires existing rustc;
no dependencies are installed and no Servo build is performed. This isolates
the exact arithmetic helpers and their three source tests, not crate integration.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import time


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def braced_item(source, pattern):
    matches = list(re.finditer(pattern, source, re.MULTILINE))
    if len(matches) != 1:
        raise ValueError(f"expected exactly one source item: {pattern}")
    start = matches[0].start()
    opening = source.index("{", matches[0].end())
    depth = 0
    quoted = False
    escaped = False
    comment = False
    for position in range(opening, len(source)):
        char = source[position]
        if comment:
            if char == "\n":
                comment = False
            continue
        if quoted:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == '"':
                quoted = False
            continue
        if source[position:position + 2] == "//":
            comment = True
        elif char == '"':
            quoted = True
        elif char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                return source[start:position + 1]
    raise ValueError("unterminated source item")


def run(command, cwd, timeout):
    started = time.monotonic()
    process = subprocess.run(command, cwd=cwd, capture_output=True, timeout=timeout,
                             creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    return {"command": command, "exit_code": process.returncode,
            "stdout": process.stdout.decode("utf-8", errors="replace"),
            "stderr": process.stderr.decode("utf-8", errors="replace"),
            "elapsed_seconds": time.monotonic() - started}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--source", type=Path, default=Path(os.path.abspath(__file__)).parents[1] / "lib.rs")
    args = parser.parse_args()
    if args.output.exists() or not args.output.parent.is_dir():
        parser.error("--output must be fresh, with an existing parent")
    args.output.mkdir()
    output = Path(os.path.abspath(args.output))
    source_path = Path(os.path.abspath(args.source))
    report = {"schema": "pliego.fragment-identity-release-check.v1", "passed": False,
              "boundary": "Source-extracted optimized arithmetic and source tests; not full Servo release integration."}
    try:
        checker_path = Path(os.path.abspath(__file__))
        report["checker"] = {"path": str(checker_path), "sha256": digest(checker_path.read_bytes())}
        source_bytes = args.source.read_bytes()
        source = source_bytes.decode("utf-8")
        report["source"] = {"path": str(source_path), "sha256": digest(source_bytes)}
        patterns = {
            "enum": r"pub enum FragmentType\b",
            "combine": r"pub fn combine_id_with_fragment_type\b",
            "recover": r"pub fn node_id_from_scroll_id\b",
        }
        items = {name: braced_item(source, pattern) for name, pattern in patterns.items()}
        constants = re.findall(r"^const FRAGMENT_TYPE_MASK:[^\n]+", source, re.MULTILINE)
        if len(constants) != 1:
            raise ValueError("expected exactly one fragment type mask")
        items["mask"] = constants[0]
        names = re.findall(r"\bfn (fragment_identity_\w+)\s*\(", source)
        if len(names) != 3 or len(set(names)) != 3:
            raise ValueError("expected exactly three distinct source regression tests")
        for name in names:
            items[name] = braced_item(source, rf"fn {re.escape(name)}\b")
        report["items"] = {name: {"sha256": digest(value.encode("utf-8")), "bytes": len(value.encode("utf-8"))}
                           for name, value in items.items()}
        harness = ("#[derive(Clone, Copy, Debug)]\n" + items["enum"] + "\n" + items["mask"]
                   + "\n" + items["combine"] + "\n" + items["recover"]
                   + "\n#[cfg(test)] mod tests {\nuse super::*;\n"
                   + "\n".join("#[test]\n" + items[name] for name in names)
                   + "\n#[test] fn optimized_debug_assertions_are_disabled() "
                   "{ assert!(!cfg!(debug_assertions)); }\n}\n")
        harness_path = output / "fragment_identity.rs"
        harness_path.write_bytes(harness.encode("utf-8"))
        report["harness"] = {"path": str(harness_path), "sha256": digest(harness_path.read_bytes())}
        rustc = shutil.which("rustc")
        if not rustc:
            raise ValueError("existing rustc not found")
        rustup = shutil.which("rustup")
        if rustup:
            resolved = run([rustup, "which", "rustc"], source_path.parent, 30)
            report["compiler_resolution"] = resolved
            if resolved["exit_code"] != 0:
                raise ValueError("cannot resolve installed compiler")
            rustc = resolved["stdout"].strip()
        compiler = Path(os.path.abspath(rustc))
        report["compiler"] = {"path": str(compiler), "sha256": digest(compiler.read_bytes()),
                              "version": run([str(compiler), "--version", "--verbose"], output, 30)}
        executable = output / ("fragment_identity.exe" if os.name == "nt" else "fragment_identity")
        compile_result = run([str(compiler), "--edition=2024", "--test", "-O", "-C", "debug-assertions=no",
                              str(harness_path), "-o", str(executable)], output, 120)
        report["compile"] = compile_result
        if compile_result["exit_code"] != 0:
            raise ValueError("isolated optimized harness compilation failed")
        report["executable"] = {"path": str(executable), "sha256": digest(executable.read_bytes())}
        report["run"] = run([str(executable)], output, 30)
        report["source_unchanged"] = source_path.read_bytes() == source_bytes
        if not report["source_unchanged"]:
            raise ValueError("source changed during optimized check")
        report["passed"] = report["run"]["exit_code"] == 0
    except Exception as error:
        report["failure"] = {"type": type(error).__name__, "message": str(error)}
    (output / "evidence.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"fragment identity optimized source check {'passed' if report['passed'] else 'failed'}: {output}")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())

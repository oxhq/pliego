#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Linux-only worker interruption and recovery using a local synthetic document."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

B = Path(sys.argv[1]).resolve(strict=True)
with tempfile.TemporaryDirectory(prefix="pliego-supervisor-check-", dir="/tmp") as path:
    root = Path(path)
    (root / "spin.html").write_text("<p>entry</p><script>while (true) {}</script>")
    (root / "pass.html").write_text("<p>RECOVERY AFTER DOCUMENT WORKER FAILURE</p>")
    def command(doc, dest):
        return [str(B), "render", doc, "--output", f"{dest}.pdf", "--artifacts",
                f"{dest}-artifacts", "--page-size", "400x400", "--page-margins", "0,0,0,0"]
    parent = subprocess.Popen(command("spin.html","interrupted"), cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    killed = False
    try:
        end = time.monotonic()+8
        seen = set()
        while time.monotonic()<end and parent.poll() is None:
            try:
                children=Path(f"/proc/{parent.pid}/task/{parent.pid}/children").read_text().split()
            except FileNotFoundError:
                break
            for child in children:
                proc=Path("/proc")/child
                try:
                    cmd=(proc/"cmdline").read_bytes()
                    cwd=(proc/"cwd").resolve(strict=True)
                except FileNotFoundError:
                    continue
                if (b"\0__pliego_document_worker_v1\0" in cmd and cwd.parent==root
                        and cwd.name.startswith(".pliego-supervised-")):
                    if child not in seen:
                        seen.add(child)
                        continue
                    os.kill(int(child), signal.SIGKILL)
                    killed=True
                    break
            if killed:
                break
            time.sleep(.04)
        assert killed, "the renderer did not delegate to a private local worker"
        stdout, _ = parent.communicate(timeout=12)
        assert parent.returncode == 1, parent.returncode
        frame=json.loads(stdout)
        assert frame["error"]["code"] == "WORKER_FAILED", frame
        assert not (root/"interrupted.pdf").exists()
        assert not (root/"interrupted-artifacts").exists()
    finally:
        if parent.poll() is None:
            parent.kill()
            parent.communicate()
    done=subprocess.run(command("pass.html","recovery"), cwd=root, capture_output=True, timeout=20)
    assert done.returncode == 0, (done.stdout,done.stderr)
    frame=json.loads(done.stdout)
    assert frame["status"] == "rendered"
    pdf=root/"recovery.pdf"
    text=subprocess.check_output(["pdftotext",pdf,"-"]).decode()
    assert "RECOVERY AFTER DOCUMENT WORKER FAILURE" == " ".join(text.split())
    assert (root/"recovery-artifacts/scene.json").is_file()
    print("Verified: private renderer kill did not publish; recovery preserved text and scene.")

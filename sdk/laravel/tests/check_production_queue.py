#!/usr/bin/env python3

# SPDX-License-Identifier: MIT
# xfail-license: The Pliego Laravel SDK is MIT-licensed; see ../LICENSE.

"""Bound the real Linux queue fixture and reap only this invocation's children.

This is a trusted CI fixture supervisor, not hostile-process containment. The
PHP fixture decides whether cancellation succeeded before this supervisor can
clean up a failed run. No process is selected by its executable name or PID alone.
"""

from __future__ import annotations

import argparse
import ctypes
from dataclasses import asdict, dataclass
import hashlib
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import time

MAX_PROCESSES = 128
MAX_CLEANUP_PROCESSES = 512
MAX_PROC_ROWS = 65536
SAMPLE_SECONDS = 0.01
CLEANUP_SECONDS = 8
_PIDFD_LIBC = None


def need(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def checked_pidfd_syscall(number: int, *arguments) -> int:
    """Exact Linux x86_64 pidfd ABI, used only when Python lacks its binding."""
    global _PIDFD_LIBC
    need(sys.platform == "linux" and os.uname().machine == "x86_64"
         and ctypes.sizeof(ctypes.c_void_p) == ctypes.sizeof(ctypes.c_long) == 8,
         "Raw pidfd syscalls require the checked Linux x86_64 64-bit ABI")
    need(number in {434, 424}, "Only the pinned pidfd syscall numbers are permitted")
    if _PIDFD_LIBC is None:
        _PIDFD_LIBC = ctypes.CDLL(None, use_errno=True)
        _PIDFD_LIBC.syscall.restype = ctypes.c_long
    ctypes.set_errno(0)
    result = _PIDFD_LIBC.syscall(ctypes.c_long(number), *arguments)
    if result == -1:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    return int(result)


def open_pidfd(pid: int) -> int:
    binding = getattr(os, "pidfd_open", None)
    if callable(binding):
        return binding(pid, 0)
    return checked_pidfd_syscall(434, ctypes.c_uint(pid), ctypes.c_uint(0))


def signal_pidfd(fd: int, value: int) -> None:
    binding = getattr(signal, "pidfd_send_signal", None)
    if callable(binding):
        binding(fd, value, None, 0)
        return
    checked_pidfd_syscall(424, ctypes.c_int(fd), ctypes.c_int(value), ctypes.c_void_p(), ctypes.c_uint(0))


@dataclass(frozen=True)
class Identity:
    pid: int
    ppid: int
    state: str
    start_ticks: int

    @property
    def key(self) -> tuple[int, int]:
        return self.pid, self.start_ticks


def parse_stat(raw: str) -> Identity:
    need(len(raw) <= 4096, "oversized /proc stat")
    prefix, separator, suffix = raw.rpartition(") ")
    pid, opening, _name = prefix.partition(" (")
    fields = suffix.split()
    need(bool(separator and opening) and len(fields) >= 20, "malformed /proc stat")
    row = Identity(int(pid), int(fields[1]), fields[0], int(fields[19]))
    need(row.pid > 0 and row.ppid >= 0 and row.start_ticks >= 0 and len(row.state) == 1,
         "invalid process identity")
    return row


def read_stat(pid: int) -> Identity:
    with Path(f"/proc/{pid}/stat").open(encoding="utf-8", errors="strict") as source:
        return parse_stat(source.read(4097))


def owned_lineage(rows: dict[int, Identity], pid: int, owner: Identity) -> list[Identity]:
    """A fresh, complete ancestry to the dedicated subreaper is ownership proof."""
    chain: list[Identity] = []
    seen: set[int] = set()
    while pid in rows and pid not in seen:
        row = rows[pid]
        if row.key == owner.key:
            return chain
        if row.pid == owner.pid:
            return []
        chain.append(row)
        seen.add(pid)
        parent = rows.get(row.ppid)
        if parent is not None and parent.start_ticks > row.start_ticks:
            return []
        pid = row.ppid
    return []


def file_descriptor(path: Path) -> dict:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return {"path": str(path), "bytes": path.stat().st_size, "sha256": digest.hexdigest()}


def exited(fd: int) -> bool:
    return bool(select.select([fd], [], [], 0)[0])


class Supervisor:
    def __init__(self, root: Path):
        self.root = root
        self.owner = read_stat(os.getpid())
        self.child: subprocess.Popen | None = None
        self.processes: dict[tuple[int, int], tuple[Identity, int]] = {}
        self.journal = (root / "process-events.jsonl").open("x", encoding="utf-8")
        self.reaped: list[dict] = []

    def event(self, kind: str, **values) -> None:
        self.journal.write(json.dumps({"kind": kind, "monotonic_ns": time.monotonic_ns(), **values}) + "\n")
        self.journal.flush()

    def census(self, *, cleanup: bool = False) -> None:
        paths = list(Path("/proc").glob("[0-9]*/stat"))
        need(len(paths) <= MAX_PROC_ROWS, "process census exceeds bound")
        rows = {}
        for path in paths:
            try:
                row = read_stat(int(path.parent.name))
                rows[row.pid] = row
            except (FileNotFoundError, ProcessLookupError):
                continue
            except PermissionError:
                # Other runner users are not ownership candidates. Own fixture
                # processes run as this user; a missing own row fails ECHILD.
                continue
        need(rows.get(self.owner.pid, self.owner).key == self.owner.key, "supervisor identity drift")
        for row in rows.values():
            if row.key in self.processes:
                continue
            chain = owned_lineage(rows, row.pid, self.owner)
            if not chain:
                continue
            limit = MAX_CLEANUP_PROCESSES if cleanup else MAX_PROCESSES
            need(len(self.processes) < limit, "owned process count exceeds bound")
            fd = None
            try:
                fd = open_pidfd(row.pid)
                current = read_stat(row.pid)
                # Confirm the complete ancestry again after opening the pidfd.
                # A recycled parent or a transient reparent cannot grant ownership.
                refreshed = {part.pid: read_stat(part.pid) for part in chain}
                refreshed[self.owner.pid] = read_stat(self.owner.pid)
                if current.key != row.key or not owned_lineage(refreshed, row.pid, self.owner):
                    self.event("transient-ownership-during-pidfd", identity=row.key)
                    continue
                self.processes[row.key] = (current, fd)
                fd = None
                self.event("owned", identity=asdict(current), ancestry=[part.key for part in chain])
            except (FileNotFoundError, ProcessLookupError):
                self.event("transient-before-pidfd", identity=row.key)
            finally:
                if fd is not None:
                    os.close(fd)

    def reap_adopted(self) -> bool:
        """Call only after Popen has reaped its direct child."""
        while True:
            try:
                pid, status = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                return True
            if pid == 0:
                return False
            record = {"pid": pid, "wait_status": status}
            self.reaped.append(record)
            self.event("reaped-adopted", **record)

    def run(self, command: list[str], environment: dict[str, str], seconds: int) -> int:
        with (self.root / "stdout.log").open("xb") as stdout, (self.root / "stderr.log").open("xb") as stderr:
            self.child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
                                          env=environment, start_new_session=True)
            # Popen has not reaped this direct child, so its PID cannot be reused.
            # Pin it before a global census, output journal, or admission check
            # could fail and leave the fixture parent outside known cleanup.
            fd = open_pidfd(self.child.pid)
            try:
                row = read_stat(self.child.pid)
                need(row.pid == self.child.pid and row.ppid == self.owner.pid
                     and read_stat(self.owner.pid).key == self.owner.key, "direct child ownership drift")
                self.processes[row.key] = (row, fd)
                fd = None
            finally:
                if fd is not None:
                    os.close(fd)
            self.event("owned-direct-child", identity=asdict(row))
            self.event("started", pid=self.child.pid, command=command)
            deadline = time.monotonic() + seconds
            while self.child.poll() is None:
                self.census()
                if time.monotonic() >= deadline:
                    raise TimeoutError("queue fixture exceeded outer deadline")
                time.sleep(SAMPLE_SECONDS)
            self.census()
            return self.child.wait(timeout=1)

    def signal_owned(self, row: Identity, fd: int, value: int, kind: str) -> str | None:
        try:
            if not exited(fd):
                signal_pidfd(fd, value)
                self.event(kind, identity=row.key)
        except ProcessLookupError as error:
            # Exit between readiness sampling and signaling is normal. Only
            # this same pidfd's observed exit permits the narrow ESRCH recovery.
            if exited(fd):
                self.event("exited-before-cleanup-signal", identity=row.key, signal=value)
            else:
                return f"{kind} {row.key}: {type(error).__name__}: {error} (pidfd not exited)"
        except OSError as error:
            return f"{kind} {row.key}: {type(error).__name__}: {error}"
        return None

    def close(self) -> dict:
        errors = []
        alive_before_cleanup = []
        deadline = time.monotonic() + CLEANUP_SECONDS

        def cleanup_census() -> None:
            try:
                # A normal admission failure remains a failed run, but must not
                # permanently prevent binding a bounded set of adopted children.
                self.census(cleanup=True)
            except BaseException as error:
                errors.append(f"cleanup census: {type(error).__name__}: {error}")

        def send_all(value: int, kind: str, reverse: bool = False) -> None:
            members = list(self.processes.values())
            for row, fd in (reversed(members) if reverse else members):
                try:
                    problem = self.signal_owned(row, fd, value, kind)
                    if problem is not None:
                        errors.append(problem)
                except BaseException as error:
                    errors.append(f"{kind} {row.key}: {type(error).__name__}: {error}")

        try:
            cleanup_census()
            # Freeze owned live parents first, then census again before killing.
            # Adopted children also lead directly to this dedicated subreaper.
            send_all(signal.SIGSTOP, "cleanup-stop")
            cleanup_census()
            alive_before_cleanup = [row.key for row, fd in self.processes.values() if not exited(fd)]
            send_all(signal.SIGKILL, "cleanup-kill", reverse=True)
            if self.child is not None:
                self.child.wait(timeout=max(0.001, deadline - time.monotonic()))
            no_children = self.reap_adopted()
            while time.monotonic() < deadline and (
                not no_children or any(not exited(fd) for _row, fd in self.processes.values())
            ):
                cleanup_census()
                # Catch a child forked during the preceding stop/census interval.
                send_all(signal.SIGKILL, "cleanup-kill")
                no_children = self.reap_adopted()
                time.sleep(SAMPLE_SECONDS)
            need(no_children, "ECHILD not observed within cleanup deadline")
            need(all(exited(fd) for _row, fd in self.processes.values()), "owned pidfd remains live")
        except BaseException as error:
            errors.append(f"{type(error).__name__}: {error}")
        finally:
            identities = [asdict(row) for row, _fd in self.processes.values()]
            for _row, fd in self.processes.values():
                os.close(fd)
            self.journal.close()
        return {"errors": errors, "owned_identities": identities, "reaped_adopted": self.reaped,
                "alive_before_outer_cleanup": alive_before_cleanup,
                "echild_observed": not errors, "scope": "This dedicated supervisor's observed descendants only."}


def self_test() -> None:
    suffix = ["S", "10"] + ["0"] * 17 + ["50"]
    row = parse_stat("20 (a name) with ) marks) " + " ".join(suffix))
    need(row == Identity(20, 10, "S", 50), "stat parser confused parenthesized comm")
    owner = Identity(10, 1, "S", 40)
    child = Identity(20, 10, "R", 50)
    grandchild = Identity(30, 20, "R", 60)
    need(owned_lineage({10: owner, 20: child, 30: grandchild}, 30, owner) == [grandchild, child],
         "complete ancestry rejected")
    need(owned_lineage({10: owner, 30: Identity(30, 10, "R", 60)}, 30, owner) != [], "adopted child rejected")
    for rows in [
        {20: child, 30: grandchild},
        {10: Identity(10, 1, "S", 41), 20: child},
        {10: owner, 20: Identity(20, 30, "R", 50), 30: grandchild},
        {10: owner, 20: Identity(20, 10, "R", 30)},
        {10: owner, 20: Identity(20, 999, "R", 50)},
    ]:
        need(owned_lineage(rows, 20, owner) == [], "invalid ancestry granted ownership")
    print("queue supervisor pure parser/ownership controls: passed (no subprocess or native execution)")


def enable_subreaper() -> dict:
    need(sys.platform == "linux", "Linux pidfds are required; no PID-only fallback")
    libc = ctypes.CDLL(None, use_errno=True)
    need(libc.prctl(36, 1, 0, 0, 0) == 0, f"cannot become child subreaper: errno {ctypes.get_errno()}")
    setting = ctypes.c_int(0)
    need(libc.prctl(37, ctypes.byref(setting), 0, 0, 0) == 0 and setting.value == 1,
         "child subreaper setting was not retained")
    fd = open_pidfd(os.getpid())
    try:
        signal_pidfd(fd, 0)
    finally:
        os.close(fd)
    return {"open": "Python" if callable(getattr(os, "pidfd_open", None)) else "checked-linux-x86_64-syscall434",
            "send": "Python" if callable(getattr(signal, "pidfd_send_signal", None)) else "checked-linux-x86_64-syscall424",
            "self_signal_zero_succeeded": True, "machine": os.uname().machine,
            "pointer_bytes": ctypes.sizeof(ctypes.c_void_p), "long_bytes": ctypes.sizeof(ctypes.c_long)}


def fresh_output(path: Path) -> Path:
    need(path.is_absolute() and path.parent.resolve(strict=True) == path.parent,
         "fresh output needs a canonical absolute existing parent")
    path.mkdir(mode=0o700)
    return path.resolve(strict=True)


def cleanup_smoke(output: Path) -> int:
    """Real pidfds, adoption and watchdog cleanup; no PHP, framework or native."""
    bindings = enable_subreaper()
    root = fresh_output(output)
    supervisor = Supervisor(root)
    # Each process has its own finite lifetime even if the outer watchdog dies.
    # An intermediate child exits; the surviving grandchild is adopted by this
    # subreaper while its original parent remains alive until the 2s deadline.
    code = """
import os, time
deadline = time.monotonic() + 20
read_fd, write_fd = os.pipe()
middle = os.fork()
if middle == 0:
    os.close(read_fd)
    if os.fork() == 0:
        os.write(write_fd, str(os.getpid()).encode() + b'\\n')
        os.close(write_fd)
        while time.monotonic() < deadline:
            time.sleep(0.01)
        os._exit(0)
    os._exit(0)
os.close(write_fd)
adopted = os.read(read_fd, 64).decode().strip()
os.close(read_fd)
os.waitpid(middle, 0)
print('ADOPTED ' + adopted, flush=True)
while time.monotonic() < deadline:
    time.sleep(0.01)
"""
    report = {"schema": "pliego.queue-supervisor-cleanup-smoke.v1", "status": "failed",
              "pidfd_bindings": bindings,
              "supervisor": file_descriptor(Path(__file__).resolve(strict=True)),
              "scope": "Finite real Python parent and adopted child; no PHP, queue or native behavior proof."}
    try:
        supervisor.run([sys.executable, "-I", "-B", "-c", code], dict(os.environ), 2)
        raise RuntimeError("finite smoke unexpectedly completed before watchdog")
    except TimeoutError as error:
        report["expected_watchdog"] = str(error) == "queue fixture exceeded outer deadline"
    except BaseException as error:
        report["failure"] = {"class": type(error).__name__, "message": str(error)}
    finally:
        try:
            lines = (root / "stdout.log").read_text(encoding="utf-8").splitlines()
            need(len(lines) == 1 and lines[0].startswith("ADOPTED "), "smoke adoption handshake missing")
            adopted = int(lines[0].split()[1])
            adopted_row = read_stat(adopted)
            need(adopted_row.ppid == os.getpid() and adopted_row.state not in {"Z", "X"},
                 "smoke grandchild was not live and adopted before outer cleanup")
            report["adopted_before_outer_cleanup"] = asdict(adopted_row)
        except BaseException as error:
            report["failure"] = {"class": type(error).__name__, "message": str(error)}
        report["cleanup"] = supervisor.close()
    try:
        output_lines = (root / "stdout.log").read_text(encoding="utf-8").splitlines()
        need(len(output_lines) == 1 and output_lines[0].startswith("ADOPTED "), "smoke adoption handshake missing")
        adopted = int(output_lines[0].split()[1])
        cleanup = report["cleanup"]
        need(not report.get("failure") and report.get("expected_watchdog") is True
             and not cleanup["errors"] and cleanup["echild_observed"],
             "watchdog/cleanup criterion failed")
        need(supervisor.child is not None and supervisor.child.returncode == -signal.SIGKILL,
             "owned direct parent was not killed/reaped by cleanup")
        bound_adopted = report["adopted_before_outer_cleanup"]
        need(len(cleanup["alive_before_outer_cleanup"]) >= 2
             and any(row["pid"] == adopted and row["start_ticks"] == bound_adopted["start_ticks"]
                     for row in cleanup["owned_identities"])
             and any(row["pid"] == adopted for row in cleanup["reaped_adopted"]), "adopted live child was not bound/reaped")
        report["status"] = "passed"
    except BaseException as error:
        report["failure"] = {"class": type(error).__name__, "message": str(error)}
    with (root / "report.json").open("x", encoding="utf-8") as target:
        json.dump(report, target, indent=2, sort_keys=True)
        target.write("\n")
    print(f"real queue supervisor cleanup smoke {report['status']}: {root}")
    return 0 if report["status"] == "passed" else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--cleanup-smoke", action="store_true")
    parser.add_argument("--php", type=Path)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--autoload", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--seconds", type=int, default=480)
    args = parser.parse_args()
    if args.self_test:
        need(not args.cleanup_smoke and not any([args.php, args.binary, args.autoload, args.output]),
             "self-test accepts no runtime paths")
        self_test()
        return 0
    if args.cleanup_smoke:
        need(args.output is not None and not any([args.php, args.binary, args.autoload]),
             "cleanup smoke accepts only --output")
        return cleanup_smoke(args.output)
    need(all([args.php, args.binary, args.autoload, args.output]), "supply --php --binary --autoload --output")
    bindings = enable_subreaper()
    need(30 <= args.seconds <= 900, "outer deadline must be 30..900 seconds")
    php, binary, autoload = [path.resolve(strict=True) for path in [args.php, args.binary, args.autoload]]
    driver = Path(__file__).with_name("production_queue_contention_test.php").resolve(strict=True)
    for path in [php, binary]:
        with path.open("rb") as source:
            need(source.read(4) == b"\x7fELF", "PHP and engine must be native ELF executables")
    root = fresh_output(args.output)
    environment = dict(os.environ, PLIEGO_TEST_AUTOLOAD=str(autoload))
    environment.pop("PLIEGO_TEST_SOURCE_ROOT", None)
    inputs = {name: file_descriptor(path) for name, path in [
        ("php", php), ("binary", binary), ("autoload", autoload),
        ("driver", driver), ("supervisor", Path(__file__).resolve(strict=True)),
    ]}
    report = {"schema": "pliego.linux-native-queue-supervisor.v1", "status": "failed", "inputs": inputs,
              "pidfd_bindings": bindings,
              "outer_seconds": args.seconds, "cleanup_seconds": CLEANUP_SECONDS,
              "max_owned_identities": MAX_PROCESSES, "max_cleanup_identities": MAX_CLEANUP_PROCESSES,
              "scope": "Real isolated queue fixture; no release, performance or hostile-input containment claim."}
    supervisor = Supervisor(root)

    def interrupt(signum, _frame):
        raise TimeoutError(f"supervisor interrupted by signal {signum}")

    for signum in [signal.SIGTERM, signal.SIGINT]:
        signal.signal(signum, interrupt)
    try:
        code = supervisor.run([str(php), str(driver), str(binary), str(root / "php"), "--phase=all"],
                              environment, args.seconds)
        report["fixture_exit_code"] = code
        fixture = json.loads((root / "php/report.json").read_text(encoding="utf-8"))
        need(code == 0 and fixture["outcome"] == "passed" and fixture["phase"] == "all", "queue fixture failed")
        need(set(fixture["phases"]) == {"contention", "retry", "alarm"}, "incomplete queue phases")
        need(all(value["outcome"] == "passed" for value in fixture["phases"].values()), "queue phase failed")
        need(fixture["phases"]["alarm"]["native_cancelled_within_budget"] is True,
             "native cancellation was not observed before outer cleanup")
        report["fixture_report"] = file_descriptor(root / "php/report.json")
        need(all(file_descriptor(Path(value["path"])) == value for value in inputs.values()), "input bytes changed")
        report["status"] = "passed"
    except BaseException as error:
        report["failure"] = {"class": type(error).__name__, "message": str(error)}
    finally:
        report["cleanup"] = supervisor.close()
        if report["cleanup"]["errors"] or report["cleanup"]["alive_before_outer_cleanup"]:
            report["status"] = "failed"
        with (root / "report.json").open("x", encoding="utf-8") as output:
            json.dump(report, output, indent=2, sort_keys=True)
            output.write("\n")
    print(f"real native queue supervisor {report['status']}: {root}")
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())

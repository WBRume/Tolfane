"""Run a foreground OverlayFS tool as the service user with delegated cgroup v2 limits."""

import os
import subprocess
import time
from pathlib import Path


def run(box, unit, timeout, output):
    parent = Path("/sys/fs/cgroup") / Path("/proc/self/cgroup").read_text().strip().split("::", 1)[1].lstrip("/")
    # The service runs in DelegateSubgroup=host. Never modify a shared parent.
    if parent.name != "host":
        raise ValueError("Workspace agent needs a dedicated delegated host subgroup")
    group = parent.parent / unit
    try:
        (parent.parent / "cgroup.subtree_control").write_text("+memory +cpu +pids")
        group.mkdir()
    except OSError as exc:
        raise ValueError("No delegated cgroup for sandbox") from exc
    try:
        for filename, value in (("memory.max", 256 * 1024**2), ("pids.max", 24), ("cpu.max", "100000 100000")):
            (group / filename).write_text(str(value))
        args = [
            "/usr/bin/unshare",
            "--user",
            "--map-root-user",
            "--mount",
            "--net",
            "--ipc",
            "--pid",
            "--fork",
            "--kill-child",
            "/usr/bin/python3",
            "-IB",
            str(Path(__file__).with_name("launcher.py")),
            str(box),
            str(group),
            os.readlink("/proc/self/ns/mnt"),
        ]
        try:
            return subprocess.run(
                args, stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT, timeout=timeout
            )
        except subprocess.TimeoutExpired as exc:
            raise ValueError("Sandbox timed out") from exc
    finally:
        (group / "cgroup.kill").write_text("1")
        for _ in range(100):
            if "populated 1" not in (group / "cgroup.events").read_text():
                break
            time.sleep(0.01)
        group.rmdir()

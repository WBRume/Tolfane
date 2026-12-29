"""Measure physical allocation and template reuse on a dedicated XFS test path.

Run from services/control with python -m benchmarks.workspace_reflink --root /data/test --agent /path/to/workspace-agent.
The default materializes 52 tasks from a repository with 2560 MiB of files.
"""

import argparse
import json
import os
import re
import secrets
import select
import shutil
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
from pathlib import Path
from uuid import uuid4


def git(repo: Path, *args: str) -> str:
    return subprocess.check_output(
        ["git", "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgSign=false", *args],
        cwd=repo,
        env={k: v for k, v in os.environ.items() if not k.startswith("GIT_")},
        text=True,
        timeout=600,
    ).strip()


class Agent:
    def __init__(self, root: Path, port: int, token: str):
        self.root = root
        self.port = port
        self.registered = []
        self.headers = {"Content-Type": "application/json", "Authorization": f"Bearer {token}"}

    def request(self, method: str, path: str, data: dict | None = None) -> dict:
        client = HTTPConnection("127.0.0.1", self.port, timeout=900)
        try:
            client.request(method, path, body=json.dumps(data).encode() if data else None, headers=self.headers)
            response = client.getresponse()
            if response.status != 200:
                raise RuntimeError(f"workspace-agent HTTP {response.status} on {path}")
            return json.load(response)
        finally:
            client.close()

    def call(self, operation: str, payload: dict):
        reply = self.request(
            "POST",
            "/operations",
            {"node": "bench", "id": str(uuid4()), "command": {"op": operation, "params": payload}},
        )
        if reply["status"] != "COMPLETED":
            raise RuntimeError(f"{operation} failed: {reply.get('failure', {}).get('code', reply['status'])}")
        if operation == "task.register":
            self.registered.append(payload["task_id"])
        return reply["result"]


@contextmanager
def launch(executable: str, root: Path, workers: int):
    token = secrets.token_hex(32)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("WORKSPACE_", "GIT_"))}
    env.update(
        WORKSPACE_DATA_ROOT=str(root),
        WORKSPACE_VIEW_SOCKET=os.environ["WORKSPACE_VIEW_SOCKET"],
        WORKSPACE_STORAGE_STRATEGY="xfs_reflink",
        WORKSPACE_NODE_ID="bench",
        WORKSPACE_TEMPLATE_LIMIT="3",
        WORKSPACE_PARALLELISM=str(workers),
        WORKSPACE_AGENT_BIND="127.0.0.1:0",
        WORKSPACE_AGENT_TOKEN=token,
    )
    with subprocess.Popen([executable], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True) as proc:
        try:
            if not select.select([proc.stdout], [], [], 60)[0]:
                raise RuntimeError("Timed out waiting for XFS checks")
            banner = proc.stdout.readline().strip()
            bound = re.fullmatch(r"workspace-agent listening 127[.]0[.]0[.]1:([0-9]+)", banner)
            if not bound:
                raise RuntimeError("Rust workspace-agent did not start on a private loopback port")
            node = Agent(root, int(bound[1]), token)
            identity = node.request("GET", "/health")
            if (identity["node_id"], identity["strategy"], Path(identity["data_root"])) != (
                "bench",
                "xfs_reflink",
                root,
            ):
                raise RuntimeError("Benchmark node identity mismatch")
            try:
                yield node
            finally:
                for task in node.registered:
                    node.call("task.release", {"task_id": task})
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


def seed(host: Agent, size_mib: int) -> Path:
    repo = host.root / "imports" / "bench"
    repo.mkdir()
    git(repo, "init", "-b", "main")
    git(repo, "config", "core.compression", "1")
    git(repo, "config", "user.name", "Tolfane Benchmark")
    git(repo, "config", "user.email", "bench@example.test")
    chunk = b"workspace-reflink".ljust(1024 * 1024, b".")
    for offset in range(0, size_mib, 40):
        with (repo / f"data-{offset:04d}.bin").open("wb") as handle:
            handle.write(offset.to_bytes(4, "little"))
            for _ in range(min(size_mib - offset, 40)):
                handle.write(chunk)
    git(repo, "add", ".")
    git(repo, "commit", "-m", "Large base")
    for index in range(5):
        git(repo, "checkout", "-B", f"line-{index}", "main")
        (repo / "branch.txt").write_text(f"line-{index}\n", encoding="ascii")
        git(repo, "add", "branch.txt")
        git(repo, "commit", "-m", f"Branch {index}")
    git(repo, "checkout", "main")
    return repo


def measure(host: Agent, size_mib: int, tasks: int, workers: int) -> dict:
    path = host.root
    current = seed(host, size_mib)
    workspace = str(host.root / "workspaces" / "bench")

    def create(task_id, branch):
        started = time.monotonic()
        host.call(
            "task.register",
            {
                "task_id": task_id,
                "workspace_path": workspace,
                "repositories": [{"relative": "bench", "url": str(current), "ref": branch}],
            },
        )
        registered = time.monotonic()
        host.call("task.materialize", {"task_id": task_id})
        created = time.monotonic()
        worktree = host.root / "tasks" / task_id / "bench"
        if branch != "main" and (worktree / "branch.txt").read_text("ascii").strip() != branch:
            raise RuntimeError(f"Wrong template for {task_id}")
        if git(worktree, "status", "--porcelain"):
            raise RuntimeError(f"Dirty worktree: {task_id}")
        return {
            "register": registered - started,
            "checkout": created - registered,
            "status": time.monotonic() - created,
        }

    create("historical", "main")
    old = host.root / "tasks" / "historical" / "bench"
    historical_head = git(old, "rev-parse", "HEAD")
    before = shutil.disk_usage(path)
    df_before = subprocess.check_output(["df", "-h", str(path)], text=True)
    started = time.monotonic()
    with ThreadPoolExecutor(max_workers=workers) as executor:
        times = list(
            executor.map(
                lambda offset: create(f"task-{offset}", f"line-{min(offset * 5 // tasks, 4)}"),
                range(tasks),
            )
        )
    elapsed = time.monotonic() - started
    after = shutil.disk_usage(path)
    df_after = subprocess.check_output(["df", "-h", str(path)], text=True)
    templates = list((host.root / "templates").glob("*/*/.ready"))
    # Active views pin all six revisions, even with an idle pool limit of three.
    if len(templates) != 6 or git(old, "rev-parse", "HEAD") != historical_head:
        raise RuntimeError("Template pinning failed")
    base = next(file.parent / "tree" for file in templates if file.parent.name == historical_head)
    mounts = {
        line.split()[4] for line in Path("/proc/self/mountinfo").read_text().splitlines() if " - overlay " in line
    }
    if any(str(path / "tasks" / task / "bench") not in mounts for task in host.registered):
        raise RuntimeError("Missing task mount")
    if any((path / "node" / "views").glob("*/upper/data-*.bin")):
        raise RuntimeError("Unmodified objects were copied to the writable layer")
    sample = "data-0000.bin"
    (old / sample).write_bytes(b"private")
    if (base / sample).stat().st_size <= len(b"private"):
        raise RuntimeError("Template changed after private write")
    return {
        "tasks": tasks,
        "workers": workers,
        "repository_mib": size_mib,
        "templates": len(templates),
        "logical_bytes": tasks * size_mib * 1024**2,
        "additional_filesystem_bytes": after.used - before.used,
        "wall_seconds": round(elapsed, 3),
        "checkout_max_seconds": round(max(t["checkout"] for t in times), 3),
        "git_status_max_seconds": round(max(t["status"] for t in times), 3),
        "df_before": df_before,
        "df_after": df_after,
        "mounted_tasks": len(host.registered),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agent", default="workspace-agent", help="Path to the native workspace-agent executable")
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--size-mib", type=int, default=2560)
    parser.add_argument("--tasks", type=int, default=52)
    parser.add_argument("--workers", type=int, default=2)
    args = parser.parse_args()
    if args.size_mib <= 0 or args.tasks < 5 or not 1 <= args.workers <= min(64, args.tasks):
        parser.error("provide a positive size, at least five tasks and a valid worker count")
    if args.root.resolve(strict=True) != Path(os.environ["TEST_XFS_ROOT"]).resolve(strict=True):
        parser.error("use the independently mounted TEST_XFS_ROOT directory")
    with tempfile.TemporaryDirectory(prefix=".tmp", dir=args.root.resolve(strict=True)) as temporary:
        started = time.monotonic()
        with launch(args.agent, Path(temporary) / "node", args.workers) as agent:
            ready = time.monotonic()
            report = measure(agent, args.size_mib, args.tasks, args.workers)
            report["startup_seconds"] = round(ready - started, 3)
            print(json.dumps(report, indent=2), flush=True)


if __name__ == "__main__":
    main()

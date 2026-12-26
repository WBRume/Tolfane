"""Time a fresh Rust process and root through authenticated readiness on Linux."""

import argparse
import json
import os
import secrets
import socket
import statistics
import subprocess
import tempfile
import time
import urllib.request
from pathlib import Path


def rss(pid):
    status = Path(f"/proc/{pid}/status").read_text().splitlines()
    return int(next(row for row in status if row.startswith("VmRSS:")).split()[1])


def sample(args):
    with tempfile.TemporaryDirectory(dir=args.root) as root:
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            addr = f"127.0.0.1:{probe.getsockname()[1]}"
        token = secrets.token_hex(32)
        env = {k: v for k, v in os.environ.items() if not k.startswith("WORKSPACE_")}
        env.update(
            WORKSPACE_DATA_ROOT=root,
            WORKSPACE_AGENT_BIND=addr,
            WORKSPACE_STORAGE_STRATEGY=args.strategy,
            WORKSPACE_AGENT_TOKEN=token,
            WORKSPACE_AGENT_TOOL_URL=f"http://{addr}",
        )
        if args.strategy == "xfs_reflink":
            env["WORKSPACE_JOINT_TOKEN"] = secrets.token_hex(32)
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        request = urllib.request.Request(
            f"http://{addr}/health", headers={"Authorization": "Bearer " + token}
        )
        start = time.perf_counter()
        proc = subprocess.Popen([args.agent], env=env, stdout=subprocess.DEVNULL)
        try:
            while proc.poll() is None and time.perf_counter() - start < 20:
                try:
                    with opener.open(request, timeout=1) as resp:
                        status = json.load(resp)
                except OSError:
                    time.sleep(0.001)
                    continue
                assert (
                    status["strategy"] == args.strategy and status["data_root"] == root
                )
                elapsed = round((time.perf_counter() - start) * 1000, 2)
                startup = rss(proc.pid)
                time.sleep(1)
                return elapsed, startup, rss(proc.pid)
            raise RuntimeError("Node did not become ready")
        finally:
            proc.terminate()
            try:
                proc.wait(10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise
            if proc.returncode != 0:
                raise RuntimeError(f"Node exited with {proc.returncode}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agent", type=Path, required=True)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument(
        "--strategy", choices=["worktree", "xfs_reflink"], default="xfs_reflink"
    )
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    args.root = args.root.resolve(strict=True)
    assert args.runs > 0 and args.root.is_dir()
    rows = [sample(args) for _ in range(args.runs)]
    print(
        json.dumps(
            {
                "fields": ["ready_ms", "ready_rss_kib", "idle_1s_rss_kib"],
                "measurements": rows,
                "median": [statistics.median(xs) for xs in zip(*rows)],
            }
        )
    )


if __name__ == "__main__":
    main()

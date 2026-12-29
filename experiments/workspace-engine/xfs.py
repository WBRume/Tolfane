"""XFS: run from a fresh private test directory, as its unprivileged owner."""

import hashlib
import json
import os
import shutil
import subprocess
import time
from pathlib import Path

ROOT = Path.cwd().resolve()
VIEW = ROOT / "view"
BASE = ROOT / "base"
BIN = os.environ.get("BIN", "./version-lab")
os.environ["PIN"] = hashlib.sha256(Path("inventory").read_bytes()).hexdigest()


def timed(args, owner=""):
    usage = "usage" + owner
    start = time.monotonic()
    item = subprocess.run(
        ["/usr/bin/time", "-f", "%U %S %M %I %O", "-o", usage, *args],
        check=True,
        capture_output=True,
    )
    row = {"wall": time.monotonic() - start}
    u, s, peak, reads, writes = map(float, Path(usage).read_text().split())
    row.update(
        user=u, system=s, rss_kb=peak, disk_in_blocks=reads, disk_out_blocks=writes
    )
    if item.stdout:
        row.update(json.loads(item.stdout))
    return row


def clear():
    if VIEW.exists():
        assert (
            VIEW.is_dir() and VIEW.resolve() == ROOT / "view" and not VIEW.is_symlink()
        )
        shutil.rmtree(VIEW)


def test(kind, count, seq):
    assert shutil.disk_usage(ROOT).free > 1.2 * 2**30 and not VIEW.exists()
    row = {"action": kind, "count": count, "seq": seq, "load": os.getloadavg()}
    # Provision the same isolated output for both strategies. The delta only
    # needs that directory at export, so charge it to export in that scenario.
    if kind in ("delta", "full", "pack", "export"):
        row["clone"] = timed(["cp", "-a", "--reflink=always", "base", "view"])
    try:
        row["engine"] = timed([BIN, kind, str(count), str(seq)])
        print(json.dumps(row), flush=True)
        return row["engine"].get("result")
    finally:
        clear()


if __name__ == "__main__":
    assert ROOT.stat().st_uid == os.getuid() != 0
    assert BASE.is_dir() and not BASE.is_symlink() and not VIEW.exists()
    if os.environ.get("PACK_TRIAL") == "1":
        for i, order in enumerate(
            ("delta pack", "pack delta", "pack delta", "delta pack"), 4
        ):
            outputs = [test(mode, 1000, i) for mode in order.split()]
            if outputs[0] != outputs[1]:
                raise RuntimeError("pack projection mismatch")
        test("proof", 0, 0)
        raise SystemExit(0)
    for i in range(4):
        os.environ["XFS_READERS"] = "1" if i == 0 else "8"
        test("hundred", 100, i)
        for size in (1, 10, 1000):
            methods = ["full", "delta"] if i in (0, 3) else ["delta", "full"]
            outcomes = [test(mode, size, i) for mode in methods]
            if outcomes[0] != outcomes[1]:
                raise RuntimeError("non-equivalent exports")
    for owner in "ABC":
        test("export", 1, owner)
    test("proof", 0, 0)

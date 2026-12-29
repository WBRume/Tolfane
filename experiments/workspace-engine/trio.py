"""Replay the three captured files together with independent XFS output roots."""

import concurrent.futures
import hashlib
import json
import os
import shutil
import time

from xfs import BIN, ROOT, timed


def run(owner, idx, variant):
    folder = "view-" + owner
    start = time.monotonic()
    clone = timed(["cp", "-a", "--reflink=always", "base", folder], owner)
    result = timed([BIN, "trio", str(variant), owner + str(idx)], owner)
    elapsed = time.monotonic() - start
    digest = hashlib.sha256(
        (ROOT / "inputs" / (owner + ".ts")).read_bytes()
    ).hexdigest()
    if digest != result["file"]:
        raise RuntimeError("wrong owner")
    return {"owner": owner, "wall": elapsed, "clone": clone, "engine": result}


def main():
    assert ROOT.stat().st_uid == os.getuid() != 0
    os.environ["XFS_READERS"] = "4"
    for i, order in enumerate(((0, 1), (1, 0), (1, 0), (0, 1))):
        for kind in order:
            dirs = [ROOT / ("view-" + c) for c in "ABC"]
            assert all(not p.exists() and not p.is_symlink() for p in dirs)
            assert shutil.disk_usage(ROOT).free > 1.4 * 2**30
            load = os.getloadavg()
            t = time.monotonic()
            with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
                futures = [pool.submit(run, owner, i, kind) for owner in "ABC"]
                results = [f.result() for f in futures]
            print(
                json.dumps(
                    {
                        "round": i,
                        "mode": "pack" if kind else "full",
                        "tasks": results,
                        "batch": time.monotonic() - t,
                        "load": load,
                    }
                ),
                flush=True,
            )
            for p in dirs:
                assert p.resolve() == p and p.parent == ROOT and not p.is_symlink()
                shutil.rmtree(p)


if __name__ == "__main__":
    main()

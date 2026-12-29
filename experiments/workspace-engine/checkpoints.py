"""Recreate each of the first 100 checkpoint payloads on XFS. One view at a time."""

import hashlib
import json
import os
import resource
import shutil
import time
from pathlib import Path

from xfs import BIN, ROOT, timed

DOC = "packages/util/time/src/duration.ts"
VIEW = ROOT / "checkpoint"
OBJECTS = ROOT / "objects"


def digest(content):
    return hashlib.sha256(content).hexdigest()


def main():
    assert ROOT.stat().st_uid == os.getuid() != 0
    manifest = Path("inventory").read_bytes()
    original = json.loads(manifest)[DOC]
    base = (ROOT / "base" / DOC).read_bytes()
    assert digest(base) == original.split(":")[1]
    for i in range(100):
        assert shutil.disk_usage(ROOT).free > 1.4 * 2**30
        assert not VIEW.exists() and not VIEW.is_symlink()
        payload = base + f"\n// experiment 0-{i}\n".encode()
        key = digest(payload)
        body = json.dumps(
            [digest(manifest), {DOC: [original, key]}], separators=(",", ":")
        ).encode()
        assert (OBJECTS / digest(body)).read_bytes() == body
        assert (OBJECTS / key).read_bytes() == payload
        row = {"index": i, "id": digest(body), "load": os.getloadavg()}
        row["clone"] = timed(["cp", "-a", "--reflink=always", "base", str(VIEW)])
        begin = time.monotonic()
        target = VIEW / DOC
        assert target.resolve() == target and target.stat().st_nlink == 1
        assert target.read_bytes() == base
        temp = target.with_suffix(".cp-part")
        with temp.open("xb") as file:
            file.write(payload)
            file.flush()
            os.fchmod(file.fileno(), target.stat().st_mode & 0o777)
            os.fsync(file.fileno())
        temp.replace(target)
        fd = os.open(target.parent, os.O_RDONLY | os.O_DIRECTORY)
        os.fsync(fd)
        os.close(fd)
        row["write"] = time.monotonic() - begin
        begin = time.monotonic()
        assert target.read_bytes() == payload
        row["readback"] = time.monotonic() - begin
        assert (
            VIEW.resolve() == ROOT / "checkpoint"
            and VIEW.is_dir()
            and not VIEW.is_symlink()
        )
        begin = time.monotonic()
        shutil.rmtree(VIEW)
        row["reclaim"] = time.monotonic() - begin
        print(json.dumps(row), flush=True)
    cpu = resource.getrusage(resource.RUSAGE_SELF)
    print(
        json.dumps(
            {
                "parent_cpu": cpu.ru_utime + cpu.ru_stime,
                "rss_kb": cpu.ru_maxrss,
                "proof": timed([BIN, "proof", "0", "0"]),
            }
        ),
        flush=True,
    )


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("assertions required")
    main()

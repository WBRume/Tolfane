"""Windows only. Run in the lab directory against an isolated clone."""

import concurrent.futures
import hashlib
import json
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path

import psutil
import win32job as job

HEAD = "03f58a161d3cd92b21ef6e94d07ab741aeb1473f"
CORES = [0, 2, 4, 6]
EXE = Path("target/release/workspace-engine-lab.exe").resolve()
PAYLOAD = b"x" * 65536
stop = threading.Event()
duty = 0.5


def worker():
    while not stop.is_set():
        now = time.monotonic()
        limit = now + duty * 0.05
        while time.monotonic() < limit:
            hashlib.sha256(PAYLOAD).digest()
        stop.wait(max(0.001, now + 0.05 - time.monotonic()))


def monitor(samples):
    global duty
    while not stop.is_set():
        cores = psutil.cpu_percent(interval=0.5, percpu=True)
        whole = sum(cores) / len(cores)
        samples.append((whole, sum(cores[i] for i in CORES) / 4, duty))
        duty = 0.0 if whole > 85 else min(1.0, duty + 0.22)


def trial(root, mode, slot, golden, samples):
    # Block the launcher until it belongs to the job. Account for all Git workers.
    group = job.CreateJobObject(None, str(uuid.uuid4()))
    script = "import subprocess,sys;input();sys.exit(subprocess.call(sys.argv[1:]))"
    args = [sys.executable, "-c", script, str(EXE), mode, str(root), slot, HEAD, golden]
    proc = subprocess.Popen(args, stdin=-1, stdout=-1, stderr=-1)
    job.AssignProcessToJobObject(group, proc._handle)
    at = len(samples)
    start = time.perf_counter()
    raw, err = proc.communicate(b"go\n")
    wall = time.perf_counter() - start
    if proc.returncode:
        raise RuntimeError((mode, slot, raw, err))
    out = json.loads(raw)
    info = job.QueryInformationJobObject(
        group, job.JobObjectBasicAndIoAccountingInformation
    )
    deadline = time.monotonic() + 10
    while info["BasicInfo"]["ActiveProcesses"]:
        if time.monotonic() >= deadline:
            raise RuntimeError("job still active after exit: " + slot)
        time.sleep(0.01)
        info = job.QueryInformationJobObject(
            group, job.JobObjectBasicAndIoAccountingInformation
        )
    drained = time.perf_counter() - start - wall
    mem = job.QueryInformationJobObject(group, job.JobObjectExtendedLimitInformation)
    group.Close()
    cpu = info["BasicInfo"]
    assert cpu["ActiveProcesses"] == 0
    out.update(
        accounting_wait=drained,
        mode=mode,
        slot=slot,
        wall=wall,
        samples=samples[at:],
        cpu=(cpu["TotalUserTime"] + cpu["TotalKernelTime"]) / 10**7,
        processes=cpu["TotalProcesses"],
        peak_commit=mem["PeakJobMemoryUsed"],
        **info["IoInfo"],
    )
    return out


def main():
    root = Path(sys.argv[1]).resolve(strict=True)
    prefix, golden = sys.argv[2:4]
    concurrency = int(sys.argv[4]) if len(sys.argv) == 5 else 1
    assert concurrency in (1, 3)
    assert prefix.isalnum() and (root / "source/.git").is_dir()
    proc = psutil.Process()
    proc.nice(psutil.BELOW_NORMAL_PRIORITY_CLASS)
    proc.cpu_affinity(CORES)
    samples = []
    with (root / (prefix + ".jsonl")).open("x") as log:
        try:
            threading.Thread(target=monitor, args=(samples,), daemon=True).start()
            for _ in range(3):
                threading.Thread(target=worker, daemon=True).start()
            time.sleep(2)
            for i, order in enumerate(["git gix", "gix git", "gix git", "git gix"]):
                for mode in order.split() + ["claim"]:
                    slot = prefix + str(i) + ("a" if mode == "git" else "b")
                    keys = [slot] if concurrency == 1 else [slot + c for c in "ABC"]
                    before = time.perf_counter()
                    with concurrent.futures.ThreadPoolExecutor(
                        max_workers=concurrency
                    ) as pool:
                        results = [
                            pool.submit(trial, root, mode, key, golden, samples)
                            for key in keys
                        ]
                        rows = [future.result() for future in results]
                    wall = time.perf_counter() - before
                    for row in rows:
                        row.update(batch=wall, round=i, concurrency=concurrency)
                        print(json.dumps(row), file=log, flush=True)
                    print(slot, mode, wall, flush=True)
                    time.sleep(0.75)
        finally:
            stop.set()


if __name__ == "__main__":
    main()

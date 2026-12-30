"""Tests for scale_tools observe / replay / audit / summarize / cli.

Runs on Windows or Linux with only the Python standard library and a git
executable on PATH.  Linux-only data sources are injected as fake /proc and
/sys trees.
"""

from __future__ import annotations

import csv
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

try:  # imported as package scale_tools.test_...
    from .audit import audit_directory
    from .cli import build_parser, main as cli_main
    from .observe import CLK_TCK, evaluate_pressure, sample_once, run_observe
    from .replay import replay_patches
    from .summarize import (
        MATRIX_COLUMNS,
        compute_overlap_ms,
        compute_three_way_overlap_ms,
        summarize_run,
    )
except ImportError:  # imported as top-level module (pytest without package)
    from audit import audit_directory
    from cli import build_parser, main as cli_main
    from observe import CLK_TCK, evaluate_pressure, sample_once, run_observe
    from replay import replay_patches
    from summarize import (
        MATRIX_COLUMNS,
        compute_overlap_ms,
        compute_three_way_overlap_ms,
        summarize_run,
    )


EXPECTED_COLUMNS = [
    "build",
    "run_id",
    "scale",
    "visible_paths",
    "changed_paths",
    "tasks",
    "repeat",
    "cache",
    "provider",
    "trace_id",
    "init_to_session_ms",
    "submit_to_provider_ms",
    "first_read_ms",
    "first_write_ms",
    "first_text_ms",
    "connect_ms",
    "first_receive_ms",
    "discover_ms",
    "queue_ms",
    "adopt_ms",
    "ui_ms",
    "local_receive_ms",
    "total_ms",
    "git_top_level",
    "walk_entries",
    "layer_files",
    "bytes_read",
    "bytes_written",
    "cpu_s",
    "peak_rss_mib",
    "overlap_ms",
    "outcome",
    "evidence",
]


# ---------------------------------------------------------------------------
# git helpers for replay / audit tests
# ---------------------------------------------------------------------------


def _clean_env() -> dict[str, str]:
    env = os.environ.copy()
    for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"):
        env.pop(key, None)
    env.update(
        {
            "GIT_TERMINAL_PROMPT": "0",
            "LC_ALL": "C",
            "LANG": "C",
            "GIT_AUTHOR_NAME": "Scale QA",
            "GIT_AUTHOR_EMAIL": "scale-qa@example.test",
            "GIT_COMMITTER_NAME": "Scale QA",
            "GIT_COMMITTER_EMAIL": "scale-qa@example.test",
            "GIT_CONFIG_COUNT": "3",
            "GIT_CONFIG_KEY_0": "core.autocrlf",
            "GIT_CONFIG_VALUE_0": "false",
            "GIT_CONFIG_KEY_1": "commit.gpgsign",
            "GIT_CONFIG_VALUE_1": "false",
            "GIT_CONFIG_KEY_2": "core.filemode",
            "GIT_CONFIG_VALUE_2": "false",
        }
    )
    return env


def _git(cwd: Path, *args: str, input_bytes: bytes | None = None) -> bytes:
    cp = subprocess.run(
        ["git", *args],
        cwd=str(cwd),
        env=_clean_env(),
        input=input_bytes,
        capture_output=True,
        check=False,
    )
    assert cp.returncode == 0, f"git {' '.join(args)} failed: {cp.stderr.decode('utf-8', 'replace')}"
    return cp.stdout


def _init_work_repo(tmp_path: Path) -> tuple[Path, str]:
    work = tmp_path / "work"
    work.mkdir(parents=True, exist_ok=True)
    _git(work, "init", "-q", "-b", "main")
    (work / "base.txt").write_bytes(b"line one\nline two\nline three\n")
    _git(work, "add", "base.txt")
    _git(work, "commit", "-q", "-m", "base")
    base = _git(work, "rev-parse", "HEAD").decode().strip()
    return work, base


def _clone_bare(tmp_path: Path, work: Path, name: str = "repo.git") -> Path:
    bare = tmp_path / name
    if bare.exists():
        shutil.rmtree(bare)
    _git(tmp_path, "clone", "-q", "--bare", str(work), str(bare))
    return bare


def _commit_and_diff(
    work: Path,
    branch: str,
    start: str,
    files: dict[str, bytes | None],
    *,
    diff_from: str | None = None,
    patch_path: Path | None = None,
) -> dict:
    _git(work, "checkout", "-q", "-B", branch, start)
    for rel, content in files.items():
        target = work / rel
        if content is None:
            if target.exists():
                _git(work, "rm", "-q", rel)
            continue
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content)
        _git(work, "add", rel)
    _git(work, "commit", "-q", "-m", branch)
    commit = _git(work, "rev-parse", "HEAD").decode().strip()
    tree = _git(work, "rev-parse", f"{commit}^{{tree}}").decode().strip()
    diff = _git(work, "diff", "--binary", diff_from or start, commit)
    sha = hashlib.sha256(diff).hexdigest()
    if patch_path is not None:
        patch_path.write_bytes(diff)
    return {"commit": commit, "tree": tree, "sha256": sha, "patch": diff}


def _patch_desc(name: str, patch_path: Path, sha: str, *, tree: str | None = None, paths: list[str] | None = None) -> dict:
    desc: dict = {"name": name, "patch_path": str(patch_path), "expected_sha256": sha}
    if paths is not None:
        desc["expected_paths"] = paths
    if tree is not None:
        desc["expected_tree"] = tree
    return desc


# ---------------------------------------------------------------------------
# observe tests
# ---------------------------------------------------------------------------


def _mem_sample(ts: float, avail_mib: float, swap_used_mib: float = 0.0) -> dict:
    return {
        "ts": ts,
        "memory": {
            "mem_available_mib": avail_mib,
            "swap_used_mib": swap_used_mib,
        },
        "filesystem": {"avail_gib": 50.0, "mount_path": "/data/traceforge"},
    }


def test_evaluate_pressure_memory_sustain_boundaries():
    # Exactly at floor is not below the floor.
    at_floor = [_mem_sample(float(t), 512.0) for t in range(0, 15)]
    assert evaluate_pressure(at_floor, mem_floor_mib=512, mem_sustain_s=10) == []

    # 9 seconds below (ts 0..9) is not sustained long enough.
    short = [_mem_sample(float(t), 500.0) for t in range(0, 10)]
    assert evaluate_pressure(short, mem_floor_mib=512, mem_sustain_s=10) == []

    # 10 seconds below (ts 0..10) triggers exactly at the boundary.
    sustained = [_mem_sample(float(t), 500.0) for t in range(0, 11)]
    alerts = evaluate_pressure(sustained, mem_floor_mib=512, mem_sustain_s=10)
    assert [a["kind"] for a in alerts] == ["mem_avail_low"]
    alert = alerts[0]
    assert alert["duration_s"] == 10.0
    assert alert["value_mib"] == 500.0
    assert alert["threshold_mib"] == 512
    assert alert["sample_count"] == 11

    # Two separate 6-second and 9-second dips must not be combined.
    interrupted = (
        [_mem_sample(float(t), 400.0) for t in range(0, 7)]
        + [_mem_sample(7.0, 900.0)]
        + [_mem_sample(float(t), 400.0) for t in range(8, 18)]
    )
    assert evaluate_pressure(interrupted, mem_floor_mib=512, mem_sustain_s=10) == []

    # Non-contiguous timestamps via utc timestamps also work.
    utc_samples = [
        {"utc": "2026-01-01T00:00:00+00:00", "memory": {"mem_available_mib": 100.0}},
        {"utc": "2026-01-01T00:00:05+00:00", "memory": {"mem_available_mib": 100.0}},
        {"utc": "2026-01-01T00:00:10+00:00", "memory": {"mem_available_mib": 100.0}},
    ]
    utc_alerts = evaluate_pressure(utc_samples)
    assert [a["kind"] for a in utc_alerts] == ["mem_avail_low"]


def test_evaluate_pressure_swap_and_disk_boundaries():
    # Rapid swap growth: 300 MiB inside 20 s triggers.
    rapid = [
        _mem_sample(0.0, 4096.0, 100.0),
        _mem_sample(10.0, 4096.0, 200.0),
        _mem_sample(20.0, 4096.0, 400.0),
    ]
    alerts = evaluate_pressure(rapid)
    assert [a["kind"] for a in alerts] == ["swap_growth"]
    swap = alerts[0]
    assert swap["delta_mib"] == 300.0
    assert swap["duration_s"] == 20.0
    assert swap["rate_mib_s"] == 15.0
    assert swap["threshold_mib"] == 256.0

    # 255.9 MiB just below threshold, 256 MiB inside 60 s just at threshold.
    below = [
        _mem_sample(0.0, 4096.0, 10.0),
        _mem_sample(60.0, 4096.0, 265.9),
    ]
    assert evaluate_pressure(below) == []
    at_threshold = [
        _mem_sample(0.0, 4096.0, 10.0),
        _mem_sample(60.0, 4096.0, 266.0),
    ]
    threshold_alerts = evaluate_pressure(at_threshold)
    assert [a["kind"] for a in threshold_alerts] == ["swap_growth"]
    assert threshold_alerts[0]["delta_mib"] == 256.0

    # Slow growth across 30-minute windows is not rapid.
    slow = [_mem_sample(float(t), 4096.0, float(t) / 30.0) for t in range(0, 3601, 30)]
    assert evaluate_pressure(slow) == []

    # Disk floor: 2.0 GiB exactly passes; 1.999 GiB alerts.
    disk_ok = [{"ts": 0.0, "memory": {"mem_available_mib": 4096, "swap_used_mib": 0}, "filesystem": {"avail_gib": 2.0, "mount_path": "/data/traceforge"}}]
    assert evaluate_pressure(disk_ok, disk_floor_gib=2.0) == []
    disk_low = [
        {"ts": 0.0, "memory": {"mem_available_mib": 4096, "swap_used_mib": 0}, "filesystem": {"avail_gib": 50.0, "mount_path": "/data/traceforge"}},
        {"ts": 2.0, "memory": {"mem_available_mib": 4096, "swap_used_mib": 0}, "filesystem": {"avail_gib": 1.999, "mount_path": "/data/traceforge"}},
        {"ts": 4.0, "memory": {"mem_available_mib": 4096, "swap_used_mib": 0}, "filesystem": {"avail_gib": 1.5, "mount_path": "/data/traceforge"}},
    ]
    disk_alerts = evaluate_pressure(disk_low, disk_floor_gib=2.0)
    assert [a["kind"] for a in disk_alerts] == ["disk_avail_low"]
    assert disk_alerts[0]["avail_gib"] == 1.5
    assert disk_alerts[0]["threshold_gib"] == 2.0
    assert disk_alerts[0]["mount_path"] == "/data/traceforge"

    # Combined memory + disk (mem ts 0..10 low) returns both alerts.
    both = [_mem_sample(float(t), 100.0, 0.0) for t in range(0, 11)]
    for sample in both:
        sample["filesystem"]["avail_gib"] = 0.5
    kinds = [a["kind"] for a in evaluate_pressure(both)]
    assert kinds == ["mem_avail_low", "disk_avail_low"]


def _fake_pid_stat(pid: int, comm: str, ppid: int, utime: int, stime: int, rss_pages: int = 100) -> str:
    fields = [
        "S", str(ppid), "0", "0", "0", "0", "0", "0", "0", "0", "0",
        str(utime), str(stime), "0", "0", "20", "0", "1", "0", "1000", "1024", str(rss_pages),
    ]
    return f"{pid} ({comm}) " + " ".join(fields) + "\n"


def _build_fake_linux_tree(root: Path) -> tuple[Path, Path]:
    proc = root / "proc"
    sys_root = root / "sys"
    (proc).mkdir(parents=True)
    (sys_root / "block" / "nvme0n1" / "nvme0n1p2").mkdir(parents=True)
    (sys_root / "block" / "sdb" / "sdb1").mkdir(parents=True)

    (sys_root / "block" / "nvme0n1" / "dev").write_text("259:0\n", encoding="utf-8")
    (sys_root / "block" / "nvme0n1" / "nvme0n1p2" / "dev").write_text("259:2\n", encoding="utf-8")
    (sys_root / "block" / "nvme0n1" / "nvme0n1p2" / "partition").write_text("2\n", encoding="utf-8")
    (sys_root / "block" / "sdb" / "dev").write_text("8:16\n", encoding="utf-8")
    (sys_root / "block" / "sdb" / "sdb1" / "dev").write_text("8:17\n", encoding="utf-8")
    (sys_root / "block" / "sdb" / "sdb1" / "partition").write_text("1\n", encoding="utf-8")

    (proc / "mounts").write_text(
        "/dev/nvme0n1p2 / xfs rw,relatime 0 0\n"
        "/dev/sdb1 /data/traceforge xfs rw,noatime 0 0\n"
        "tmpfs /run tmpfs rw,nosuid 0 0\n",
        encoding="utf-8",
    )
    (proc / "stat").write_text(
        "cpu  100 0 50 800 20 0 5 0 0 0\n"
        "cpu0 50 0 25 400 10 0 2 0 0 0\n"
        "ctxt 1234\n"
        "btime 1700000000\n"
        "processes 99\n"
        "procs_running 2\n"
        "procs_blocked 1\n",
        encoding="utf-8",
    )
    (proc / "meminfo").write_text(
        "MemTotal:        8388608 kB\n"
        "MemFree:         1048576 kB\n"
        "MemAvailable:    2097152 kB\n"
        "Buffers:          102400 kB\n"
        "Cached:           409600 kB\n"
        "SwapTotal:       2097152 kB\n"
        "SwapFree:        1048576 kB\n",
        encoding="utf-8",
    )
    (proc / "diskstats").write_text(
        " 259       0 nvme0n1 100 0 4000 25 100 0 4000 25 0 50 50\n"
        " 259       2 nvme0n1p2 50 0 2000 10 50 0 2000 10 0 20 20\n"
        "   8      16 sdb 100 0 8192 50 200 0 16384 100 0 150 250\n"
        "   8      17 sdb1 10 0 2048 5 20 0 4096 10 0 15 25\n",
        encoding="utf-8",
    )
    (proc / "loadavg").write_text("0.50 0.40 0.30 2/345 6789\n", encoding="utf-8")

    # systemd unit traceforge-views: main pid 100 with child 101
    for pid, comm, ppid, utime, stime, rss_kb in (
        (100, "views", 1, 100, 25, 102400),
        (101, "views-worker", 100, 50, 25, 51200),
    ):
        pid_dir = proc / str(pid) / "task" / str(pid)
        pid_dir.mkdir(parents=True)
        (proc / str(pid) / "stat").write_text(
            _fake_pid_stat(pid, comm, ppid, utime, stime, rss_pages=rss_kb // 4),
            encoding="utf-8",
        )
        (proc / str(pid) / "status").write_text(
            f"Name:\t{comm}\nVmRSS:\t{rss_kb:6d} kB\nThreads:\t4\n",
            encoding="utf-8",
        )
        (pid_dir / "children").write_text("", encoding="utf-8")
    (proc / "100" / "task" / "100" / "children").write_text("101 \n", encoding="utf-8")

    # container tolfane-api: main pid 200
    (proc / "200" / "task" / "200").mkdir(parents=True)
    (proc / "200" / "stat").write_text(_fake_pid_stat(200, "api", 1, 300, 0), encoding="utf-8")
    (proc / "200" / "status").write_text("Name:\tapi\nVmRSS:\t 204800 kB\nThreads:\t8\n", encoding="utf-8")
    (proc / "200" / "task" / "200" / "children").write_text("", encoding="utf-8")
    return proc, sys_root


def _fake_runner(argv, timeout=5.0):
    argv = list(argv)
    if argv[0] == "systemctl":
        unit = argv[2]
        if unit == "traceforge-views":
            return (
                0,
                "ActiveState=active\nSubState=running\nMainPID=100\nUser=traceforge\n"
                "FragmentPath=/etc/systemd/system/traceforge-views.service\n",
                "",
            )
        return (0, "ActiveState=inactive\nSubState=dead\nMainPID=0\nUser=\nFragmentPath=\n", "")
    if argv[0] == "docker":
        name = argv[-1]
        if name == "tolfane-api":
            return (0, "200|true|tolfane/api:test\n", "")
        return (1, "", f"No such container: {name}\n")
    return (127, "", f"unexpected command: {argv}")


def _fake_statvfs(_path: str):
    # 10 GiB total, 500000 * 4096 available (1.9073 GiB), inode counts.
    return os.statvfs_result((4096, 4096, 2621440, 524288, 500000, 100000, 90000, 89000, 0, 255))


def test_sample_once_resolves_mount_device_from_proc_and_sys(tmp_path):
    proc, sys_root = _build_fake_linux_tree(tmp_path)
    sample = sample_once(
        "/data/traceforge",
        units=("traceforge-views", "traceforge-workspace-agent"),
        containers=("tolfane-api",),
        proc_root=proc,
        sys_root=sys_root,
        statvfs_fn=_fake_statvfs,
        runner=_fake_runner,
    )

    # Mount chosen by longest prefix, backing device resolved dynamically (not vda).
    mount = sample["mount"]
    assert mount["mountpoint"] == "/data/traceforge"
    assert mount["source"] == "/dev/sdb1"
    assert mount["fstype"] == "xfs"
    assert mount["device"] == "sdb1"
    assert mount["disk"] == "sdb"
    assert mount["partition"] == "sdb1"
    assert mount["major_minor"] == "8:17"
    assert mount["disk_major_minor"] == "8:16"

    disk = sample["diskstats"]
    assert disk["name"] == "sdb1"
    assert disk["is_parent"] is False
    assert disk["sectors_read"] == 2048
    assert disk["read_mib"] == 1.0
    assert disk["sectors_written"] == 4096
    assert disk["write_mib"] == 2.0
    assert disk["io_ms"] == 15

    cpu = sample["cpu"]
    assert cpu["total_jiffies"] == 975
    assert cpu["busy_jiffies"] == 155
    assert cpu["idle_jiffies"] == 820
    assert cpu["iowait_jiffies"] == 20
    assert cpu["ctxt"] == 1234
    assert cpu["procs_running"] == 2
    assert cpu["procs_blocked"] == 1

    memory = sample["memory"]
    assert memory["mem_total_mib"] == 8192.0
    assert memory["mem_available_mib"] == 2048.0
    assert memory["swap_total_mib"] == 2048.0
    assert memory["swap_used_mib"] == 1024.0

    loadavg = sample["loadavg"]
    assert loadavg == {"load1": 0.5, "load5": 0.4, "load15": 0.3, "running": 2, "total": 345, "last_pid": 6789}

    fs = sample["filesystem"]
    assert fs["mount_path"] == "/data/traceforge"
    assert fs["total_gib"] == 10.0
    assert fs["avail_gib"] == round(500000 * 4096 / (1024**3), 4)
    assert fs["inodes_total"] == 100000
    assert fs["inodes_free"] == 90000

    views = sample["units"]["traceforge-views"]
    assert views["available"] is True
    assert views["active_state"] == "active"
    assert views["main_pid"] == 100
    assert views["main_pid_exists"] is True
    assert views["pids"] == [100, 101]
    assert views["process_count"] == 2
    assert views["rss_mib"] == 150.0
    assert views["cpu_s"] == round(200 / CLK_TCK, 3)

    # Missing systemctl unit is gracefully reported, not raised.
    agent = sample["units"]["traceforge-workspace-agent"]
    assert agent["available"] is True
    assert agent["active_state"] == "inactive"
    assert agent["main_pid"] == 0
    assert agent["pids"] == []

    api = sample["containers"]["tolfane-api"]
    assert api["available"] is True
    assert api["running"] is True
    assert api["image"] == "tolfane/api:test"
    assert api["main_pid"] == 200
    assert api["pids"] == [200]
    assert api["rss_mib"] == 200.0
    assert api["cpu_s"] == round(300 / CLK_TCK, 3)

    assert isinstance(sample["ts"], float)
    assert sample["errors"] == []

    # A path under "/" resolves the nvme partition and its parent disk.
    root_sample = sample_once(
        "/opt/traceforge-deploy",
        units=(),
        containers=(),
        proc_root=proc,
        sys_root=sys_root,
        statvfs_fn=_fake_statvfs,
        runner=_fake_runner,
    )
    assert root_sample["mount"]["mountpoint"] == "/"
    assert root_sample["mount"]["device"] == "nvme0n1p2"
    assert root_sample["mount"]["disk"] == "nvme0n1"
    assert root_sample["diskstats"]["name"] == "nvme0n1p2"

    # A runner that fails is also handled gracefully.
    failing = sample_once(
        "/data/traceforge",
        units=("traceforge-views",),
        containers=("missing-container",),
        proc_root=proc,
        sys_root=sys_root,
        statvfs_fn=_fake_statvfs,
        runner=lambda argv, timeout=5.0: (1, "", "boom"),
    )
    assert failing["units"]["traceforge-views"]["available"] is False
    assert "boom" in failing["units"]["traceforge-views"]["error"]
    assert failing["containers"]["missing-container"]["available"] is False


def test_run_observe_graceful_stop_file_and_max_seconds(tmp_path):
    proc, sys_root = _build_fake_linux_tree(tmp_path)

    # Stop file present before start: zero samples, clean exit.
    stop_file = tmp_path / "STOP"
    stop_file.write_text("stop\n", encoding="utf-8")
    out_stop = tmp_path / "stop_run" / "resources.jsonl"
    result = run_observe(
        out_path=out_stop,
        stop_file=stop_file,
        interval=0.01,
        max_seconds=5,
        units=(),
        containers=(),
        proc_root=proc,
        sys_root=sys_root,
        statvfs_fn=_fake_statvfs,
        runner=_fake_runner,
    )
    assert result["stopped_by"] == "stop_file"
    assert result["samples"] == 0
    assert out_stop.exists()
    assert (out_stop.parent / "alerts.jsonl").exists()

    # max-seconds exits on its own after collecting at least one cross-platform sample.
    out_max = tmp_path / "max_run" / "resources.jsonl"
    result_max = run_observe(
        out_path=out_max,
        interval=0.01,
        max_seconds=0.005,
        units=(),
        containers=(),
        proc_root=proc,
        sys_root=sys_root,
        statvfs_fn=_fake_statvfs,
        runner=_fake_runner,
    )
    assert result_max["stopped_by"] == "max_seconds"
    assert result_max["samples"] >= 1
    lines = [json.loads(line) for line in out_max.read_text(encoding="utf-8").splitlines() if line.strip()]
    assert len(lines) == result_max["samples"]
    assert lines[0]["meta"]["interval_s"] == 0.01
    assert lines[0]["mount"]["device"] == "sdb1"
    # 1.9073 GiB available is below the default 2.0 GiB floor.
    assert [a["kind"] for a in result_max["alerts"]] == ["disk_avail_low"]
    alert_lines = [
        json.loads(line)
        for line in (out_max.parent / "alerts.jsonl").read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    assert [a["kind"] for a in alert_lines] == ["disk_avail_low"]

    # Stop file created during the wait loop: one sample then clean stop_file exit.
    late_stop = tmp_path / "LATE_STOP"
    out_late = tmp_path / "late_run" / "resources.jsonl"
    created = {"done": False}

    def fake_sleep(_seconds: float) -> None:
        if not created["done"]:
            created["done"] = True
            late_stop.write_text("stop\n", encoding="utf-8")

    result_late = run_observe(
        out_path=out_late,
        stop_file=late_stop,
        interval=0.05,
        max_seconds=10,
        units=(),
        containers=(),
        proc_root=proc,
        sys_root=sys_root,
        statvfs_fn=_fake_statvfs,
        runner=_fake_runner,
        sleep=fake_sleep,
    )
    assert result_late["stopped_by"] == "stop_file"
    assert result_late["samples"] == 1


# ---------------------------------------------------------------------------
# replay tests
# ---------------------------------------------------------------------------


def test_replay_single_patch_and_cli_manifest(tmp_path):
    work, base = _init_work_repo(tmp_path)
    patch_path = tmp_path / "p1.patch"
    one = _commit_and_diff(work, "task1", base, {"p1.txt": b"one\n"}, diff_from=base, patch_path=patch_path)
    bare = _clone_bare(tmp_path, work)
    desc = _patch_desc("p1", patch_path, one["sha256"], tree=one["tree"], paths=["p1.txt"])

    out_path = tmp_path / "replay.jsonl"
    results = replay_patches(bare, base, [desc], out_path=out_path)
    assert len(results) == 1
    record = results[0]
    assert record["ok"] is True
    assert record["status"] == "ok"
    assert record["kind"] == "single"
    assert record["order"] == ["p1"]
    assert record["base_tree"] == _git(work, "rev-parse", f"{base}^{{tree}}").decode().strip()
    assert record["tree"] == one["tree"]
    assert record["applied"] == ["p1"]
    assert record["steps"][0]["changed_paths"] == ["p1.txt"]
    assert record["steps"][0]["unexpected_paths"] == []
    assert record["steps"][0]["missing_expected_paths"] == []
    assert record["standalone"]["p1"]["ok"] is True
    assert record["unexpected_paths"] == []
    persisted = [json.loads(line) for line in out_path.read_text(encoding="utf-8").splitlines() if line.strip()]
    assert len(persisted) == 1
    assert persisted[0]["tree"] == one["tree"]

    # CLI manifest path writes replay.jsonl and tags records with case_id.
    manifest = tmp_path / "manifest.json"
    manifest.write_text(
        json.dumps(
            {
                "bare": str(bare),
                "base_sha": base,
                "patches": [desc],
                "orders": [["p1"]],
            }
        ),
        encoding="utf-8",
    )
    cli_out = tmp_path / "cli_replay.jsonl"
    rc = cli_main(
        [
            "replay",
            "--manifest",
            str(manifest),
            "--out",
            str(cli_out),
            "--case-id",
            "case-1",
            "--trace-id",
            "trace-1",
        ]
    )
    assert rc == 0
    cli_records = [json.loads(line) for line in cli_out.read_text(encoding="utf-8").splitlines() if line.strip()]
    assert len(cli_records) == 1
    assert cli_records[0]["case_id"] == "case-1"
    assert cli_records[0]["trace_id"] == "trace-1"
    assert cli_records[0]["tree"] == one["tree"]


def test_replay_three_patches_six_permutations(tmp_path):
    work, base = _init_work_repo(tmp_path)
    descs = []
    for idx in (1, 2, 3):
        patch_path = tmp_path / f"p{idx}.patch"
        change = _commit_and_diff(
            work,
            f"task{idx}",
            base,
            {f"file{idx}.txt": f"content {idx}\n".encode("utf-8")},
            diff_from=base,
            patch_path=patch_path,
        )
        descs.append(
            _patch_desc(f"p{idx}", patch_path, change["sha256"], tree=change["tree"], paths=[f"file{idx}.txt"])
        )
    combined = _commit_and_diff(
        work,
        "all-three",
        base,
        {f"file{idx}.txt": f"content {idx}\n".encode("utf-8") for idx in (1, 2, 3)},
        diff_from=base,
    )
    bare = _clone_bare(tmp_path, work)

    results = replay_patches(
        bare,
        base,
        descs,
        permutations=True,
        expected_final_tree=combined["tree"],
    )
    assert len(results) == 6
    orders = {tuple(record["order"]) for record in results}
    assert orders == {
        ("p1", "p2", "p3"),
        ("p1", "p3", "p2"),
        ("p2", "p1", "p3"),
        ("p2", "p3", "p1"),
        ("p3", "p1", "p2"),
        ("p3", "p2", "p1"),
    }
    for record in results:
        assert record["ok"] is True, record
        assert record["status"] == "ok"
        assert record["kind"] == "permutation"
        assert record["expect_failure"] is False
        assert record["tree"] == combined["tree"]
        assert record["applied"] == record["order"]
        assert record["standalone"][record["order"][0]]["ok"] is True
        # Each patch must have changed exactly its own file at its step.
        for step in record["steps"]:
            assert step["changed_paths"] == [f"file{step['patch'][1:]}.txt"]
            assert step["unexpected_paths"] == []
        assert sorted(name for step in record["steps"] for name in step["changed_paths"]) == [
            "file1.txt",
            "file2.txt",
            "file3.txt",
        ]


def test_replay_rejects_unexpected_paths_and_wrong_sha_and_tree(tmp_path):
    work, base = _init_work_repo(tmp_path)
    dirty_path = tmp_path / "dirty.patch"
    dirty = _commit_and_diff(
        work,
        "dirty",
        base,
        {"a.txt": b"a\n", "extra.txt": b"polluted\n"},
        diff_from=base,
        patch_path=dirty_path,
    )
    bare = _clone_bare(tmp_path, work)

    # Pollution: extra.txt is not in expected_paths.
    pollution = replay_patches(
        bare,
        base,
        [_patch_desc("dirty", dirty_path, dirty["sha256"], tree=dirty["tree"], paths=["a.txt"])],
    )
    record = pollution[0]
    assert record["ok"] is False
    assert record["status"] == "unexpected_paths"
    assert record["unexpected_paths"] == ["extra.txt"]
    assert record["missing_expected_paths"] == []
    assert record["steps"][0]["changed_paths"] == ["a.txt", "extra.txt"]
    assert record["tree"] == dirty["tree"]

    # Missing expected path is also rejected.
    missing = replay_patches(
        bare,
        base,
        [_patch_desc("dirty", dirty_path, dirty["sha256"], paths=["a.txt", "extra.txt", "never.txt"])],
    )
    assert missing[0]["ok"] is False
    assert missing[0]["status"] == "missing_expected_paths"
    assert missing[0]["missing_expected_paths"] == ["never.txt"]

    # Wrong expected SHA-256: rejected before touching the index.
    bad_sha = _patch_desc("dirty", dirty_path, "0" * 64)
    wrong_sha = replay_patches(bare, base, [bad_sha])
    rec_sha = wrong_sha[0]
    assert rec_sha["ok"] is False
    assert rec_sha["status"] == "sha256_mismatch"
    assert rec_sha["expected_sha256"] == "0" * 64
    assert rec_sha["actual_sha256"] == dirty["sha256"]
    assert rec_sha["applied"] == []
    assert rec_sha["tree"] == _git(work, "rev-parse", f"{base}^{{tree}}").decode().strip()

    # Wrong expected tree: standalone tree check rejects it.
    wrong_tree = replay_patches(
        bare,
        base,
        [_patch_desc("dirty", dirty_path, dirty["sha256"], tree="f" * 40, paths=["a.txt", "extra.txt"])],
    )
    rec_tree = wrong_tree[0]
    assert rec_tree["ok"] is False
    assert rec_tree["status"] == "tree_mismatch"
    assert rec_tree["expected_tree"] == "f" * 40
    assert rec_tree["observed_tree"] == dirty["tree"]
    assert rec_tree["tree"] == dirty["tree"]

    # Missing patch file.
    missing_file = replay_patches(bare, base, [_patch_desc("nope", tmp_path / "absent.patch", "1" * 64)])
    assert missing_file[0]["ok"] is False
    assert missing_file[0]["status"] == "patch_missing"


def test_replay_conflict_between_competing_patches(tmp_path):
    work, base = _init_work_repo(tmp_path)
    patch_a = tmp_path / "a.patch"
    patch_b = tmp_path / "b.patch"
    a = _commit_and_diff(
        work, "branch-a", base, {"base.txt": b"line one\nLINE TWO A\nline three\n"}, diff_from=base, patch_path=patch_a
    )
    b = _commit_and_diff(
        work, "branch-b", base, {"base.txt": b"line one\nLINE TWO B\nline three\n"}, diff_from=base, patch_path=patch_b
    )
    bare = _clone_bare(tmp_path, work)
    descs = [
        _patch_desc("a", patch_a, a["sha256"], tree=a["tree"], paths=["base.txt"]),
        _patch_desc("b", patch_b, b["sha256"], tree=b["tree"], paths=["base.txt"]),
    ]
    results = replay_patches(bare, base, descs, orders=[["a", "b"], ["b", "a"]])
    assert len(results) == 2
    for record in results:
        assert record["ok"] is False
        assert record["status"] == "conflict"
        assert record["failed_patch"] == record["order"][1]
        assert record["step"] == 2
        assert record["applied"] == [record["order"][0]]
        first = "a" if record["order"][0] == "a" else "b"
        assert record["tree"] == (a["tree"] if first == "a" else b["tree"])
        assert record["error"]
        assert record["stderr"]
        assert record["steps"][-1]["ok"] is False

    # same conflict in reverse order
    direct = replay_patches(bare, base, descs, orders=[["b", "a"]])
    assert direct[0]["status"] == "conflict"
    assert direct[0]["failed_patch"] == "a"


def test_replay_allowed_and_forbidden_dependency_orders(tmp_path):
    work, base = _init_work_repo(tmp_path)
    p1_path = tmp_path / "dep1.patch"
    p2_path = tmp_path / "dep2.patch"
    dep1 = _commit_and_diff(work, "dep1", base, {"lib.py": b"def value():\n    return 1\n"}, diff_from=base, patch_path=p1_path)
    dep2 = _commit_and_diff(
        work,
        "dep2",
        dep1["commit"],
        {"lib.py": b"def value():\n    return 2\n"},
        diff_from=dep1["commit"],
        patch_path=p2_path,
    )
    bare = _clone_bare(tmp_path, work)
    descs = [
        _patch_desc("dep1", p1_path, dep1["sha256"], tree=dep1["tree"], paths=["lib.py"]),
        # dep2 is only meaningful after dep1, so it has no standalone expected_tree.
        _patch_desc("dep2", p2_path, dep2["sha256"], paths=["lib.py"]),
    ]

    results = replay_patches(
        bare,
        base,
        descs,
        orders=[["dep1", "dep2"]],
        forbidden_orders=[["dep2", "dep1"]],
    )
    assert len(results) == 2
    allowed = next(r for r in results if r["order"] == ["dep1", "dep2"])
    assert allowed["ok"] is True
    assert allowed["status"] == "ok"
    assert allowed["kind"] == "order"
    assert allowed["expect_failure"] is False
    assert allowed["tree"] == dep2["tree"]
    assert allowed["applied"] == ["dep1", "dep2"]
    assert allowed["steps"][1]["changed_paths"] == ["lib.py"]

    forbidden = next(r for r in results if r["order"] == ["dep2", "dep1"])
    assert forbidden["ok"] is True  # the expected rejection occurred
    assert forbidden["expect_failure"] is True
    assert forbidden["kind"] == "forbidden"
    assert forbidden["status"] == "forbidden_order_rejected"
    assert forbidden["reason"] == "conflict"
    assert forbidden["failed_patch"] == "dep2"
    assert forbidden["step"] == 1
    assert forbidden["applied"] == []
    assert forbidden["tree"] == allowed["base_tree"]

    # Without the forbidden expectation the same order is a normal conflict failure.
    plain = replay_patches(bare, base, descs, permutations=True)
    assert len(plain) == 2
    by_order = {tuple(r["order"]): r for r in plain}
    assert by_order[("dep1", "dep2")]["ok"] is True
    assert by_order[("dep2", "dep1")]["ok"] is False
    assert by_order[("dep2", "dep1")]["status"] == "conflict"
    assert by_order[("dep2", "dep1")]["expect_failure"] is False

    # A "forbidden" order that applies cleanly must be reported as a failure.
    applied_forbidden = replay_patches(
        bare,
        base,
        [descs[0]],
        forbidden_orders=[["dep1"]],
    )
    by_order = {tuple(r["order"]): r for r in applied_forbidden}
    # Default singles [dep1] and forbidden [dep1] refer to the same order: forbidden wins.
    rec = by_order[("dep1",)]
    assert rec["expect_failure"] is True
    assert rec["kind"] == "forbidden"
    assert rec["ok"] is False
    assert rec["status"] == "forbidden_order_applied"
    assert rec["tree"] == dep1["tree"]


def test_replay_forbidden_order_reporting_and_input_errors(tmp_path):
    work, base = _init_work_repo(tmp_path)
    patches = []
    for idx in (1, 2):
        pp = tmp_path / f"p{idx}.patch"
        change = _commit_and_diff(
            work, f"t{idx}", base, {f"f{idx}.txt": f"{idx}\n".encode()}, diff_from=base, patch_path=pp
        )
        patches.append(_patch_desc(f"p{idx}", pp, change["sha256"], paths=[f"f{idx}.txt"]))
    bare = _clone_bare(tmp_path, work)

    results = replay_patches(bare, base, patches, forbidden_orders=[["p1", "p2"]])
    by_order = {tuple(r["order"]): r for r in results}
    assert by_order[("p1",)]["ok"] is True
    assert by_order[("p2",)]["ok"] is True
    assert by_order[("p1", "p2")]["ok"] is False
    assert by_order[("p1", "p2")]["status"] == "forbidden_order_applied"

    # Missing base commit yields a single error record, not an exception.
    bad_base = replay_patches(bare, "0" * 40, patches)
    assert len(bad_base) == 1
    assert bad_base[0]["ok"] is False
    assert bad_base[0]["status"] == "base_missing"

    # Duplicate names are rejected.
    dup = replay_patches(bare, base, [patches[0], patches[0]])
    assert len(dup) == 1
    assert dup[0]["ok"] is False
    assert dup[0]["status"] == "duplicate_patch_name"

    # Order referencing an unknown patch fails cleanly.
    unknown = replay_patches(bare, base, patches, orders=[["p1", "ghost"]])
    assert unknown[0]["ok"] is False
    assert unknown[0]["status"] == "missing_patch"
    assert unknown[0]["failed_patch"] == "ghost"
    assert unknown[0]["applied"] == ["p1"]


# ---------------------------------------------------------------------------
# audit tests
# ---------------------------------------------------------------------------


def _write_tree(dst: Path, files: dict[str, bytes]) -> None:
    for rel, data in files.items():
        target = dst / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)


def _audit_fixture(tmp_path: Path, *, with_exec: bool = False, name: str = "audit") -> tuple[Path, str, Path, dict[str, bytes]]:
    work, base = _init_work_repo(tmp_path)
    files: dict[str, bytes] = {
        "src/app.py": b"print('hello')\n",
        "src/util.py": b"def add(a, b):\n    return a + b\n",
        "docs/readme.md": b"# Readme\n",
    }
    if with_exec:
        files["tools/run.dat"] = b"#!/bin/sh\necho ok\n"
    _write_tree(work, files)
    _git(work, "add", *files.keys())
    if with_exec:
        _git(work, "update-index", "--chmod=+x", "tools/run.dat")
    _git(work, "commit", "-q", "-m", f"{name} tree")
    commit = _git(work, "rev-parse", "HEAD").decode().strip()
    bare = _clone_bare(tmp_path, work, name=f"{name}.git")
    actual = tmp_path / f"{name}-actual"
    actual.mkdir()
    actual_files = {"base.txt": (work / "base.txt").read_bytes(), **files}
    _write_tree(actual, actual_files)
    return bare, commit, actual, actual_files


def test_audit_pass_and_ignored_prefixes(tmp_path):
    bare, commit, actual, files = _audit_fixture(tmp_path)
    # Ignored workspace metadata should not count as extra files.
    (actual / ".git").mkdir()
    (actual / ".git" / "config").write_text("[core]\n", encoding="utf-8")
    (actual / ".workspace-meta").mkdir()
    (actual / ".workspace-meta" / "state.json").write_text("{}\n", encoding="utf-8")

    result = audit_directory(bare, commit, actual)
    assert result["ok"] is True, result
    assert result["status"] == "ok"
    assert result["expected_count"] == len(files) == 4
    assert result["actual_count"] == len(files)
    assert result["matched_count"] == len(files)
    assert result["ignored_count"] == 2
    assert result["differences"] == []
    assert result["missing"] == []
    assert result["extra"] == []
    assert result["content_mismatches"] == []
    assert result["mode_mismatches"] == []
    assert result["errors"] == []
    json.dumps(result)

    # Optional custom ignore prefixes replace the defaults.
    custom = audit_directory(bare, commit, actual, ignore_prefixes=(".git/",))
    assert custom["ok"] is False
    assert [item["path"] for item in custom["extra"]] == [".workspace-meta/state.json"]

    # Short commit SHA resolves and passes.
    short = audit_directory(bare, commit[:12], actual)
    assert short["ok"] is True
    assert short["commit_oid"] == commit

    assert cli_main(["audit", "--bare", str(bare), "--commit", commit, "--actual", str(actual)]) == 0


def test_audit_detects_content_tamper_extra_and_missing(tmp_path):
    bare, commit, actual, _files = _audit_fixture(tmp_path)
    (actual / "src" / "app.py").write_bytes(b"print('tampered')\n")
    (actual / "untracked.txt").write_bytes(b"extra\n")
    (actual / "docs" / "readme.md").unlink()

    result = audit_directory(bare, commit, actual)
    assert result["ok"] is False
    assert result["status"] == "mismatch"
    assert result["missing_count"] == 1
    assert result["extra_count"] == 1
    assert result["content_mismatch_count"] == 1
    assert result["mode_mismatch_count"] == 0
    assert result["difference_count"] == 3
    assert [item["path"] for item in result["missing"]] == ["docs/readme.md"]
    assert [item["path"] for item in result["extra"]] == ["untracked.txt"]
    content = result["content_mismatches"][0]
    assert content["path"] == "src/app.py"
    expected_sha = hashlib.sha256(b"print('hello')\n").hexdigest()
    actual_sha = hashlib.sha256(b"print('tampered')\n").hexdigest()
    assert content["expected_sha256"] == expected_sha
    assert content["actual_sha256"] == actual_sha
    assert content["expected_sha256"] != content["actual_sha256"]
    assert [d["path"] for d in result["differences"]] == ["docs/readme.md", "src/app.py", "untracked.txt"]

    assert cli_main(["audit", "--bare", str(bare), "--commit", commit, "--actual", str(actual)]) == 1


def test_audit_detects_mode_mismatch_and_invalid_commit(tmp_path):
    bare, commit, actual, files = _audit_fixture(tmp_path, with_exec=True, name="mode")
    assert "tools/run.dat" in files

    result = audit_directory(bare, commit, actual)
    assert result["ok"] is False
    assert result["status"] == "mismatch"
    assert result["content_mismatch_count"] == 0
    assert result["mode_mismatch_count"] == 1
    diff = result["mode_mismatches"][0]
    assert diff["path"] == "tools/run.dat"
    assert diff["expected_mode"] == "100755"
    assert diff["actual_mode"] == "100644"
    assert [d["path"] for d in result["differences"]] == ["tools/run.dat"]

    invalid = audit_directory(bare, "0" * 40, actual)
    assert invalid["ok"] is False
    assert invalid["status"] == "invalid_commit"
    assert cli_main(["audit", "--bare", str(bare), "--commit", "0" * 40, "--actual", str(actual)]) == 1

    missing_actual = audit_directory(bare, commit, tmp_path / "does-not-exist")
    assert missing_actual["ok"] is False
    assert missing_actual["status"] == "actual_missing"


# ---------------------------------------------------------------------------
# summarize tests
# ---------------------------------------------------------------------------


def test_matrix_columns_exact_33():
    assert MATRIX_COLUMNS == EXPECTED_COLUMNS
    assert len(MATRIX_COLUMNS) == 33
    assert len(set(MATRIX_COLUMNS)) == 33


def test_overlap_formulas():
    assert compute_overlap_ms([]) == 0
    assert compute_overlap_ms([(0, 100)]) == 0
    assert compute_overlap_ms([(0, 100), (50, 200)]) == 50
    assert compute_overlap_ms([(0, 100), (10, 20)]) == 10
    assert compute_overlap_ms([(0, 10), (20, 30)]) == 0
    assert compute_overlap_ms([(0, 100), (100, 200)]) == 0
    assert compute_overlap_ms([(0, 100), (50, 200), (60, 150)]) == 40  # 150 - 60

    # Three-way: min(end) - max(start) over three valid intervals.
    assert compute_three_way_overlap_ms([(1000, 5000), (2000, 6000), (3000, 4000)]) == 1000
    # Pairwise intersections exist, but no common three-way overlap.
    assert compute_overlap_ms([(0, 10), (5, 20)]) == 5
    assert compute_three_way_overlap_ms([(0, 10), (5, 20), (15, 30)]) == 0
    # Fewer than three valid intervals yields 0.
    assert compute_three_way_overlap_ms([]) == 0
    assert compute_three_way_overlap_ms([(0, 100), (50, 200)]) == 0
    assert compute_three_way_overlap_ms([(0, 100), (50, 200), (300, 100)]) == 0
    # Three valid plus an extra valid interval uses the global intersection.
    assert compute_three_way_overlap_ms([(0, 100), (10, 90), (20, 80), (30, 70)]) == 40  # 70 - 30
    # Non-numeric entries are ignored.
    assert compute_three_way_overlap_ms([(0, 100), (10, 90), ("x", 80), (20, 80)]) == 60


def _write_case_run(
    run_dir: Path,
    specs: list[dict],
    *,
    drop_files: tuple[str, ...] = (),
    omit_resources_metrics: tuple[str, ...] = (),
    replay_fail: bool = False,
    empty_replay: bool = False,
    untagged_replay: bool = False,
) -> None:
    run_dir.mkdir(parents=True, exist_ok=True)
    cases_lines: list[str] = []
    timing_lines: list[str] = []
    bench_lines: list[str] = []
    native_lines: list[str] = []
    resource_lines: list[str] = []
    replay_lines: list[str] = []

    for spec in specs:
        cid = spec["case_id"]
        build = spec.get("build", "A")
        rep = spec.get("repeat", 1)
        scale = spec.get("scale", "R50")
        outcome = spec.get("outcome", "ok")
        first_receive = spec["first_receive_ms"]
        cpu_s = spec.get("cpu_s", 10.0 + rep * 0.5)
        peak_rss = spec.get("peak_rss_mib", 300.0 + rep * 5.0)

        case = {
            "case_id": cid,
            "build": build,
            "run_id": "run-001",
            "scale": scale,
            "visible_paths": 50000,
            "changed_paths": 30,
            "tasks": 3,
            "repeat": rep,
            "cache": "cold",
            "provider": "fixed",
            "trace_id": f"trace-{cid}",
            "outcome": outcome,
            "evidence": f"deliveries/{cid}.json",
        }
        cases_lines.append(json.dumps(case, ensure_ascii=False))

        timing = {
            "case_id": cid,
            "init_to_session_ms": 1000 + rep,
            "submit_to_provider_ms": 50 + rep,
            "first_read_ms": 300 + rep * 10,
            "first_write_ms": 700 + rep * 10,
            "first_text_ms": 800 + rep * 10,
            "connect_ms": 500 + rep,
            "first_receive_ms": first_receive,
            "total_ms": first_receive + 600 + rep,
        }
        timing_lines.append(json.dumps(timing))
        # Three real task intervals: overlap = min(end) - max(start) = 800 - 200 = 600.
        for task, start, end in (("L1", 0, 1000), ("L2", 100, 900), ("S", 200, 800)):
            timing_lines.append(json.dumps({"case_id": cid, "task": task, "start_ms": start, "end_ms": end}))

        bench_lines.append(
            json.dumps(
                {
                    "case_id": cid,
                    "discover_ms": 100 + rep,
                    "queue_ms": 20 + rep,
                    "adopt_ms": 30 + rep,
                    "ui_ms": 40 + rep,
                    "local_receive_ms": 200 + rep,
                }
            )
        )
        native_lines.append(
            json.dumps(
                {
                    "case_id": cid,
                    "git_top_level": 2,
                    "walk_entries": 26000 + rep,
                    "layer_files": 150 + rep,
                    "bytes_read": 1048576,
                    "bytes_written": 524288,
                }
            )
        )
        resource_metrics: dict = {"cpu_s": cpu_s, "peak_rss_mib": peak_rss}
        for key in omit_resources_metrics:
            resource_metrics.pop(key, None)
        resource_lines.append(json.dumps({"case_id": cid, **resource_metrics}))
        replay_lines.append(
            json.dumps(
                {
                    "case_id": cid,
                    "order": ["p1"],
                    "ok": not replay_fail,
                    "status": "conflict" if replay_fail else "ok",
                    "failed_patch": "p1" if replay_fail else None,
                    "error": "boom" if replay_fail else None,
                }
            )
        )

    if untagged_replay:
        replay_lines.append(json.dumps({"order": ["run-level"], "ok": True, "status": "ok"}))

    payloads = {
        "cases.jsonl": cases_lines,
        "timing.jsonl": timing_lines,
        "bench.jsonl": bench_lines,
        "native.jsonl": native_lines,
        "resources.jsonl": resource_lines,
        "replay.jsonl": replay_lines,
    }
    for name, lines in payloads.items():
        if name in drop_files:
            continue
        path = run_dir / name
        if name == "replay.jsonl" and empty_replay:
            path.write_text("", encoding="utf-8")
        else:
            path.write_text("\n".join(lines) + ("\n" if lines else ""), encoding="utf-8")


def _six_case_specs() -> list[dict]:
    specs = []
    for build, values in (("A", [1000, 1100, 1200]), ("B", [2000, 2200, 2400])):
        for rep, value in enumerate(values, start=1):
            specs.append(
                {
                    "case_id": f"{build}-{rep}",
                    "build": build,
                    "repeat": rep,
                    "first_receive_ms": value,
                    "scale": "R50",
                }
            )
    return specs


def test_summarize_complete_matrix_stats_and_ab_ratio(tmp_path):
    run_dir = tmp_path / "run"
    _write_case_run(run_dir, _six_case_specs(), untagged_replay=True)
    out_dir = tmp_path / "summary"

    summary = summarize_run(run_dir, out_dir)

    assert summary["complete"] is True
    assert summary["gaps"] == []
    assert summary["gaps_by_case"] == {}
    assert summary["case_count"] == 6
    assert summary["failure_count"] == 0
    assert summary["failure_breakdown"] == {"cases": 0, "replay": 0}
    assert summary["failures"] == []

    # All six evidence files are present and parsed; one untagged replay row is a warning only.
    for name in ("cases.jsonl", "timing.jsonl", "bench.jsonl", "native.jsonl", "resources.jsonl"):
        assert summary["files"][name]["exists"] is True
        assert summary["files"][name]["records"] > 0
        assert summary["files"][name]["unmatched"] == 0
    assert summary["files"]["replay.jsonl"]["exists"] is True
    assert summary["files"]["replay.jsonl"]["records"] == 7
    assert summary["files"]["replay.jsonl"]["matched"] == 6
    assert summary["files"]["timing.jsonl"]["records"] == 24  # 6 metric rows + 18 interval rows
    assert summary["files"]["timing.jsonl"]["matched"] == 24
    assert summary["files"]["replay.jsonl"]["unmatched"] == 1
    assert any(w["kind"] == "unmatched_records" and w["file"] == "replay.jsonl" for w in summary["warnings"])
    assert not any(w["kind"] == "fewer_than_three_samples" for w in summary["warnings"])

    # matrix.csv has exactly the 33 declared columns, in order, all populated.
    csv_path = out_dir / "matrix.csv"
    assert csv_path.exists()
    with csv_path.open("r", encoding="utf-8", newline="") as fp:
        parsed = list(csv.reader(fp))
    header, data_rows = parsed[0], parsed[1:]
    assert header == EXPECTED_COLUMNS
    assert len(header) == 33
    assert len(data_rows) == 6
    for row in data_rows:
        assert len(row) == 33
        assert all(cell != "" for cell in row), row

    by_build_receive = {}
    for row in data_rows:
        values = dict(zip(header, row))
        by_build_receive.setdefault(values["build"], []).append(float(values["first_receive_ms"]))
        assert values["run_id"] == "run-001"
        assert values["scale"] == "R50"
        assert values["visible_paths"] == "50000"
        assert values["changed_paths"] == "30"
        assert values["tasks"] == "3"
        assert values["cache"] == "cold"
        assert values["provider"] == "fixed"
        assert values["local_receive_ms"] != ""
        assert values["overlap_ms"] == "600"  # computed from the three task intervals
        assert values["cpu_s"] != ""
        assert values["peak_rss_mib"] != ""
        assert values["outcome"] == "ok"
        assert values["evidence"].startswith("deliveries/")
    assert by_build_receive == {"A": [1000.0, 1100.0, 1200.0], "B": [2000.0, 2200.0, 2400.0]}
    first_row = dict(zip(header, data_rows[0]))
    assert first_row["trace_id"] == "trace-A-1"
    assert first_row["git_top_level"] == "2"
    assert first_row["bytes_read"] == "1048576"
    assert first_row["walk_entries"] == "26001"

    # Group statistics: n, median, range, max, raw values.
    group_key = "scale=R50|changed=30|tasks=3|cache=cold|provider=fixed"
    assert group_key in summary["groups"]
    group = summary["groups"][group_key]
    build_a = group["builds"]["A"]
    build_b = group["builds"]["B"]
    assert build_a["n"] == 3 and build_b["n"] == 3
    assert build_a["failure_count"] == 0 and build_b["failure_count"] == 0
    stat_a = build_a["metrics"]["first_receive_ms"]
    stat_b = build_b["metrics"]["first_receive_ms"]
    assert stat_a["values"] == [1000, 1100, 1200]
    assert stat_a["median"] == 1100
    assert stat_a["min"] == 1000
    assert stat_a["max"] == 1200
    assert stat_a["range"] == 200
    assert stat_a["n"] == 3
    assert stat_b["values"] == [2000, 2200, 2400]
    assert stat_b["median"] == 2200
    assert stat_b["min"] == 2000
    assert stat_b["max"] == 2400
    assert stat_b["range"] == 400
    assert build_a["metrics"]["overlap_ms"]["median"] == 600

    # A/B ratios (both directions).
    ratio = summary["ab_ratios"][group_key]["first_receive_ms"]
    assert ratio["a_build"] == "A" and ratio["b_build"] == "B"
    assert ratio["a_median"] == 1100 and ratio["b_median"] == 2200
    assert ratio["a_over_b"] == 0.5
    assert ratio["b_over_a"] == 2.0

    # summary.json on disk equals returned summary.
    on_disk = json.loads((out_dir / "summary.json").read_text(encoding="utf-8"))
    assert on_disk == summary
    assert on_disk["complete"] is True
    assert on_disk["failure_count"] == 0

    # CLI returns 0 for a complete and passing run.
    cli_out = tmp_path / "cli_out"
    assert cli_main(["summarize", "--run-dir", str(run_dir), "--out-dir", str(cli_out)]) == 0
    assert (cli_out / "matrix.csv").exists()
    assert (cli_out / "summary.json").exists()


def test_summarize_missing_evidence_sets_complete_false(tmp_path):
    # 1. Missing a single matrix column from evidence.
    run_missing_col = tmp_path / "run-missing-col"
    _write_case_run(
        run_missing_col,
        [{"case_id": "A-1", "build": "A", "repeat": 1, "first_receive_ms": 1000, "scale": "R50"}],
        omit_resources_metrics=("peak_rss_mib",),
    )
    out_missing_col = tmp_path / "out-missing-col"
    summary = summarize_run(run_missing_col, out_missing_col)
    assert summary["complete"] is False
    assert summary["gaps_by_case"]["A-1"] == ["peak_rss_mib"]
    assert {"kind": "missing_column", "case_id": "A-1", "column": "peak_rss_mib"} in summary["gaps"]
    assert {"kind": "missing_column", "case_id": "A-1", "column": "overlap_ms"} not in summary["gaps"]
    assert summary["case_count"] == 1
    on_disk = json.loads((out_missing_col / "summary.json").read_text(encoding="utf-8"))
    assert on_disk["complete"] is False
    # CSV still emits the row with an empty cell for the missing column.
    with (out_missing_col / "matrix.csv").open("r", encoding="utf-8", newline="") as fp:
        rows = list(csv.reader(fp))
    header = rows[0]
    data = dict(zip(header, rows[1]))
    assert data["peak_rss_mib"] == ""
    assert data["overlap_ms"] == "600"
    assert cli_main(["summarize", "--run-dir", str(run_missing_col), "--out-dir", str(tmp_path / "x1")]) == 1

    # 2. Missing a whole evidence file.
    run_missing_file = tmp_path / "run-missing-file"
    _write_case_run(
        run_missing_file,
        [{"case_id": "A-1", "build": "A", "repeat": 1, "first_receive_ms": 1000, "scale": "R50"}],
        drop_files=("resources.jsonl",),
    )
    summary2 = summarize_run(run_missing_file, tmp_path / "out-missing-file")
    assert summary2["complete"] is False
    assert {"kind": "missing_file", "file": "resources.jsonl"} in summary2["gaps"]
    missing_columns = set(summary2["gaps_by_case"]["A-1"])
    assert {"cpu_s", "peak_rss_mib"}.issubset(missing_columns)
    assert cli_main(["summarize", "--run-dir", str(run_missing_file), "--out-dir", str(tmp_path / "x2")]) == 1

    # 3. Empty replay evidence also makes the run incomplete even when all cells are filled.
    run_empty_replay = tmp_path / "run-empty-replay"
    _write_case_run(
        run_empty_replay,
        [{"case_id": "A-1", "build": "A", "repeat": 1, "first_receive_ms": 1000, "scale": "R50"}],
        empty_replay=True,
    )
    summary3 = summarize_run(run_empty_replay, tmp_path / "out-empty-replay")
    assert summary3["gaps_by_case"] == {}
    assert {"kind": "empty_file", "file": "replay.jsonl"} in summary3["gaps"]
    assert summary3["complete"] is False
    assert cli_main(["summarize", "--run-dir", str(run_empty_replay), "--out-dir", str(tmp_path / "x3")]) == 1
    assert summary3["matrix"][0]["first_receive_ms"] == 1000

    # 4. Missing directory entirely: every evidence file is reported missing.
    summary4 = summarize_run(tmp_path / "no-such-run", tmp_path / "out-none")
    assert summary4["complete"] is False
    missing_files = {g["file"] for g in summary4["gaps"] if g["kind"] == "missing_file"}
    assert missing_files == {
        "cases.jsonl",
        "timing.jsonl",
        "bench.jsonl",
        "native.jsonl",
        "resources.jsonl",
        "replay.jsonl",
    }
    assert {"kind": "no_cases"} in summary4["gaps"]
    assert summary4["case_count"] == 0


def test_summarize_counts_failures_and_replay_failure(tmp_path):
    run_dir = tmp_path / "run-failed"
    _write_case_run(
        run_dir,
        [
            {
                "case_id": "A-1",
                "build": "A",
                "repeat": 1,
                "first_receive_ms": 1000,
                "scale": "R50",
                "outcome": "timeout",
            }
        ],
        replay_fail=True,
    )
    out_dir = tmp_path / "out-failed"
    summary = summarize_run(run_dir, out_dir)
    # Evidence is complete even though there are failures.
    assert summary["complete"] is True
    assert summary["gaps"] == []
    assert summary["failure_breakdown"] == {"cases": 1, "replay": 1}
    assert summary["failure_count"] == 2
    case_failure = next(f for f in summary["failures"] if f["kind"] == "case")
    replay_failure = next(f for f in summary["failures"] if f["kind"] == "replay")
    assert case_failure["case_id"] == "A-1" and case_failure["outcome"] == "timeout"
    assert replay_failure["case_id"] == "A-1"
    assert replay_failure["status"] == "conflict"
    assert replay_failure["failed_patch"] == "p1"
    group_key = "scale=R50|changed=30|tasks=3|cache=cold|provider=fixed"
    assert summary["groups"][group_key]["builds"]["A"]["failure_count"] == 1
    assert summary["replay"] == {"total": 1, "ok": 0, "failed": 1}
    # CLI must be non-zero when any case or replay failed.
    assert cli_main(["summarize", "--run-dir", str(run_dir), "--out-dir", str(tmp_path / "out-failed-cli")]) == 1


# ---------------------------------------------------------------------------
# cli test
# ---------------------------------------------------------------------------


def test_cli_registers_all_commands_and_parses_static_subcommands():
    parser = build_parser()
    help_text = parser.format_help()
    for command in ("seed", "advance", "observe", "replay", "audit", "summarize"):
        assert command in help_text

    observe_args = parser.parse_args(["observe", "--run-dir", "r", "--interval", "0.5"])
    assert observe_args.command == "observe" and observe_args.func is not None
    replay_args = parser.parse_args(["replay", "--bare", "b.git", "--base", "abc", "--permutations"])
    assert replay_args.command == "replay" and replay_args.func is not None
    audit_args = parser.parse_args(["audit", "--bare", "b.git", "--commit", "abc", "--actual", "dir"])
    assert audit_args.command == "audit" and audit_args.func is not None
    summarize_args = parser.parse_args(["summarize", "--run-dir", "run"])
    assert summarize_args.command == "summarize" and summarize_args.func is not None

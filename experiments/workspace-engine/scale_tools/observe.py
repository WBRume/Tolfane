"""Cross-platform resource sampler and pressure guard for scale runs.

On Linux the sampler reads ``/proc`` and ``/sys`` directly.  Every Linux
specific root and command runner is injectable so the data-structure logic can
be unit tested on Windows without a Linux host.
"""

from __future__ import annotations

import argparse
import json
import os
import posixpath
import re
import shutil
import subprocess
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable, Iterable, Sequence

DEFAULT_UNITS: tuple[str, ...] = (
    "traceforge-views",
    "traceforge-workspace-agent",
    "traceforge-opencode",
)
DEFAULT_CONTAINERS: tuple[str, ...] = ("tolfane-api",)

MIB = 1024.0 * 1024.0
GIB = 1024.0 * 1024.0 * 1024.0
SECTOR_BYTES = 512
DEFAULT_SWAP_GROWTH_MIB = 256.0
DEFAULT_SWAP_GROWTH_WINDOW_S = 60.0

Runner = Callable[..., tuple[int, str, str]]


# ---------------------------------------------------------------------------
# small parsing helpers
# ---------------------------------------------------------------------------


def _clk_tck() -> int:
    try:
        return int(os.sysconf("SC_CLK_TCK"))
    except (AttributeError, ValueError, OSError):
        return 100


def _page_size() -> int:
    try:
        return int(os.sysconf("SC_PAGE_SIZE"))
    except (AttributeError, ValueError, OSError):
        return 4096


CLK_TCK = _clk_tck()
PAGE_SIZE = _page_size()


def _read_text(path: str | Path, errors: list[str] | None = None, label: str | None = None) -> str | None:
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        if errors is not None:
            errors.append(f"{label or str(path)}: {exc}")
        return None


def _to_float(value: Any) -> float | None:
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, (int, float)):
        return float(value)
    if isinstance(value, str):
        try:
            return float(value.strip())
        except ValueError:
            return None
    return None


def _unescape_mount(value: str) -> str:
    """Decode octal escapes used by /proc/mounts (for example ``\\040``)."""
    return re.sub(r"\\([0-7]{3})", lambda m: chr(int(m.group(1), 8)), value)


def _default_runner(argv: Sequence[str], timeout: float = 5.0) -> tuple[int, str, str]:
    try:
        cp = subprocess.run(
            list(argv),
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
        return cp.returncode, cp.stdout or "", cp.stderr or ""
    except FileNotFoundError as exc:
        return 127, "", f"executable not found: {exc}"
    except subprocess.TimeoutExpired:
        return 124, "", f"command timed out after {timeout}s: {' '.join(argv)}"
    except (OSError, subprocess.SubprocessError) as exc:
        return 126, "", str(exc)


# ---------------------------------------------------------------------------
# /proc and /sys parsing
# ---------------------------------------------------------------------------


def parse_mounts(text: str) -> list[dict[str, str]]:
    entries: list[dict[str, str]] = []
    for line in text.splitlines():
        parts = line.split()
        if len(parts) < 3:
            continue
        entries.append(
            {
                "source": _unescape_mount(parts[0]),
                "mountpoint": _unescape_mount(parts[1]),
                "fstype": parts[2],
                "options": parts[3] if len(parts) > 3 else "",
            }
        )
    return entries


def parse_proc_stat(text: str) -> dict[str, int]:
    out: dict[str, int] = {}
    for line in text.splitlines():
        parts = line.split()
        if not parts:
            continue
        if parts[0] == "cpu":
            vals = [int(x) for x in parts[1:]]
            while len(vals) < 10:
                vals.append(0)
            user, nice, system, idle, iowait, irq, softirq, steal, _guest, _guest_nice = vals[:10]
            busy = user + nice + system + irq + softirq + steal
            out.update(
                {
                    "user_jiffies": user,
                    "nice_jiffies": nice,
                    "system_jiffies": system,
                    "idle_jiffies": idle + iowait,
                    "iowait_jiffies": iowait,
                    "irq_jiffies": irq,
                    "softirq_jiffies": softirq,
                    "steal_jiffies": steal,
                    "busy_jiffies": busy,
                    "total_jiffies": busy + idle + iowait,
                }
            )
        elif parts[0] in ("ctxt", "btime", "processes") and len(parts) >= 2:
            try:
                out[parts[0]] = int(parts[1])
            except ValueError:
                continue
        elif parts[0] in ("procs_running", "procs_blocked") and len(parts) >= 2:
            try:
                out[parts[0]] = int(parts[1])
            except ValueError:
                continue
    return out


def parse_meminfo(text: str) -> dict[str, float]:
    raw: dict[str, int] = {}
    for line in text.splitlines():
        key, sep, rest = line.partition(":")
        if not sep:
            continue
        parts = rest.split()
        if not parts:
            continue
        try:
            raw[key.strip()] = int(parts[0])
        except ValueError:
            continue

    def mib(key: str) -> float:
        return round(raw.get(key, 0) / 1024.0, 3)

    mem_total = mib("MemTotal")
    mem_free = mib("MemFree")
    buffers = mib("Buffers")
    cached = mib("Cached")
    if "MemAvailable" in raw:
        available = mib("MemAvailable")
        available_estimated = False
    else:
        available = round(mem_free + buffers + cached + mib("SReclaimable") - mib("Shmem"), 3)
        available = max(0.0, available)
        available_estimated = True
    swap_total = mib("SwapTotal")
    swap_free = mib("SwapFree")
    return {
        "mem_total_mib": mem_total,
        "mem_free_mib": mem_free,
        "mem_available_mib": available,
        "mem_available_estimated": available_estimated,
        "buffers_mib": buffers,
        "cached_mib": cached,
        "swap_total_mib": swap_total,
        "swap_free_mib": swap_free,
        "swap_used_mib": round(max(0.0, swap_total - swap_free), 3),
    }


def parse_diskstats(text: str) -> dict[str, dict[str, Any]]:
    """Parse /proc/diskstats into ``name -> stats`` with MiB derived fields."""
    entries: dict[str, dict[str, Any]] = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) < 14:
            continue
        name = parts[2]
        try:
            vals = [int(x) for x in parts[3:14]]
        except ValueError:
            continue
        entries[name] = {
            "name": name,
            "reads_completed": vals[0],
            "reads_merged": vals[1],
            "sectors_read": vals[2],
            "ms_reading": vals[3],
            "writes_completed": vals[4],
            "writes_merged": vals[5],
            "sectors_written": vals[6],
            "ms_writing": vals[7],
            "io_in_progress": vals[8],
            "io_ms": vals[9],
            "weighted_io_ms": vals[10],
            "read_mib": round(vals[2] * SECTOR_BYTES / MIB, 4),
            "write_mib": round(vals[6] * SECTOR_BYTES / MIB, 4),
        }
    return entries


def parse_loadavg(text: str) -> dict[str, Any]:
    parts = text.split()
    out: dict[str, Any] = {
        "load1": None,
        "load5": None,
        "load15": None,
        "running": None,
        "total": None,
        "last_pid": None,
    }
    if len(parts) >= 3:
        for key, token in zip(("load1", "load5", "load15"), parts[:3]):
            try:
                out[key] = float(token)
            except ValueError:
                pass
    if len(parts) >= 4 and "/" in parts[3]:
        left, _, right = parts[3].partition("/")
        if left.isdigit() and right.isdigit():
            out["running"] = int(left)
            out["total"] = int(right)
    if len(parts) >= 5 and parts[4].isdigit():
        out["last_pid"] = int(parts[4])
    return out


def _resolve_block_device(source: str, sys_root: str | Path, errors: list[str] | None = None) -> dict[str, Any] | None:
    """Resolve a /proc/mounts source to a block device via /sys/block.

    No device name is hard-coded: partitions and whole disks are discovered
    dynamically from ``<sys_root>/block/*/dev`` and ``<sys_root>/block/*/*/dev``.
    """
    if not source.startswith("/dev/"):
        return None

    names: list[str] = []
    # On POSIX, match st_rdev against /sys major:minor first (handles mapper).
    stat_mm: str | None = None
    if os.name == "posix":
        try:
            st = os.stat(source)
            stat_mm = f"{os.major(st.st_rdev)}:{os.minor(st.st_rdev)}"
        except OSError:
            pass
    try:
        real = os.path.realpath(source)
        if real.startswith("/dev/") and real != source:
            names.append(real[len("/dev/") :].lstrip("/"))
    except OSError:
        pass
    relative = source[len("/dev/") :].lstrip("/")
    names.append(relative)
    base = posixpath.basename(relative)
    if base not in names:
        names.append(base)

    sys_block = Path(sys_root) / "block"
    lookup: dict[str, dict[str, Any]] = {}
    if sys_block.is_dir():
        for disk in sorted(sys_block.iterdir()):
            if not disk.is_dir():
                continue
            disk_dev_text = _read_text(disk / "dev", None)
            disk_mm = disk_dev_text.strip() if disk_dev_text else None
            lookup.setdefault(
                disk.name,
                {
                    "device": disk.name,
                    "disk": disk.name,
                    "major_minor": disk_mm,
                    "disk_major_minor": disk_mm,
                    "partition": None,
                },
            )
            try:
                children = sorted(disk.iterdir())
            except OSError:
                children = []
            for child in children:
                if not child.is_dir():
                    continue
                dev_file = child / "dev"
                if not dev_file.is_file():
                    continue
                child_text = _read_text(dev_file, None)
                if not child_text:
                    continue
                lookup.setdefault(
                    child.name,
                    {
                        "device": child.name,
                        "disk": disk.name,
                        "major_minor": child_text.strip(),
                        "disk_major_minor": disk_mm,
                        "partition": child.name,
                    },
                )

    # Fallback for devices exposed only through /sys/class/block (e.g. dm-*).
    sys_class_block = Path(sys_root) / "class" / "block"
    for name in names:
        if name in lookup:
            continue
        dev_file = sys_class_block / name / "dev"
        if dev_file.is_file():
            text = _read_text(dev_file, None)
            if text:
                mm = text.strip()
                lookup[name] = {
                    "device": name,
                    "disk": name,
                    "major_minor": mm,
                    "disk_major_minor": mm,
                    "partition": None,
                }

    chosen: dict[str, Any] | None = None
    if stat_mm is not None:
        for entry in lookup.values():
            if entry["major_minor"] == stat_mm:
                chosen = entry
                break
    if chosen is None:
        for name in names:
            if name in lookup:
                chosen = lookup[name]
                break
    if chosen is None:
        if errors is not None:
            errors.append(f"mount source {source!r} has no matching entry under {sys_block}")
        return None
    return dict(chosen)


def resolve_mount(
    mount_path: str,
    proc_root: str | Path = "/proc",
    sys_root: str | Path = "/sys",
    errors: list[str] | None = None,
) -> dict[str, Any] | None:
    """Find the mount containing ``mount_path`` and its backing block device."""
    proc = Path(proc_root)
    text = _read_text(proc / "mounts", None)
    if text is None:
        text = _read_text(proc / "self" / "mounts", None)
        if text is None:
            if errors is not None:
                errors.append(f"{proc / 'mounts'}: unreadable")
            return None
    mounts = parse_mounts(text)
    target = posixpath.normpath(str(mount_path))
    best: dict[str, str] | None = None
    for entry in mounts:
        mp = entry["mountpoint"] or "/"
        if target == mp or (mp == "/" and target.startswith("/")) or target.startswith(mp.rstrip("/") + "/"):
            if best is None or len(mp) > len(best["mountpoint"]):
                best = entry
    if best is None:
        if errors is not None:
            errors.append(f"no /proc/mounts entry contains {mount_path!r}")
        return None
    resolved: dict[str, Any] = dict(best)
    resolved["requested_path"] = str(mount_path)
    dev = _resolve_block_device(best["source"], sys_root, errors)
    if dev is None:
        resolved.update(
            {
                "device": None,
                "disk": None,
                "major_minor": None,
                "disk_major_minor": None,
                "partition": None,
            }
        )
    else:
        resolved.update(dev)
    return resolved


def _filesystem_stats(
    mount_path: str | Path,
    statvfs_fn: Callable[[str], Any] | None,
    errors: list[str] | None,
) -> dict[str, Any] | None:
    fn = statvfs_fn if statvfs_fn is not None else getattr(os, "statvfs", None)
    path = str(mount_path)
    if fn is not None:
        try:
            st = fn(path)
        except OSError as exc:
            if errors is not None:
                errors.append(f"statvfs({path}): {exc}")
            return None
        frsize = st.f_frsize or st.f_bsize
        total_b = st.f_blocks * frsize
        free_b = st.f_bfree * frsize
        avail_b = st.f_bavail * frsize
        used_b = total_b - free_b
        inodes_total = int(st.f_files)
        inodes_free = int(st.f_ffree)
        return {
            "mount_path": path,
            "total_bytes": int(total_b),
            "free_bytes": int(free_b),
            "avail_bytes": int(avail_b),
            "total_gib": round(total_b / GIB, 4),
            "free_gib": round(free_b / GIB, 4),
            "avail_gib": round(avail_b / GIB, 4),
            "used_gib": round(used_b / GIB, 4),
            "used_pct": round(100.0 * used_b / total_b, 2) if total_b > 0 else None,
            "inodes_total": inodes_total,
            "inodes_free": inodes_free,
            "inodes_avail": int(st.f_favail),
            "inodes_used_pct": round(100.0 * (inodes_total - inodes_free) / inodes_total, 2)
            if inodes_total > 0
            else None,
        }
    # Non-POSIX fallback (Windows smoke diagnostics): no inode data.
    try:
        usage = shutil.disk_usage(path)
    except OSError as exc:
        if errors is not None:
            errors.append(f"disk_usage({path}): {exc}")
        return None
    return {
        "mount_path": path,
        "total_bytes": int(usage.total),
        "free_bytes": int(usage.free),
        "avail_bytes": int(usage.free),
        "total_gib": round(usage.total / GIB, 4),
        "free_gib": round(usage.free / GIB, 4),
        "avail_gib": round(usage.free / GIB, 4),
        "used_gib": round(usage.used / GIB, 4),
        "used_pct": round(100.0 * usage.used / usage.total, 2) if usage.total > 0 else None,
        "inodes_total": None,
        "inodes_free": None,
        "inodes_avail": None,
        "inodes_used_pct": None,
    }


# ---------------------------------------------------------------------------
# process, systemd unit and container inspection
# ---------------------------------------------------------------------------


def _parse_pid_stat(text: str) -> dict[str, int] | None:
    close = text.rfind(")")
    if close < 0:
        return None
    rest = text[close + 1 :].split()
    if len(rest) < 22:
        return None
    try:
        return {
            "state": rest[0],
            "ppid": int(rest[1]),
            "utime": int(rest[11]),
            "stime": int(rest[12]),
            "starttime": int(rest[19]),
            "rss_pages": int(rest[21]),
        }
    except (ValueError, IndexError):
        return None


def _parse_pid_status(text: str) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for line in text.splitlines():
        key, sep, rest = line.partition(":")
        if not sep:
            continue
        if key == "Name":
            out["name"] = rest.strip()
        elif key in ("VmRSS", "Threads"):
            parts = rest.split()
            if parts:
                try:
                    out[key] = int(parts[0])
                except ValueError:
                    pass
    return out


def _read_pid(pid: int, proc_root: str | Path) -> dict[str, Any] | None:
    base = Path(proc_root) / str(pid)
    stat_text = _read_text(base / "stat", None)
    if stat_text is None:
        return None
    stat = _parse_pid_stat(stat_text)
    if stat is None:
        return None
    status_text = _read_text(base / "status", None) or ""
    status = _parse_pid_status(status_text)
    rss_kb = status.get("VmRSS")
    rss_mib = round(rss_kb / 1024.0, 3) if rss_kb is not None else round(stat["rss_pages"] * PAGE_SIZE / MIB, 3)
    return {
        "pid": pid,
        "name": status.get("name"),
        "state": stat["state"],
        "ppid": stat["ppid"],
        "rss_mib": rss_mib,
        "cpu_s": round((stat["utime"] + stat["stime"]) / CLK_TCK, 3),
        "threads": status.get("Threads"),
        "starttime": stat["starttime"],
    }


def _collect_process_tree(root_pid: int, proc_root: str | Path = "/proc") -> dict[str, Any]:
    empty: dict[str, Any] = {
        "pids": [],
        "process_count": 0,
        "rss_mib": 0.0,
        "cpu_s": 0.0,
        "threads": 0,
    }
    if not isinstance(root_pid, int) or root_pid <= 0:
        return empty
    seen: set[int] = set()
    queue: list[int] = [root_pid]
    infos: list[dict[str, Any]] = []
    while queue and len(seen) < 4096:
        pid = queue.pop(0)
        if pid in seen:
            continue
        seen.add(pid)
        info = _read_pid(pid, proc_root)
        if info is None:
            continue
        infos.append(info)
        task_dir = Path(proc_root) / str(pid) / "task"
        try:
            tids = sorted(task_dir.iterdir())
        except OSError:
            tids = []
        for tid_dir in tids:
            children_text = _read_text(tid_dir / "children", None)
            if not children_text:
                continue
            for token in children_text.split():
                if token.isdigit():
                    child = int(token)
                    if child not in seen:
                        queue.append(child)
    if not infos:
        return empty
    infos.sort(key=lambda item: item["pid"])
    return {
        "pids": [item["pid"] for item in infos],
        "process_count": len(infos),
        "rss_mib": round(sum(item["rss_mib"] for item in infos), 3),
        "cpu_s": round(sum(item["cpu_s"] for item in infos), 3),
        "threads": int(sum(item.get("threads") or 0 for item in infos)),
    }


def _collect_unit(
    unit: str,
    proc_root: str | Path,
    runner: Runner,
    systemctl_bin: str,
) -> dict[str, Any]:
    result: dict[str, Any] = {
        "unit": unit,
        "available": False,
        "active_state": None,
        "sub_state": None,
        "user": None,
        "fragment_path": None,
        "main_pid": 0,
        "main_pid_exists": False,
        "pids": [],
        "process_count": 0,
        "rss_mib": 0.0,
        "cpu_s": 0.0,
        "threads": 0,
        "error": None,
    }
    rc, out, err = runner(
        [
            systemctl_bin,
            "show",
            unit,
            "-p",
            "ActiveState",
            "-p",
            "SubState",
            "-p",
            "MainPID",
            "-p",
            "User",
            "-p",
            "FragmentPath",
        ],
        timeout=5.0,
    )
    if rc != 0:
        result["error"] = (err or out or f"systemctl exited {rc}").strip()[:400]
        return result
    props: dict[str, str] = {}
    for line in out.splitlines():
        key, sep, value = line.partition("=")
        if sep:
            props[key.strip()] = value.strip()
    try:
        main_pid = int(props.get("MainPID", "0") or 0)
    except ValueError:
        main_pid = 0
    tree = _collect_process_tree(main_pid, proc_root)
    result.update(
        {
            "available": True,
            "active_state": props.get("ActiveState"),
            "sub_state": props.get("SubState"),
            "user": props.get("User"),
            "fragment_path": props.get("FragmentPath"),
            "main_pid": main_pid,
            "main_pid_exists": main_pid in tree["pids"],
            "pids": tree["pids"],
            "process_count": tree["process_count"],
            "rss_mib": tree["rss_mib"],
            "cpu_s": tree["cpu_s"],
            "threads": tree["threads"],
        }
    )
    return result


def _collect_container(
    container: str,
    proc_root: str | Path,
    runner: Runner,
    docker_bin: str,
) -> dict[str, Any]:
    result: dict[str, Any] = {
        "container": container,
        "available": False,
        "running": False,
        "image": None,
        "main_pid": 0,
        "pids": [],
        "process_count": 0,
        "rss_mib": 0.0,
        "cpu_s": 0.0,
        "threads": 0,
        "error": None,
    }
    rc, out, err = runner(
        [docker_bin, "inspect", "-f", "{{.State.Pid}}|{{.State.Running}}|{{.Config.Image}}", container],
        timeout=5.0,
    )
    if rc != 0:
        result["error"] = (err or out or f"docker inspect exited {rc}").strip()[:400]
        return result
    text = out.strip()
    pid_text, _, rest = text.partition("|")
    running_text, _, image = rest.partition("|")
    try:
        main_pid = int(pid_text.strip() or 0)
    except ValueError:
        main_pid = 0
    tree = _collect_process_tree(main_pid, proc_root)
    result.update(
        {
            "available": True,
            "running": running_text.strip().lower() == "true",
            "image": image.strip() or None,
            "main_pid": main_pid,
            "pids": tree["pids"],
            "process_count": tree["process_count"],
            "rss_mib": tree["rss_mib"],
            "cpu_s": tree["cpu_s"],
            "threads": tree["threads"],
        }
    )
    return result


# ---------------------------------------------------------------------------
# one sample
# ---------------------------------------------------------------------------


def sample_once(
    mount_path: str = "/data/traceforge",
    units: Sequence[str] | None = DEFAULT_UNITS,
    containers: Sequence[str] | None = DEFAULT_CONTAINERS,
    *,
    proc_root: str | Path = "/proc",
    sys_root: str | Path = "/sys",
    statvfs_fn: Callable[[str], Any] | None = None,
    runner: Runner | None = None,
    systemctl_bin: str = "systemctl",
    docker_bin: str = "docker",
) -> dict[str, Any]:
    """Collect one resource sample across the host, mount, units and containers."""
    errors: list[str] = []
    proc = Path(proc_root)
    run_cmd = runner or _default_runner

    mount = resolve_mount(mount_path, proc_root, sys_root, errors)
    fs = _filesystem_stats(mount_path, statvfs_fn, errors)

    diskstats_raw = _read_text(proc / "diskstats", errors)
    diskstats_all = parse_diskstats(diskstats_raw) if diskstats_raw else {}
    disk_selected: dict[str, Any] = {}
    if mount:
        wanted: list[tuple[str, bool]] = []
        if mount.get("device"):
            wanted.append((str(mount["device"]), False))
        if mount.get("disk") and mount.get("disk") != mount.get("device"):
            wanted.append((str(mount["disk"]), True))
        for name, is_parent in wanted:
            stats = diskstats_all.get(name)
            if stats is not None:
                disk_selected = dict(stats)
                disk_selected["is_parent"] = is_parent
                break
        if not disk_selected and wanted:
            errors.append(f"no /proc/diskstats entry for {[w[0] for w in wanted]}")

    cpu_text = _read_text(proc / "stat", errors)
    cpu = parse_proc_stat(cpu_text) if cpu_text else {}
    mem_text = _read_text(proc / "meminfo", errors)
    memory = parse_meminfo(mem_text) if mem_text else {}
    load_text = _read_text(proc / "loadavg", errors)
    loadavg = parse_loadavg(load_text) if load_text else parse_loadavg("")

    unit_samples: dict[str, dict[str, Any]] = {}
    for unit in units or ():
        unit_samples[str(unit)] = _collect_unit(str(unit), proc_root, run_cmd, systemctl_bin)
    container_samples: dict[str, dict[str, Any]] = {}
    for container in containers or ():
        container_samples[str(container)] = _collect_container(str(container), proc_root, run_cmd, docker_bin)

    return {
        "ts": time.time(),
        "utc": datetime.now(timezone.utc).isoformat(timespec="milliseconds"),
        "mount": mount,
        "filesystem": fs,
        "diskstats": disk_selected,
        "cpu": cpu,
        "memory": memory,
        "loadavg": loadavg,
        "units": unit_samples,
        "containers": container_samples,
        "derived": {},
        "errors": errors,
    }


# ---------------------------------------------------------------------------
# pressure protection
# ---------------------------------------------------------------------------


def _sample_ts(sample: dict[str, Any]) -> float | None:
    value = _to_float(sample.get("ts"))
    if value is not None:
        return value
    value = _to_float(sample.get("time"))
    if value is not None:
        return value
    utc = sample.get("utc")
    if isinstance(utc, str):
        try:
            return datetime.fromisoformat(utc.replace("Z", "+00:00")).timestamp()
        except ValueError:
            return None
    return None


def _mem_available_mib(sample: dict[str, Any]) -> float | None:
    memory = sample.get("memory") or {}
    value = _to_float(memory.get("mem_available_mib"))
    if value is None:
        value = _to_float(sample.get("mem_avail_mib"))
    return value


def _swap_used_mib(sample: dict[str, Any]) -> float | None:
    memory = sample.get("memory") or {}
    value = _to_float(memory.get("swap_used_mib"))
    if value is None:
        value = _to_float(sample.get("swap_used_mib"))
    return value


def _disk_avail_gib(sample: dict[str, Any]) -> tuple[float | None, str | None]:
    filesystem = sample.get("filesystem") or {}
    mount = sample.get("mount") or {}
    for key in ("avail_gib", "free_gib"):
        value = _to_float(filesystem.get(key))
        if value is not None:
            return value, filesystem.get("mount_path") or mount.get("mountpoint") or mount.get("requested_path")
    for key in ("disk_avail_gib", "disk_free_gib"):
        value = _to_float(sample.get(key))
        if value is not None:
            return value, None
    return None, None


def evaluate_pressure(
    samples: Iterable[dict[str, Any]],
    mem_floor_mib: float = 512,
    mem_sustain_s: float = 10,
    disk_floor_gib: float = 2.0,
) -> list[dict[str, Any]]:
    """Return pressure alerts for a sample series.

    - ``mem_avail_low``: MemAvailable strictly below ``mem_floor_mib`` for a
      continuous run of at least ``mem_sustain_s`` seconds.
    - ``swap_growth``: swap used grew by at least ``DEFAULT_SWAP_GROWTH_MIB``
      (256 MiB) inside a window of at most ``DEFAULT_SWAP_GROWTH_WINDOW_S``
      (60 s).
    - ``disk_avail_low``: filesystem available space strictly below
      ``disk_floor_gib`` in any sample.
    """
    series = list(samples)
    alerts: list[dict[str, Any]] = []

    # 1. Sustained low available memory.
    run_start_ts: float | None = None
    run_last_ts: float | None = None
    run_min: float | None = None
    run_last: float | None = None
    run_start_idx = 0
    run_count = 0
    for idx, sample in enumerate(series):
        value = _mem_available_mib(sample)
        ts = _sample_ts(sample)
        below = value is not None and value < mem_floor_mib
        if below and ts is not None:
            if run_start_ts is None:
                run_start_ts = ts
                run_start_idx = idx
                run_min = value
                run_count = 1
            else:
                run_min = min(run_min, value) if run_min is not None else value
                run_count += 1
            run_last_ts = ts
            run_last = value
            duration = run_last_ts - run_start_ts
            if duration >= mem_sustain_s - 1e-9:
                alerts.append(
                    {
                        "kind": "mem_avail_low",
                        "severity": "critical",
                        "message": (
                            f"MemAvailable below {mem_floor_mib} MiB for {duration:.1f}s "
                            f"(min {run_min:.3f} MiB, floor {mem_floor_mib} MiB)"
                        ),
                        "value_mib": round(run_min, 3),
                        "last_mib": round(run_last, 3),
                        "threshold_mib": mem_floor_mib,
                        "duration_s": round(duration, 3),
                        "start_ts": run_start_ts,
                        "end_ts": run_last_ts,
                        "sample_count": run_count,
                        "start_index": run_start_idx,
                    }
                )
                break
        else:
            run_start_ts = None
            run_last_ts = None
            run_min = None
            run_last = None
            run_count = 0

    # 2. Rapid swap growth inside a sliding window.
    best: dict[str, Any] | None = None
    window: list[tuple[float, float]] = []
    for sample in series:
        ts = _sample_ts(sample)
        used = _swap_used_mib(sample)
        if ts is None or used is None:
            window.clear()
            continue
        window.append((ts, used))
        while window and ts - window[0][0] > DEFAULT_SWAP_GROWTH_WINDOW_S:
            window.pop(0)
        for base_ts, base_used in window[:-1]:
            duration = ts - base_ts
            if duration <= 0:
                continue
            delta = used - base_used
            if delta >= DEFAULT_SWAP_GROWTH_MIB and (best is None or delta > best["delta_mib"]):
                best = {
                    "delta_mib": delta,
                    "start_ts": base_ts,
                    "end_ts": ts,
                    "duration_s": duration,
                    "baseline_mib": base_used,
                    "peak_mib": used,
                }
    if best is not None:
        duration = best["duration_s"]
        alerts.append(
            {
                "kind": "swap_growth",
                "severity": "warning",
                "message": (
                    f"swap used grew {best['delta_mib']:.1f} MiB in {duration:.1f}s "
                    f"(threshold {DEFAULT_SWAP_GROWTH_MIB} MiB / "
                    f"{DEFAULT_SWAP_GROWTH_WINDOW_S}s)"
                ),
                "delta_mib": round(best["delta_mib"], 3),
                "threshold_mib": DEFAULT_SWAP_GROWTH_MIB,
                "window_s": DEFAULT_SWAP_GROWTH_WINDOW_S,
                "duration_s": round(duration, 3),
                "rate_mib_s": round(best["delta_mib"] / duration, 3),
                "baseline_mib": round(best["baseline_mib"], 3),
                "peak_mib": round(best["peak_mib"], 3),
                "start_ts": best["start_ts"],
                "end_ts": best["end_ts"],
            }
        )

    # 3. Low disk space (any sample).
    lowest: tuple[float, float | None, str | None, float | None, float | None] | None = None
    for sample in series:
        value, mount_path = _disk_avail_gib(sample)
        if value is None or value >= disk_floor_gib:
            continue
        ts = _sample_ts(sample)
        if lowest is None or value < lowest[0]:
            lowest = (value, ts, mount_path, ts, ts)
        elif lowest is not None:
            lowest = (lowest[0], lowest[1], lowest[2], lowest[3], ts)
    if lowest is not None:
        value, first_ts, mount_path, _, last_ts = lowest
        alerts.append(
            {
                "kind": "disk_avail_low",
                "severity": "critical",
                "message": (
                    f"filesystem available space {value:.3f} GiB below floor "
                    f"{disk_floor_gib} GiB"
                    + (f" on {mount_path}" if mount_path else "")
                ),
                "avail_gib": round(value, 3),
                "threshold_gib": disk_floor_gib,
                "mount_path": mount_path,
                "first_ts": first_ts,
                "last_ts": last_ts,
            }
        )

    return alerts


# ---------------------------------------------------------------------------
# continuous observation loop
# ---------------------------------------------------------------------------


def _derive_rates(prev: dict[str, Any], cur: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    p_ts = _sample_ts(prev)
    c_ts = _sample_ts(cur)
    dt = c_ts - p_ts if p_ts is not None and c_ts is not None else 0.0
    if dt <= 0:
        return out
    pc = prev.get("cpu") or {}
    cc = cur.get("cpu") or {}
    if pc.get("total_jiffies") is not None and cc.get("total_jiffies") is not None:
        d_total = cc["total_jiffies"] - pc["total_jiffies"]
        d_busy = (cc.get("busy_jiffies") or 0) - (pc.get("busy_jiffies") or 0)
        if d_total > 0:
            out["cpu_busy_pct"] = round(100.0 * max(0, d_busy) / d_total, 2)
    pd = prev.get("diskstats") or {}
    cd = cur.get("diskstats") or {}
    if pd and cd and pd.get("name") == cd.get("name"):
        for key, out_key in (("read_mib", "disk_read_mib_s"), ("write_mib", "disk_write_mib_s")):
            if pd.get(key) is not None and cd.get(key) is not None:
                out[out_key] = round(max(0.0, cd[key] - pd[key]) / dt, 4)
        if pd.get("io_ms") is not None and cd.get("io_ms") is not None:
            out["disk_io_util_pct"] = round(
                100.0 * max(0.0, cd["io_ms"] - pd["io_ms"]) / (dt * 1000.0), 2
            )
    p_swap = _swap_used_mib(prev)
    c_swap = _swap_used_mib(cur)
    if p_swap is not None and c_swap is not None:
        out["swap_used_delta_mib"] = round(c_swap - p_swap, 3)
    return out


def _wait_for_next(
    seconds: float,
    stop_file: str | Path | None,
    mono: Callable[[], float],
    sleep: Callable[[float], None],
) -> bool:
    """Sleep up to ``seconds``; return False early if the stop file appears."""
    deadline = mono() + max(0.0, seconds)
    while True:
        if stop_file is not None and Path(stop_file).exists():
            return False
        remaining = deadline - mono()
        if remaining <= 0:
            return True
        sleep(min(0.1, remaining))


def run_observe(
    run_dir: str | Path | None = None,
    out_path: str | Path | None = None,
    *,
    mount_path: str = "/data/traceforge",
    interval: float = 2.0,
    max_seconds: float = 0.0,
    stop_file: str | Path | None = None,
    units: Sequence[str] | None = DEFAULT_UNITS,
    containers: Sequence[str] | None = DEFAULT_CONTAINERS,
    run: str | None = None,
    scene: str | None = None,
    tasks: Sequence[str] | None = None,
    case_id: str | None = None,
    trace_id: str | None = None,
    mem_floor_mib: float = 512,
    mem_sustain_s: float = 10,
    disk_floor_gib: float = 2.0,
    proc_root: str | Path = "/proc",
    sys_root: str | Path = "/sys",
    statvfs_fn: Callable[[str], Any] | None = None,
    runner: Runner | None = None,
    systemctl_bin: str = "systemctl",
    docker_bin: str = "docker",
    write: bool = True,
    max_samples: int | None = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
    now: Callable[[], float] = time.time,
) -> dict[str, Any]:
    """Sample continuously until ``max_seconds``, ``--stop-file`` or interrupt.

    Each record is appended as one JSON line to ``resources.jsonl`` (by default
    ``<run_dir>/resources.jsonl``).  A final ``alerts.jsonl`` holds any pressure
    alerts from :func:`evaluate_pressure`.
    """
    if out_path is None:
        out_file = Path(run_dir) / "resources.jsonl" if run_dir is not None else Path("resources.jsonl")
    else:
        out_file = Path(out_path)
    alerts_file = out_file.parent / "alerts.jsonl"
    if interval <= 0:
        interval = 0.01

    samples: list[dict[str, Any]] = []
    started = monotonic()
    stopped_by = "completed"
    prev: dict[str, Any] | None = None

    if write:
        out_file.parent.mkdir(parents=True, exist_ok=True)
    out_fp = out_file.open("w", encoding="utf-8") if write else None
    try:
        while True:
            if stop_file is not None and Path(stop_file).exists():
                stopped_by = "stop_file"
                break
            if max_seconds and monotonic() - started >= max_seconds:
                stopped_by = "max_seconds"
                break
            if max_samples is not None and len(samples) >= max_samples:
                stopped_by = "max_samples"
                break

            sample = sample_once(
                mount_path,
                units,
                containers,
                proc_root=proc_root,
                sys_root=sys_root,
                statvfs_fn=statvfs_fn,
                runner=runner,
                systemctl_bin=systemctl_bin,
                docker_bin=docker_bin,
            )
            ts = float(now())
            sample["ts"] = ts
            sample["utc"] = datetime.fromtimestamp(ts, timezone.utc).isoformat(timespec="milliseconds")
            if prev is not None:
                sample["derived"] = _derive_rates(prev, sample)
            meta: dict[str, Any] = {
                "run": run,
                "scene": scene,
                "tasks": list(tasks) if tasks else [],
                "interval_s": interval,
            }
            if case_id is not None:
                meta["case_id"] = case_id
                sample["case_id"] = case_id
            if trace_id is not None:
                meta["trace_id"] = trace_id
                sample["trace_id"] = trace_id
            sample["meta"] = meta
            samples.append(sample)
            if out_fp is not None:
                out_fp.write(json.dumps(sample, ensure_ascii=False, sort_keys=True) + "\n")
                out_fp.flush()
            prev = sample

            if max_samples is not None and len(samples) >= max_samples:
                stopped_by = "max_samples"
                break
            if max_seconds and monotonic() - started >= max_seconds:
                stopped_by = "max_seconds"
                break
            wait_for = interval
            if max_seconds:
                remaining = max_seconds - (monotonic() - started)
                if remaining <= 0:
                    stopped_by = "max_seconds"
                    break
                wait_for = min(wait_for, remaining)
            if not _wait_for_next(wait_for, stop_file, monotonic, sleep):
                stopped_by = "stop_file"
                break
    except KeyboardInterrupt:
        stopped_by = "interrupt"
    finally:
        if out_fp is not None:
            out_fp.close()

    alerts = evaluate_pressure(
        samples,
        mem_floor_mib=mem_floor_mib,
        mem_sustain_s=mem_sustain_s,
        disk_floor_gib=disk_floor_gib,
    )
    if write:
        alerts_file.parent.mkdir(parents=True, exist_ok=True)
        with alerts_file.open("w", encoding="utf-8") as fp:
            for alert in alerts:
                fp.write(json.dumps(alert, ensure_ascii=False, sort_keys=True) + "\n")
    return {
        "samples": len(samples),
        "out_path": str(out_file) if write else None,
        "alerts_path": str(alerts_file) if write else None,
        "alerts": alerts,
        "stopped_by": stopped_by,
        "interval_s": interval,
        "max_seconds": max_seconds,
    }


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _split_csv(value: str | None) -> list[str]:
    if not value:
        return []
    return [item.strip() for item in value.split(",") if item.strip()]


def run_observe_cli(args: argparse.Namespace) -> int:
    result = run_observe(
        run_dir=getattr(args, "run_dir", None),
        out_path=getattr(args, "out", None),
        mount_path=args.mount_path,
        interval=args.interval,
        max_seconds=args.max_seconds,
        stop_file=args.stop_file,
        units=_split_csv(args.units),
        containers=_split_csv(args.containers),
        run=args.run,
        scene=args.scene,
        tasks=_split_csv(args.tasks) or None,
        case_id=getattr(args, "case_id", None),
        trace_id=getattr(args, "trace_id", None),
        mem_floor_mib=args.mem_floor_mib,
        mem_sustain_s=args.mem_sustain_s,
        disk_floor_gib=args.disk_floor_gib,
        systemctl_bin=args.systemctl_bin,
        docker_bin=args.docker_bin,
    )
    print(
        f"observe: samples={result['samples']} stopped_by={result['stopped_by']} "
        f"alerts={len(result['alerts'])} out={result['out_path']}"
    )
    for alert in result["alerts"]:
        print(f"ALERT {alert['kind']}: {alert['message']}")
    return 0


def register_parser(subparsers: argparse._SubParsersAction) -> argparse.ArgumentParser:
    parser = subparsers.add_parser(
        "observe",
        help="Sample host, mount, systemd unit and container resources over time",
        description="Collect a resource time series (resources.jsonl) and pressure alerts.",
    )
    parser.add_argument("--mount-path", default="/data/traceforge", help="filesystem path to inspect")
    parser.add_argument("--run-dir", help="run evidence directory (default output: <run-dir>/resources.jsonl)")
    parser.add_argument("--out", help="explicit resources.jsonl output path")
    parser.add_argument("--interval", type=float, default=2.0, help="sampling interval in seconds")
    parser.add_argument("--max-seconds", type=float, default=0.0, help="stop after this many seconds (0 = no limit)")
    parser.add_argument("--stop-file", help="exit gracefully once this file exists")
    parser.add_argument("--run", help="run identifier recorded on every sample")
    parser.add_argument("--scene", help="scene name recorded on every sample")
    parser.add_argument("--tasks", help="comma separated task identifiers (e.g. L1,L2,S)")
    parser.add_argument("--case-id", help="case identifier recorded for summarize joins")
    parser.add_argument("--trace-id", help="trace identifier recorded for summarize joins")
    parser.add_argument("--units", default=",".join(DEFAULT_UNITS), help="comma separated systemd units (empty for none)")
    parser.add_argument("--containers", default=",".join(DEFAULT_CONTAINERS), help="comma separated docker containers")
    parser.add_argument("--mem-floor-mib", type=float, default=512.0)
    parser.add_argument("--mem-sustain-s", type=float, default=10.0)
    parser.add_argument("--disk-floor-gib", type=float, default=2.0)
    parser.add_argument("--systemctl-bin", default="systemctl")
    parser.add_argument("--docker-bin", default="docker")
    parser.set_defaults(func=run_observe_cli)
    return parser

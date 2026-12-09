"""Filesystem measurements and bounded, single-flight usage snapshots."""

import logging
import os
import shutil
import stat
import threading
import time
from collections import Counter
from collections.abc import Callable
from contextlib import AbstractContextManager, contextmanager, nullcontext
from dataclasses import asdict, dataclass
from pathlib import Path

logger = logging.getLogger(__name__)
USAGE_TTL_SECONDS = 300
SCAN_INTERVAL_SECONDS = 60
SCAN_BUDGET_SECONDS = 12


def volume_capacity(path: Path, *, gc_min_free: int = 0) -> dict:
    if hasattr(os, "statvfs"):
        fs = os.statvfs(path)
        size = fs.f_frsize or fs.f_bsize
        total = fs.f_blocks * size
        used = (fs.f_blocks - fs.f_bfree) * size
        free = fs.f_bavail * size
        inodes = (fs.f_files, fs.f_files - fs.f_ffree, fs.f_favail) if fs.f_files else (None, None, None)
    else:
        total, used, free = shutil.disk_usage(path)
        inodes = (None, None, None)
    percent = 100 * used / (used + free) if used + free else 0
    inode_percent = 100 * inodes[1] / inodes[0] if inodes[0] else 0
    pressure = max(percent, inode_percent)
    return {
        "total_bytes": total,
        "used_bytes": used,
        "free_bytes": free,
        "used_percent": round(percent, 1),
        "gc_min_free_bytes": gc_min_free,
        "inodes_total": inodes[0],
        "inodes_used": inodes[1],
        "inodes_free": inodes[2],
        "status": "critical"
        if pressure >= 90 or free < gc_min_free
        else ("warning" if pressure >= 80 or free <= 2 * gc_min_free else "healthy"),
    }


def is_link(info: os.stat_result) -> bool:
    return stat.S_ISLNK(info.st_mode) or bool(
        getattr(info, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0)
    )


@dataclass
class DirectoryUsage:
    bytes: int = 0
    file_count: int = 0
    item_count: int = 0
    complete: bool = True


def _count_file(info: os.stat_result, usage: DirectoryUsage, hardlinks: set[int]) -> int:
    usage.file_count += 1
    if info.st_nlink > 1:
        if info.st_ino in hardlinks:
            return 0
        hardlinks.add(info.st_ino)
    size = info.st_blocks * 512 if hasattr(info, "st_blocks") else info.st_size
    usage.bytes += size
    return size


@contextmanager
def _open_directory(path: Path, expected: os.stat_result):
    # POSIX uses the descriptor for traversal and never follows a replacement link.
    if os.scandir in os.supports_fd:
        fd = os.open(path, os.O_NOFOLLOW | os.O_DIRECTORY)
        try:
            actual = os.fstat(fd)
            if (actual.st_dev, actual.st_ino) != (expected.st_dev, expected.st_ino):
                raise FileNotFoundError(path)
            with os.scandir(fd) as entries:
                yield entries
        finally:
            os.close(fd)
    else:
        actual = path.lstat()
        if is_link(actual) or (actual.st_dev, actual.st_ino) != (expected.st_dev, expected.st_ino):
            raise FileNotFoundError(path)
        with os.scandir(path) as entries:
            yield entries


def _directory_stat(path: Path, usage: DirectoryUsage) -> os.stat_result | None:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    except OSError:
        usage.complete = False
        return None
    if is_link(info) or not stat.S_ISDIR(info.st_mode):
        usage.complete = False
        return None
    return info


def scan_directory(
    root: Path, deadline: float, *, owner_depth: int = 0, exclude: frozenset[str] = frozenset()
) -> tuple[dict, Counter[str]]:
    """Count per-file allocated blocks where available. Stay on the starting filesystem."""
    usage = DirectoryUsage()
    owners: Counter[str] = Counter()
    info = _directory_stat(root, usage)
    if info is None:
        return asdict(usage), owners
    device = info.st_dev
    pending = [(root, info, 0, None)]
    hardlinks: set[int] = set()
    while pending and time.monotonic() < deadline:
        path, expected, depth, owner = pending.pop()
        try:
            with _open_directory(path, expected) as entries:
                for entry in entries:
                    if time.monotonic() >= deadline:
                        usage.complete = False
                        return asdict(usage), owners
                    if depth == 0 and entry.name in exclude:
                        continue
                    try:
                        # Windows DirEntry.stat omits device and inode identity.
                        info = (
                            os.stat(path / entry.name, follow_symlinks=False)
                            if os.name == "nt"
                            else entry.stat(follow_symlinks=False)
                        )
                    except FileNotFoundError:
                        continue
                    except OSError:
                        usage.complete = False
                        continue
                    if is_link(info) or info.st_dev != device:
                        continue
                    if depth == 0:
                        usage.item_count += 1
                    entry_owner = entry.name if depth + 1 == owner_depth else owner
                    if stat.S_ISDIR(info.st_mode):
                        pending.append((path / entry.name, info, depth + 1, entry_owner))
                    elif stat.S_ISREG(info.st_mode):
                        size = _count_file(info, usage, hardlinks)
                        if entry_owner:
                            owners[entry_owner] += size
        except FileNotFoundError:
            continue
        except OSError:
            usage.complete = False
    usage.complete = usage.complete and not pending
    return asdict(usage), owners


class UsageCache:
    """Start scans off the request path, retain a completed sample through failed refreshes."""

    def __init__(
        self,
        scan: Callable[[float], dict],
        *,
        load: Callable[[], dict] | None = None,
        save: Callable[[dict], None] | None = None,
        guard: Callable[[], AbstractContextManager] = nullcontext,
        invalidated_at: Callable[[], float] = lambda: 0,
    ):
        self._scan = scan
        self._load = load or (lambda: self._state)
        self._save = save or self._save_local
        self._guard = guard
        self._invalidated_at = invalidated_at
        self._state: dict = {}
        self._flight = threading.Lock()

    def _save_local(self, state: dict) -> None:
        self._state = state

    def _status(self, state: dict, now: float) -> tuple[bool, bool]:
        sample = state.get("sample") or {}
        sampled_at = sample.get("scanned_at", 0)
        stale = (
            not sample
            or not sample["complete"]
            or now - sampled_at >= USAGE_TTL_SECONDS
            or sampled_at < self._invalidated_at()
        )
        return stale, now - state.get("attempted_at", 0) >= SCAN_INTERVAL_SECONDS

    def get(self, *, refresh: bool = False) -> tuple[dict, dict]:
        state = self._load()
        now = time.time()
        stale, allowed = self._status(state, now)
        started_here = (stale or refresh) and allowed and self._flight.acquire(blocking=False)
        if started_here:
            try:
                threading.Thread(target=self._run, args=(refresh,), name="storage-usage-scan", daemon=True).start()
            except BaseException:
                self._flight.release()
                raise
        sample = state.get("sample") or {}
        running = (
            started_here
            or self._flight.locked()
            or (state.get("scanning") and now - state.get("attempted_at", 0) < SCAN_BUDGET_SECONDS * 2)
        )
        status = "scanning" if running else "unavailable"
        if not running and sample:
            status = "partial" if not sample["complete"] else "stale" if stale else "ready"
        return {
            "status": status,
            "scanned_at": sample.get("scanned_at"),
            "last_attempt_complete": state.get("last_attempt_complete"),
            "retry_after_seconds": max(0, int(state.get("attempted_at", 0) + SCAN_INTERVAL_SECONDS - now + 0.999)),
            "basis": "allocated" if os.name != "nt" else "apparent",
        }, sample

    def _run(self, refresh: bool) -> None:
        try:
            with self._guard():
                state = self._load()
                started = time.time()
                stale, allowed = self._status(state, started)
                if not allowed or not (refresh or stale):
                    return
                state = {**state, "attempted_at": started, "scanning": True}
                self._save(state)
                try:
                    sample = {**self._scan(time.monotonic() + SCAN_BUDGET_SECONDS), "scanned_at": started}
                    if sample["complete"] or not (state.get("sample") or {}).get("complete"):
                        state["sample"] = sample
                    state["last_attempt_complete"] = sample["complete"]
                except Exception:
                    state["last_attempt_complete"] = False
                    logger.exception("Storage usage scan failed")
                finally:
                    self._save({**state, "scanning": False})
        except Exception as exc:
            if getattr(exc, "code", None) != "WORKSPACE_RESOURCE_BUSY":
                logger.exception("Could not update the storage usage snapshot")
        finally:
            self._flight.release()

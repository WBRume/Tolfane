"""Node metrics. The synchronous path never traverses checkout contents."""

import stat
import time
from collections import Counter, defaultdict
from functools import lru_cache
from pathlib import Path

from app.config import settings
from app.core.git_failures import redact
from app.core.storage_stats import UsageCache, is_link, scan_directory, volume_capacity

from . import preview, repo_generations
from .layout import Layout, inside, read_json, write_json

_TASK_NAMESPACES = ("assets", "snapshots_undo", "snapshots_updates", "snapshots_collaboration")


def _record(path: Path) -> dict:
    try:
        info = path.lstat()
        data = read_json(path) if stat.S_ISREG(info.st_mode) and not is_link(info) else None
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def _directories(root: Path):
    try:
        for path in root.iterdir():
            try:
                info = path.lstat()
                if not is_link(info) and stat.S_ISDIR(info.st_mode):
                    yield path, info
            except FileNotFoundError:
                continue
    except FileNotFoundError:
        return


def expired_trash(path: Path, cutoff: float) -> bool:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    return not is_link(info) and stat.S_ISDIR(info.st_mode) and info.st_mtime < cutoff


def _tasks(layout: Layout) -> tuple[dict, dict, Counter[str], Counter[str]]:
    root = layout.root / "state"
    counts: Counter[str] = Counter({"total": 0, "hot": 0, "cold": 0, "provisioning": 0, "cooling_or_waking": 0})
    tasks = {}
    active_refs: Counter[str] = Counter()
    cold_refs: Counter[str] = Counter()
    for record in root.glob("*.json"):
        if record.name == "storage-stats.json":
            continue
        state = _record(record)
        if "ready" not in state or not isinstance(state.get("entries"), list):
            continue
        phase = state.get("cold_phase") or ("COLD" if state.get("cold") else "HOT")
        bucket = {"COLD": "cold", "COOLING": "cooling_or_waking", "WAKING": "cooling_or_waking"}.get(phase, "hot")
        if not state["ready"]:
            phase, bucket = "PROVISIONING", "provisioning"
        try:
            modified = record.lstat().st_mtime
        except FileNotFoundError:
            continue
        counts.update(["total", bucket])
        tasks[record.stem] = {"task_id": record.stem, "cold_phase": phase, "last_active_at": modified}
        refs = {
            key
            for entry in state["entries"]
            if isinstance(entry, dict) and isinstance(entry.get("base"), str)
            if (key := repo_generations.key_for(Path(entry["base"]).name))
        }
        (cold_refs if bucket == "cold" else active_refs).update(refs)
    return dict(counts), tasks, active_refs, cold_refs


def _hibernate_retries(layout: Layout, tasks: dict) -> list[dict]:
    retries = []
    for path in (layout.root / "state" / "hibernate-retries").glob("*.json"):
        value = _record(path)
        if isinstance(value.get("at"), (int, float)) and isinstance(value.get("count"), int):
            task = tasks.get(path.stem, {"task_id": path.stem, "cold_phase": None, "last_active_at": None})
            retries.append({**task, "retry_count": value["count"], "next_retry_at": value["at"]})
    return sorted(retries, key=lambda row: (row["next_retry_at"], row["task_id"]))


def _templates(host) -> Counter[str]:
    counts: Counter[str] = Counter()
    if host.pool:
        for path, _ in _directories(host.layout.root / "templates"):
            if key := repo_generations.key_for(path.name + ".git"):
                counts[key] += len(host.pool._ready(path))
    return counts


def _repositories(host, templates, active_refs, cold_refs, measured: dict) -> list[dict]:
    root = host.layout.root
    routes = {
        path.stem: _record(path)
        for path in (root / "state" / "repo-generations").glob("*.json")
        if repo_generations.key_for(path.stem + ".git") == path.stem
    }
    on_disk: dict[str, list[str]] = defaultdict(list)
    for path, _ in _directories(root / "repos"):
        if key := repo_generations.key_for(path.name):
            on_disk[key].append(path.name)
    result = []
    for key in sorted(on_disk.keys() | routes.keys() | active_refs.keys() | cold_refs.keys()):
        route = routes.get(key, {})
        current = route.get("current", f"{key}.git")
        retired = route.get("retired")
        schedule = _record(root / "state" / "repo-gc" / f"{key}.json")
        deferred = schedule.get("deferred")
        result.append(
            {
                "repo_key": key,
                "current_dir": current
                if isinstance(current, str) and repo_generations.key_for(current) == key
                else None,
                "retired_dir": retired
                if isinstance(retired, str) and repo_generations.key_for(retired) == key
                else None,
                "bytes": sum(measured[name] for name in on_disk[key] if name in measured)
                if any(name in measured for name in on_disk[key])
                else None,
                "template_count": templates[key],
                "template_limit": host.pool.limit,
                "active_task_refs": active_refs[key],
                "cold_task_refs": cold_refs[key],
                "last_heavy_at": schedule.get("last_heavy_completed_at"),
                "next_at": schedule.get("next_at"),
                "retry_heavy_at": schedule.get("retry_heavy_at"),
                "deferred_reason": redact(deferred)[:300] if isinstance(deferred, str) else None,
            }
        )
    return result


def _scan(layout: Layout, deadline: float) -> dict:
    root = layout.root
    snapshots = root / "snapshots"
    specifications = {
        "repos": (root / "repos", 1),
        "assets": (root / "assets", 1),
        "snapshots_undo": (snapshots, 2),
        "snapshots_updates": (snapshots / "repository-updates", 1),
        "snapshots_collaboration": (snapshots / "collaboration", 1),
        "trash": (root / "trash", 0),
        "previews": (root / "previews", 0),
        "transfers": (root / "transfers", 0),
    }
    namespaces = {}
    owners = {}
    for index, (name, (path, depth)) in enumerate(specifications.items()):
        now = time.monotonic()
        share = max(0, deadline - now) / (len(specifications) - index)
        exclude = frozenset(("collaboration", "repository-updates")) if name == "snapshots_undo" else frozenset()
        namespaces[name], owners[name] = scan_directory(path, now + share, owner_depth=depth, exclude=exclude)

    task_bytes: dict[str, dict] = defaultdict(dict)
    for name in _TASK_NAMESPACES:
        for owner, size in owners[name].items():
            task_id = owner.split("_", 1)[0] if name == "snapshots_undo" else owner
            task_bytes[task_id][name] = task_bytes[task_id].get(name, 0) + size
    top = [
        {"task_id": task_id, "bytes": sum(parts.values()), **{name: parts.get(name, 0) for name in _TASK_NAMESPACES}}
        for task_id, parts in task_bytes.items()
    ]
    return {
        "complete": all(value["complete"] for value in namespaces.values()),
        "namespaces": namespaces,
        "repo_bytes": dict(owners["repos"]),
        "top_tasks": sorted(top, key=lambda row: (-row["bytes"], row["task_id"]))[:20],
    }


def _invalidation_path(layout: Layout) -> Path:
    return inside(layout.root / "state", layout.root / "state" / ".storage-stats-invalidated")


def _invalidated_at(layout: Layout) -> float:
    try:
        return _invalidation_path(layout).stat().st_mtime
    except FileNotFoundError:
        return 0


def invalidate_usage(layout: Layout) -> None:
    _invalidation_path(layout).touch()


@lru_cache(maxsize=8)
def _cache(layout: Layout) -> UsageCache:
    path = inside(layout.root / "state", layout.root / "state" / "storage-stats.json")
    return UsageCache(
        lambda deadline: _scan(layout, deadline),
        load=lambda: _record(path),
        save=lambda state: write_json(path, state),
        guard=lambda: layout.lock("storage-stats", timeout=0),
        invalidated_at=lambda: _invalidated_at(layout),
    )


def collect_stats(host, *, refresh_usage: bool = False) -> dict:
    layout = host.layout
    state = layout.root / "state"
    now = time.time()
    usage, sample = _cache(layout).get(refresh=refresh_usage)
    counts, tasks, active_refs, cold_refs = _tasks(layout)
    retries = _hibernate_retries(layout, tasks)
    counts["retry_failed_count"] = len(retries)
    templates = _templates(host)
    namespaces = {key: {**row, "scanned_at": usage["scanned_at"]} for key, row in sample.get("namespaces", {}).items()}
    namespaces["tasks"] = {
        "item_count": sum(1 for _ in _directories(layout.root / "tasks")),
        "shared_reflink": bool(host.pool),
    }
    namespaces["templates"] = {"item_count": sum(templates.values()), "shared_reflink": bool(host.pool)}
    previews = Counter({"active": 0, "expired": 0, "protected": 0})
    boot = repo_generations.boot_id()
    for path in (state / "previews").glob("*.json"):
        detail = _record(path)
        expiry = detail.get("expires")
        if isinstance(expiry, (int, float)):
            previews["expired" if expiry <= now else "active"] += 1
            if expiry <= now and preview.native_preview_protected(detail, boot):
                previews["protected"] += 1
    trash = Counter({"items": 0, "expired": 0})
    cutoff = now - settings.WORKSPACE_TRASH_TTL_HOURS * 3600
    for _, info in _directories(layout.root / "trash"):
        trash["items"] += 1
        trash["expired"] += int(info.st_mtime < cutoff)
    gc = state / "repo-gc"
    return {
        **host.identity(),
        "capacity": volume_capacity(
            layout.root, gc_min_free=settings.WORKSPACE_REPO_GC_MIN_FREE_MIB * 1024**2 if host.pool else 0
        ),
        "usage": usage,
        "tasks": counts,
        "hibernate_retries": retries,
        "hot_tasks": sorted(
            (task for task in tasks.values() if task["cold_phase"] == "HOT"), key=lambda task: task["last_active_at"]
        )[:30],
        "top_tasks": [{**tasks.get(row["task_id"], {}), **row} for row in sample.get("top_tasks", [])],
        "repositories": _repositories(host, templates, active_refs, cold_refs, sample.get("repo_bytes", {}))
        if host.pool
        else [],
        "gc": {
            "enabled": bool(host.pool and settings.WORKSPACE_REPO_GC_INTERVAL_HOURS),
            "last_references_at": _record(gc / "references.json").get("received"),
            "last_cleanup_at": _record(gc / "cleanup.json").get("last_cleanup_at"),
            "deferred_reason": _record(gc / "status.json").get("deferred_reason"),
        },
        "namespaces": namespaces,
        "previews": {**previews, "bytes": namespaces.get("previews", {}).get("bytes")},
        "trash": {**trash, "bytes": namespaces.get("trash", {}).get("bytes")},
    }

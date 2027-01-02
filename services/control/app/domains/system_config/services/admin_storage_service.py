"""Platform storage overview and the maintenance operations exposed to administrators."""

import asyncio
import time
from collections import Counter
from contextlib import asynccontextmanager
from functools import lru_cache
from pathlib import Path

from redis.exceptions import RedisError
from sqlalchemy import func

from app.config import _resolve_backend_path, settings
from app.core.distributed_lock import LockAcquireTimeout, RedisLockUnavailableError, get_lock_provider, lock_task
from app.core.git_failures import redact
from app.core.offload import run_db_txn, run_file_job
from app.core.redis_client import get_redis_client
from app.core.source_validation import repo_key
from app.core.storage_stats import SCAN_INTERVAL_SECONDS, UsageCache, scan_directory, volume_capacity
from app.core.timestamps import utc_isoformat
from app.domains.auth.models.user import Workspace
from app.domains.task.models.task import Task
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.workspace.models.workspace_repository import WorkspaceRepository
from app.workspace_node import client, maintenance
from app.workspace_node.health import compute_node_heat, health_monitor
from app.workspace_node.registry import registry
from app.workspace_node.scheduler import USAGE_KEYS, node_usage_counts

NODE_STATS_TIMEOUT_SECONDS = 6.0
NODE_CARD_STATS_TIMEOUT_SECONDS = 2.5


def _local_paths() -> tuple[tuple[str, Path], ...]:
    return (
        ("skills", Path(settings.SKILLS_STORAGE_ROOT_ABS)),
        ("evidence", Path(settings.TASK_EVIDENCE_ATTACHMENT_ROOT)),
        ("transfers", Path(settings.WORKSPACE_TRANSFER_TEMP_DIR).absolute()),
        (
            "local_assets",
            Path(_resolve_backend_path("storage/local-resource-assets", fallback="storage/local-resource-assets")),
        ),
    )


@lru_cache(maxsize=4)
def _local_cache(paths: tuple[tuple[str, Path], ...]) -> UsageCache:
    def scan(deadline: float) -> dict:
        rows = {}
        measured = {}
        for index, (name, path) in enumerate(paths):
            now = time.monotonic()
            if path not in measured:
                measured[path], _ = scan_directory(path, now + max(0, deadline - now) / (len(paths) - index))
            rows[name] = measured[path]
        return {"namespaces": rows, "complete": all(row["complete"] for row in rows.values())}

    return UsageCache(scan)


def _volume(path: Path) -> tuple[str, Path] | None:
    for candidate in (path, *path.parents):
        try:
            info = candidate.stat()
            key = str(info.st_dev) if info.st_dev else candidate.anchor
            return key, candidate
        except FileNotFoundError:
            continue
        except OSError:
            break
    return None


def _local_stats(refresh_usage: bool) -> dict:
    paths = tuple((name, path.resolve()) for name, path in _local_paths())
    usage, sample = _local_cache(paths).get(refresh=refresh_usage)
    volumes = {}
    directories = []
    for name, path in paths:
        volume = _volume(path)
        key = volume[0] if volume else None
        if volume and key not in volumes:
            try:
                volumes[key] = {"id": key, "path": volume[1].as_posix(), "capacity": volume_capacity(volume[1])}
            except OSError:
                key = None
        rows = sample.get("namespaces", {})
        directories.append({"key": name, "path": path.as_posix(), "volume_id": key, "usage": rows.get(name)})
    return {"usage": usage, "volumes": list(volumes.values()), "directories": directories}


def _num(value):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    return int(value)


def _capacity_numbers(capacity) -> tuple[int | None, int | None, int | None, float | None]:
    if not isinstance(capacity, dict):
        return None, None, None, None
    total = _num(capacity.get("total_bytes", capacity.get("total")))
    used = _num(capacity.get("used_bytes", capacity.get("used")))
    free = _num(capacity.get("free_bytes", capacity.get("free")))
    if used is None and total is not None and free is not None:
        used = max(0, total - free)
    if free is None and total is not None and used is not None:
        free = max(0, total - used)
    ratio = None
    if total and total > 0 and used is not None:
        ratio = max(0.0, min(1.0, float(used) / float(total)))
    return total, used, free, ratio


def _node_stats(refresh_usage: bool, node_id: str | None = None) -> dict:
    nodes = registry.list_all()
    if not nodes:
        return {"status": "disabled"}
    config = None
    if node_id:
        config = registry.get(node_id)
        if config is None:
            return {"status": "unreachable", "error_code": "EXECUTION_NODE_NOT_FOUND", "node_id": node_id}
    else:
        config = next((node for node in nodes if node.status == "enabled"), nodes[0])
    try:
        return {
            **client.call("node.stats", node_id=config.node_id, refresh_usage=refresh_usage),
            "node_id": config.node_id,
            "status": "online",
        }
    except (GitWorktreeError, OSError, ValueError, KeyError, TimeoutError) as exc:
        code = getattr(exc, "code", None) or "WORKSPACE_STORAGE_UNAVAILABLE"
        status_code = getattr(exc, "status_code", None)
        if status_code == 404:
            code = "WORKSPACE_AGENT_STATS_UNSUPPORTED"
        return {"status": "unreachable", "error_code": code, "node_id": config.node_id}


async def _isolated_node_stats(
    node_id: str,
    refresh_usage: bool,
    *,
    timeout: float = NODE_STATS_TIMEOUT_SECONDS,
) -> dict:
    try:
        return await asyncio.wait_for(
            run_file_job(_node_stats, refresh_usage, node_id),
            timeout=timeout,
        )
    except asyncio.CancelledError:
        raise
    except TimeoutError:
        return {"status": "unreachable", "error_code": "WORKSPACE_AGENT_READ_TIMEOUT", "node_id": node_id}
    except Exception as exc:
        code = getattr(exc, "code", None) or "WORKSPACE_STORAGE_UNAVAILABLE"
        return {"status": "unreachable", "error_code": code, "node_id": node_id}


def _select_storage_node(nodes, node_id: str | None):
    if node_id is not None:
        requested = str(node_id).strip()
        config = registry.get(requested) if requested else None
        if config is None:
            raise GitWorktreeError("执行节点不存在。", status_code=404, code="EXECUTION_NODE_NOT_FOUND")
        return config
    if not nodes:
        return None
    for config in nodes:
        if health_monitor.get(config.node_id).health_status == "healthy":
            return config
    for config in nodes:
        if health_monitor.get(config.node_id).workspace_agent_ok:
            return config
    return nodes[0]


def _task_counts(db) -> dict:
    counts: Counter[str] = Counter({"total": 0, "server": 0, "local": 0, "running": 0})
    statuses: Counter[str] = Counter()
    rows = db.query(Task.execution_location, Task.status, func.count(Task.id)).group_by(
        Task.execution_location,
        Task.status,
    )
    for location, status, count in rows:
        counts["total"] += count
        if location in {"SERVER", "LOCAL"}:
            counts[location.lower()] += count
        if status:
            statuses[status.value] += count
    counts["running"] = statuses["RUNNING"]
    return {**counts, "by_status": dict(statuses)}


def _enrich_tasks(db, node: dict, *, node_id: str | None = None, strategy: str | None = None) -> None:
    keys = ("hibernate_retries", "hot_tasks", "top_tasks")
    ids = sorted({row["task_id"] for key in keys for row in (node.get(key) or [])})
    node_id = node_id or node.get("node_id")
    strategy = strategy or node.get("strategy")
    if not ids or not isinstance(node_id, str) or not node_id:
        return
    details = {}
    foreign_ids: set[str] = set()
    for offset in range(0, len(ids), 500):
        rows = (
            db.query(
                Task.id,
                Task.name,
                Task.status,
                Task.updated_at,
                Task.workspace_id,
                Workspace.name,
                Workspace.workspace_host,
            )
            .join(Workspace, Workspace.id == Task.workspace_id)
            .filter(Task.id.in_(ids[offset : offset + 500]))
            .all()
        )
        for task_id, name, status, updated, workspace_id, workspace_name, host in rows:
            matches = (
                isinstance(host, dict)
                and host.get("node_id") == node_id
                and (not strategy or host.get("strategy") == strategy)
            )
            if not matches:
                foreign_ids.add(task_id)
                continue
            details[task_id] = {
                "task_name": name,
                "task_status": getattr(status, "value", status),
                "workspace_name": workspace_name,
                "workspace_id": workspace_id,
                "updated_at": utc_isoformat(updated) if updated else None,
            }
    for key in keys:
        kept = []
        for row in node.get(key) or []:
            task_id = row.get("task_id")
            if task_id in foreign_ids:
                continue
            if task_id in details:
                row.update(details[task_id])
            kept.append(row)
        node[key] = kept


def _enrich_repositories(db, node: dict, *, node_id: str | None = None, strategy: str | None = None) -> None:
    repositories = {row["repo_key"]: row for row in (node.get("repositories") or [])}
    if not repositories:
        return
    node_id = node_id or node.get("node_id")
    if not isinstance(node_id, str) or not node_id:
        return
    config = registry.get(node_id)
    strategy = strategy or node.get("strategy") or (config.storage_strategy if config is not None else None)
    bound_here = [
        Workspace.workspace_host.isnot(None),
        Workspace.workspace_host["node_id"].as_string() == node_id,
    ]
    if strategy:
        bound_here.append(Workspace.workspace_host["strategy"].as_string() == strategy)
    legacy = db.query(Workspace.git_repo_url).filter(*bound_here, Workspace.git_repo_url.isnot(None))
    current = (
        db.query(WorkspaceRepository.repo_url)
        .join(
            Workspace,
            Workspace.id == WorkspaceRepository.workspace_id,
        )
        .filter(*bound_here)
    )
    for (url,) in current.union(legacy):
        if not url:
            continue
        try:
            row = repositories.get(repo_key(url))
        except ValueError:
            continue
        if row is not None:
            row["repo_url"] = redact(url)


def _business_stats(db, node: dict, *, node_id: str | None = None, strategy: str | None = None) -> dict:
    counts = _task_counts(db)
    if node.get("status") == "online":
        _enrich_tasks(db, node, node_id=node_id, strategy=strategy)
        _enrich_repositories(db, node, node_id=node_id, strategy=strategy)
    return counts


def _build_node_cards(
    db,
    nodes,
    stats_by_node: dict[str, dict],
    selected_node_id: str | None,
) -> list[dict]:
    usage_map = node_usage_counts(db, [node.node_id for node in nodes]) if nodes else {}
    cards = []
    for config in nodes:
        usage = usage_map.get(config.node_id) or dict.fromkeys(USAGE_KEYS, 0)
        snapshot = health_monitor.get(config.node_id)
        online = bool(snapshot.workspace_agent_ok)
        error_code = None if snapshot.workspace_agent_ok else snapshot.workspace_agent_error_code
        hot_count = int(usage.get("active_sessions", 0))
        capacity = snapshot.capacity
        node_stats = stats_by_node.get(config.node_id)
        if isinstance(node_stats, dict):
            if node_stats.get("status") == "online":
                online = True
                capacity = node_stats.get("capacity") or capacity
                error_code = None
                tasks = node_stats.get("tasks")
                hot = _num(tasks.get("hot")) if isinstance(tasks, dict) else None
                if hot is not None and hot >= 0:
                    hot_count = hot
                else:
                    hot_tasks = node_stats.get("hot_tasks")
                    if isinstance(hot_tasks, list):
                        hot_count = len(hot_tasks)
            elif node_stats.get("status") == "unreachable":
                online = False
                error_code = node_stats.get("error_code") or error_code
        total, used, free, ratio = _capacity_numbers(capacity)
        heat = compute_node_heat(
            workspace_count=int(usage.get("workspace_count", 0)),
            pending_workspace_count=int(usage.get("pending_workspace_count", 0)),
            max_workspaces=config.max_workspaces,
            active_sessions=int(usage.get("active_sessions", 0)),
            max_concurrent_sessions=config.max_concurrent_sessions,
            disk_used_ratio=ratio,
            hot_task_count=hot_count,
        )
        cards.append(
            {
                "node_id": config.node_id,
                "display_name": config.display_name,
                "storage_strategy": config.storage_strategy,
                "status": config.status,
                "health_status": snapshot.health_status,
                "online": bool(online),
                "workspace_count": int(usage.get("workspace_count", 0)),
                "pending_workspace_count": int(usage.get("pending_workspace_count", 0)),
                "max_workspaces": int(config.max_workspaces),
                "active_sessions": int(usage.get("active_sessions", 0)),
                "max_concurrent_sessions": int(config.max_concurrent_sessions),
                "hot_task_count": int(hot_count),
                "disk_used_ratio": heat["disk_used_ratio"],
                "disk_total_bytes": total,
                "disk_used_bytes": used,
                "disk_free_bytes": free,
                "heat_score": heat["heat_score"],
                "heat_level": heat["heat_level"],
                "error_code": error_code,
            }
        )
    return cards


async def overview(refresh_usage: bool, node_id: str | None = None) -> dict:
    nodes = registry.list_all()
    selected = _select_storage_node(nodes, node_id)
    selected_node_id = selected.node_id if selected else None
    other_node_ids = [
        node.node_id
        for node in nodes
        if node.node_id != selected_node_id and health_monitor.get(node.node_id).workspace_agent_ok
    ]
    local_coro = run_file_job(_local_stats, refresh_usage)
    if selected_node_id:
        local, node, *other_stats = await asyncio.gather(
            local_coro,
            _isolated_node_stats(selected_node_id, refresh_usage),
            *(
                _isolated_node_stats(other_id, False, timeout=NODE_CARD_STATS_TIMEOUT_SECONDS)
                for other_id in other_node_ids
            ),
        )
    else:
        local = await local_coro
        node = {"status": "disabled"}
        other_stats = []
    stats_by_node: dict[str, dict] = {}
    if selected_node_id:
        stats_by_node[selected_node_id] = node
    for other_id, other_stat in zip(other_node_ids, other_stats, strict=True):
        stats_by_node[other_id] = other_stat

    def database_snapshot(db):
        cards = _build_node_cards(db, nodes, stats_by_node, selected_node_id)
        database = _business_stats(
            db,
            node,
            node_id=selected_node_id,
            strategy=selected.storage_strategy if selected else None,
        )
        return cards, database

    cards, database = await run_db_txn(database_snapshot)
    return {
        "host_mode": "agent",
        "storage_strategy": selected.storage_strategy if selected else settings.WORKSPACE_STORAGE_STRATEGY,
        "automatic_hibernation": settings.WORKSPACE_HIBERNATE_ENABLED,
        "selected_node_id": selected_node_id,
        "nodes": cards,
        "local": local,
        "node": node,
        "database": database,
    }


def _require_action_node(node_id: str | None):
    nodes = registry.list_all()
    if not nodes:
        raise GitWorktreeError("当前部署未启用托管工作区。", status_code=409, code="STORAGE_NODE_DISABLED")
    if node_id is not None and str(node_id).strip():
        config = registry.get(str(node_id).strip())
        if config is None:
            raise GitWorktreeError("执行节点不存在。", status_code=404, code="EXECUTION_NODE_NOT_FOUND")
        return config
    if len(nodes) == 1:
        return nodes[0]
    raise GitWorktreeError("请指定要操作的执行节点。", status_code=400, code="STORAGE_NODE_REQUIRED")


async def _cooldown(action: str, node_id: str) -> None:
    key = f"storage-admin:{node_id}:{action}"
    redis = await get_redis_client()
    allowed = await redis.set(key, "1", nx=True, ex=SCAN_INTERVAL_SECONDS)
    if not allowed:
        raise GitWorktreeError("操作触发过于频繁，请等待 60 秒。", status_code=429, code="STORAGE_ACTION_COOLDOWN")


@asynccontextmanager
async def _node_action(action: str, node_id: str | None = None):
    config = _require_action_node(node_id)
    try:
        provider = await get_lock_provider()
        if provider.backend_name != "redis":
            raise RuntimeError("Redis lock provider is unavailable")
        async with provider.lock(resource_type="storage-maintenance", resource_id=config.node_id, blocking_timeout=0.2):
            await _cooldown(action, config.node_id)
            yield config
    except LockAcquireTimeout as exc:
        raise GitWorktreeError("节点维护操作仍在执行，请稍后再试。", status_code=409, code="STORAGE_NODE_BUSY") from exc
    except (RedisError, RuntimeError) as exc:
        raise GitWorktreeError(
            "维护锁暂不可用，请稍后再试。", status_code=503, code="STORAGE_LOCK_UNAVAILABLE"
        ) from exc


async def collect(node_id: str | None = None) -> dict:
    async with _node_action("collect", node_id) as config:
        await maintenance.collect_node_references(config.node_id)
    status = "scheduled" if config.storage_strategy == "xfs_reflink" else "completed"
    return {"status": status, "node_id": config.node_id}


async def purge_expired(node_id: str | None = None) -> dict:
    async with _node_action("purge-expired", node_id) as config:
        result = await run_file_job(client.call, "node.purge_expired", node_id=config.node_id)
    if not isinstance(result, dict):
        result = {"result": result}
    return {**result, "node_id": config.node_id}


async def hibernate(task_id: str) -> dict:
    try:
        async with lock_task(task_id, blocking_timeout=0.2):
            profile, workspace_id, _, keep, update_id = await run_db_txn(
                lambda db: maintenance.hibernation_candidate(db, task_id, manual=True),
            )
            cold = await run_file_job(client.call, "task.hibernate", profile=profile, task_id=task_id, idle_seconds=0)
            if not cold:
                raise GitWorktreeError(
                    "任务刚刚唤醒或处于休眠重试期，请稍后再试。", status_code=409, code="STORAGE_HIBERNATE_DEFERRED"
                )
            await maintenance.prune_task(task_id, profile, workspace_id, keep, update_id)
    except LockAcquireTimeout as exc:
        raise GitWorktreeError("任务仍有操作进行中，请稍后再试。", status_code=409, code="STORAGE_TASK_BUSY") from exc
    except RedisLockUnavailableError as exc:
        raise GitWorktreeError(
            "维护锁暂不可用，请稍后再试。", status_code=503, code="STORAGE_LOCK_UNAVAILABLE"
        ) from exc
    return {"status": "cold"}

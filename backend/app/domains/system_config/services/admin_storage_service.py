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
from app.core.distributed_lock import LockAcquireTimeout, get_lock_provider, lock_task
from app.core.git_failures import redact
from app.core.offload import run_db_txn, run_file_job
from app.core.redis_client import get_redis_client
from app.core.storage_stats import SCAN_INTERVAL_SECONDS, UsageCache, scan_directory, volume_capacity
from app.core.timestamps import utc_isoformat
from app.domains.auth.models.user import Workspace
from app.domains.task.models.task import SddTask
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.workspace.models.workspace_repository import SddWorkspaceRepository
from app.workspace_host import client, maintenance
from app.workspace_host.repository import repo_key

_local_cooldown: dict[str, float] = {}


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


def _node_stats(refresh_usage: bool) -> dict:
    if not client.enabled():
        return {"status": "disabled"}
    try:
        return {**client.call("node.stats", refresh_usage=refresh_usage), "status": "online"}
    except (GitWorktreeError, OSError, ValueError, KeyError) as exc:
        code = getattr(exc, "code", None) or "WORKSPACE_STORAGE_UNAVAILABLE"
        status_code = getattr(exc, "status_code", None)
        if status_code == 404:
            code = "WORKSPACE_AGENT_STATS_UNSUPPORTED"
        return {"status": "unreachable", "error_code": code, "node_id": settings.WORKSPACE_NODE_ID}


def _task_counts(db) -> dict:
    counts: Counter[str] = Counter({"total": 0, "server": 0, "local": 0, "running": 0})
    statuses: Counter[str] = Counter()
    rows = db.query(SddTask.execution_location, SddTask.status, func.count(SddTask.id)).group_by(
        SddTask.execution_location,
        SddTask.status,
    )
    for location, status, count in rows:
        counts["total"] += count
        if location in {"SERVER", "LOCAL"}:
            counts[location.lower()] += count
        if status:
            statuses[status.value] += count
    counts["running"] = statuses["RUNNING"]
    return {**counts, "by_status": dict(statuses)}


def _enrich_tasks(db, node: dict) -> None:
    keys = ("hibernate_retries", "hot_tasks", "top_tasks")
    ids = sorted({row["task_id"] for key in keys for row in node[key]})
    details = {}
    for offset in range(0, len(ids), 500):
        rows = (
            db.query(SddTask.id, SddTask.name, SddTask.status, SddTask.updated_at, SddTask.workspace_id, Workspace.name)
            .join(Workspace, Workspace.id == SddTask.workspace_id)
            .filter(SddTask.id.in_(ids[offset : offset + 500]))
        )
        details.update(
            {
                task_id: {
                    "task_name": name,
                    "task_status": status.value,
                    "workspace_name": workspace_name,
                    "workspace_id": workspace_id,
                    "updated_at": utc_isoformat(updated) if updated else None,
                }
                for task_id, name, status, updated, workspace_id, workspace_name in rows
            }
        )
    for key in keys:
        for row in node[key]:
            row.update(details.get(row["task_id"], {}))


def _enrich_repositories(db, node: dict) -> None:
    repositories = {row["repo_key"]: row for row in node["repositories"]}
    if not repositories:
        return
    bound_here = (
        Workspace.workspace_host["node_id"].as_string() == settings.WORKSPACE_NODE_ID,
        Workspace.workspace_host["strategy"].as_string() == settings.WORKSPACE_STORAGE_STRATEGY,
    )
    legacy = db.query(Workspace.git_repo_url).filter(*bound_here, Workspace.git_repo_url.isnot(None))
    current = (
        db.query(SddWorkspaceRepository.repo_url)
        .join(
            Workspace,
            Workspace.id == SddWorkspaceRepository.workspace_id,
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


def _business_stats(db, node: dict) -> dict:
    counts = _task_counts(db)
    if node["status"] == "online":
        _enrich_tasks(db, node)
        _enrich_repositories(db, node)
    return counts


async def overview(refresh_usage: bool) -> dict:
    local, node = await asyncio.gather(
        run_file_job(_local_stats, refresh_usage), run_file_job(_node_stats, refresh_usage)
    )
    database = await run_db_txn(lambda db: _business_stats(db, node))
    return {
        "host_mode": settings.WORKSPACE_HOST_MODE,
        "storage_strategy": settings.WORKSPACE_STORAGE_STRATEGY,
        "automatic_hibernation": settings.WORKSPACE_HIBERNATE_ENABLED,
        "local": local,
        "node": node,
        "database": database,
    }


def _require_node() -> None:
    if not client.enabled():
        raise GitWorktreeError("当前部署未启用托管工作区。", status_code=409, code="STORAGE_NODE_DISABLED")


async def _cooldown(action: str, backend: str) -> None:
    key = f"storage-admin:{settings.WORKSPACE_NODE_ID}:{action}"
    if backend == "redis":
        redis = await get_redis_client()
        allowed = await redis.set(key, "1", nx=True, ex=SCAN_INTERVAL_SECONDS)
    else:
        now = time.monotonic()
        allowed = _local_cooldown.get(key, 0) <= now
        if allowed:
            _local_cooldown[key] = now + SCAN_INTERVAL_SECONDS
    if not allowed:
        raise GitWorktreeError("操作触发过于频繁，请等待 60 秒。", status_code=429, code="STORAGE_ACTION_COOLDOWN")


@asynccontextmanager
async def _node_action(action: str):
    _require_node()
    try:
        provider = await get_lock_provider()
        if settings.DISTRIBUTED_LOCK_BACKEND == "redis" and provider.backend_name != "redis":
            raise RuntimeError("Redis lock provider is unavailable")
        async with provider.lock(
            resource_type="storage-maintenance", resource_id=settings.WORKSPACE_NODE_ID, blocking_timeout=0.2
        ):
            await _cooldown(action, provider.backend_name)
            yield
    except LockAcquireTimeout as exc:
        raise GitWorktreeError("节点维护操作仍在执行，请稍后再试。", status_code=409, code="STORAGE_NODE_BUSY") from exc
    except (RedisError, RuntimeError) as exc:
        raise GitWorktreeError(
            "维护锁暂不可用，请稍后再试。", status_code=503, code="STORAGE_LOCK_UNAVAILABLE"
        ) from exc


async def collect() -> dict:
    async with _node_action("collect"):
        await maintenance.collect_node_references()
    status = "scheduled" if settings.WORKSPACE_STORAGE_STRATEGY == "xfs_reflink" else "completed"
    return {"status": status}


async def purge_expired() -> dict:
    async with _node_action("purge-expired"):
        return await run_file_job(client.call, "node.purge_expired")


async def hibernate(task_id: str) -> dict:
    _require_node()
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
    return {"status": "cold"}

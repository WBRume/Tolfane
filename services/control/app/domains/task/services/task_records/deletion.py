"""Shared task cleanup for task deletion and workspace deletion."""

import asyncio
import errno
import os
import re
import time
from datetime import datetime, timedelta
from pathlib import Path

from sqlalchemy import select
from sqlalchemy.orm import Session

from app.config import settings
from app.core.distributed_lock import LockAcquireTimeout, lock_task
from app.core.filesystem import remove_owned_directory
from app.core.logging import get_logger
from app.core.offload import run_db_txn, run_db_txn_with_bind, run_file_job
from app.domains.ai.models.ai_job import AiJob, AiJobChannel
from app.domains.ai.services.jobs.attempts import mark_task_chat_jobs_cancelled
from app.domains.ai.services.jobs.registry import runtime
from app.domains.ai.services.jobs.store import blocking_attempt_predicate
from app.domains.auth.models.user import Workspace
from app.domains.local_resource import service as local_resources
from app.domains.local_resource.client import ResourceClient
from app.domains.task.models.deletion import TaskDeletionCleanup
from app.domains.task.models.task import Task
from app.domains.task.services.task_cli_paths import _safe_rmtree, _task_state_root
from app.workspace_node import client as workspace_host
from app.workspace_node.registry import registry as node_registry

logger = get_logger(__name__, category="task_execution")
NODE_CLEANUP_BACKOFF_BASE_SECONDS = 10.0
NODE_CLEANUP_BACKOFF_MAX_SECONDS = 300.0
RELEASE_HOST_TIMEOUT_SECONDS = 30.0
_PENDING_BATCH_SIZE = 20
_node_cleanup_state: dict[str, dict[str, float | int]] = {}


def enqueue(db: Session, task: Task) -> None:
    profile = None
    if local_resources.is_local(task):
        binding = local_resources.binding(db, task.id)
        profile = local_resources.runtime_profile(db, binding, require_access=False)
        profile = {key: profile[key] for key in ("id", "host_id", "resource_service_url", "encrypted_credentials")}
    elif host := workspace_host.task_profile(task):
        profile = {"workspace_host": host}
    db.add(
        TaskDeletionCleanup(
            task_id=task.id, workspace_id=task.workspace_id, resource_profile=profile, retry_at=datetime.utcnow()
        )
    )


def enqueue_workspace(db: Session, workspace) -> None:
    db.add(
        TaskDeletionCleanup(
            task_id=workspace.id,
            workspace_id=workspace.id,
            resource_profile={"workspace_host": workspace.workspace_host, "workspace_path": workspace.project_path},
            retry_at=datetime.utcnow(),
        )
    )


def ensure_execution_stopped(db: Session, task_id: str) -> None:
    task = db.get(Task, task_id)
    jobs = db.query(AiJob.id).filter(AiJob.task_id == task_id, blocking_attempt_predicate())
    profile = workspace_host.task_profile(task)
    if not profile or profile.get("strategy") != "xfs_reflink":
        jobs = jobs.filter(AiJob.channel == AiJobChannel.TASK_CHAT)
    if jobs.with_for_update().first():
        label = f"任务「{task.name}」" if task else "任务"
        raise ValueError(f"{label}的执行尚未确认停止，请稍后重试删除")


async def stop_task_execution(db_bind, workspace_id: str, task_id: str) -> None:
    from app.engine.session.registry import list_task_engines

    cancelled_ids = await run_db_txn_with_bind(
        db_bind,
        lambda db: mark_task_chat_jobs_cancelled(
            db, workspace_id=workspace_id, task_id=task_id, message="Task deletion requested"
        ),
    )
    for engine in list_task_engines(task_id):
        await engine.stop()

    # A worker on another process can still own an attempt. Keep the task and
    # its binding available for cancellation to converge before deleting them.
    await run_db_txn_with_bind(db_bind, lambda db: ensure_execution_stopped(db, task_id))
    for job_id in cancelled_ids:
        runtime.clear_cancel(job_id)


def _rmdir_if_empty(path: Path) -> None:
    try:
        path.rmdir()
    except OSError as exc:
        if exc.errno not in (errno.ENOENT, errno.ENOTEMPTY, errno.EEXIST):
            raise


def record_trash_expiry(target: str) -> None:
    from app.workspace_node.paths import write_json

    path = Path(target)
    owner = path.parent / ".expiry"
    if owner.resolve() != owner:
        raise ValueError("Task trash metadata must stay inside the workspace")
    owner.mkdir(exist_ok=True)
    write_json(owner / f"{path.name}.json", {"saved_at": time.time()})


def _legacy_workspace_roots(db: Session) -> list[str]:
    return [
        row[0]
        for row in db.query(Workspace.project_path).filter(
            Workspace.project_path.isnot(None), Workspace.workspace_host.is_(None)
        )
    ]


def _expire_trash(roots: list[str]) -> None:
    from app.workspace_node.paths import read_json

    cutoff = time.time() - settings.WORKSPACE_TRASH_TTL_HOURS * 3600
    for raw in {*roots, os.getcwd()}:
        path = Path(raw)
        if not path.is_absolute() or path.parent == path or path.resolve() != path:
            continue
        trash = path / ".delete"
        expiry = trash / ".expiry"
        if expiry.resolve() != expiry:
            continue
        for record in expiry.glob("*.json"):
            if record.is_symlink():
                continue
            saved = read_json(record)
            if saved is not None and saved["saved_at"] < cutoff:
                remove_owned_directory(trash / record.stem)
                record.unlink(missing_ok=True)


def _cleanup_files(workspace_id: str, task_id: str) -> None:
    if not all(re.fullmatch(r"[a-zA-Z0-9_-]+", identity) for identity in (workspace_id, task_id)):
        raise ValueError("Invalid task or workspace identity")
    cli = Path(_task_state_root(workspace_id, task_id))
    if cli.parent.resolve() != cli.parent.parent.resolve() / cli.parent.name:
        raise ValueError("CLI workspace directory resolves outside the CLI state root")
    _safe_rmtree(str(cli))
    _rmdir_if_empty(cli.parent)
    remove_owned_directory(Path(settings.TASK_EVIDENCE_ATTACHMENT_ROOT).resolve() / task_id)

    snapshots = Path(settings.TASK_SESSION_SNAPSHOT_ROOT).resolve()
    collaboration = Path(settings.COLLABORATION_SNAPSHOT_ROOT or snapshots / "collaboration").resolve()
    remove_owned_directory(collaboration / task_id)
    # Names can change. The ID prefix identifies the task's snapshot stores.
    for workspace_dir in snapshots.iterdir() if snapshots.is_dir() else ():
        if not workspace_dir.name.startswith(f"{workspace_id}_") or workspace_dir.resolve() != workspace_dir:
            continue
        for task_dir in workspace_dir.iterdir():
            if task_dir.name.startswith(f"{task_id}_"):
                remove_owned_directory(task_dir)
        _rmdir_if_empty(workspace_dir)


def cleanup_node_key(profile: dict | None) -> str:
    if isinstance(profile, dict):
        host = profile.get("workspace_host")
        if isinstance(host, dict):
            node_id = host.get("node_id")
            if isinstance(node_id, str) and node_id.strip():
                return f"node:{node_id.strip()}"
        host_id = profile.get("host_id")
        if isinstance(host_id, str) and host_id.strip():
            return f"desktop:{host_id.strip()}"
    return "local"


def _node_in_backoff(node_key: str) -> bool:
    state = _node_cleanup_state.get(node_key)
    return bool(state and float(state.get("backoff_until") or 0) > time.monotonic())


def _blocked_node_keys() -> set[str]:
    return {key for key in _node_cleanup_state if _node_in_backoff(key)}


def _record_node_failure(node_key: str) -> float:
    state = _node_cleanup_state.setdefault(node_key, {"failures": 0, "backoff_until": 0.0})
    state["failures"] = int(state.get("failures") or 0) + 1
    failures = int(state["failures"])
    delay = min(NODE_CLEANUP_BACKOFF_MAX_SECONDS, NODE_CLEANUP_BACKOFF_BASE_SECONDS * (2 ** min(failures - 1, 10)))
    state["backoff_until"] = time.monotonic() + delay
    return delay


def _clear_node_failure(node_key: str) -> None:
    _node_cleanup_state.pop(node_key, None)


def _pending_entries(db: Session) -> list[tuple[str, str]]:
    rows = db.execute(
        select(TaskDeletionCleanup.task_id, TaskDeletionCleanup.resource_profile)
        .where(TaskDeletionCleanup.retry_at <= datetime.utcnow())
        .order_by(TaskDeletionCleanup.retry_at, TaskDeletionCleanup.task_id)
    ).all()
    blocked = _blocked_node_keys()
    buckets: dict[str, list[str]] = {}
    for task_id, profile in rows:
        node_key = cleanup_node_key(profile)
        if node_key in blocked:
            continue
        buckets.setdefault(node_key, []).append(task_id)
    selected: list[tuple[str, str]] = []
    while len(selected) < _PENDING_BATCH_SIZE and buckets:
        for node_key in list(buckets):
            task_ids = buckets[node_key]
            if task_ids:
                selected.append((task_ids.pop(0), node_key))
                if len(selected) >= _PENDING_BATCH_SIZE:
                    break
            if not task_ids:
                buckets.pop(node_key, None)
    return selected


def _pending(db: Session) -> list[str]:
    return [task_id for task_id, _node_key in _pending_entries(db)]


def _load(db: Session, task_id: str) -> tuple[str, dict | None] | None:
    row = db.get(TaskDeletionCleanup, task_id)
    profile = row.resource_profile if row else None
    if profile and profile.get("workspace_path"):
        pending_children = (
            db.query(TaskDeletionCleanup.task_id)
            .filter(TaskDeletionCleanup.workspace_id == row.workspace_id, TaskDeletionCleanup.task_id != task_id)
            .first()
        )
        if pending_children:
            row.retry_at = datetime.utcnow() + timedelta(seconds=10)
            return None
    return (row.workspace_id, profile) if row and row.retry_at <= datetime.utcnow() else None


def _finish(db: Session, task_id: str, *, retry: bool, retry_after: float = 10.0) -> None:
    row = db.get(TaskDeletionCleanup, task_id)
    if row:
        if retry:
            row.retry_at = datetime.utcnow() + timedelta(seconds=retry_after)
        else:
            db.delete(row)


def _release_desktop(task_id: str, profile: dict) -> None:
    ResourceClient(profile, timeout=15).operation(task_id, "release", {}, f"release-{task_id}")


def _release_host(task_id: str, workspace_id: str, profile: dict) -> None:
    host = profile["workspace_host"]
    if path := profile.get("workspace_path"):
        workspace_host.call(
            "workspace.archive",
            profile=host,
            workspace_id=workspace_id,
            workspace_path=path,
        )
        return
    workspace_host.call("task.release", profile=host, task_id=task_id)
    workspace_host.call("task.archive_snapshots", profile=host, task_id=task_id, workspace_id=workspace_id)


def _release_host_timeout(profile: dict) -> float:
    host = profile.get("workspace_host") if isinstance(profile, dict) else None
    node_id = host.get("node_id") if isinstance(host, dict) else None
    config = node_registry.get(node_id) if isinstance(node_id, str) and node_id else None
    configured = float(getattr(config, "workspace_agent_timeout_seconds", 0) or 0) if config is not None else 0
    if configured > 0:
        return max(0.05, min(RELEASE_HOST_TIMEOUT_SECONDS, configured))
    return RELEASE_HOST_TIMEOUT_SECONDS


async def _finalize(task_id: str) -> None:
    try:
        async with lock_task(task_id, blocking_timeout=0.5):
            intent = await run_db_txn(lambda db: _load(db, task_id))
            if intent is None:
                return
            workspace_id, profile = intent
            node_key = cleanup_node_key(profile)
            if _node_in_backoff(node_key):
                return
            try:
                if profile and profile.get("workspace_host"):
                    await asyncio.wait_for(
                        run_file_job(_release_host, task_id, workspace_id, profile),
                        timeout=_release_host_timeout(profile),
                    )
                if not profile or not profile.get("workspace_path"):
                    await run_file_job(_cleanup_files, workspace_id, task_id)
                if profile and "host_id" in profile:
                    await run_file_job(_release_desktop, task_id, profile)
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                delay = _record_node_failure(node_key)
                logger.warning(
                    "Task deletion cleanup deferred: task={}, node={}, error={}",
                    task_id,
                    node_key,
                    str(exc),
                )
                await run_db_txn(lambda db: _finish(db, task_id, retry=True, retry_after=delay))
            else:
                _clear_node_failure(node_key)
                await run_db_txn(lambda db: _finish(db, task_id, retry=False))
    except LockAcquireTimeout:
        return


async def _finalize_node_group(task_ids: list[str]) -> None:
    for task_id in task_ids:
        await _finalize(task_id)


async def run_worker() -> None:
    loop = asyncio.get_running_loop()
    next_expiry = loop.time() + settings.WORKSPACE_MAINTENANCE_INTERVAL_SECONDS
    while True:
        try:
            entries = await run_db_txn(_pending_entries)
            groups: dict[str, list[str]] = {}
            for task_id, node_key in entries:
                groups.setdefault(node_key, []).append(task_id)
            results = await asyncio.gather(
                *(_finalize_node_group(task_ids) for task_ids in groups.values()),
                return_exceptions=True,
            )
            for result in results:
                if isinstance(result, asyncio.CancelledError):
                    raise result
            if loop.time() >= next_expiry:
                next_expiry = loop.time() + settings.WORKSPACE_MAINTENANCE_INTERVAL_SECONDS
                roots = await run_db_txn(_legacy_workspace_roots)
                await run_file_job(_expire_trash, roots)
        except asyncio.CancelledError:
            raise
        except Exception:
            logger.exception("Task deletion cleanup scan failed")
        await asyncio.sleep(2)

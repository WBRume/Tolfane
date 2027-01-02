"""Reclaim inactive workspaces with the same task lock as chat and collaboration."""

import asyncio
import time
from dataclasses import dataclass, field
from datetime import datetime, timedelta

from sqlalchemy import and_, or_
from sqlalchemy.orm import selectinload

from app.config import settings
from app.core.distributed_lock import LockAcquireTimeout, lock_task
from app.core.logging import get_logger
from app.core.offload import run_db_txn, run_file_job
from app.domains.ai.models.ai_job import AiJob
from app.domains.ai.services.jobs.store import blocking_attempt_predicate
from app.domains.asset.models.asset import AssetVersion
from app.domains.auth.models.user import Workspace
from app.domains.task.models.chat_submission import TaskChatSubmission
from app.domains.task.models.session_turn import (
    TaskSessionOperation,
    TaskSessionOperationStatus,
    TaskSessionTurn,
    TaskSessionTurnStatus,
)
from app.domains.task.models.task import Task, TaskStatus
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.task.services.repository_updates.storage import BLOCKED
from app.domains.workspace_collaboration.models import CollaborationState
from app.domains.workspace_collaboration.session import driver_connected

from . import client
from .registry import registry

logger = get_logger(__name__, category="task_execution")
_FINISHED = {TaskStatus.COMPLETED, TaskStatus.FAILED}
MAX_NODE_BACKOFF_SECONDS = 600.0
NODE_ROUND_TIMEOUT_SECONDS = 30.0


@dataclass
class _NodeMaintenanceState:
    cursor: str = ""
    next_references: datetime = field(default_factory=lambda: datetime.min)
    failures: int = 0
    backoff_until: datetime = field(default_factory=lambda: datetime.min)


def _cutoff():
    return datetime.utcnow() - timedelta(hours=settings.WORKSPACE_HIBERNATE_IDLE_HOURS)


def _batch(db, cursor: str, node_id: str, strategy: str) -> list[str]:
    return [
        row[0]
        for row in db.query(Task.id)
        .join(Workspace, Workspace.id == Task.workspace_id)
        .filter(
            Workspace.workspace_host.isnot(None),
            Workspace.workspace_host["node_id"].as_string() == node_id,
            Workspace.workspace_host["strategy"].as_string() == strategy,
            Task.id > cursor,
            Task.execution_location == "SERVER",
            Task.status.notin_([TaskStatus.RUNNING, TaskStatus.PROVISIONING]),
            (Task.status.in_(_FINISHED)) | (Task.updated_at <= _cutoff()),
        )
        .order_by(Task.id)
        .limit(20)
    ]


class HibernateBlocked(GitWorktreeError):
    def __init__(self, detail: str, code: str, status_code: int = 409):
        super().__init__(detail, status_code=status_code, code=code)


def hibernation_candidate(db, task_id: str, *, manual: bool = False, expected_node_id: str | None = None):
    task = db.get(Task, task_id)
    if not task:
        raise HibernateBlocked("任务不存在。", "STORAGE_TASK_NOT_FOUND", 404)
    profile = client.task_profile(task)
    node_id = str((profile or {}).get("node_id") or "")
    config = registry.get(node_id) if node_id else None
    if (
        not profile
        or config is None
        or profile.get("strategy") != config.storage_strategy
        or (expected_node_id is not None and node_id != expected_node_id)
    ):
        raise HibernateBlocked("任务不由当前工作区节点托管。", "STORAGE_TASK_NOT_MANAGED")
    if task.status in {TaskStatus.RUNNING, TaskStatus.PROVISIONING}:
        raise HibernateBlocked("任务仍在执行或准备，无法休眠。", "STORAGE_TASK_RUNNING")
    if manual and task.status == TaskStatus.AWAITING_INPUT:
        raise HibernateBlocked("任务正在等待人工输入，无法休眠。", "STORAGE_TASK_AWAITING_INPUT")
    finished = task.status in _FINISHED
    if not manual and not finished and (not settings.WORKSPACE_HIBERNATE_ENABLED or task.updated_at > _cutoff()):
        raise HibernateBlocked("任务尚未达到自动休眠条件。", "STORAGE_TASK_RECENTLY_ACTIVE")
    metadata = task.task_meta_json or {}
    if (initializing := metadata.get("initialization")) and initializing.get("state") != "COMPLETED":
        raise HibernateBlocked("任务正在初始化，无法休眠。", "STORAGE_TASK_INITIALIZING")
    if (metadata.get("repository_update") or {}).get("state") in BLOCKED:
        raise HibernateBlocked("任务正在更新仓库，无法休眠。", "STORAGE_TASK_UPDATING")
    collaboration = db.get(CollaborationState, task_id)
    if driver_connected(collaboration) or (
        collaboration and collaboration.sync_phase not in {"READY", "DELIVERY_PENDING"}
    ):
        raise HibernateBlocked("本地协同仍在进行，请先断开协同或等待同步完成。", "STORAGE_TASK_COLLABORATING")
    if db.query(AiJob.id).filter(AiJob.task_id == task_id, blocking_attempt_predicate()).first():
        raise HibernateBlocked("仍有 AI 作业未结束，无法休眠。", "STORAGE_TASK_AI_JOB")
    if db.query(TaskChatSubmission.id).filter_by(active_task_id=task_id).first():
        raise HibernateBlocked("有聊天提交尚未处理，无法休眠。", "STORAGE_TASK_PENDING_CHAT")
    operations = db.query(TaskSessionOperation).filter_by(task_id=task_id)
    if operations.filter(
        TaskSessionOperation.status.in_([TaskSessionOperationStatus.REVERTING, TaskSessionOperationStatus.FAILED])
    ).first():
        raise HibernateBlocked("任务正在撤销或有撤销操作待恢复，无法休眠。", "STORAGE_TASK_UNDO")
    keep = [metadata.get(key) for key in ("initial_workspace_checkpoint", "workspace_snapshot_checkpoint")]
    keep.extend(item["checkpoint"] for item in metadata.get("repository_update_history", []) if item.get("checkpoint"))
    keep.extend(_undo_checkpoints(db, task, metadata, operations))
    update_id = (metadata.get("repository_update") or {}).get("id")
    return profile, task.workspace_id, finished, [path for path in keep if path], update_id


def _eligible(db, task_id: str):
    try:
        return hibernation_candidate(db, task_id)
    except HibernateBlocked:
        return None


def _undo_checkpoints(db, task, metadata, operations) -> list[str]:
    finalizing = operations.filter(TaskSessionOperation.finalize_after.isnot(None))
    turns = db.query(TaskSessionTurn.checkpoint_path).filter(
        TaskSessionTurn.task_id == task.id,
        TaskSessionTurn.checkpoint_path.isnot(None),
        or_(
            and_(
                TaskSessionTurn.status == TaskSessionTurnStatus.ACTIVE,
                TaskSessionTurn.session_generation == task.session_generation,
                TaskSessionTurn.session_revision > int(metadata.get("repository_update_revision", -1)),
            ),
            TaskSessionTurn.status == TaskSessionTurnStatus.REVERTING,
            TaskSessionTurn.operation_id.in_(finalizing.with_entities(TaskSessionOperation.operation_id)),
        ),
    )
    backups = finalizing.with_entities(TaskSessionOperation.current_state_backup_path)
    return [path for (path,) in turns.union_all(backups) if path]


async def _maintain(task_id: str) -> None:
    try:
        async with lock_task(task_id, blocking_timeout=0.1):
            candidate = await run_db_txn(lambda db: _eligible(db, task_id))
            if not candidate:
                return
            profile, workspace_id, finished, keep, update_id = candidate
            cold = False
            if settings.WORKSPACE_HIBERNATE_ENABLED:
                cold = await run_file_job(
                    client.call,
                    "task.hibernate",
                    profile=profile,
                    task_id=task_id,
                    idle_seconds=0 if finished else settings.WORKSPACE_HIBERNATE_IDLE_HOURS * 3600,
                )
            if cold or finished:
                await prune_task(task_id, profile, workspace_id, keep, update_id)
    except LockAcquireTimeout:
        return
    except Exception as exc:
        logger.warning("Workspace maintenance deferred for task {}: {}", task_id, exc)


async def prune_task(task_id: str, profile: dict, workspace_id: str, keep: list[str], update_id: str | None) -> None:
    await run_file_job(
        client.call,
        "task.prune",
        profile=profile,
        task_id=task_id,
        workspace_id=workspace_id,
        keep=keep,
        update_id=update_id,
    )


async def collect_node_references(node_id: str) -> None:
    config = registry.require(node_id)
    references_at = time.time_ns()
    urls, assets, pins = await run_db_txn(lambda db: _node_references(db, config.node_id, config.storage_strategy))
    await run_file_job(
        client.call,
        "node.collect",
        node_id=config.node_id,
        bound_urls=urls,
        asset_refs=assets,
        repo_pins=pins,
        references_at=references_at,
    )


def _node_round_timeout(config) -> float:
    configured = float(getattr(config, "workspace_agent_timeout_seconds", 0) or 0)
    if configured <= 0:
        return NODE_ROUND_TIMEOUT_SECONDS
    return max(0.05, min(NODE_ROUND_TIMEOUT_SECONDS, configured))


def _record_node_failure(config, state: _NodeMaintenanceState, error: BaseException | None = None) -> float:
    state.failures += 1
    base_interval = max(0.05, float(settings.WORKSPACE_MAINTENANCE_INTERVAL_SECONDS or 60))
    exponent = min(max(state.failures - 1, 0), 10)
    delay = min(MAX_NODE_BACKOFF_SECONDS, base_interval * (2**exponent))
    state.backoff_until = datetime.utcnow() + timedelta(seconds=delay)
    logger.warning(
        "Workspace maintenance deferred for node {} (failure {}): retry_in={}s error={}",
        config.node_id,
        state.failures,
        delay,
        type(error).__name__ if error is not None else "unknown",
    )
    return delay


async def _maintain_node_once(config, state: _NodeMaintenanceState) -> None:
    task_ids = await run_db_txn(lambda db: _batch(db, state.cursor, config.node_id, config.storage_strategy))
    for task_id in task_ids:
        await _maintain(task_id)
    state.cursor = task_ids[-1] if len(task_ids) == 20 else ""
    if state.next_references <= datetime.utcnow():
        await collect_node_references(config.node_id)
        state.next_references = datetime.utcnow() + timedelta(hours=1)
    else:
        await run_file_job(client.call, "node.collect", node_id=config.node_id)


async def _run_node_guarded(config, state: _NodeMaintenanceState) -> bool:
    if state.backoff_until > datetime.utcnow():
        return False
    try:
        await asyncio.wait_for(_maintain_node_once(config, state), timeout=_node_round_timeout(config))
    except asyncio.CancelledError:
        raise
    except Exception as exc:
        _record_node_failure(config, state, exc)
        return False
    state.failures = 0
    state.backoff_until = datetime.min
    return True


async def run_worker() -> None:
    states: dict[str, _NodeMaintenanceState] = {}
    while True:
        try:
            nodes = registry.list_all()
            active_ids = {config.node_id for config in nodes}
            for node_id in list(states):
                if node_id not in active_ids:
                    states.pop(node_id, None)
            for config in nodes:
                states.setdefault(config.node_id, _NodeMaintenanceState())
            results = await asyncio.gather(
                *(_run_node_guarded(config, states[config.node_id]) for config in nodes),
                return_exceptions=True,
            )
            for result in results:
                if isinstance(result, asyncio.CancelledError):
                    raise result
        except asyncio.CancelledError:
            raise
        except Exception:
            logger.exception("Workspace maintenance scan failed")
        await asyncio.sleep(settings.WORKSPACE_MAINTENANCE_INTERVAL_SECONDS)


def _node_references(db, node_id: str, strategy: str) -> tuple[list[str], list[str], dict[str, list[str]]]:
    from app.core.source_validation import repo_key

    workspaces = (
        db.query(Workspace)
        .options(selectinload(Workspace.repositories))
        .filter(
            Workspace.workspace_host["node_id"].as_string() == node_id,
            Workspace.workspace_host["strategy"].as_string() == strategy,
        )
    )
    urls = {
        url
        for workspace in workspaces
        for url in [workspace.git_repo_url, *(row.repo_url for row in workspace.repositories)]
        if url
    }
    prefix = f"workspace-asset://{node_id}/"
    assets = db.query(AssetVersion.original_path).filter(AssetVersion.original_path.startswith(prefix))
    pins: dict[str, set[str]] = {}
    for workspace in workspaces:
        for row in workspace.repositories:
            if row.repo_url and row.base_commit_sha:
                pins.setdefault(repo_key(row.repo_url), set()).add(row.base_commit_sha)
    return sorted(urls), [path for (path,) in assets], {key: sorted(values) for key, values in pins.items()}

"""Per-node usage accounting and workspace placement selection."""

from __future__ import annotations

from typing import Any

from sqlalchemy import or_

from app.domains.ai.models.ai_job import AiJob, AiJobStatus
from app.domains.auth.models.user import Workspace
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.task.models.deletion import TaskDeletionCleanup
from app.domains.task.models.task import Task
from app.domains.workflow.models.provision_job import ProvisionJob, ProvisionJobType
from app.workspace_node.agent_endpoints import NODE_AGENT_SPECS
from app.workspace_node.health import NodeHealthSnapshot, capacity_disk_used_ratio, health_monitor, unknown_snapshot
from app.workspace_node.registry import ExecutionNodeConfig, ExecutionNodeError, registry

ACTIVE_JOB_STATUSES = (
    AiJobStatus.PENDING,
    AiJobStatus.RUNNING,
    AiJobStatus.WAITING_HITL,
    AiJobStatus.TERMINATING,
    AiJobStatus.ORPHANED,
)
ACTIVE_SESSION_STATUSES = (AiJobStatus.RUNNING, AiJobStatus.TERMINATING)
PENDING_PROVISION_STATUSES = (AiJobStatus.PENDING, AiJobStatus.RUNNING)
USAGE_KEYS = (
    "workspace_count",
    "pending_workspace_count",
    "active_sessions",
    "active_jobs",
    "pending_deletions",
)


def _default_usage() -> dict[str, int]:
    return dict.fromkeys(USAGE_KEYS, 0)


def _host_node_id(host: Any) -> str | None:
    if not isinstance(host, dict):
        return None
    node_id = host.get("node_id")
    return node_id if isinstance(node_id, str) else None


def node_usage_counts(db, node_ids=None) -> dict[str, dict[str, int]]:
    if node_ids is None:
        ids = [row[0] for row in db.query(ExecutionNode.node_id).all()]
    else:
        ids = [str(node_id) for node_id in node_ids]
    counts = {node_id: _default_usage() for node_id in ids}
    _count_workspaces(db, counts)
    _count_pending_provisions(db, counts)
    _count_ai_jobs(db, counts)
    _count_pending_deletions(db, counts)
    return counts


def _count_workspaces(db, counts: dict[str, dict[str, int]]) -> None:
    for (host,) in db.query(Workspace.workspace_host).filter(Workspace.workspace_host.isnot(None)).all():
        node_id = _host_node_id(host)
        if node_id in counts:
            counts[node_id]["workspace_count"] += 1


def _count_pending_provisions(db, counts: dict[str, dict[str, int]]) -> None:
    rows = (
        db.query(ProvisionJob.context_json)
        .join(AiJob, AiJob.id == ProvisionJob.id)
        .filter(
            ProvisionJob.job_type == ProvisionJobType.CREATE_WORKSPACE,
            ProvisionJob.workspace_id.is_(None),
            AiJob.status.in_(PENDING_PROVISION_STATUSES),
        )
        .all()
    )
    for (context,) in rows:
        if not isinstance(context, dict):
            continue
        node_id = context.get("target_node_id")
        if isinstance(node_id, str) and node_id in counts:
            counts[node_id]["pending_workspace_count"] += 1


def _count_ai_jobs(db, counts: dict[str, dict[str, int]]) -> None:
    rows = (
        db.query(AiJob.status, AiJob.process_execution_kind, Workspace.workspace_host)
        .join(Workspace, Workspace.id == AiJob.workspace_id)
        .outerjoin(Task, Task.id == AiJob.task_id)
        .filter(
            AiJob.status.in_(ACTIVE_JOB_STATUSES),
            or_(AiJob.task_id.is_(None), Task.execution_location != "LOCAL"),
        )
        .all()
    )
    for status, execution_kind, host in rows:
        node_id = _host_node_id(host)
        if node_id not in counts:
            continue
        counts[node_id]["active_jobs"] += 1
        if execution_kind == "REMOTE_SESSION" and status in ACTIVE_SESSION_STATUSES:
            counts[node_id]["active_sessions"] += 1


def _count_pending_deletions(db, counts: dict[str, dict[str, int]]) -> None:
    rows = db.query(TaskDeletionCleanup.resource_profile).filter(TaskDeletionCleanup.resource_profile.isnot(None)).all()
    for (profile,) in rows:
        if not isinstance(profile, dict):
            continue
        node_id = _host_node_id(profile.get("workspace_host"))
        if node_id in counts:
            counts[node_id]["pending_deletions"] += 1


def _health_status(health) -> str:
    if health is None:
        return "unknown"
    if isinstance(health, str):
        return health
    if isinstance(health, dict):
        return str(health.get("health_status") or "unknown")
    return str(getattr(health, "health_status", "unknown"))


def _healthy_for_backend(health, backend: str) -> bool:
    if hasattr(health, "is_healthy_for"):
        return bool(health.is_healthy_for(backend))
    if isinstance(health, dict):
        if not health.get("workspace_agent_ok"):
            return False
        agents = health.get("agents") if isinstance(health.get("agents"), dict) else {}
        status = agents.get(backend)
        if isinstance(status, dict):
            return bool(status.get("ok"))
        return bool(status)
    return False


def evaluate_node_selectability(
    node,
    usage,
    health,
    *,
    required_backend: str | None = None,
) -> tuple[bool, str | None]:
    if getattr(node, "status", None) == "disabled":
        return False, "NODE_DISABLED"
    if getattr(node, "status", None) == "draining":
        return False, "NODE_DRAINING"
    if required_backend in NODE_AGENT_SPECS:
        if not node.has_agent(required_backend):
            return False, "NODE_AGENT_UNCONFIGURED"
        if not _healthy_for_backend(health, required_backend):
            return False, "NODE_UNHEALTHY"
    elif _health_status(health) != "healthy":
        return False, "NODE_UNHEALTHY"
    used = int(usage.get("workspace_count", 0)) + int(usage.get("pending_workspace_count", 0))
    if used >= int(node.max_workspaces):
        return False, "NODE_WORKSPACE_QUOTA_EXCEEDED"
    return True, None


def _selection_error(reason: str | None, node_id: str) -> ExecutionNodeError:
    mapping = {
        "NODE_DISABLED": (409, "执行节点已禁用，不能承接新工作区。"),
        "NODE_DRAINING": (409, "执行节点正在排空，暂不接受新工作区。"),
        "NODE_UNHEALTHY": (503, "执行节点当前不健康，暂不可用。"),
        "NODE_AGENT_UNCONFIGURED": (409, "执行节点未配置所需的 Agent 引擎，不能承接新工作区。"),
        "NODE_WORKSPACE_QUOTA_EXCEEDED": (409, "执行节点工作区配额已满。"),
    }
    status_code, message = mapping.get(reason or "", (409, "执行节点不可用。"))
    return ExecutionNodeError(
        f"{message}（节点：{node_id}）",
        status_code=status_code,
        code=reason or "EXECUTION_NODE_UNAVAILABLE",
        details={"node_id": node_id, "reason": reason},
    )


def _resolve_snapshot(node_id: str, health_snapshots) -> Any:
    if health_snapshots is None:
        return health_monitor.get(node_id)
    if isinstance(health_snapshots, dict):
        return health_snapshots.get(node_id) or unknown_snapshot(node_id)
    return unknown_snapshot(node_id)


def _snapshot_capacity(snapshot: Any) -> dict | None:
    if snapshot is None:
        return None
    if isinstance(snapshot, dict):
        capacity = snapshot.get("capacity")
    else:
        capacity = getattr(snapshot, "capacity", None)
    return capacity if isinstance(capacity, dict) else None


def selection_score(
    node: ExecutionNodeConfig, usage: dict[str, int], snapshot: NodeHealthSnapshot | dict | None
) -> float:
    workspace_ratio = (usage.get("workspace_count", 0) + usage.get("pending_workspace_count", 0)) / node.max_workspaces
    session_ratio = usage.get("active_sessions", 0) / node.max_concurrent_sessions
    workspace_remaining = max(0.0, min(1.0, 1.0 - workspace_ratio))
    session_remaining = max(0.0, min(1.0, 1.0 - session_ratio))
    disk_used = capacity_disk_used_ratio(_snapshot_capacity(snapshot))
    disk_available = 0.5 if disk_used is None else max(0.0, min(1.0, 1.0 - disk_used))
    return 0.45 * workspace_remaining + 0.35 * session_remaining + 0.20 * disk_available


def _select_explicit_node(db, node_id: str, health_snapshots, *, required_backend=None) -> ExecutionNodeConfig:
    node = registry.get(node_id)
    if node is None:
        raise ExecutionNodeError("执行节点不存在。", status_code=404, code="EXECUTION_NODE_NOT_FOUND")
    usage = node_usage_counts(db, [node.node_id])[node.node_id]
    health = _resolve_snapshot(node.node_id, health_snapshots)
    selectable, reason = evaluate_node_selectability(node, usage, health, required_backend=required_backend)
    if not selectable:
        raise _selection_error(reason, node.node_id)
    return node


def _select_automatic_node(db, health_snapshots, *, required_backend=None) -> ExecutionNodeConfig:
    nodes = registry.list_all()
    if not nodes:
        raise ExecutionNodeError("系统中没有已注册的执行节点。", status_code=503, code="NO_EXECUTION_NODES")
    enabled = [node for node in nodes if node.status == "enabled"]
    if not enabled:
        raise ExecutionNodeError("没有已启用的执行节点。", status_code=503, code="NO_ENABLED_EXECUTION_NODES")
    if required_backend in NODE_AGENT_SPECS:
        configured = [node for node in enabled if node.has_agent(required_backend)]
        if not configured:
            raise ExecutionNodeError(
                "没有已配置当前 Agent 引擎的执行节点。",
                status_code=503,
                code="NODE_AGENT_UNCONFIGURED",
            )
        healthy = [
            node
            for node in configured
            if _healthy_for_backend(_resolve_snapshot(node.node_id, health_snapshots), required_backend)
        ]
    else:
        healthy = [
            node for node in enabled if _health_status(_resolve_snapshot(node.node_id, health_snapshots)) == "healthy"
        ]
    if not healthy:
        raise ExecutionNodeError("没有健康的执行节点。", status_code=503, code="NO_HEALTHY_EXECUTION_NODES")
    usage_map = node_usage_counts(db, [node.node_id for node in healthy])
    ranked: list[tuple[float, ExecutionNodeConfig]] = []
    for node in healthy:
        usage = usage_map[node.node_id]
        if usage["workspace_count"] + usage["pending_workspace_count"] >= node.max_workspaces:
            continue
        snapshot = _resolve_snapshot(node.node_id, health_snapshots)
        ranked.append((selection_score(node, usage, snapshot), node))
    if not ranked:
        raise ExecutionNodeError(
            "所有可用执行节点的工作区配额均已满。",
            status_code=503,
            code="ALL_NODES_WORKSPACE_QUOTA_EXCEEDED",
        )
    ranked.sort(key=lambda item: (-item[0], item[1].node_id))
    return ranked[0][1]


def select_node_for_workspace(
    db,
    *,
    target_node_id=None,
    health_snapshots=None,
    required_backend: str | None = None,
) -> ExecutionNodeConfig:
    target = str(target_node_id).strip() if target_node_id is not None else ""
    if target and target.lower() != "auto":
        return _select_explicit_node(db, target, health_snapshots, required_backend=required_backend)
    return _select_automatic_node(db, health_snapshots, required_backend=required_backend)

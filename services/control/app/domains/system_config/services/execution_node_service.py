"""Administration of registered execution nodes."""

from __future__ import annotations

import uuid
from datetime import datetime
from typing import Any

from sqlalchemy.exc import IntegrityError

from app.core.timestamps import utc_isoformat
from app.core.transaction_lock import lock_write_transaction
from app.database import SessionLocal
from app.domains.system_config.models.execution_node import ExecutionNode
from app.workspace_node import health as node_health
from app.workspace_node import registry as registry_module
from app.workspace_node.agent_endpoints import (
    compute_next_generations,
    decrypt_agent_endpoints,
    encrypt_agent_endpoints,
    serialize_public_agent_endpoints,
    validate_and_merge_agent_endpoints,
)
from app.workspace_node.health import (
    NodeHealthSnapshot,
    capacity_disk_used_ratio,
    compute_node_heat,
    serialize_health_snapshot,
    unknown_snapshot,
)
from app.workspace_node.registry import (
    NODE_STATUSES,
    PATH_STYLES,
    STORAGE_STRATEGIES,
    ExecutionNodeConfig,
    ExecutionNodeConfigError,
    ExecutionNodeError,
    decrypt_secret,
    encrypt_secret,
    mask_secret,
    sanitize_url,
    validate_choice,
    validate_http_url,
    validate_node_id,
    validate_positive_int,
    validate_secret_input,
    validate_text,
    validate_timeout,
)
from app.workspace_node.scheduler import USAGE_KEYS, node_usage_counts

CREATE_FIELDS = frozenset(
    {
        "node_id",
        "display_name",
        "description",
        "storage_strategy",
        "status",
        "workspace_agent_url",
        "workspace_agent_token",
        "workspace_agent_timeout_seconds",
        "agent_endpoints",
        "max_workspaces",
        "max_concurrent_sessions",
    }
)
UPDATE_FIELDS = frozenset(
    {
        "node_id",
        "display_name",
        "description",
        "storage_strategy",
        "workspace_agent_url",
        "workspace_agent_token",
        "workspace_agent_timeout_seconds",
        "agent_endpoints",
        "max_workspaces",
        "max_concurrent_sessions",
        "revision",
    }
)
STATUS_FIELDS = frozenset({"status", "revision"})
TEST_FIELDS = CREATE_FIELDS | {"existing_node_id"}
DELETE_BLOCK_KEYS = (
    ("workspace_count", "关联工作区"),
    ("pending_workspace_count", "创建中的工作区任务"),
    ("active_jobs", "活跃作业"),
    ("pending_deletions", "待清理任务"),
)


def _invalid(message: str) -> ExecutionNodeError:
    return ExecutionNodeError(message, status_code=422, code="EXECUTION_NODE_INVALID")


def _not_found() -> ExecutionNodeError:
    return ExecutionNodeError("执行节点不存在。", status_code=404, code="EXECUTION_NODE_NOT_FOUND")


def _conflict() -> ExecutionNodeError:
    return ExecutionNodeError(
        "执行节点配置已被其他管理员修改，请刷新后重试。",
        status_code=409,
        code="EXECUTION_NODE_CONFLICT",
    )


def _payload(payload: Any) -> dict[str, Any]:
    if not isinstance(payload, dict):
        raise _invalid("请求体必须是 JSON 对象。")
    return payload


def _check_fields(data: dict[str, Any], allowed: frozenset[str]) -> None:
    unknown = sorted(set(data) - allowed)
    if unknown:
        raise _invalid("请求包含不支持的字段：" + "、".join(unknown))


def _validate(fn, *args, **kwargs):
    try:
        return fn(*args, **kwargs)
    except ExecutionNodeConfigError as exc:
        raise _invalid(str(exc)) from None


def _text(value: Any, *, label: str, max_length: int, required: bool = False) -> str:
    return _validate(validate_text, value, label=label, max_length=max_length, required=required)


def _positive_int(value: Any, label: str) -> int:
    return _validate(validate_positive_int, value, label=label)


def _revision_value(value: Any) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < 1:
        raise _invalid("配置版本 revision 必须是正整数。")
    return value


def _new_row(data: dict[str, Any]) -> ExecutionNode:
    _check_fields(data, CREATE_FIELDS)
    node_id = _validate(validate_node_id, data.get("node_id"))
    display_name = _text(data.get("display_name", node_id), label="节点显示名称", max_length=120, required=True)
    description = _text(data.get("description", ""), label="节点描述", max_length=500)
    strategy = _validate(
        validate_choice,
        data.get("storage_strategy", "worktree"),
        STORAGE_STRATEGIES,
        label="存储策略",
    )
    status = _validate(validate_choice, data.get("status", "enabled"), NODE_STATUSES, label="节点状态")
    agent_url = _validate(validate_http_url, data.get("workspace_agent_url"), "执行节点代理地址")
    token = _validate(
        validate_secret_input,
        data.get("workspace_agent_token"),
        required=True,
        label="执行节点代理令牌",
    )
    timeout = _validate(validate_timeout, data.get("workspace_agent_timeout_seconds", 300.0))
    endpoints = _validate(validate_and_merge_agent_endpoints, data.get("agent_endpoints"))
    generations = compute_next_generations({}, endpoints, {})
    return ExecutionNode(
        id=str(uuid.uuid4()),
        node_id=node_id,
        display_name=display_name,
        description=description,
        storage_strategy=strategy,
        status=status,
        workspace_agent_url=agent_url,
        workspace_agent_token_encrypted=encrypt_secret(token),
        workspace_agent_timeout_seconds=timeout,
        agent_endpoints_encrypted=encrypt_agent_endpoints(endpoints),
        agent_address_generations=generations,
        max_workspaces=_positive_int(data.get("max_workspaces", 50), "最大工作区数"),
        max_concurrent_sessions=_positive_int(data.get("max_concurrent_sessions", 10), "最大并发会话数"),
        data_root=None,
        path_style=None,
        revision=1,
    )


def _apply_plain_fields(row: ExecutionNode, data: dict[str, Any]) -> None:
    if "display_name" in data:
        row.display_name = _text(data["display_name"], label="节点显示名称", max_length=120, required=True)
    if "description" in data:
        row.description = _text(data["description"], label="节点描述", max_length=500)
    if "storage_strategy" in data:
        row.storage_strategy = _validate(
            validate_choice,
            data["storage_strategy"],
            STORAGE_STRATEGIES,
            label="存储策略",
        )
    if "workspace_agent_url" in data:
        row.workspace_agent_url = _validate(validate_http_url, data["workspace_agent_url"], "执行节点代理地址")
    if "workspace_agent_timeout_seconds" in data:
        row.workspace_agent_timeout_seconds = _validate(
            validate_timeout,
            data["workspace_agent_timeout_seconds"],
        )
    if "max_workspaces" in data:
        row.max_workspaces = _positive_int(data["max_workspaces"], "最大工作区数")
    if "max_concurrent_sessions" in data:
        row.max_concurrent_sessions = _positive_int(data["max_concurrent_sessions"], "最大并发会话数")


def _host_node_id(host: Any) -> str | None:
    if not isinstance(host, dict):
        return None
    node_id = host.get("node_id")
    return node_id.strip() if isinstance(node_id, str) and node_id.strip() else None


def _reject_removed_agent_backends(
    db,
    row: ExecutionNode,
    old_endpoints: dict[str, dict[str, str]],
    new_endpoints: dict[str, dict[str, str]],
) -> None:
    removed = set(old_endpoints) - set(new_endpoints)
    if not removed:
        return
    from app.agents.selection import default_backend_name, normalize_backend_name
    from app.domains.ai.models.ai_job import AiJob
    from app.domains.auth.models.user import Workspace
    from app.domains.task.models.task import Task
    from app.domains.workflow.models.provision_job import ProvisionJob, ProvisionJobStatus, ProvisionJobType
    from app.workspace_node.scheduler import ACTIVE_JOB_STATUSES

    default_backend = default_backend_name()
    workspaces = [
        workspace for workspace in db.query(Workspace).all() if _host_node_id(workspace.workspace_host) == row.node_id
    ]
    workspace_ids = [workspace.id for workspace in workspaces]
    workspace_backend = {
        workspace.id: normalize_backend_name(workspace.agent_backend) or default_backend for workspace in workspaces
    }
    used_backends: set[str] = set()
    blocking_workspaces: set[str] = set()
    for workspace in workspaces:
        if workspace_backend[workspace.id] in removed:
            used_backends.add(workspace_backend[workspace.id])
            blocking_workspaces.add(workspace.id)
    task_backends: dict[str, str] = {}
    if workspace_ids:
        for task in db.query(Task).filter(Task.workspace_id.in_(workspace_ids)).all():
            backend = normalize_backend_name(task.agent_backend)
            if backend:
                task_backends[task.id] = backend
                if backend in removed:
                    used_backends.add(backend)
                    blocking_workspaces.add(task.workspace_id)
    blocking_jobs = 0
    if workspace_ids:
        jobs = (
            db.query(AiJob).filter(AiJob.workspace_id.in_(workspace_ids), AiJob.status.in_(ACTIVE_JOB_STATUSES)).all()
        )
        for job in jobs:
            binding = job.agent_service_binding if isinstance(job.agent_service_binding, dict) else {}
            backend = (
                normalize_backend_name(binding.get("backend"))
                or normalize_backend_name(job.agent_backend)
                or task_backends.get(job.task_id)
                or workspace_backend.get(job.workspace_id)
                or default_backend
            )
            if backend in removed:
                used_backends.add(backend)
                blocking_jobs += 1
    pending_provisions = 0
    rows = (
        db.query(ProvisionJob)
        .filter(
            ProvisionJob.job_type == ProvisionJobType.CREATE_WORKSPACE,
            ProvisionJob.status.in_((ProvisionJobStatus.PENDING, ProvisionJobStatus.RUNNING)),
        )
        .all()
    )
    for provision in rows:
        context = provision.context_json if isinstance(provision.context_json, dict) else {}
        node_id = _host_node_id(context.get("workspace_host"))
        if not node_id:
            target = context.get("target_node_id")
            node_id = (
                target.strip()
                if isinstance(target, str) and target.strip() and target.strip().lower() != "auto"
                else None
            )
        if node_id == row.node_id and default_backend in removed:
            used_backends.add(default_backend)
            pending_provisions += 1
    if used_backends:
        backend_list = "、".join(sorted(used_backends))
        raise ExecutionNodeError(
            f"执行节点仍有工作区或活跃作业正在使用 Agent 后端：{backend_list}，无法移除。",
            status_code=409,
            code="EXECUTION_NODE_IN_USE",
            details={
                "backends": sorted(used_backends),
                "workspace_count": len(blocking_workspaces),
                "active_jobs": blocking_jobs,
                "pending_workspace_count": pending_provisions,
            },
        )


def _apply_agent_endpoints(db, row: ExecutionNode, data: dict[str, Any]) -> None:
    if "agent_endpoints" not in data:
        return
    old_endpoints = decrypt_agent_endpoints(row.agent_endpoints_encrypted or "")
    new_endpoints = _validate(
        validate_and_merge_agent_endpoints,
        data["agent_endpoints"],
        existing_endpoints=old_endpoints,
    )
    _reject_removed_agent_backends(db, row, old_endpoints, new_endpoints)
    old_generations = row.agent_address_generations if isinstance(row.agent_address_generations, dict) else {}
    generations = compute_next_generations(old_endpoints, new_endpoints, old_generations)
    row.agent_endpoints_encrypted = encrypt_agent_endpoints(new_endpoints)
    row.agent_address_generations = generations


def _apply_secret_fields(row: ExecutionNode, data: dict[str, Any]) -> None:
    if "workspace_agent_token" in data:
        value = data["workspace_agent_token"]
        if value is not None and value != "":
            token = _validate(
                validate_secret_input,
                value,
                required=True,
                label="执行节点代理令牌",
            )
            row.workspace_agent_token_encrypted = encrypt_secret(token)


def _delete_reason(counts: dict[str, int]) -> str:
    parts = [f"{label} {int(counts.get(key, 0))} 个" for key, label in DELETE_BLOCK_KEYS if int(counts.get(key, 0)) > 0]
    return "执行节点仍在使用中，无法删除：" + "、".join(parts)


def _serialize_row(
    row: ExecutionNode,
    counts: dict[str, int],
    snapshot: NodeHealthSnapshot,
    include_sensitive_admin_fields: bool,
) -> dict[str, Any]:
    disk_used_ratio = capacity_disk_used_ratio(snapshot.capacity)
    heat = compute_node_heat(
        workspace_count=counts.get("workspace_count", 0),
        pending_workspace_count=counts.get("pending_workspace_count", 0),
        max_workspaces=row.max_workspaces,
        active_sessions=counts.get("active_sessions", 0),
        max_concurrent_sessions=row.max_concurrent_sessions,
        disk_used_ratio=disk_used_ratio,
        hot_task_count=counts.get("active_sessions", 0),
    )
    usage = {key: int(counts.get(key, 0)) for key in USAGE_KEYS}
    usage["disk_used_ratio"] = heat["disk_used_ratio"]
    blocking = any(int(counts.get(key, 0)) > 0 for key, _ in DELETE_BLOCK_KEYS)
    endpoints = decrypt_agent_endpoints(row.agent_endpoints_encrypted or "")
    generations = row.agent_address_generations if isinstance(row.agent_address_generations, dict) else {}
    public_endpoints = serialize_public_agent_endpoints(endpoints, generations)
    item: dict[str, Any] = {
        "id": row.id,
        "node_id": row.node_id,
        "display_name": row.display_name,
        "description": row.description,
        "storage_strategy": row.storage_strategy,
        "status": row.status,
        "workspace_agent_url": sanitize_url(row.workspace_agent_url),
        "workspace_agent_timeout_seconds": row.workspace_agent_timeout_seconds,
        "agent_endpoints": public_endpoints,
        "max_workspaces": row.max_workspaces,
        "max_concurrent_sessions": row.max_concurrent_sessions,
        "data_root": row.data_root,
        "path_style": row.path_style,
        "revision": row.revision,
        "updated_by": row.updated_by,
        "created_at": utc_isoformat(row.created_at) if row.created_at else None,
        "updated_at": utc_isoformat(row.updated_at) if row.updated_at else None,
        "workspace_agent_token_configured": bool(row.workspace_agent_token_encrypted),
        "health": serialize_health_snapshot(snapshot),
        "usage": usage,
        "heat": heat,
        "can_delete": not blocking,
        "delete_block_reason": _delete_reason(counts) if blocking else None,
    }
    if include_sensitive_admin_fields:
        item["workspace_agent_token_masked"] = mask_secret("x" if row.workspace_agent_token_encrypted else "")
    return item


def _serialize_rows(
    db,
    rows: list[ExecutionNode],
    include_sensitive_admin_fields: bool,
) -> list[dict[str, Any]]:
    counts = node_usage_counts(db, [row.node_id for row in rows]) if rows else {}
    snapshots = node_health.health_monitor.all_snapshots()
    items = []
    for row in rows:
        row_counts = counts.get(row.node_id) or dict.fromkeys(USAGE_KEYS, 0)
        snapshot = snapshots.get(row.node_id) or unknown_snapshot(row.node_id)
        items.append(_serialize_row(row, row_counts, snapshot, include_sensitive_admin_fields))
    return items


def get_node(db, node_id: str, *, include_sensitive_admin_fields: bool = True) -> dict[str, Any]:
    row = db.query(ExecutionNode).filter(ExecutionNode.node_id == node_id).populate_existing().first()
    if row is None:
        raise _not_found()
    return _serialize_rows(db, [row], include_sensitive_admin_fields)[0]


def list_nodes(db, *, include_sensitive_admin_fields: bool = True) -> list[dict[str, Any]]:
    rows = db.query(ExecutionNode).order_by(ExecutionNode.created_at.asc(), ExecutionNode.node_id.asc()).all()
    return _serialize_rows(db, rows, include_sensitive_admin_fields)


def initialize_startup_nodes() -> None:
    db = SessionLocal()
    try:
        registry_module.registry.bootstrap_from_env_if_empty(db)
        db.commit()
        registry_module.registry.load_from_db(db)
    except Exception:
        db.rollback()
        raise
    finally:
        db.close()


def create_node(db, payload, actor_id) -> dict[str, Any]:
    data = _payload(payload)
    row = _new_row(data)
    existing = db.query(ExecutionNode.id).filter(ExecutionNode.node_id == row.node_id).first()
    if existing is not None:
        raise ExecutionNodeError("执行节点标识已存在。", status_code=409, code="EXECUTION_NODE_EXISTS")
    row.updated_by = actor_id or None
    db.add(row)
    try:
        db.flush()
    except IntegrityError:
        raise ExecutionNodeError("执行节点标识已存在。", status_code=409, code="EXECUTION_NODE_EXISTS") from None
    return get_node(db, row.node_id)


def _reject_storage_strategy_change(db, row: ExecutionNode, value: Any) -> None:
    strategy = _validate(validate_choice, value, STORAGE_STRATEGIES, label="存储策略")
    if strategy == row.storage_strategy:
        return
    counts = node_usage_counts(db, [row.node_id])[row.node_id]
    workspace_count = int(counts.get("workspace_count", 0))
    pending_count = int(counts.get("pending_workspace_count", 0))
    if workspace_count > 0 or pending_count > 0:
        raise ExecutionNodeError(
            "执行节点已关联工作区或创建中的工作区，无法修改存储策略。",
            status_code=409,
            code="EXECUTION_NODE_IN_USE",
            details={
                "workspace_count": workspace_count,
                "pending_workspace_count": pending_count,
            },
        )


def update_node(db, node_id: str, payload, actor_id) -> dict[str, Any]:
    data = _payload(payload)
    _check_fields(data, UPDATE_FIELDS)
    if "node_id" in data and data["node_id"] != node_id:
        raise _invalid("节点标识创建后不可修改。")
    expected = _revision_value(data.get("revision"))
    lock_write_transaction(db, f"execution-node:{node_id}")
    row = db.query(ExecutionNode).filter(ExecutionNode.node_id == node_id).with_for_update().first()
    if row is None:
        raise _not_found()
    if int(row.revision) != expected:
        raise _conflict()
    if "storage_strategy" in data:
        _reject_storage_strategy_change(db, row, data["storage_strategy"])
    _apply_agent_endpoints(db, row, data)
    _apply_plain_fields(row, data)
    _apply_secret_fields(row, data)
    row.revision = int(row.revision) + 1
    row.updated_by = actor_id or None
    row.updated_at = datetime.utcnow()
    db.flush()
    return get_node(db, node_id)


def update_node_status(db, node_id: str, status, revision, actor_id) -> dict[str, Any]:
    normalized = _validate(validate_choice, status, NODE_STATUSES, label="节点状态")
    expected = _revision_value(revision)
    lock_write_transaction(db, f"execution-node:{node_id}")
    row = db.query(ExecutionNode).filter(ExecutionNode.node_id == node_id).with_for_update().first()
    if row is None:
        raise _not_found()
    if int(row.revision) != expected:
        raise _conflict()
    row.status = normalized
    row.revision = int(row.revision) + 1
    row.updated_by = actor_id or None
    row.updated_at = datetime.utcnow()
    db.flush()
    return get_node(db, node_id)


def delete_node(db, node_id: str, actor_id) -> dict[str, Any]:
    lock_write_transaction(db, f"execution-node:{node_id}")
    row = db.query(ExecutionNode).filter(ExecutionNode.node_id == node_id).with_for_update().first()
    if row is None:
        raise _not_found()
    counts = node_usage_counts(db, [node_id])[node_id]
    if any(int(counts.get(key, 0)) > 0 for key, _ in DELETE_BLOCK_KEYS):
        raise ExecutionNodeError(
            _delete_reason(counts),
            status_code=409,
            code="EXECUTION_NODE_IN_USE",
            details={key: int(counts.get(key, 0)) for key in USAGE_KEYS},
        )
    db.delete(row)
    db.flush()
    node_health.health_monitor.remove(node_id)
    return {"node_id": node_id, "deleted": True}


def _pick_test_value(data: dict[str, Any], key: str, existing: ExecutionNode | None, attr: str, default=None):
    if key in data and data[key] not in (None, ""):
        return data[key]
    if existing is not None:
        return getattr(existing, attr)
    return default


def _resolve_test_connection(db, payload) -> tuple[ExecutionNodeConfig, ExecutionNode | None]:
    data = _payload(payload)
    _check_fields(data, TEST_FIELDS)
    existing = None
    existing_id = data.get("existing_node_id")
    if existing_id not in (None, ""):
        if not isinstance(existing_id, str) or not existing_id.strip():
            raise _invalid("existing_node_id 必须是有效节点标识。")
        existing = db.query(ExecutionNode).filter(ExecutionNode.node_id == existing_id.strip()).first()
        if existing is None:
            raise _not_found()
    raw_node_id = data.get("node_id")
    if raw_node_id in (None, "") and existing is not None:
        raw_node_id = existing.node_id
    node_id = _validate(validate_node_id, raw_node_id)
    token_value = data.get("workspace_agent_token")
    if token_value in (None, ""):
        token_raw = _validate(decrypt_secret, existing.workspace_agent_token_encrypted or "") if existing else ""
    else:
        token_raw = token_value
    token = _validate(validate_secret_input, token_raw, required=True, label="执行节点代理令牌")
    agent_url = _validate(
        validate_http_url,
        _pick_test_value(data, "workspace_agent_url", existing, "workspace_agent_url"),
        "执行节点代理地址",
    )
    strategy = _validate(
        validate_choice,
        _pick_test_value(data, "storage_strategy", existing, "storage_strategy", "worktree"),
        STORAGE_STRATEGIES,
        label="存储策略",
    )
    timeout = _validate(
        validate_timeout,
        _pick_test_value(data, "workspace_agent_timeout_seconds", existing, "workspace_agent_timeout_seconds", 300.0),
    )
    existing_endpoints = decrypt_agent_endpoints(existing.agent_endpoints_encrypted or "") if existing else {}
    raw_endpoints = data.get("agent_endpoints", existing_endpoints)
    endpoints = _validate(
        validate_and_merge_agent_endpoints,
        raw_endpoints,
        existing_endpoints=existing_endpoints,
    )
    existing_generations = (
        dict(existing.agent_address_generations or {})
        if existing and isinstance(existing.agent_address_generations, dict)
        else {}
    )
    generations = compute_next_generations(existing_endpoints, endpoints, existing_generations)
    config = ExecutionNodeConfig(
        id=existing.id if existing else "",
        node_id=node_id,
        display_name=existing.display_name if existing else "connection-test",
        description=existing.description if existing else "",
        storage_strategy=strategy,
        status=existing.status if existing else "enabled",
        workspace_agent_url=agent_url,
        workspace_agent_token=token,
        workspace_agent_timeout_seconds=timeout,
        max_workspaces=existing.max_workspaces if existing else 50,
        max_concurrent_sessions=existing.max_concurrent_sessions if existing else 10,
        data_root=existing.data_root if existing else None,
        path_style=existing.path_style if existing else None,
        revision=existing.revision if existing else 1,
        agent_endpoints=endpoints,
        agent_address_generations=generations,
    )
    return config, existing


def _apply_identity_from_snapshot(db, row: ExecutionNode, snapshot: NodeHealthSnapshot) -> bool:
    if not snapshot.workspace_agent_ok or not isinstance(snapshot.identity, dict):
        return False
    data_root = snapshot.identity.get("data_root")
    path_style = snapshot.identity.get("path_style")
    if not isinstance(data_root, str) or not data_root or len(data_root) > 500:
        return False
    if not isinstance(path_style, str) or path_style not in PATH_STYLES:
        return False
    changed = row.data_root != data_root or row.path_style != path_style
    row.data_root = data_root
    row.path_style = path_style
    if changed:
        row.updated_at = datetime.utcnow()
        db.flush()
    registry_module.registry.update_identity_cache(row.node_id, data_root, path_style)
    return changed


def format_connection_test_result(config: ExecutionNodeConfig, snapshot: NodeHealthSnapshot) -> dict[str, Any]:
    return {
        "ok": snapshot.health_status == "healthy",
        "node_id": config.node_id,
        "storage_strategy": config.storage_strategy,
        "health_status": snapshot.health_status,
        "latency_ms": snapshot.latency_ms,
        "last_checked_at": snapshot.last_checked_at,
        "workspace_agent": {
            "ok": snapshot.workspace_agent_ok,
            "error_code": snapshot.workspace_agent_error_code,
            "error": snapshot.workspace_agent_error,
            "identity": snapshot.identity,
            "capacity": snapshot.capacity,
        },
        "agents": {name: status.as_public_dict() for name, status in snapshot.agents.items()},
    }


async def test_connection(db, payload) -> dict[str, Any]:
    config, existing = _resolve_test_connection(db, payload)
    previous = node_health.health_monitor.get(config.node_id) if existing is not None else None
    snapshot = await node_health.probe_node_endpoints(config, timeout=4.0, previous=previous)
    if existing is not None:
        node_health.health_monitor.record_snapshot(snapshot)
        if _apply_identity_from_snapshot(db, existing, snapshot):
            db.commit()
    return format_connection_test_result(config, snapshot)

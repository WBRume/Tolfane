"""Administrator-only execution node management API."""

from __future__ import annotations

from typing import Any

from fastapi import APIRouter, Depends, HTTPException, Response
from sqlalchemy.orm import Session

from app.core.logging import audit_log, get_logger
from app.dependencies import get_db, require_admin
from app.domains.auth.models.user import User
from app.domains.system_config.services import execution_node_service as service
from app.workspace_node import health as node_health
from app.workspace_node import registry as registry_module
from app.workspace_node.registry import ExecutionNodeConfigError, ExecutionNodeError

router = APIRouter(
    prefix="/admin/execution-nodes",
    tags=["Admin Execution Nodes"],
    dependencies=[Depends(require_admin)],
)
logger = get_logger(__name__, category="system_config")
STATUS_FIELDS = frozenset({"status", "revision"})


def _http_exception(exc: Exception) -> HTTPException:
    if isinstance(exc, ExecutionNodeConfigError):
        return HTTPException(
            status_code=422,
            detail={"code": "EXECUTION_NODE_INVALID", "message": str(exc)},
        )
    assert isinstance(exc, ExecutionNodeError)
    detail: dict[str, Any] = {"code": exc.code or "EXECUTION_NODE_ERROR", "message": str(exc)}
    if exc.details:
        detail["details"] = exc.details
    return HTTPException(status_code=exc.status_code, detail=detail)


def _audit_rejected(action: str, user: User, resource_id: str | None, exc: Exception, **extra: Any) -> None:
    code = getattr(exc, "code", None) or "EXECUTION_NODE_INVALID"
    status_code = getattr(exc, "status_code", 422)
    audit_log(
        action,
        "rejected",
        resource_type="execution_node",
        resource_id=resource_id,
        user_id=user.id,
        error_code=code,
        status_code=status_code,
        **extra,
    )


def _safe_resource_id(payload: Any) -> str | None:
    if not isinstance(payload, dict):
        return None
    value = payload.get("node_id")
    if isinstance(value, str) and 1 <= len(value) <= 160:
        return value
    return None


def _changed_field_names(payload: Any) -> list[str]:
    if not isinstance(payload, dict):
        return []
    return sorted(str(key) for key in payload)


def _status_payload(payload: Any) -> dict[str, Any]:
    if not isinstance(payload, dict) or set(payload) - STATUS_FIELDS:
        raise ExecutionNodeError("请求包含不支持的字段。", status_code=422, code="EXECUTION_NODE_INVALID")
    return payload


def _no_cache(response: Response) -> None:
    response.headers["Cache-Control"] = "no-store, private"
    response.headers["Pragma"] = "no-cache"


@router.get("")
async def list_execution_nodes(
    response: Response,
    refresh_health: bool = False,
    current_user: User = Depends(require_admin),
    db: Session = Depends(get_db),
) -> dict:
    _no_cache(response)
    if refresh_health:
        try:
            await node_health.health_monitor.probe_all_nodes(timeout=4.0)
        except Exception as exc:
            logger.warning("Execution node health refresh failed: {}", type(exc).__name__)
    from app.agents.registry import node_hosted_agent_schemas

    try:
        items = service.list_nodes(db)
    except (ExecutionNodeError, ExecutionNodeConfigError) as exc:
        raise _http_exception(exc) from None
    return {"items": items, "total": len(items), "agent_schemas": node_hosted_agent_schemas()}


@router.post("/test-connection")
async def test_execution_node_connection(
    payload: dict,
    current_user: User = Depends(require_admin),
    db: Session = Depends(get_db),
) -> dict:
    action = "test_execution_node_connection"
    try:
        result = await service.test_connection(db, payload)
    except (ExecutionNodeError, ExecutionNodeConfigError) as exc:
        _audit_rejected(action, current_user, _safe_resource_id(payload), exc)
        raise _http_exception(exc) from None
    agents = result.get("agents") if isinstance(result.get("agents"), dict) else {}
    audit_log(
        action,
        "success" if result["ok"] else "failed",
        resource_type="execution_node",
        resource_id=result["node_id"],
        user_id=current_user.id,
        health_status=result["health_status"],
        workspace_agent_ok=result["workspace_agent"]["ok"],
        workspace_agent_error_code=result["workspace_agent"]["error_code"],
        agent_results={
            name: {"ok": item.get("ok"), "error_code": item.get("error_code")} for name, item in agents.items()
        },
    )
    return result


@router.post("", status_code=201)
async def create_execution_node(
    payload: dict,
    current_user: User = Depends(require_admin),
    db: Session = Depends(get_db),
) -> dict:
    action = "create_execution_node"
    resource_id = _safe_resource_id(payload)
    try:
        created = service.create_node(db, payload, current_user.id)
        db.commit()
        registry_module.registry.reload(db)
    except (ExecutionNodeError, ExecutionNodeConfigError) as exc:
        db.rollback()
        _audit_rejected(action, current_user, resource_id, exc)
        raise _http_exception(exc) from None
    node_id = created["node_id"]
    detail = created
    try:
        config = registry_module.registry.get(node_id)
        if config is not None:
            await node_health.health_monitor.probe_node(config, persist_identity=True, timeout=4.0)
            db.expire_all()
            detail = service.get_node(db, node_id)
    except Exception as exc:
        logger.warning("Immediate health probe for execution node {} failed: {}", node_id, type(exc).__name__)
    audit_log(
        action,
        "success",
        resource_type="execution_node",
        resource_id=node_id,
        user_id=current_user.id,
        changed_fields=_changed_field_names(payload),
        storage_strategy=detail["storage_strategy"],
        health_status=detail["health"]["health_status"],
    )
    return detail


@router.put("/{node_id}")
async def update_execution_node(
    node_id: str,
    payload: dict,
    current_user: User = Depends(require_admin),
    db: Session = Depends(get_db),
) -> dict:
    action = "update_execution_node"
    try:
        detail = service.update_node(db, node_id, payload, current_user.id)
        db.commit()
        registry_module.registry.reload(db)
    except (ExecutionNodeError, ExecutionNodeConfigError) as exc:
        db.rollback()
        _audit_rejected(action, current_user, node_id, exc, changed_fields=_changed_field_names(payload))
        raise _http_exception(exc) from None
    try:
        config = registry_module.registry.get(node_id)
        if config is not None:
            await node_health.health_monitor.probe_node(config, persist_identity=True, timeout=4.0)
            db.expire_all()
            detail = service.get_node(db, node_id)
    except Exception as exc:
        logger.warning("Immediate health probe for execution node {} failed: {}", node_id, type(exc).__name__)
    audit_log(
        action,
        "success",
        resource_type="execution_node",
        resource_id=node_id,
        user_id=current_user.id,
        changed_fields=_changed_field_names(payload),
        revision=detail["revision"],
        agent_endpoints={
            name: item.get("address_generation") for name, item in (detail.get("agent_endpoints") or {}).items()
        },
    )
    return detail


@router.patch("/{node_id}/status")
async def update_execution_node_status(
    node_id: str,
    payload: dict,
    current_user: User = Depends(require_admin),
    db: Session = Depends(get_db),
) -> dict:
    action = "update_execution_node_status"
    try:
        data = _status_payload(payload)
        detail = service.update_node_status(
            db,
            node_id,
            data.get("status"),
            data.get("revision"),
            current_user.id,
        )
        db.commit()
        registry_module.registry.reload(db)
    except (ExecutionNodeError, ExecutionNodeConfigError) as exc:
        db.rollback()
        _audit_rejected(
            action, current_user, node_id, exc, status=payload.get("status") if isinstance(payload, dict) else None
        )
        raise _http_exception(exc) from None
    audit_log(
        action,
        "success",
        resource_type="execution_node",
        resource_id=node_id,
        user_id=current_user.id,
        status=detail["status"],
        revision=detail["revision"],
    )
    return detail


@router.delete("/{node_id}")
async def delete_execution_node(
    node_id: str,
    current_user: User = Depends(require_admin),
    db: Session = Depends(get_db),
) -> dict:
    action = "delete_execution_node"
    try:
        result = service.delete_node(db, node_id, current_user.id)
        db.commit()
        registry_module.registry.reload(db)
    except (ExecutionNodeError, ExecutionNodeConfigError) as exc:
        db.rollback()
        _audit_rejected(action, current_user, node_id, exc)
        raise _http_exception(exc) from None
    audit_log(
        action,
        "success",
        resource_type="execution_node",
        resource_id=node_id,
        user_id=current_user.id,
    )
    return result

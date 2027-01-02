"""
Workspace API routes.
"""

import asyncio
import time
from contextlib import AsyncExitStack
from uuid import UUID, uuid4

from fastapi import APIRouter, Depends, HTTPException, Query, Request, Response
from fastapi.responses import JSONResponse
from sqlalchemy.orm import Session

from app.core.distributed_lock import (
    LockAcquireTimeout,
    lock_task,
    lock_workspace_repo,
    make_resource_busy_error,
)
from app.core.logging import audit_log, get_logger
from app.core.offload import run_db_txn, run_db_txn_with_bind
from app.core.server_paths import redact_server_text
from app.core.transaction_lock import lock_write_transaction
from app.dependencies import get_current_user, get_db
from app.domains.ai.schemas.ai_job import AiJobResponse
from app.domains.ai.services.jobs import attempts as ai_job_attempts
from app.domains.ai.services.jobs import publishing as ai_job_publishing
from app.domains.ai.services.jobs.store import get_job, serialize_job
from app.domains.asset.schemas.asset import (
    WorkspaceAgentBackendResponse,
    WorkspaceAgentBackendTestRequest,
    WorkspaceAgentBackendTestResponse,
    WorkspaceAgentBackendUpdate,
    WorkspaceAvatarResponse,
    WorkspaceAvatarUpdate,
    WorkspaceCreate,
    WorkspaceInviteLinkCreate,
    WorkspaceInviteLinkListResponse,
    WorkspaceInviteLinkResponse,
    WorkspaceMemberAdd,
    WorkspaceMemberListResponse,
    WorkspaceMemberResponse,
    WorkspaceMemberUpdate,
    WorkspaceMyPermissionsResponse,
    WorkspacePlanDocUpdate,
    WorkspacePreflight,
    WorkspaceResponse,
)
from app.domains.auth.models.user import User
from app.domains.auth.routers.avatar_http import AvatarExtension, avatar_image_response, read_avatar_upload
from app.domains.auth.services.avatar_image import AvatarImageTooLargeError
from app.domains.auth.services.avatar_media import encode_avatar_upload
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.task.routers.task.deps import raise_task_lock_conflict
from app.domains.task.services.avatar_service import sanitize_avatar_svg
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.task.services.task_records import deletion as task_deletion
from app.domains.workflow.schemas.provision import ProvisionJobAcceptedResponse
from app.domains.workflow.services import provision_job_service
from app.domains.workspace.services import workspace_creation, workspace_service
from app.workspace_node import health as node_health
from app.workspace_node import scheduler as node_scheduler
from app.workspace_node.registry import registry as execution_node_registry

router = APIRouter(prefix="/workspaces", tags=["Workspaces"])
logger = get_logger(__name__)
_WORKSPACE_BUSY_MSG = "Workspace repository is busy. Please retry later."


def _raise_workspace_lock_conflict(exc: LockAcquireTimeout) -> None:
    busy = make_resource_busy_error(exc, _WORKSPACE_BUSY_MSG)
    raise HTTPException(status_code=busy.status_code, detail=str(busy))


def _ensure_workspace_member(db: Session, ws_id: str, user_id: str):
    member = workspace_service.get_workspace_member(db, ws_id, user_id)
    if not member:
        raise HTTPException(status_code=403, detail="No access to this workspace")
    return member


def _ensure_member_manager(db: Session, ws_id: str, user_id: str):
    member = _ensure_workspace_member(db, ws_id, user_id)
    if not workspace_service.user_has_permission(db, ws_id, user_id, "MANAGE_MEMBERS"):
        raise HTTPException(status_code=403, detail="No permission to manage workspace members")
    return member


@router.post("", response_model=ProvisionJobAcceptedResponse, status_code=202)
async def create_workspace(
    data: WorkspaceCreate,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    from app.domains.system_config.services import system_config_service

    user_id = current_user.id
    await node_health.health_monitor.ensure_checked(execution_node_registry.list_all(), timeout=2.5)

    def accept(session: Session):
        lock_write_transaction(session, workspace_creation.CREATION_LOCK)
        candidate_ids = [config.node_id for config in execution_node_registry.list_all()]
        if candidate_ids:
            (
                session.query(ExecutionNode)
                .filter(ExecutionNode.node_id.in_(candidate_ids))
                .order_by(ExecutionNode.node_id.asc())
                .with_for_update()
                .all()
            )
        actor = session.get(User, user_id)
        if actor is None:
            raise HTTPException(403, "当前账号未获工作区创建权限")
        workspace_creation.require_workspace_creation_permission(session, actor)
        mgmt_selection_enabled = system_config_service.get_config_bool(
            session, system_config_service.CONFIG_PROJECT_PRODUCT_MANAGEMENT_ENABLED
        )
        if not mgmt_selection_enabled:
            if data.project_id or (data.product_ids or []):
                raise ValueError(
                    "Project/product selection is disabled by system config; "
                    "provide project_name/product_name; repositories are optional"
                )
            if not str(data.project_name or "").strip() or not str(data.product_name or "").strip():
                raise ValueError("project_name and product_name are required")
            missing_branch = [
                item.repository_id for item in (data.repositories or []) if not str(item.branch_name or "").strip()
            ]
            if missing_branch:
                raise ValueError("branch_name is required for every selected repository")

        plan = workspace_creation.plan_workspace_creation(session, actor, data.name, target_node_id=data.target_node_id)
        operation_key = str(uuid4())
        job = provision_job_service.create_job(
            session,
            job_type=provision_job_service.ProvisionJobType.CREATE_WORKSPACE,
            creator_id=user_id,
            context_json={
                "name": data.name.strip(),
                "description": data.description,
                "project_path": plan["resolved_project_path"],
                "auto_project_path": True,
                "git_repo_url": data.git_repo_url,
                "project_id": data.project_id,
                "product_ids": list(data.product_ids or []),
                "project_name": data.project_name,
                "product_name": data.product_name,
                "repositories": [item.model_dump() for item in (data.repositories or [])],
                "target_node_id": plan.get("target_node_id"),
                "workspace_host": plan.get("resolved_workspace_host"),
                "workspace_operation_key": operation_key,
                "allocation_mode": plan.get("allocation_mode"),
            },
            stage="QUEUED",
            message="Workspace provisioning queued",
        )
        return provision_job_service.serialize_accepted(job)

    try:
        accepted = await run_db_txn_with_bind(db.get_bind(), accept)
        audit_log(
            action="create_workspace",
            outcome="accepted",
            resource_type="workspace",
            user_id=current_user.id,
            workspace_name=data.name,
            job_id=accepted["job_id"],
        )
        provision_job_service.schedule_job(accepted["job_id"])
        return accepted
    except ValueError as exc:
        audit_log(
            action="create_workspace",
            outcome="failed",
            resource_type="workspace",
            user_id=current_user.id,
            workspace_name=data.name,
            job_id=None,
            reason=str(exc),
        )
        logger.warning(
            "Create workspace rejected: user_id={}, name={}, reason={}",
            current_user.id,
            data.name,
            str(exc),
        )
        return _workspace_create_error(exc, current_user)
    except HTTPException:
        raise
    except Exception as exc:
        audit_log(
            action="create_workspace",
            outcome="failed",
            resource_type="workspace",
            user_id=current_user.id,
            workspace_name=data.name,
            job_id=None,
            reason=str(exc),
        )
        logger.exception(
            "Create workspace failed unexpectedly: user_id={}, name={}",
            current_user.id,
            data.name,
        )
        raise HTTPException(status_code=500, detail="创建工作区失败，请联系管理员") from exc


def _workspace_create_error(exc: ValueError, user: User) -> JSONResponse:
    body = {"detail": _workspace_message(str(exc), user)}
    if code := getattr(exc, "code", None):
        body["code"] = code
    return JSONResponse(status_code=getattr(exc, "status_code", 400), content=body)


def _workspace_message(message: str, user: User) -> str:
    return message if user.is_admin else redact_server_text(message)


def _redact_preflight_result(result: dict) -> dict:
    sanitized = dict(result)
    sanitized["resolved_project_path"] = None
    host = sanitized.get("resolved_workspace_host")
    if isinstance(host, dict):
        sanitized["resolved_workspace_host"] = {key: value for key, value in host.items() if key != "data_root"}
    return sanitized


@router.post("/preflight")
async def preflight_workspace(
    data: WorkspacePreflight,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    await node_health.health_monitor.ensure_checked(execution_node_registry.list_all(), timeout=2.5)
    try:
        result = workspace_creation.plan_workspace_creation(
            db, current_user, data.name, target_node_id=data.target_node_id, preflight=True
        )
        if db.dirty or db.new:
            db.commit()
    except GitWorktreeError as exc:
        db.rollback()
        return _workspace_create_error(exc, current_user)
    if not current_user.is_admin:
        return _redact_preflight_result(result)
    return result


@router.get("/execution-nodes")
async def list_workspace_execution_nodes(
    backend: str | None = Query(default=None),
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    from app.agents.registry import is_node_hosted_backend
    from app.agents.selection import default_backend_name, normalize_backend_name

    if backend is not None and backend.strip():
        required_backend = normalize_backend_name(backend)
        if not is_node_hosted_backend(required_backend):
            raise HTTPException(status_code=400, detail=f"Unsupported agent backend: {backend!r}")
    else:
        required_backend = default_backend_name()
    nodes = execution_node_registry.list_all()
    await node_health.health_monitor.ensure_checked(nodes, timeout=2.5)
    usage_map = node_scheduler.node_usage_counts(db, [node.node_id for node in nodes]) if nodes else {}
    items = []
    for node in nodes:
        usage = usage_map.get(node.node_id) or dict.fromkeys(node_scheduler.USAGE_KEYS, 0)
        snapshot = node_health.health_monitor.get(node.node_id)
        heat = node_health.compute_node_heat(
            workspace_count=int(usage.get("workspace_count", 0)),
            pending_workspace_count=int(usage.get("pending_workspace_count", 0)),
            max_workspaces=node.max_workspaces,
            active_sessions=int(usage.get("active_sessions", 0)),
            max_concurrent_sessions=node.max_concurrent_sessions,
            disk_used_ratio=node_health.capacity_disk_used_ratio(snapshot.capacity),
            hot_task_count=int(usage.get("active_sessions", 0)),
        )
        selectable, reason = node_scheduler.evaluate_node_selectability(
            node,
            usage,
            snapshot,
            required_backend=required_backend,
        )
        items.append(
            {
                "node_id": node.node_id,
                "display_name": node.display_name,
                "description": node.description,
                "storage_strategy": node.storage_strategy,
                "status": node.status,
                "health_status": snapshot.health_status,
                "workspace_agent_ok": bool(snapshot.workspace_agent_ok),
                "supported_backends": list(node.configured_backends()),
                "agents": {
                    name: {
                        "ok": snapshot.agent_ok(name),
                        "error_code": (
                            snapshot.agents[name].error_code
                            if snapshot.agents.get(name) and not snapshot.agent_ok(name)
                            else None
                        ),
                    }
                    for name in node.configured_backends()
                },
                "workspace_count": int(usage.get("workspace_count", 0)),
                "pending_workspace_count": int(usage.get("pending_workspace_count", 0)),
                "max_workspaces": int(node.max_workspaces),
                "active_sessions": int(usage.get("active_sessions", 0)),
                "max_concurrent_sessions": int(node.max_concurrent_sessions),
                "heat_score": heat["heat_score"],
                "heat_level": heat["heat_level"],
                "disk_used_ratio": heat["disk_used_ratio"],
                "selectable": bool(selectable),
                "disabled_reason_code": reason,
            }
        )
    return {
        "items": items,
        "total": len(items),
        "selectable_count": sum(1 for item in items if item["selectable"]),
    }


@router.get("", response_model=list[WorkspaceResponse])
def get_workspaces(
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    return workspace_service.list_user_workspace_summaries(db, current_user)


@router.get("/agent-backends", response_model=WorkspaceAgentBackendResponse)
def list_agent_backends(
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    """可选 agent backend 列表 + 全局默认值（未指定工作区上下文）。"""
    from app.agents.selection import default_backend_name
    from app.agents.selection import list_agent_backends as list_backends

    return WorkspaceAgentBackendResponse(
        agent_backend=None,
        effective_agent_backend=default_backend_name(),
        default_agent_backend=default_backend_name(),
        options=list_backends(),
    )


@router.get("/{ws_id}", response_model=WorkspaceResponse)
def get_workspace(
    ws_id: str,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    summary = workspace_service.get_workspace_summary(db, ws_id, current_user)
    if not summary:
        raise HTTPException(status_code=404, detail="Workspace not found or no access")
    return summary


@router.put("/{ws_id}/avatar", response_model=WorkspaceAvatarResponse)
def update_workspace_avatar(
    ws_id: str,
    data: WorkspaceAvatarUpdate,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
) -> WorkspaceAvatarResponse:
    """Save a workspace avatar template or restore the default."""
    _ensure_member_manager(db, ws_id, current_user.id)
    try:
        svg = sanitize_avatar_svg(data.avatar_svg) if data.avatar_svg is not None else None
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    if not workspace_service.update_workspace_avatar(db, ws_id, avatar_svg=svg):
        raise HTTPException(status_code=404, detail="Workspace not found")
    db.commit()
    return WorkspaceAvatarResponse(avatar_svg=svg)


@router.put("/{ws_id}/avatar/image", response_model=WorkspaceAvatarResponse)
async def upload_workspace_avatar_image(
    ws_id: str,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
) -> WorkspaceAvatarResponse:
    """Replace the workspace avatar with a static or animated crop."""
    raw, media_type = await read_avatar_upload(request)
    user_id = current_user.id

    def save_avatar(worker_db: Session) -> WorkspaceAvatarResponse:
        _ensure_member_manager(worker_db, ws_id, user_id)
        url, image = encode_avatar_upload(raw, media_type, workspace_service.workspace_avatar_path(ws_id))
        if not workspace_service.update_workspace_avatar(worker_db, ws_id, avatar_url=url, avatar_image=image):
            raise HTTPException(status_code=404, detail="Workspace not found")
        return WorkspaceAvatarResponse(avatar_url=url)

    try:
        return await run_db_txn_with_bind(db.get_bind(), save_avatar)
    except AvatarImageTooLargeError as exc:
        raise HTTPException(status_code=413, detail=str(exc)) from exc
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc


@router.get("/{ws_id}/avatars/{revision}.{extension}", response_class=Response)
def get_workspace_avatar_image(
    ws_id: str,
    revision: UUID,
    extension: AvatarExtension,
    db: Session = Depends(get_db),
) -> Response:
    """Serve the image at the versioned URL included in workspace summaries."""
    image = workspace_service.read_workspace_avatar_image(db, ws_id, str(revision), extension)
    return avatar_image_response(image, extension)


@router.get("/{ws_id}/agent-backends", response_model=WorkspaceAgentBackendResponse)
def get_workspace_agent_backends(
    ws_id: str,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_workspace_member(db, ws_id, current_user.id)
    from app.agents.selection import (
        default_backend_name,
        normalize_backend_name,
        resolve_workspace_backend,
    )
    from app.agents.selection import (
        list_agent_backends as list_backends,
    )

    ws = workspace_service.get_workspace(db, ws_id, current_user)
    if not ws:
        raise HTTPException(status_code=404, detail="Workspace not found")
    configured = normalize_backend_name(ws.agent_backend)
    return WorkspaceAgentBackendResponse(
        agent_backend=configured,
        effective_agent_backend=resolve_workspace_backend(db, ws_id),
        default_agent_backend=default_backend_name(),
        options=list_backends(),
    )


@router.get("/{ws_id}/plan-docs-settings")
def get_workspace_plan_doc_settings(
    ws_id: str,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_workspace_member(db, ws_id, current_user.id)
    workspace = workspace_service.get_workspace(db, ws_id, current_user)
    if workspace is None:
        raise HTTPException(status_code=404, detail="Workspace not found")
    return {
        "workspace_id": workspace.id,
        "roots": workspace.plan_doc_roots or [],
        "can_edit": workspace_service.user_has_permission(db, ws_id, current_user.id, "MANAGE_MEMBERS"),
    }


@router.put("/{ws_id}/plan-docs-settings")
def update_workspace_plan_doc_settings(
    ws_id: str,
    data: WorkspacePlanDocUpdate,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_member_manager(db, ws_id, current_user.id)
    workspace = workspace_service.get_workspace(db, ws_id, current_user)
    if workspace is None:
        raise HTTPException(status_code=404, detail="Workspace not found")
    workspace.plan_doc_roots = data.roots
    db.commit()
    audit_log(
        action="update_workspace_plan_doc_roots",
        outcome="success",
        resource_type="workspace",
        resource_id=ws_id,
        user_id=current_user.id,
        roots=data.roots,
    )
    return {"workspace_id": workspace.id, "roots": workspace.plan_doc_roots or [], "can_edit": True}


@router.post("/{ws_id}/agent-backends/test", response_model=WorkspaceAgentBackendTestResponse)
async def test_workspace_agent_backend(
    ws_id: str,
    data: WorkspaceAgentBackendTestRequest,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_workspace_member(db, ws_id, current_user.id)
    from app.agents.registry import selectable_backend_names
    from app.agents.selection import (
        create_agent_backend_by_name,
        normalize_backend_name,
    )

    backend_name = normalize_backend_name(data.backend)
    if not backend_name or backend_name not in selectable_backend_names():
        raise HTTPException(
            status_code=400,
            detail=f"Unsupported agent backend: {data.backend!r}; expected one of {list(selectable_backend_names())}",
        )

    backend = None
    started = time.monotonic()
    try:
        backend = create_agent_backend_by_name(backend_name, workspace_id=ws_id)
        probe = getattr(backend, "probe", None)
        if probe is None:
            message = f"{backend_name} backend created successfully"
        else:
            message = await asyncio.wait_for(probe(), timeout=15)
        return WorkspaceAgentBackendTestResponse(
            backend=backend_name,
            success=True,
            message=_workspace_message(message, current_user),
            duration_ms=int((time.monotonic() - started) * 1000),
        )
    except Exception as exc:
        return WorkspaceAgentBackendTestResponse(
            backend=backend_name,
            success=False,
            message=_workspace_message(str(exc), current_user),
            duration_ms=int((time.monotonic() - started) * 1000),
        )
    finally:
        if backend is not None:
            close = getattr(backend, "close", None)
            if close is not None:
                try:
                    await close()
                except Exception:
                    logger.exception("Agent backend close failed during test")


@router.put("/{ws_id}/agent-backend", response_model=WorkspaceAgentBackendResponse)
def update_workspace_agent_backend(
    ws_id: str,
    data: WorkspaceAgentBackendUpdate,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_member_manager(db, ws_id, current_user.id)
    from app.agents.registry import selectable_backend_names
    from app.agents.selection import (
        default_backend_name,
        normalize_backend_name,
        resolve_workspace_backend,
    )
    from app.agents.selection import (
        list_agent_backends as list_backends,
    )

    ws = workspace_service.get_workspace(db, ws_id, current_user)
    if not ws:
        raise HTTPException(status_code=404, detail="Workspace not found")

    requested = str(data.agent_backend or "").strip() or None
    if requested is not None and requested not in selectable_backend_names():
        raise HTTPException(
            status_code=400,
            detail=f"Unsupported agent backend: {requested!r}; expected one of {list(selectable_backend_names())}",
        )
    ws.agent_backend = requested
    db.commit()
    db.refresh(ws)

    audit_log(
        action="update_workspace_agent_backend",
        outcome="success",
        resource_type="workspace",
        resource_id=ws_id,
        user_id=current_user.id,
        agent_backend=requested or "default",
    )
    configured = normalize_backend_name(ws.agent_backend)
    return WorkspaceAgentBackendResponse(
        agent_backend=configured,
        effective_agent_backend=resolve_workspace_backend(db, ws_id),
        default_agent_backend=default_backend_name(),
        options=list_backends(),
    )


@router.delete("/{ws_id}")
async def delete_workspace(
    ws_id: str,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_workspace_member(db, ws_id, current_user.id)
    if not workspace_service.can_delete_workspace(db, ws_id, current_user.id):
        raise HTTPException(status_code=403, detail="Only owner can delete workspace")

    try:
        async with lock_workspace_repo(ws_id), AsyncExitStack() as locks:
            db_bind = db.get_bind()
            task_ids = await run_db_txn_with_bind(
                db_bind, lambda session: workspace_service.workspace_deletion_tasks(session, ws_id)
            )
            for task_id in task_ids:
                await locks.enter_async_context(lock_task(task_id))
            for task_id in task_ids:
                await task_deletion.stop_task_execution(db_bind, ws_id, task_id)
            success = await run_db_txn_with_bind(
                db_bind, lambda session: workspace_service.delete_workspace(session, ws_id, locked_task_ids=task_ids)
            )
    except LockAcquireTimeout as exc:
        if exc.resource_type == "task":
            raise_task_lock_conflict(exc)
        _raise_workspace_lock_conflict(exc)
    except ValueError as exc:
        audit_log(
            action="delete_workspace",
            outcome="failed",
            resource_type="workspace",
            resource_id=ws_id,
            user_id=current_user.id,
            reason=str(exc),
        )
        logger.warning(
            "Delete workspace rejected: ws_id={}, user_id={}, reason={}",
            ws_id,
            current_user.id,
            str(exc),
        )
        raise HTTPException(
            status_code=int(getattr(exc, "status_code", 409)), detail=_workspace_message(str(exc), current_user)
        ) from exc
    except HTTPException:
        raise
    except Exception as exc:
        audit_log(
            action="delete_workspace",
            outcome="failed",
            resource_type="workspace",
            resource_id=ws_id,
            user_id=current_user.id,
            reason=str(exc),
        )
        logger.exception(
            "Delete workspace failed unexpectedly: ws_id={}, user_id={}",
            ws_id,
            current_user.id,
        )
        raise HTTPException(status_code=500, detail=_workspace_message(str(exc), current_user)) from exc
    if not success:
        raise HTTPException(status_code=404, detail="Workspace not found")
    audit_log(
        action="delete_workspace",
        outcome="success",
        resource_type="workspace",
        resource_id=ws_id,
        user_id=current_user.id,
    )
    return {"msg": "Workspace deleted successfully"}


@router.get("/{ws_id}/permissions/me", response_model=WorkspaceMyPermissionsResponse)
def get_my_workspace_permissions(
    ws_id: str,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    payload = workspace_service.get_user_permission_payload(db, ws_id, current_user.id)
    if not payload:
        raise HTTPException(status_code=403, detail="No access to this workspace")
    return payload


@router.post("/{ws_id}/ai-jobs/{job_id}/cancel", response_model=AiJobResponse)
async def cancel_ai_job(
    ws_id: str,
    job_id: str,
    current_user: User = Depends(get_current_user),
):
    try:

        def cancel_sync(db: Session):
            _ensure_workspace_member(db, ws_id, current_user.id)
            job = get_job(db, job_id=job_id)
            if not job or str(job.workspace_id) != str(ws_id):
                raise HTTPException(status_code=404, detail="AI job not found")
            can_manage = workspace_service.user_has_permission(db, ws_id, current_user.id, "MANAGE_TASK_STATUS")
            is_owner = str(job.creator_id or "") == str(current_user.id)
            if not (can_manage or is_owner):
                raise HTTPException(status_code=403, detail="No permission to cancel AI jobs")
            cancelled = ai_job_attempts.cancel_job(db, workspace_id=ws_id, job_id=job_id)
            if not cancelled:
                raise HTTPException(status_code=404, detail="AI job not found")
            return serialize_job(cancelled)

        payload = await run_db_txn(cancel_sync)
    except ValueError as exc:
        raise HTTPException(status_code=409, detail=str(exc)) from exc

    await ai_job_publishing.publish_job_state(str(payload["id"]))
    return AiJobResponse(**payload)


@router.get("/{ws_id}/members", response_model=WorkspaceMemberListResponse)
def list_workspace_members(
    ws_id: str,
    page: int = Query(default=1, ge=1),
    page_size: int = Query(default=5, ge=1, le=100),
    keyword: str = Query(default="", max_length=100),
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_workspace_member(db, ws_id, current_user.id)

    owner_member, members, total = workspace_service.list_workspace_members_paginated(
        db,
        ws_id,
        page=page,
        page_size=page_size,
        keyword=keyword,
    )
    return WorkspaceMemberListResponse(
        owner=(WorkspaceMemberResponse(**workspace_service.member_to_response(owner_member)) if owner_member else None),
        items=[WorkspaceMemberResponse(**workspace_service.member_to_response(member)) for member in members],
        total=total,
        page=page,
        page_size=page_size,
    )


@router.post("/{ws_id}/members", response_model=WorkspaceMemberResponse)
def add_workspace_member(
    ws_id: str,
    data: WorkspaceMemberAdd,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_member_manager(db, ws_id, current_user.id)

    try:
        member = workspace_service.add_member(
            db,
            ws_id,
            data.user_email,
            data.role,
            permissions_flags=(data.permissions.model_dump() if data.permissions else None),
            is_expert=data.is_expert,
        )
        reloaded = workspace_service.get_workspace_member_by_id(db, ws_id, member.id)
        if not reloaded:
            raise HTTPException(status_code=500, detail="Failed to load new member")
        audit_log(
            action="update_workspace_member",
            outcome="success",
            resource_type="workspace_member",
            resource_id=member.id,
            user_id=current_user.id,
            workspace_id=ws_id,
            operation="add_member",
            member_email=data.user_email,
            member_role=data.role,
        )
        return WorkspaceMemberResponse(**workspace_service.member_to_response(reloaded))
    except ValueError as exc:
        audit_log(
            action="update_workspace_member",
            outcome="failed",
            resource_type="workspace_member",
            user_id=current_user.id,
            workspace_id=ws_id,
            operation="add_member",
            member_email=data.user_email,
            reason=str(exc),
        )
        raise HTTPException(status_code=400, detail=str(exc)) from exc


@router.put("/{ws_id}/members/{member_id}", response_model=WorkspaceMemberResponse)
def update_workspace_member(
    ws_id: str,
    member_id: str,
    data: WorkspaceMemberUpdate,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_member_manager(db, ws_id, current_user.id)

    try:
        member = workspace_service.update_member(
            db,
            ws_id,
            member_id,
            role=data.role,
            permissions_flags=(data.permissions.model_dump() if data.permissions else None),
            is_expert=data.is_expert,
        )
        reloaded = workspace_service.get_workspace_member_by_id(db, ws_id, member.id)
        if not reloaded:
            raise HTTPException(status_code=500, detail="Failed to load member")
        audit_log(
            action="update_workspace_member",
            outcome="success",
            resource_type="workspace_member",
            resource_id=member.id,
            user_id=current_user.id,
            workspace_id=ws_id,
            operation="edit_member",
            member_role=data.role,
        )
        return WorkspaceMemberResponse(**workspace_service.member_to_response(reloaded))
    except ValueError as exc:
        audit_log(
            action="update_workspace_member",
            outcome="failed",
            resource_type="workspace_member",
            resource_id=member_id,
            user_id=current_user.id,
            workspace_id=ws_id,
            operation="edit_member",
            reason=str(exc),
        )
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    except PermissionError as exc:
        audit_log(
            action="update_workspace_member",
            outcome="failed",
            resource_type="workspace_member",
            resource_id=member_id,
            user_id=current_user.id,
            workspace_id=ws_id,
            operation="edit_member",
            reason=str(exc),
        )
        raise HTTPException(status_code=403, detail=str(exc)) from exc


@router.delete("/{ws_id}/members/{member_id}", response_model=dict)
def remove_workspace_member(
    ws_id: str,
    member_id: str,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_member_manager(db, ws_id, current_user.id)

    try:
        workspace_service.remove_member(db, ws_id, member_id, operator_user_id=current_user.id)
    except ValueError as exc:
        audit_log(
            action="update_workspace_member",
            outcome="failed",
            resource_type="workspace_member",
            resource_id=member_id,
            user_id=current_user.id,
            workspace_id=ws_id,
            operation="remove_member",
            reason=str(exc),
        )
        raise HTTPException(status_code=404, detail=str(exc)) from exc
    except PermissionError as exc:
        audit_log(
            action="update_workspace_member",
            outcome="failed",
            resource_type="workspace_member",
            resource_id=member_id,
            user_id=current_user.id,
            workspace_id=ws_id,
            operation="remove_member",
            reason=str(exc),
        )
        raise HTTPException(status_code=403, detail=str(exc)) from exc

    audit_log(
        action="update_workspace_member",
        outcome="success",
        resource_type="workspace_member",
        resource_id=member_id,
        user_id=current_user.id,
        workspace_id=ws_id,
        operation="remove_member",
    )
    return {"msg": "Member removed"}


@router.post("/{ws_id}/invite-links", response_model=WorkspaceInviteLinkResponse, status_code=201)
def create_workspace_invite_link(
    ws_id: str,
    data: WorkspaceInviteLinkCreate,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_member_manager(db, ws_id, current_user.id)

    try:
        link = workspace_service.create_invite_link(
            db,
            ws_id,
            creator_user_id=current_user.id,
            role=data.role,
            permissions_flags=(data.permissions.model_dump() if data.permissions else None),
            is_expert=data.is_expert,
            valid_days=data.valid_days,
            max_uses=data.max_uses,
        )
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc

    audit_log(
        action="create_workspace_invite_link",
        outcome="success",
        resource_type="workspace_invite_link",
        resource_id=link.id,
        user_id=current_user.id,
        workspace_id=ws_id,
        operation="create_invite_link",
        invite_role=data.role,
        invite_valid_days=data.valid_days,
        invite_max_uses=data.max_uses,
    )
    return WorkspaceInviteLinkResponse(**workspace_service.serialize_invite_link(link))


@router.get("/{ws_id}/invite-links", response_model=WorkspaceInviteLinkListResponse)
def list_workspace_invite_links(
    ws_id: str,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_member_manager(db, ws_id, current_user.id)
    links = workspace_service.list_invite_links(db, ws_id)
    return WorkspaceInviteLinkListResponse(
        items=[WorkspaceInviteLinkResponse(**workspace_service.serialize_invite_link(link)) for link in links],
        total=len(links),
    )


@router.delete("/{ws_id}/invite-links/{link_id}", response_model=WorkspaceInviteLinkResponse)
def revoke_workspace_invite_link(
    ws_id: str,
    link_id: str,
    current_user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _ensure_member_manager(db, ws_id, current_user.id)

    # 服务只加锁并 flush（与 accept 相同的锁顺序 Workspace → Link）；
    # commit/rollback 归路由。撤销即删除，
    # 响应返回删除快照（status=REVOKED，行已不存在）。
    link = workspace_service.revoke_invite_link_in_txn(db, ws_id, link_id)
    if not link:
        db.rollback()
        raise HTTPException(status_code=404, detail="Invite link not found")
    db.commit()

    audit_log(
        action="create_workspace_invite_link",
        outcome="success",
        resource_type="workspace_invite_link",
        resource_id=link.id,
        user_id=current_user.id,
        workspace_id=ws_id,
        operation="revoke_invite_link",
    )
    return WorkspaceInviteLinkResponse(
        id=link.id,
        workspace_id=link.workspace_id,
        token=link.token,
        role=link.role,
        permissions=workspace_service.permissions_to_flags(workspace_service.default_permissions_for_role(link.role)),
        is_expert=bool(link.is_expert),
        max_uses=link.max_uses,
        used_count=int(link.used_count or 0),
        remaining_uses=None if link.max_uses is None else max(0, link.max_uses - int(link.used_count or 0)),
        expires_at=link.expires_at,
        created_at=link.created_at,
        status="REVOKED",
        created_by_name="",
    )

"""Administrator-only storage diagnostics and maintenance actions."""

from collections.abc import Awaitable
from typing import Annotated

from fastapi import APIRouter, Body, Depends, HTTPException, Path, Query, Response

from app.core.git_failures import redact
from app.core.logging import audit_log
from app.core.storage_stats import SCAN_INTERVAL_SECONDS
from app.dependencies import require_admin
from app.domains.auth.models.user import User
from app.domains.system_config.services import admin_storage_service as storage
from app.domains.task.services.git_worktree_service import GitWorktreeError

router = APIRouter(prefix="/admin/storage", tags=["Storage administration"])
Admin = Annotated[User, Depends(require_admin)]


@router.get("/overview")
async def overview(
    response: Response,
    _current_user: Admin,
    node_id: str | None = None,
    refresh_usage: bool = False,
) -> dict:
    response.headers["Cache-Control"] = "no-store"
    try:
        return await storage.overview(refresh_usage, node_id=node_id)
    except GitWorktreeError as exc:
        raise HTTPException(
            exc.status_code,
            {"code": exc.code, "message": redact(str(exc))},
        ) from exc


def _audit_node_hint(selected: str | None) -> str | None:
    if selected:
        return selected
    try:
        nodes = storage.registry.list_all()
    except Exception:
        return None
    return nodes[0].node_id if len(nodes) == 1 else None


def _action_node_id(query_node_id: str | None, payload: dict | None) -> str | None:
    if query_node_id is not None:
        cleaned = str(query_node_id).strip()
        if cleaned:
            return cleaned
    if isinstance(payload, dict):
        value = payload.get("node_id")
        if value is not None:
            if not isinstance(value, str):
                raise GitWorktreeError("node_id 必须是字符串。", status_code=400, code="STORAGE_NODE_REQUIRED")
            cleaned = value.strip()
            if cleaned:
                return cleaned
    return None


async def _audit(
    action: str,
    user: User,
    result: Awaitable[dict],
    *,
    task_id: str | None = None,
    node_id: str | None = None,
) -> dict:
    fields = {
        "user_id": user.id,
        "resource_type": "task" if task_id else "workspace_node",
        "resource_id": task_id or node_id or "",
    }
    try:
        response = await result
    except GitWorktreeError as exc:
        audit_log(action, "rejected", **fields, error_code=exc.code, status_code=exc.status_code)
        headers = {"Retry-After": str(SCAN_INTERVAL_SECONDS)} if exc.status_code == 429 else None
        raise HTTPException(
            exc.status_code,
            {"code": exc.code, "message": redact(str(exc))},
            headers=headers,
        ) from exc
    except Exception:
        audit_log(action, "error", **fields)
        raise
    if not task_id and isinstance(response, dict) and response.get("node_id"):
        fields["resource_id"] = response["node_id"]
    audit_log(action, "success", **fields, result=response)
    return response


@router.post("/collect")
async def collect(
    current_user: Admin,
    node_id: str | None = Query(default=None),
    payload: dict | None = Body(default=None),
) -> dict:
    try:
        selected = _action_node_id(node_id, payload)
    except GitWorktreeError as exc:
        return await _audit("storage_collect", current_user, _raise_storage_error(exc), node_id=node_id)
    return await _audit(
        "storage_collect",
        current_user,
        storage.collect(selected),
        node_id=_audit_node_hint(selected),
    )


async def _raise_storage_error(exc: GitWorktreeError) -> dict:
    raise exc


@router.post("/purge-expired")
async def purge_expired(
    current_user: Admin,
    node_id: str | None = Query(default=None),
    payload: dict | None = Body(default=None),
) -> dict:
    try:
        selected = _action_node_id(node_id, payload)
    except GitWorktreeError as exc:
        return await _audit("storage_purge_expired", current_user, _raise_storage_error(exc), node_id=node_id)
    return await _audit(
        "storage_purge_expired",
        current_user,
        storage.purge_expired(selected),
        node_id=_audit_node_hint(selected),
    )


@router.post("/tasks/{task_id}/hibernate")
async def hibernate(task_id: Annotated[str, Path(min_length=1, max_length=36)], current_user: Admin) -> dict:
    return await _audit("storage_hibernate", current_user, storage.hibernate(task_id), task_id=task_id)

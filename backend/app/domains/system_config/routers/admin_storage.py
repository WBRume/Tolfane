"""Administrator-only storage diagnostics and maintenance actions."""

from collections.abc import Awaitable
from typing import Annotated

from fastapi import APIRouter, Depends, HTTPException, Path, Response

from app.config import settings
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
async def overview(response: Response, _current_user: Admin, refresh_usage: bool = False) -> dict:
    response.headers["Cache-Control"] = "no-store"
    return await storage.overview(refresh_usage)


async def _audit(action: str, user: User, result: Awaitable[dict], *, task_id: str | None = None) -> dict:
    fields = {
        "user_id": user.id,
        "resource_type": "task" if task_id else "workspace_node",
        "resource_id": task_id or settings.WORKSPACE_NODE_ID,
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
    audit_log(action, "success", **fields, result=response)
    return response


@router.post("/collect")
async def collect(current_user: Admin) -> dict:
    return await _audit("storage_collect", current_user, storage.collect())


@router.post("/purge-expired")
async def purge_expired(current_user: Admin) -> dict:
    return await _audit("storage_purge_expired", current_user, storage.purge_expired())


@router.post("/tasks/{task_id}/hibernate")
async def hibernate(task_id: Annotated[str, Path(min_length=1, max_length=36)], current_user: Admin) -> dict:
    return await _audit("storage_hibernate", current_user, storage.hibernate(task_id), task_id=task_id)

"""Authenticated collaboration API; local paths never cross this boundary."""

from __future__ import annotations

import gzip
from contextlib import contextmanager, nullcontext
from typing import Literal

from fastapi import APIRouter, BackgroundTasks, Depends, HTTPException, Query, Request
from fastapi.responses import JSONResponse, Response, StreamingResponse
from pydantic import BaseModel, Field, field_validator
from sqlalchemy.orm import Session
from starlette.background import BackgroundTask
from starlette.concurrency import run_in_threadpool

from app.core.distributed_lock import LockAcquireTimeout, lock_task
from app.dependencies import get_current_user, get_db
from app.domains.auth.models.user import User, WorkspacePermission
from app.domains.task.models.task import Task
from app.domains.workspace.services import workspace_service
from app.workspace_node import binary

from . import (
    content,
    expert,
    export,
    history,
    joint,
    metrics,
    permit,
    permit_timing,
    review_knowledge,
    service,
    session,
)
from .parallel_review import ParallelReview, compare
from .schemas import (
    DeliveryReceipt,
    DisableRequest,
    DriverOperation,
    EnableRequest,
    Fence,
    HandoffRequest,
    LeaseRequest,
    MissingObjectsRequest,
)


async def _trace_dependency(request: Request):
    with metrics.bind_trace(
        request.headers.get(metrics.TRACE_ID_HEADER),
        request.headers.get(metrics.OP_ID_HEADER),
        request.headers.get(metrics.PARENT_OP_ID_HEADER),
    ):
        yield


@contextmanager
def _trace_scope():
    current = metrics.current_trace()
    with metrics.bind_trace(current["trace_id"], current["operation_id"], current["parent_op_id"]):
        yield


router = APIRouter(
    prefix="/workspaces/{ws_id}/tasks/{task_id}/collaboration",
    tags=["Workspace collaboration"],
    dependencies=[Depends(_trace_dependency)],
)


def _task(
    db: Session, ws_id: str, task_id: str, user: User | str, *, write: bool = False, allow_baselined: bool = False
) -> Task:
    user_id = user if isinstance(user, str) else user.id
    if not workspace_service.get_workspace_member(db, ws_id, user_id):
        raise HTTPException(403, "No access to this workspace")
    task = db.query(Task).filter_by(id=task_id, workspace_id=ws_id).first()
    if task is None:
        raise HTTPException(404, "Task not found")
    if write:
        if not workspace_service.user_has_permission(db, ws_id, user_id, WorkspacePermission.START_TASK):
            raise HTTPException(403, "No permission to collaborate on this task")
        if task.baselined_at is not None and not allow_baselined:
            raise HTTPException(403, "Baselined task is read-only")
    return task


def _invoke(db: Session, function, *args, **kwargs):
    with _trace_scope():
        try:
            result = function(db, *args, **kwargs)
            db.commit()
            return result
        except service.CollaborationError as exc:
            if exc.code == "RECOVERY_REQUIRED":
                db.commit()
            else:
                db.rollback()
            detail = {"code": exc.code, "message": str(exc)}
            if getattr(exc, "retryable", True) is False:
                detail["retryable"] = False
            raise HTTPException(exc.status_code, detail) from exc
        except (ValueError, OSError) as exc:
            db.rollback()
            raise HTTPException(409, {"code": "COLLABORATION_CONTENT_ERROR", "message": str(exc)}) from exc


async def _locked(
    db: Session,
    ws_id: str,
    task_id: str,
    user: User,
    function,
    *args,
    write: bool = True,
    allow_baselined: bool = False,
):
    with _trace_scope():
        user_id = user.id
        bind = db.get_bind()
        db.close()

        def execute():
            permit_timing.mark("pool")
            with Session(bind=bind) as transaction:
                task = _task(transaction, ws_id, task_id, user_id, write=write, allow_baselined=allow_baselined)
                permit_timing.mark("access")
                result = _invoke(transaction, function, task, user_id, *args)
                permit_timing.mark("commit")
                return result

        trace = (
            permit_timing.measure(task_id, function.__name__)
            if function in (permit.issue, permit.finalize)
            else nullcontext()
        )
        try:
            with trace:
                async with lock_task(task_id):
                    permit_timing.mark("lock")
                    result = await run_in_threadpool(execute)
                permit_timing.mark("unlock")
                return result
        except LockAcquireTimeout as exc:
            raise HTTPException(409, {"code": "TASK_BUSY", "message": "Task is being updated; retry shortly"}) from exc


@router.get("")
def state(ws_id: str, task_id: str, user: User = Depends(get_current_user), db: Session = Depends(get_db)):
    return _invoke(
        db,
        lambda session, task: service.get_state(session, task, include_driver_profile=True),
        _task(db, ws_id, task_id, user),
    )


@router.post("/enable")
async def enable(
    ws_id: str, task_id: str, data: EnableRequest, user: User = Depends(get_current_user), db: Session = Depends(get_db)
):
    return await _locked(db, ws_id, task_id, user, service.enable, data)


class ReceiveReview(Fence):
    snapshot_id: str = Field(min_length=1, max_length=128)
    version: str = Field(pattern=r"^[0-9a-f]{64}$")


class DeliveryTarget(BaseModel):
    input_receipt: bool = False
    binding_id: str = Field(min_length=1, max_length=128)
    snapshot_id: str = Field(min_length=1, max_length=128)


reviews = APIRouter(
    prefix="/workspaces/{ws_id}/reviews",
    tags=["Workspace collaboration"],
    dependencies=[Depends(_trace_dependency)],
)


@reviews.get("")
def review_queue(ws_id: str, user: User = Depends(get_current_user), db: Session = Depends(get_db)):
    from . import followup

    if not workspace_service.get_workspace_member(db, ws_id, user.id):
        raise HTTPException(403, "No access to this workspace")
    return followup.inbox(db, ws_id, user.id)


class VerificationProfile(BaseModel, extra="forbid", strict=True):
    enabled: bool
    compile: str = Field(default="", max_length=1024)
    tests: str = Field(default="", max_length=1024)
    timeout_seconds: int = Field(default=120, ge=1, le=1800)

    @field_validator("compile", "tests")
    @classmethod
    def single_line(cls, value: str) -> str:
        if len(value.encode()) > 1024 or any(ord(c) < 32 or 127 <= ord(c) < 160 for c in value):
            raise ValueError("命令须为不超过 1024 字节的单行文本")
        return value


class ResetVerification(BaseModel, extra="forbid", strict=True):
    reset: Literal[True]


def _verification(db, ws_id, repo_id, user_id, profile=None):
    from app.domains.auth.models.user import Workspace
    from app.domains.workspace.models.workspace_repository import WorkspaceRepository
    from app.workspace_node import client

    member = workspace_service.get_workspace_member(db, ws_id, user_id)
    if not member:
        raise HTTPException(403, "无法访问此工作区")
    ws = db.get(Workspace, ws_id)
    if not db.query(WorkspaceRepository.id).filter_by(workspace_id=ws_id, repository_id=repo_id).first():
        raise HTTPException(404, "仓库不在当前工作区")
    editable = member.is_expert or ws.owner_id == user_id
    params = {}
    if profile is not None:
        if not editable:
            raise HTTPException(403, "仅工作区负责人或专家可以设置验证命令")
        if (
            isinstance(profile, VerificationProfile)
            and profile.enabled
            and not (profile.compile.strip() or profile.tests.strip())
        ):
            raise HTTPException(422, "至少填写一个验证命令")
        params["verification"] = profile.model_dump()
    value = client.call(
        "workspace.verification", profile=ws.workspace_host, workspace_id=ws_id, repository_id=repo_id, **params
    )
    return {"editable": bool(editable), "profile": value}


@reviews.get("/verification/{repo_id}")
def get_verification(ws_id: str, repo_id: str, user: User = Depends(get_current_user), db: Session = Depends(get_db)):
    return _verification(db, ws_id, repo_id, user.id)


@reviews.put("/verification/{repo_id}")
def set_verification(
    ws_id: str,
    repo_id: str,
    data: VerificationProfile | ResetVerification,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    return _verification(db, ws_id, repo_id, user.id, data)


class StackDecision(BaseModel, extra="forbid"):
    version: str = Field(pattern=r"^[0-9a-f]{64}$")
    parent: str | None = Field(max_length=36, min_length=1)


@router.post("/review/stack")
async def stack_decision(
    ws_id: str, task_id: str, data: StackDecision, user: User = Depends(get_current_user), db: Session = Depends(get_db)
):
    def decide(tx, task, viewer, decision):
        member = workspace_service.get_workspace_member(tx, ws_id, viewer)
        if not member or not (
            member.is_expert
            or (
                task.creator_id == viewer
                and workspace_service.user_has_permission(tx, ws_id, viewer, WorkspacePermission.START_TASK)
            )
        ):
            raise HTTPException(403, "仅任务开发者或工作区专家可调整依赖")
        if (joint.context(task) or {}).get("running") or task.baselined_at is not None:
            raise HTTPException(409, "请在本轮结束后调整依赖")
        return joint.call(task, "stack", **decision.model_dump())

    return await _locked(db, ws_id, task_id, user, decide, data, write=False)


class ExpertDecision(BaseModel, extra="forbid"):
    note: str = Field(default="", max_length=600)
    version: str = Field(pattern=r"^[0-9a-f]{64}$")
    task_id: str = Field(min_length=1, max_length=36)


@router.get("/review/expert")
def expert_review(
    ws_id: str,
    task_id: str,
    version: str | None = None,
    adapter=Depends(review_knowledge.provider),
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    actor = user.id
    rows = _invoke(db, expert.view, _task(db, ws_id, task_id, user), actor, version)
    return review_knowledge.enrich(adapter, ws_id, actor, rows)


@router.post("/review/expert")
async def expert_decision(
    ws_id: str,
    task_id: str,
    data: ExpertDecision,
    background: BackgroundTasks,
    adapter=Depends(review_knowledge.provider),
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    actor = user.id

    def decide(tx, task, viewer, request):
        result = expert.decide(tx, task, viewer, request)
        if adapter is not None:
            receipt = expert.view(tx, task, viewer, request.version)[0]
            context = review_knowledge.ReviewContext(
                ws_id, actor, request.version, receipt["path"], receipt["question"]
            )
            background.add_task(review_knowledge.publish, adapter, context, request)
        return result

    return await _locked(db, ws_id, task_id, user, decide, data, write=False)


@router.post("/review/rework")
async def rework(
    ws_id: str, task_id: str, data: ReceiveReview, user: User = Depends(get_current_user), db: Session = Depends(get_db)
):
    return await _locked(db, ws_id, task_id, user, joint.rework, data)


@router.post("/review/receive")
async def receive_review(
    ws_id: str, task_id: str, data: ReceiveReview, user: User = Depends(get_current_user), db: Session = Depends(get_db)
):
    return await _locked(db, ws_id, task_id, user, joint.accept, data)


@router.post("/permit")
async def delivery_permit(
    ws_id: str,
    task_id: str,
    data: DeliveryTarget,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    return await _locked(db, ws_id, task_id, user, permit.issue, data, write=False)


class PreparedDelivery(DeliveryTarget):
    version: str = Field(pattern=r"^[0-9a-f]{64}$")


@router.post("/permit/apply")
async def apply_permit(
    ws_id: str,
    task_id: str,
    data: PreparedDelivery,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    return await _locked(db, ws_id, task_id, user, permit.finalize, data, write=False)


@router.get("/review/diff")
async def review_diff(
    ws_id: str,
    task_id: str,
    scope: str = "cumulative",
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    from . import review

    return await _locked(
        db, ws_id, task_id, user, lambda session, task, user_id: review.diff(session, task, user_id, scope), write=False
    )


class DocumentRequest(BaseModel):
    repository: str = Field(min_length=1, max_length=160)
    path: str = Field(min_length=1, max_length=1024)
    version: str | None = Field(default=None, pattern="^[a-f0-9]{64}$")


@router.post("/review/document")
def document_review(
    ws_id: str,
    task_id: str,
    data: DocumentRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    from . import documents

    task = _task(db, ws_id, task_id, user)
    result = _invoke(db, documents.preview, task, user.id, data)
    if data.version:
        if not result or result["version"] != data.version or result["status"] not in {"clear", "single"}:
            raise HTTPException(409, "合稿状态已变化，请重新预览")
        return Response(
            result["text"],
            media_type="text/markdown; charset=utf-8",
            headers={"Cache-Control": "no-store", "Content-Disposition": "attachment"},
        )
    return JSONResponse(result, headers={"Cache-Control": "no-store"})


@router.post("/review/document/leave")
async def leave_document(
    ws_id: str,
    task_id: str,
    data: DocumentRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    from . import documents

    return await _locked(db, ws_id, task_id, user, documents.leave, data.path)


@router.post("/review/parallel")
def parallel_review(
    ws_id: str,
    task_id: str,
    data: ParallelReview,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    task = _task(db, ws_id, task_id, user)
    if data.selection:
        _task(db, ws_id, data.selection.peer_id, user)
    return _invoke(db, compare, task, data)


@router.post("/lease")
def lease(
    ws_id: str, task_id: str, data: LeaseRequest, user: User = Depends(get_current_user), db: Session = Depends(get_db)
):
    # Existing delivery connections may finish and leave after the task is frozen.
    task = _task(db, ws_id, task_id, user, write=True, allow_baselined=True)
    return _invoke(db, service.renew_lease, task, user.id, data)


@router.post("/claim-driver")
async def claim_driver(
    ws_id: str,
    task_id: str,
    data: DriverOperation,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    return await _locked(db, ws_id, task_id, user, service.claim_driver, data)


@router.get("/handoffs")
def handoffs(ws_id: str, task_id: str, user: User = Depends(get_current_user), db: Session = Depends(get_db)):
    _task(db, ws_id, task_id, user)
    return _invoke(db, service.handoff_history, task_id)


@router.get("/human-changes")
def human_changes(
    ws_id: str,
    task_id: str,
    page: int = Query(1, ge=1),
    page_size: int = Query(20, ge=1, le=100),
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _task(db, ws_id, task_id, user)
    return history.list_changes(db, task_id, page, page_size)


@router.get("/human-changes/{handoff_id}")
def human_change(
    ws_id: str,
    task_id: str,
    handoff_id: str,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _task(db, ws_id, task_id, user)
    return _invoke(db, history.change_detail, task_id, handoff_id)


class ReleaseRequest(LeaseRequest):
    operation_id: str = Field(min_length=1, max_length=128)


@router.post("/release-driver")
async def release_driver(
    ws_id: str,
    task_id: str,
    data: ReleaseRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    return await _locked(db, ws_id, task_id, user, session.release_driver, data, allow_baselined=True)


class LatestSnapshotRequest(BaseModel):
    base_snapshot_id: str | None = Field(default=None, max_length=128)
    # Explicit opt-in for one same-snapshot, empty-diff stage grant. The
    # response is a {manifest, stage_permit} wrapper only when this field is present.
    stage_binding_id: str | None = Field(default=None, min_length=1, max_length=128)
    # Known verified joint review version from GET state, used only to opt into
    # a combined real stage grant; never trusted without the server assessment.
    stage_review_version: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")


_STAGE_SOURCES = frozenset({"AGENT_OUTPUT", "PROGRESS", "RESTORE", "DOWNLOAD"})


class _StagePermitBusy(service.CollaborationError):
    retryable = False


def _same_snapshot_stage_eligible(manifest, task_id: str, base_snapshot_id: str | None) -> bool:
    if (
        not isinstance(manifest, dict)
        or not base_snapshot_id
        or base_snapshot_id.startswith("checkout:")
        or manifest.get("task_id") != task_id
        or manifest.get("snapshot_id") != base_snapshot_id
        or manifest.get("source") not in _STAGE_SOURCES
    ):
        return False
    header = manifest.get("delta")
    if (
        not isinstance(header, dict)
        or header.get("base_snapshot_id") != base_snapshot_id
        or "base_repository_set_digest" in header
    ):
        return False
    repositories = manifest.get("repositories")
    return (
        isinstance(repositories, list)
        and bool(repositories)
        and all(
            isinstance(repo, dict) and repo.get("files") == [] and repo.get("deleted") == [] for repo in repositories
        )
    )


def _joint_stage_request_ready(task, manifest) -> bool:
    context = joint.context(task)
    if not isinstance(context, dict):
        return False
    return not (
        context.get("running")
        or context.get("cancelled")
        or not context.get("matches")
        or not context.get("revision")
        or context.get("accepted")
        or context.get("document")
        or context.get("pending")
        or context.get("snapshot") != manifest.get("snapshot_id")
    )


def _combined_stage_grant(grant, request) -> bool:
    projections = grant.get("projections") if isinstance(grant, dict) else None
    return (
        isinstance(grant, dict)
        and grant.get("purpose") == "stage"
        and grant.get("binding_id") == request.stage_binding_id
        and grant.get("version") == request.stage_review_version
        and isinstance(grant.get("signature"), str)
        and bool(grant.get("signature"))
        and isinstance(projections, list)
        and bool(projections)
        and all(
            isinstance(row, list) and len(row) == 4 and all(isinstance(value, str) and value for value in row)
            for row in projections
        )
    )


def _download_with_stage_plan(db, task, user_id, request):
    manifest = session.download(db, task, user_id, request.base_snapshot_id)
    if request.stage_binding_id is None:
        return manifest
    plan = {"manifest": manifest, "stage_permit": None}
    if not _same_snapshot_stage_eligible(manifest, task.id, request.base_snapshot_id):
        return plan
    target = DeliveryTarget(
        input_receipt=False,
        binding_id=request.stage_binding_id,
        snapshot_id=manifest["snapshot_id"],
    )
    combined = request.stage_review_version is not None
    if joint.context(task) is not None:
        if not combined or not _joint_stage_request_ready(task, manifest):
            return plan
    elif combined:
        return plan
    try:
        if combined:
            grant = permit.issue(db, task, user_id, target, combined_review_version=request.stage_review_version)
        else:
            grant = permit.issue(db, task, user_id, target)
    except service.CollaborationError as exc:
        if exc.code == "TASK_BUSY":
            raise _StagePermitBusy(exc.code, str(exc), exc.status_code) from exc
        raise
    if combined:
        if _combined_stage_grant(grant, request):
            plan["stage_permit"] = grant
        return plan
    if (
        isinstance(grant, dict)
        and grant.get("purpose") == "stage"
        and grant.get("binding_id") == request.stage_binding_id
        and grant.get("projections") == []
        and grant.get("version") == content.digest([task.id, manifest["snapshot_id"], request.stage_binding_id])
    ):
        plan["stage_permit"] = grant
    return plan


def _download_response(manifest: dict, accept_encoding: str) -> Response:
    headers = {"Vary": "Accept-Encoding"}
    response = JSONResponse(manifest, headers=headers)
    if len(response.body) < 4096:
        return response
    for item in accept_encoding.split(","):
        coding, _, quality = item.strip().lower().partition(";")
        if coding.strip() != "gzip":
            continue
        if quality:
            key, _, value = quality.partition("=")
            try:
                if key.strip() != "q" or not 0 < float(value) <= 1:
                    return response
            except ValueError:
                return response
        compressed = gzip.compress(response.body, compresslevel=3)
        return Response(compressed, media_type="application/json", headers={**headers, "Content-Encoding": "gzip"})
    return response


@router.post("/latest-snapshot")
async def latest_snapshot(
    ws_id: str,
    task_id: str,
    data: LatestSnapshotRequest,
    request: Request,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    result = await _locked(db, ws_id, task_id, user, _download_with_stage_plan, data, write=False)
    return await run_in_threadpool(_download_response, result, request.headers.get("accept-encoding", ""))


@router.get("/snapshots/{snapshot_id}")
def snapshot(
    ws_id: str,
    task_id: str,
    snapshot_id: str,
    base_snapshot_id: str | None = None,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _task(db, ws_id, task_id, user)
    from .delta import for_download, for_download_snapshot

    if base_snapshot_id and not base_snapshot_id.startswith("checkout:"):
        return _invoke(db, for_download_snapshot, task_id, base_snapshot_id, snapshot_id)
    target = _invoke(db, service.get_snapshot, task_id, snapshot_id)
    return _invoke(db, for_download, task_id, base_snapshot_id, target) if base_snapshot_id else target


@router.get("/snapshots/{snapshot_id}/tree")
def snapshot_tree(
    ws_id: str,
    task_id: str,
    snapshot_id: str,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    task = _task(db, ws_id, task_id, user)
    return _invoke(db, service.get_snapshot_tree, task, snapshot_id)


@router.get("/snapshots/{snapshot_id}/pages")
def snapshot_page(
    ws_id: str,
    task_id: str,
    snapshot_id: str,
    task_repository_id: str = Query(..., min_length=1, max_length=128),
    page_index: int = Query(0, ge=0),
    cursor: str | None = Query(None, max_length=8192),
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    task = _task(db, ws_id, task_id, user)
    return _invoke(db, service.get_snapshot_page, task, snapshot_id, task_repository_id, page_index, cursor)


@router.get("/initial-delivery/{snapshot_id}")
def initial_delivery(
    ws_id: str, task_id: str, snapshot_id: str, user: User = Depends(get_current_user), db: Session = Depends(get_db)
):
    from . import initial_delivery as checkout

    _task(db, ws_id, task_id, user)
    return _invoke(db, checkout.read, task_id, snapshot_id)


@router.post("/objects/batch")
def download_objects(
    ws_id: str,
    task_id: str,
    data: MissingObjectsRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    from base64 import b64encode

    task = _task(db, ws_id, task_id, user)
    store = content.ObjectStore(task)
    hashes = data.hashes
    if (
        not 1 <= len(hashes) <= 128
        or len(set(hashes)) != len(hashes)
        or any(not content.HASH.fullmatch(x) for x in hashes)
    ):
        raise HTTPException(422, "Invalid digest batch")
    try:
        if store.host:
            return store.execute("read_objects", hashes=hashes)
        sizes = store.object_sizes(hashes)
        if len(sizes) != len(hashes) or sum(sizes.values()) > 1024 * 1024:
            raise HTTPException(422, "Invalid object batch")
        return [{"sha256": h, "content": b64encode(store.read(h)).decode("ascii")} for h in hashes]
    except (ValueError, FileNotFoundError) as exc:
        raise HTTPException(409, "文件内容已变化，请刷新任务版本。") from exc


@router.post("/objects/missing")
def missing(
    ws_id: str,
    task_id: str,
    data: MissingObjectsRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    _task(db, ws_id, task_id, user)
    store = content.ObjectStore(db.get(Task, task_id))
    try:
        available = store.has_many(data.hashes)
        return {"missing": [value for value in data.hashes if value not in available]}
    except ValueError as exc:
        raise HTTPException(422, str(exc)) from exc


def _object_upload_store(db: Session, ws_id: str, task_id: str, user: User, data: LeaseRequest):
    _task(db, ws_id, task_id, user, write=True)
    active = service._state(db, task_id)
    if active is None:
        raise HTTPException(409, {"code": "COLLABORATION_DISABLED", "message": "Enable collaboration first"})
    try:
        service._check_driver(active, user.id, data)
        return content.ObjectStore(db.get(Task, task_id))
    except service.CollaborationError as exc:
        raise HTTPException(exc.status_code, {"code": exc.code, "message": str(exc)}) from exc


@router.put("/objects/{sha256}")
async def upload_object(
    ws_id: str,
    task_id: str,
    sha256: str,
    request: Request,
    client_id: str,
    instance_id: str,
    lease_epoch: int,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    identity = LeaseRequest(client_id=client_id, instance_id=instance_id, lease_epoch=lease_epoch)
    store = await run_in_threadpool(_object_upload_store, db, ws_id, task_id, user, identity)
    db.close()
    try:
        with binary.temporary_file() as source:
            await binary.receive(request, source, content.MAX_OBJECT_BYTES)
            return await run_in_threadpool(store.put_file, source, sha256)
    except ValueError as exc:
        raise HTTPException(getattr(exc, "status_code", 422), str(exc)) from exc


@router.get("/objects/{sha256}")
def download_object(
    ws_id: str, task_id: str, sha256: str, user: User = Depends(get_current_user), db: Session = Depends(get_db)
):
    task = _task(db, ws_id, task_id, user)
    store = content.ObjectStore(task)
    db.close()
    try:
        return binary.DownloadResponse(
            store.download(sha256), headers={"ETag": '"' + sha256 + '"', "Cache-Control": "private, immutable"}
        )
    except FileNotFoundError as exc:
        raise HTTPException(404, "Collaboration object not found") from exc
    except ValueError as exc:
        raise HTTPException(getattr(exc, "status_code", 422), str(exc)) from exc


@router.post("/review/export")
def export_review(
    ws_id: str,
    task_id: str,
    data: export.ExportRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    task = _task(db, ws_id, task_id, user)
    store = content.ObjectStore(task)
    db.close()
    try:
        archive = export.archive(store, data.files)
    except FileNotFoundError as exc:
        raise HTTPException(404, str(exc)) from exc
    except OverflowError as exc:
        raise HTTPException(413, str(exc)) from exc
    except ValueError as exc:
        raise HTTPException(getattr(exc, "status_code", 422), str(exc)) from exc
    return StreamingResponse(
        iter(lambda: archive.read(1024 * 1024), b""),
        media_type="application/zip",
        headers={"Content-Disposition": 'attachment; filename="task-files.zip"', "Cache-Control": "private, no-store"},
        background=BackgroundTask(archive.close),
    )


@router.post("/handoff")
async def handoff(
    ws_id: str,
    task_id: str,
    data: HandoffRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    result = await _locked(db, ws_id, task_id, user, service.handoff, data)
    if data.submission_id:
        from app.domains.task.services.chat_submission_service import schedule

        schedule(data.submission_id)
    return result


@router.post("/receipt")
def receipt(
    ws_id: str,
    task_id: str,
    data: DeliveryReceipt,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    task = _task(db, ws_id, task_id, user, write=True, allow_baselined=True)
    return _invoke(db, service.receipt, task, user.id, data)


@router.post("/disable")
def disable(
    ws_id: str,
    task_id: str,
    data: DisableRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    task = _task(db, ws_id, task_id, user, write=True, allow_baselined=True)
    return _invoke(db, service.disable, task, user.id, data, data.operation_id)


class CancelRequest(Fence):
    operation_id: str = Field(min_length=1, max_length=128)
    submission_id: str


@router.post("/cancel-preparation")
async def cancel(
    ws_id: str, task_id: str, data: CancelRequest, user: User = Depends(get_current_user), db: Session = Depends(get_db)
):
    return await _locked(db, ws_id, task_id, user, service.cancel_preparation, data, data.submission_id)


class PreparationFailureRequest(CancelRequest):
    error_message: str = Field(min_length=1, max_length=1000)


@router.post("/fail-preparation")
async def fail_preparation(
    ws_id: str,
    task_id: str,
    data: PreparationFailureRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    return await _locked(
        db, ws_id, task_id, user, service.cancel_preparation, data, data.submission_id, data.error_message
    )


class RecoverRequest(Fence):
    operation_id: str = Field(min_length=1, max_length=128)


@router.post("/recover-input")
async def recover_input(
    ws_id: str,
    task_id: str,
    data: RecoverRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    result = await _locked(db, ws_id, task_id, user, service.recover_input, data, data.operation_id)
    if result.get("pending_submission_id"):
        from app.domains.task.services.chat_submission_service import schedule

        schedule(result["pending_submission_id"])
    return result


@router.post("/recover-output")
async def recover_output(
    ws_id: str,
    task_id: str,
    data: RecoverRequest,
    user: User = Depends(get_current_user),
    db: Session = Depends(get_db),
):
    return await _locked(db, ws_id, task_id, user, service.recover_output, data)

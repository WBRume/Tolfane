"""Overlap OpenCode's first inference with a fenced, private input capture."""

from __future__ import annotations

import asyncio
from contextlib import asynccontextmanager

from app.core.offload import run_git_job
from app.database import SessionLocal
from app.domains.ai.models.ai_job import AiJob
from app.domains.ai.services.jobs.fencing import attempt_is_current_sync, task_session_matches_job
from app.domains.task.models.task import Task, TaskStatus
from app.domains.workspace_collaboration import joint, service


def reserve(db, task, job, backend, token):
    if (task.task_meta_json or {}).get("launch_job") != job.id:
        return False
    if not (job.context_json or {}).get("parallel_start") or backend != "opencode" or not token:
        raise ValueError("First turn requires the approved OpenCode execution")
    current = joint.context(task)
    if current and not current.get("pending"):
        # Recovery of a fully armed attempt uses the ordinary authorization path.
        if current.get("job") != job.id or not (job.context_json or {}).get("collaboration"):
            raise ValueError("Different author owns the workspace")
        return False
    if (
        job.session_id
        or job.provider_execution_json
        and job.provider_execution_json.get("phase") in {"submitting", "submitted"}
    ):
        raise ValueError("Unfinished launch must not submit a duplicate prompt")
    epoch = int(job.attempt_count or 0)
    path = joint.call(
        task,
        "reserve",
        workspace=task.workspace_id,
        workspace_path=task.workspace.project_path,
        repositories=[
            {
                "task_repository_id": r.id,
                "repository_id": r.repository_id,
                "rel_path": r.rel_path,
                "repo_url": r.repo_url,
                "branch_name": r.branch_name,
                "base_commit_sha": "",
            }
            for r in task.repo_bindings
        ],
        job=job.id,
        epoch=epoch,
    )
    # Registration and snapshot capture can both commit while the RPC is
    # in flight. Merge into the locked current row, never the pre-RPC JSON.
    db.refresh(task, with_for_update=True)
    db.refresh(job)
    if (
        (task.task_meta_json or {}).get("launch_job") != job.id
        or joint.context(task) != current
        or task.status != TaskStatus.RUNNING
        or task.status_run_id != job.id
        or job.attempt_count != epoch
        or not task_session_matches_job(task, job)
        or not attempt_is_current_sync(db, job_id=job.id, run_token=token)
    ):
        raise ValueError("Launch changed during reservation")
    joint.save(task, {"job": job.id, "directory": path, "epoch": epoch, "running": True, "pending": True})
    return True


def _owner(db, job_id, token, sid):
    job = db.get(AiJob, job_id)
    if not job or not attempt_is_current_sync(db, job_id=job_id, run_token=token):
        raise ValueError("Launch owner changed")
    task = db.get(Task, job.task_id)
    current = joint.context(task) or {}
    if (
        not task_session_matches_job(task, job)
        or task.status != TaskStatus.RUNNING
        or task.status_run_id != job.id
        or task.session_id != sid
        or job.cancel_requested_at
        or current.get("job") != job_id
        or current.get("epoch") != job.attempt_count
        or not current.get("pending")
    ):
        raise ValueError("Launch session changed")
    return task, job


def _ready(job_id, token, sid, offered: bool) -> tuple[bool, bool]:
    """Return full input readiness separately from the single-read offer."""
    from app.domains.auth.models.user import WorkspacePermission
    from app.domains.workspace.services.workspace_service import user_has_permission

    with SessionLocal() as db:
        task, job = _owner(db, job_id, token, sid)
        if task.current_phase == "PREPARE_FAILED":
            raise ValueError("Workspace setup failed")
        meta = task.task_meta_json
        ready = meta.get("launch_ready")
        registration = meta.get("provision_worktrees") or {}
        if not ready and (offered or not registration.get("files_ready")):
            return False, offered
        if task.skill_links:
            raise ValueError("Task skills changed during launch")
        if not user_has_permission(db, task.workspace_id, task.creator_id, WorkspacePermission.START_TASK):
            raise ValueError("Workspace permission revoked")
        if ready:
            if not meta.get("initial_workspace_checkpoint"):
                raise ValueError("Missing initial checkpoint")
            return True, offered
        # Only a newly materialized, pinned single Git repository can offer
        # one read. This never authorizes a driver, a write or a local checkout.
        repos = service.repository_metadata(db, task)
        if len(repos) == 1 and repos[0]["repository_id"] and meta.get("launch_job") == job_id:
            joint.call(
                task,
                "grant_read",
                job=job_id,
                epoch=job.attempt_count,
                workspace=task.workspace_id,
                session=sid,
                repositories=repos,
            )
        return False, True


def _account_for_rules(job_id):
    from app.core.logging import get_logger
    from app.domains.task.services import context_token_service as accounting

    try:
        # Accounting commits its own segments. It may never commit a pending
        # author, keep a row lock during I/O or bypass the execution gate.
        with SessionLocal() as db:
            job = db.get(AiJob, job_id)
            task = db.get(Task, job.task_id)
            snapshot = accounting.ensure_snapshot_for_job(db, job)
            accounting.record_superpowers_rules_from_task(db, snapshot=snapshot, task=task)
    except Exception:
        get_logger(__name__, category="task_execution").exception("Deferred rule accounting failed for {}", job_id)


def _lock_launch(db, job_id, token, sid):
    from app.domains.ai.services.ai_job_convergence_service import lock_job_in_txn

    job = lock_job_in_txn(db, db.query(AiJob).filter_by(id=job_id))
    if not job:
        raise ValueError("Launch lost")
    task = db.get(Task, job.task_id)
    if (
        not attempt_is_current_sync(db, job_id=job_id, run_token=token)
        or job.cancel_requested_at
        or not task_session_matches_job(task, job)
        or task.session_id != sid
        or task.status_run_id != job_id
        or task.status != TaskStatus.RUNNING
    ):
        raise ValueError("Launch was superseded")
    return task, job


def _publish(job_id, token, sid):
    with SessionLocal.begin() as db:
        task, job = _owner(db, job_id, token, sid)
        path = joint.directory(task)
        joint.prepare(db, task, job, "opencode", token)
        if joint.directory(task) != path or joint.context(task).get("pending"):
            raise ValueError("Unexpected launch directory")
        # A full UPDATE lock on ai_jobs conflicts with a context segment's
        # foreign key, which may already own a key-share lock while waiting
        # for this task. The common writer lock serializes changes to the
        # attempt without excluding foreign key readers.
        db.flush()
        _lock_launch(db, job_id, token, sid)
        meta = dict(task.task_meta_json)
        meta.pop("launch_job")
        meta.pop("launch_ready")
        task.task_meta_json = meta
    # A transaction failure cannot accidentally expose the mounted tree.
    with SessionLocal.begin() as db:
        task, job = _lock_launch(db, job_id, token, sid)
        service.execution_snapshot(db, task, job_id, expected_run_token=token)
        joint.bind(task, job, sid)


@asynccontextmanager
async def during_inference(engine, job_id, token):
    from .hooks import execution

    loop = asyncio.get_running_loop()
    ready = loop.create_future()
    stopped = asyncio.Event()
    connection = None
    original = engine.on_session

    async def connect(sid):
        try:
            await _wait_for_input(job_id, token, sid, stopped)
            await run_git_job(_account_for_rules, job_id)
            async with execution(job_id) as manifest:
                if not manifest or not manifest.get("cloud_input"):
                    raise ValueError("Missing authorized cloud input")
                await run_git_job(_publish, job_id, token, sid)
                ready.set_result(True)
                await stopped.wait()
        except Exception as exc:
            if not ready.done():
                ready.set_exception(exc)
                if engine.running:
                    await engine.interrupt()
            else:
                raise

    async def started(sid, current_job):
        nonlocal connection
        if connection is not None:
            return
        try:
            if not sid or current_job != job_id:
                raise ValueError("Provider did not identify the launch")
            await original(sid, current_job)
            connection = asyncio.create_task(connect(sid))
        except Exception as exc:
            ready.set_exception(exc)
            raise

    async def verified():
        if connection is None and not ready.done():
            raise ValueError("Provider did not establish a workspace session")
        await asyncio.shield(ready)

    engine.on_session = started
    try:
        yield verified
    finally:
        engine.on_session = original
        stopped.set()
        if connection:
            await asyncio.shield(connection)
        if ready.done() and not ready.cancelled():
            ready.exception()


async def _wait_for_input(job_id, token, sid, stopped):
    delay = 0.12
    offered = False
    while True:
        ready, offered = await run_git_job(_ready, job_id, token, sid, offered)
        if ready:
            return
        if stopped.is_set():
            raise ValueError("Launch stopped")
        await asyncio.sleep(delay)
        delay = min(delay * 1.45, 0.8)

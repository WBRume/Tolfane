"""Connect collaboration input/output barriers to the existing chat lifecycle."""

from __future__ import annotations

import asyncio
from contextlib import asynccontextmanager

from app.core.logging import get_logger
from app.core.offload import run_db_txn, run_file_job
from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.task.models.task import Task

logger = get_logger(__name__, category="task_execution")
STOPPED_STATUSES = {AiJobStatus.SUCCESS, AiJobStatus.FAILED, AiJobStatus.CANCELLED, AiJobStatus.INTERRUPTED}
_settling_jobs: set[str] = set()


def request_input(db, task, submission) -> None:
    from app.domains.task.services.chat_submission_service import SubmissionError
    from app.domains.workspace_collaboration import service

    try:
        from . import followup, joint

        if (joint.context(task) or {}).get("document"):
            followup.fence_submission(db, task.id, submission.id)
        service.request_input(db, task, submission.id, submission.creator_id)
    except service.CollaborationError as exc:
        raise SubmissionError(str(exc), exc.code, exc.status_code) from exc


def input_ready(db, task_id: str, submission_id: str) -> bool:
    from app.domains.workspace_collaboration import service

    return service.input_ready(db, task_id, submission_id)


def advance_session(db, task, submission_id: str | None) -> None:
    from app.domains.task.services.task_session_service import TaskSessionUndoError
    from app.domains.workspace_collaboration import service

    try:
        service.advance_session(db, task, submission_id)
    except service.CollaborationError as exc:
        raise TaskSessionUndoError(str(exc), code=exc.code, status_code=exc.status_code) from exc


def authorize_job(db, job) -> None:
    from app.domains.workspace_collaboration import service

    task = db.get(Task, job.task_id)
    context = dict(job.context_json or {})
    # Caller-controlled metadata never authorizes the file input.
    context.pop("collaboration", None)
    accepted = service.authorize_execution(db, task, context.get("submission_id"), job.id)
    if accepted:
        context["collaboration"] = accepted
    job.context_json = context


def _validate_job(db, job_id: str, run_token: str | None):
    from app.domains.workspace_collaboration import service

    job = db.get(AiJob, job_id)
    if not job or not job.task_id:
        return None, None
    task = db.get(Task, job.task_id)
    if not (job.context_json or {}).get("collaboration"):
        service.start_cloud(db, task, job, run_token)
    snapshot = service.execution_snapshot(db, task, job.id, expected_run_token=run_token)
    manifest = None
    prime = None
    if snapshot:
        from . import joint

        prime = joint.baseline_request(db, task, job)
        manifest = {"snapshot_id": snapshot.id, "workspace_revision": snapshot.manifest_json["workspace_revision"]}
        from .session import is_cloud_input

        submission = (job.context_json or {}).get("submission_id")
        manifest["cloud_input"] = not submission or is_cloud_input(db, task.id, submission)
    return manifest, prime


def _prepare_input(job_id, run_token):
    from app.database import SessionLocal

    # Publish the frozen input first. A cold Git projection can take longer
    # than a PostgreSQL statement timeout. It owns no driver or author state.
    with SessionLocal() as db, db.begin():
        manifest, prime = _validate_job(db, job_id, run_token)
    if prime:
        prime()
    # The execution transaction rechecks ownership, generation, repositories
    # and the live inventory before opening an author or dispatching a tool.
    return manifest


def _stage_progress(db, job_id: str, run_token: str | None):
    from app.domains.workspace_collaboration import service

    job = db.get(AiJob, job_id)
    if not job or job.status not in {AiJobStatus.RUNNING, AiJobStatus.WAITING_HITL}:
        return None
    return service.stage_progress(db, db.get(Task, job.task_id), job.id, expected_run_token=run_token)


def _publish_progress(db, job_id: str, run_token: str | None, staged, captured):
    from app.domains.workspace_collaboration import service

    job = db.get(AiJob, job_id)
    if not job or job.status not in {AiJobStatus.RUNNING, AiJobStatus.WAITING_HITL}:
        return None
    return service.publish_progress(
        db, db.get(Task, job.task_id), job.id, staged, captured, expected_run_token=run_token
    )


async def _progress_loop(job_id: str, stop: asyncio.Event, run_token: str | None) -> None:
    from app.domains.workspace_collaboration import service

    while not stop.is_set():
        try:
            await asyncio.wait_for(stop.wait(), timeout=2.0)
        except TimeoutError:
            try:
                staged = await run_db_txn(lambda db: _stage_progress(db, job_id, run_token))
                if staged is None:
                    return
                if staged.get("unchanged"):
                    continue
                # One collection at a time; filesystem work does not hold a
                # database transaction or enqueue an unbounded preview backlog.
                captured = await run_file_job(service.collect_progress, staged)
                if not stop.is_set():
                    await run_db_txn(
                        lambda db, staged=staged, captured=captured: _publish_progress(
                            db, job_id, run_token, staged, captured
                        )
                    )
            except service.CollaborationError as exc:
                if exc.code == "TASK_BUSY":
                    continue
                if exc.code in {"EXECUTION_FENCED", "SESSION_CHANGED", "REPOSITORY_SET_CHANGED"}:
                    return
                logger.warning("Collaboration preview deferred: job_id={}, code={}", job_id, exc.code)
            except Exception:
                # Preview failure is separate from the provider outcome. The
                # final snapshot remains mandatory before another execution.
                logger.exception("Collaboration preview deferred: job_id={}", job_id)


@asynccontextmanager
async def execution(job_id: str):
    """Validate the authorized input and collect shell/tool changes off-loop."""
    from app.agents import current_agent_attempt

    attempt = current_agent_attempt()
    run_token = attempt.run_token if attempt else None
    from app.core.offload import run_git_job

    accepted = await run_git_job(_prepare_input, job_id, run_token)
    stop = asyncio.Event()
    collector = asyncio.create_task(_progress_loop(job_id, stop, run_token)) if accepted else None
    try:
        yield accepted
    finally:
        stop.set()
        if collector:
            # Finish the in-flight read instead of abandoning its file worker.
            # Publication independently rechecks job status and version fences;
            # a final result may already have converged inside the executor.
            await asyncio.shield(collector)


def _settle_job(db, job_id: str) -> None:
    from app.domains.workspace_collaboration import documents, joint, service
    from app.domains.workspace_collaboration.models import CollaborationState

    job = db.get(AiJob, job_id)
    if not job or job.channel != AiJobChannel.TASK_CHAT or not job.task_id:
        return
    if job.status not in {*STOPPED_STATUSES, AiJobStatus.ORPHANED}:
        return
    task = db.get(Task, job.task_id)
    current = joint.context(task) or {}
    if current.get("pending") and current["job"] == job.id:
        joint.withdraw(task)
    if current.get("document") and current["job"] == job.id:
        if job.status in STOPPED_STATUSES:
            documents.settle(db, task, job, current)
        return
    state = db.get(CollaborationState, job.task_id)
    if not service.managed(state) or state.run_id != job.id:
        if row := documents.operation(db, job.task_id, job.id):
            row.status = "COMPLETED"
        return
    if task is not None:
        service.finish_execution(
            db,
            task,
            job.id,
            confirmed_stopped=job.status in STOPPED_STATUSES,
            cancelled=job.status in {AiJobStatus.CANCELLED, AiJobStatus.FAILED},
        )


async def settle_job(job_id: str) -> None:
    """Use persisted convergence, never a provider result event, as stop proof."""
    from app.domains.workspace_collaboration import service

    # The publisher and recovery sweep may observe the same terminal job. The
    # database NOWAIT fence also defers a competing process without blocking a
    # worker or mistaking an in-flight capture for failed delivery.
    if job_id in _settling_jobs:
        return
    _settling_jobs.add(job_id)
    try:
        try:
            await run_db_txn(lambda db: _settle_job(db, job_id))
        except Exception as exc:
            if isinstance(exc, service.CollaborationError) and exc.code == "TASK_BUSY":
                return
            logger.exception("Collaboration final delivery requires recovery: job_id={}", job_id)

            def mark_failed(db):
                job = db.get(AiJob, job_id)
                if job and job.task_id:
                    service.mark_recovery(
                        db, job.task_id, "最终代码快照未完成，请重新核对后继续", expected_run_id=job_id
                    )

            try:
                await run_db_txn(mark_failed)
            except service.CollaborationError as recovery_error:
                if recovery_error.code != "TASK_BUSY":
                    raise
    finally:
        _settling_jobs.discard(job_id)


async def recover_deliveries() -> None:
    """Reconcile convergence committed before a process lost its broadcast."""
    from app.domains.workspace_collaboration.models import CollaborationState

    from . import documents

    def pending(db):
        return documents.pending(db) + [
            row[0]
            for row in db.query(AiJob.id)
            .join(CollaborationState, CollaborationState.run_id == AiJob.id)
            .filter(
                CollaborationState.sync_phase.in_(["RUNNING", "WAITING_HITL", "STOPPING"]),
                AiJob.status.in_([*STOPPED_STATUSES, AiJobStatus.ORPHANED]),
            )
            .limit(50)
            .all()
        ]

    for job_id in await run_db_txn(pending):
        await settle_job(job_id)
    from . import followup

    await followup.recover()


def begin_restore(db, task, operation_id: str) -> None:
    from app.domains.task.services.task_session_service import TaskSessionUndoError
    from app.domains.workspace_collaboration import joint, service

    try:
        if (joint.context(task) or {}).get("document"):
            service._assert_no_writer(db, task.id)
            joint.withdraw(task)
        service.begin_restore(db, task, operation_id=operation_id)
    except service.CollaborationError as exc:
        raise TaskSessionUndoError(str(exc), code=exc.code, status_code=exc.status_code) from exc


async def finish_restore(task_id: str, operation_id: str, run_txn) -> None:
    from app.domains.workspace_collaboration import service

    try:
        await run_txn(lambda db: service.finish_restore(db, db.get(Task, task_id), operation_id))
    except Exception:
        logger.exception("Restored server code still requires local delivery: task_id={}", task_id)
        await run_txn(
            lambda db: service.mark_recovery(
                db,
                task_id,
                "历史代码已恢复，等待重新捕获交付版本",
                expected_restore_operation_id=operation_id,
            )
        )
        raise


def minimal_context(accepted) -> str:
    """Small deterministic metadata; source files stay in the task workspace."""
    if not accepted or accepted.get("cloud_input"):
        return ""
    snapshot = accepted.get("input_snapshot_id") or accepted.get("snapshot_id") or ""
    revision = accepted.get("workspace_revision", "")
    return (
        "\n\n[Tolfane 本地协同输入]\n"
        f"输入版本: {snapshot}; 工作区版本: {revision}。\n"
        "任务工作目录已包含本轮确认的本地修改。请重新读取相关代码，不复用上一轮的文件内容；"
        "用户在执行期间新增的本地修改不会注入本轮。\n"
    )

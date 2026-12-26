"""Writer availability guards shared by collaboration coordinators."""

from collections.abc import Callable

from sqlalchemy.orm import Session

from app.domains.task.models.task import Task


def assert_no_writer(
    db: Session,
    task_id: str,
    *,
    read_only: bool = False,
    fail: Callable[[str, str], None],
) -> None:
    from app.domains.task.services.initialization.state import require_available as require_initialized
    from app.domains.task.services.repository_updates.storage import require_available

    try:
        task = db.get(Task, task_id)
        require_initialized(task)
        update = (getattr(task, "task_meta_json", None) or {}).get("repository_update") or {}
        if not read_only or update.get("state") in {"APPLYING", "RECOVERY_REQUIRED"}:
            require_available(task)
    except ValueError as exc:
        fail("REPOSITORY_UPDATE_BUSY", str(exc))
    from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus

    live = (
        db.query(AiJob.id)
        .filter(
            AiJob.task_id == task_id,
            AiJob.channel == AiJobChannel.TASK_CHAT,
            AiJob.id != update.get("job_id") if read_only and update.get("state") == "ADAPTING" else True,
            AiJob.status.in_(
                [
                    AiJobStatus.PENDING,
                    AiJobStatus.RUNNING,
                    AiJobStatus.WAITING_HITL,
                    AiJobStatus.TERMINATING,
                    AiJobStatus.ORPHANED,
                ]
            ),
        )
        .first()
    )
    if live:
        fail("WRITER_ACTIVE", "Wait for the server execution writer to stop")

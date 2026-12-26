"""Shared workspace and session checks for durable task activity."""

from sqlalchemy import and_, or_
from sqlalchemy.sql.elements import ColumnElement

from app.domains.ai.models.ai_job import AiJob, AiJobChannel
from app.domains.task.models.session_turn import TaskSessionTurn, TaskSessionTurnStatus
from app.domains.task.models.task import Task


def task_chat_job_scope(workspace_id: str, *, include_legacy_history: bool = False) -> tuple[ColumnElement[bool], ...]:
    """Scope joined job and task records to the visible, current task session."""
    legacy_job_matches: ColumnElement[bool] = Task.status_run_id == AiJob.id
    if include_legacy_history:
        # Jobs predating generation tracking belong to the initial session unless it has been reset.
        legacy_job_matches = or_(legacy_job_matches, Task.session_generation == 0)
    return (
        AiJob.workspace_id == workspace_id,
        Task.workspace_id == workspace_id,
        AiJob.channel == AiJobChannel.TASK_CHAT,
        AiJob.visibility == "workspace",
        or_(
            AiJob.session_generation == Task.session_generation,
            and_(AiJob.session_generation.is_(None), legacy_job_matches),
        ),
    )


def active_task_chat_turn() -> ColumnElement[bool]:
    """Verify that a joined turn belongs to the task's current session and is still effective."""
    return and_(
        TaskSessionTurn.task_id == Task.id,
        TaskSessionTurn.workspace_id == Task.workspace_id,
        TaskSessionTurn.session_generation == Task.session_generation,
        TaskSessionTurn.status == TaskSessionTurnStatus.ACTIVE,
    )

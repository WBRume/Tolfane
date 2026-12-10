"""Per-viewer ordering for the conversation sidebar."""

from __future__ import annotations

import base64
import hashlib
import json
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from typing import Any, Literal

from pydantic import BaseModel, Field
from sqlalchemy import and_, case, exists, func, or_, select, tuple_
from sqlalchemy.dialects.postgresql import insert
from sqlalchemy.orm import Session

from app.domains.task.models.chat import ChatMessage, MessageRole
from app.domains.task.models.pre_input import (
    PreInputStatus,
    SddTaskPreInput,
    SddTaskPreInputContribution,
    SddTaskPreInputMention,
)
from app.domains.task.models.task import SddTask, TaskSessionVisit
from app.domains.task.services.task_records.queries import filtered_task_query, with_task_list_details

RECENT_MESSAGE_WINDOW = timedelta(days=3)
TASK_LIST_CHANNEL = "task_list_changed"


class ActivityCursorExpired(ValueError):
    """A time-based priority change invalidated the cursor."""


class ActivityCursor(BaseModel):
    scope: str
    as_of: datetime
    next_priority_change_at: datetime | None
    personal: Literal[0, 1]
    activity_at: datetime
    task_id: str = Field(min_length=1, max_length=36)


@dataclass(frozen=True)
class ActivityPage:
    items: list[SddTask]
    next_cursor: str | None
    next_priority_change_at: datetime | None


def _decode_cursor(value: str, scope: str, now: datetime) -> ActivityCursor:
    try:
        cursor = ActivityCursor.model_validate_json(base64.b64decode(value, altchars=b"-_", validate=True))
        if cursor.scope != scope or any(
            value is not None and value.tzinfo is not None
            for value in (cursor.as_of, cursor.activity_at, cursor.next_priority_change_at)
        ):
            raise ValueError("Cursor scope or timestamps do not match")
    except ValueError as exc:
        raise ValueError("Invalid task list cursor") from exc
    if cursor.next_priority_change_at is not None and cursor.next_priority_change_at <= now:
        raise ActivityCursorExpired("Task list priority changed")
    return cursor


def _unhandled_mentions(workspace_id: str, user_id: str):
    pre_input = SddTaskPreInput
    mention = SddTaskPreInputMention
    contribution = SddTaskPreInputContribution
    return (
        select(
            pre_input.task_id, pre_input.deadline_at, pre_input.created_at, pre_input.status, pre_input.submit_reason
        )
        .select_from(mention)
        .join(pre_input, pre_input.id == mention.pre_input_id)
        .where(
            mention.user_id == user_id,
            pre_input.workspace_id == workspace_id,
            ~exists().where(contribution.pre_input_id == pre_input.id, contribution.user_id == user_id),
        )
    )


def _priority_mentions(workspace_id: str, user_id: str, as_of: datetime):
    pending = _unhandled_mentions(workspace_id, user_id).subquery()
    seen = TaskSessionVisit.last_entered_at >= pending.c.created_at
    collecting = pending.c.status == PreInputStatus.COLLECTING
    return (
        select(
            pending.c.task_id,
            func.min(case((and_(collecting, seen, pending.c.deadline_at > as_of), pending.c.deadline_at))).label(
                "next_deadline"
            ),
        )
        .select_from(pending)
        .outerjoin(
            TaskSessionVisit, and_(TaskSessionVisit.task_id == pending.c.task_id, TaskSessionVisit.user_id == user_id)
        )
        .where(
            or_(
                and_(collecting, or_(pending.c.deadline_at.is_(None), pending.c.deadline_at > as_of)),
                and_(
                    or_(~seen, TaskSessionVisit.last_entered_at.is_(None)),
                    or_(
                        and_(collecting, pending.c.deadline_at <= as_of),
                        and_(pending.c.status == PreInputStatus.SUBMITTED, pending.c.submit_reason == "timeout"),
                    ),
                ),
            )
        )
        .group_by(pending.c.task_id)
        .subquery()
    )


def list_activity_tasks(
    db: Session,
    workspace_id: str,
    user_id: str,
    page_size: int,
    cursor_value: str | None,
    *,
    now: datetime | None = None,
    **filters: Any,
) -> ActivityPage:
    now = now or datetime.now(timezone.utc).replace(tzinfo=None)
    scope = hashlib.sha256(json.dumps([workspace_id, user_id, filters], sort_keys=True).encode()).hexdigest()
    cursor = _decode_cursor(cursor_value, scope, now) if cursor_value else None
    as_of = cursor.as_of if cursor else now
    recent = (
        select(ChatMessage.task_id, func.max(ChatMessage.created_at).label("last_message"))
        .where(
            ChatMessage.workspace_id == workspace_id,
            ChatMessage.creator_id == user_id,
            ChatMessage.role == MessageRole.USER,
            ChatMessage.created_at > as_of - RECENT_MESSAGE_WINDOW,
            ChatMessage.created_at <= as_of,
        )
        .group_by(ChatMessage.task_id)
        .subquery()
    )
    mentions = _priority_mentions(workspace_id, user_id, as_of)
    personal = case((or_(recent.c.task_id.is_not(None), mentions.c.task_id.is_not(None)), 1), else_=0)
    query = (
        filtered_task_query(db, workspace_id, current_user_id=user_id, **filters)
        .outerjoin(recent, recent.c.task_id == SddTask.id)
        .outerjoin(mentions, mentions.c.task_id == SddTask.id)
        .with_entities(SddTask.id, SddTask.last_activity_at, personal.label("personal"))
    )
    if cursor is None:
        query = query.add_columns(
            func.min(recent.c.last_message).over().label("earliest_message"),
            func.min(mentions.c.next_deadline).over().label("earliest_deadline"),
        )
    else:
        query = query.filter(
            tuple_(personal, SddTask.last_activity_at, SddTask.id)
            < tuple_(cursor.personal, cursor.activity_at, cursor.task_id)
        )
    page = (
        query.order_by(personal.desc(), SddTask.last_activity_at.desc(), SddTask.id.desc())
        .limit(page_size + 1)
        .subquery()
    )
    # Rank and fetch the page in one statement so the order and task snapshots agree.
    rows = (
        with_task_list_details(db.query(SddTask, *page.c).join(page, page.c.id == SddTask.id))
        .order_by(page.c.personal.desc(), page.c.last_activity_at.desc(), page.c.id.desc())
        .all()
    )
    next_change = cursor.next_priority_change_at if cursor else None
    if rows and cursor is None:
        head = rows[0]
        next_change = min(
            (
                when
                for when in (
                    head.earliest_message + RECENT_MESSAGE_WINDOW if head.earliest_message else None,
                    head.earliest_deadline,
                )
                if when is not None
            ),
            default=None,
        )
    next_cursor = None
    if len(rows) > page_size:
        last = rows[page_size - 1]
        value = ActivityCursor(
            scope=scope,
            as_of=as_of,
            next_priority_change_at=next_change,
            personal=last.personal,
            activity_at=last.last_activity_at,
            task_id=last.id,
        )
        next_cursor = base64.urlsafe_b64encode(value.model_dump_json().encode()).decode()
    return ActivityPage([row[0] for row in rows[:page_size]], next_cursor, next_change)


def record_task_visit(db: Session, workspace_id: str, task_id: str, user_id: str) -> bool:
    """Record an explicit visit and signal only when it can change this user's priority."""
    now = datetime.now(timezone.utc).replace(tzinfo=None)
    pending = _unhandled_mentions(workspace_id, user_id).subquery()
    last_visit = (
        select(TaskSessionVisit.last_entered_at)
        .where(
            TaskSessionVisit.user_id == user_id,
            TaskSessionVisit.task_id == task_id,
        )
        .scalar_subquery()
    )
    priority_affected = bool(
        db.scalar(
            select(
                exists().where(
                    pending.c.task_id == task_id,
                    pending.c.created_at <= now,
                    or_(last_visit.is_(None), last_visit < pending.c.created_at),
                    or_(
                        and_(pending.c.status == PreInputStatus.COLLECTING, pending.c.deadline_at.is_not(None)),
                        and_(pending.c.status == PreInputStatus.SUBMITTED, pending.c.submit_reason == "timeout"),
                    ),
                )
            )
        )
    )
    statement = insert(TaskSessionVisit).values(user_id=user_id, task_id=task_id, last_entered_at=now)
    db.execute(
        statement.on_conflict_do_update(
            index_elements=[TaskSessionVisit.user_id, TaskSessionVisit.task_id],
            set_={"last_entered_at": statement.excluded.last_entered_at},
            where=TaskSessionVisit.last_entered_at < statement.excluded.last_entered_at,
        )
    )
    if priority_affected:
        db.execute(select(func.pg_notify(TASK_LIST_CHANNEL, json.dumps([workspace_id, user_id]))))
    return priority_affected

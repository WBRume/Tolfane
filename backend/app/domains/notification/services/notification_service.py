"""
站内信服务：创建、列表、已读、未读数、删除（消息消费）。
"""

from __future__ import annotations

from datetime import datetime

from sqlalchemy.orm import Session

from app.core.logging import get_logger
from app.domains.notification.models.notification import SddUserNotification
from app.domains.notification.services.task_awareness import capture_inbox
from app.domains.notification.types import inbox_event

logger = get_logger(__name__, category="task_execution")


def create_notifications(
    db: Session,
    recipient_user_ids: list[str],
    *,
    type: str,
    title: str,
    body: str | None = None,
    payload_json: dict | None = None,
    workspace_id: str | None = None,
    actor_id: str | None = None,
    dedupe_key: str | None = None,
) -> list[SddUserNotification]:
    """Stage the inbox rows and their outbox event in the caller's transaction."""
    recipients = list(dict.fromkeys(uid for raw in recipient_user_ids if (uid := str(raw or "").strip())))
    if not recipients:
        return []
    title = title[:300]
    event = inbox_event(type)
    if event is None:
        logger.warning("Unregistered inbox notification type: {}", type)
    else:
        data = payload_json or {}
        if not capture_inbox(
            db,
            event,
            recipient_ids=recipients,
            actor_id=actor_id,
            workspace_id=workspace_id,
            task_id=data.get("task_id"),
            summary=title,
            data=data,
            dedupe_key=dedupe_key,
        ):
            return []

    rows = [
        SddUserNotification(
            workspace_id=workspace_id,
            recipient_user_id=uid,
            type=type,
            title=title,
            body=body,
            payload_json=payload_json,
        )
        for uid in recipients
    ]
    db.add_all(rows)
    db.flush()
    return rows


def serialize_notification(item: SddUserNotification) -> dict:
    return {
        "id": item.id,
        "workspace_id": item.workspace_id,
        "type": item.type,
        "title": item.title,
        "body": item.body,
        "payload": item.payload_json if isinstance(item.payload_json, dict) else None,
        "read_at": item.read_at.isoformat() if item.read_at else None,
        "created_at": item.created_at.isoformat() if item.created_at else None,
    }


def list_notifications(
    db: Session,
    user_id: str,
    *,
    unread_only: bool = False,
    page: int = 1,
    page_size: int = 20,
) -> tuple[list[dict], int]:
    query = db.query(SddUserNotification).filter(SddUserNotification.recipient_user_id == user_id)
    if unread_only:
        query = query.filter(SddUserNotification.read_at.is_(None))
    total = query.count()
    rows = (
        query.order_by(SddUserNotification.created_at.desc(), SddUserNotification.id.desc())
        .offset((page - 1) * page_size)
        .limit(page_size)
        .all()
    )
    return [serialize_notification(row) for row in rows], total


def unread_count(db: Session, user_id: str) -> int:
    return (
        db.query(SddUserNotification)
        .filter(
            SddUserNotification.recipient_user_id == user_id,
            SddUserNotification.read_at.is_(None),
        )
        .count()
    )


def mark_read(db: Session, user_id: str, notification_id: str) -> bool:
    row = (
        db.query(SddUserNotification)
        .filter(
            SddUserNotification.id == notification_id,
            SddUserNotification.recipient_user_id == user_id,
        )
        .first()
    )
    if not row:
        return False
    if row.read_at is None:
        row.read_at = datetime.utcnow()
        db.commit()
    return True


def mark_all_read(db: Session, user_id: str) -> int:
    now = datetime.utcnow()
    updated = (
        db.query(SddUserNotification)
        .filter(
            SddUserNotification.recipient_user_id == user_id,
            SddUserNotification.read_at.is_(None),
        )
        .update({"read_at": now}, synchronize_session=False)
    )
    if updated:
        db.commit()
    return updated


def delete_notification(db: Session, user_id: str, notification_id: str) -> bool | None:
    """删除单条通知。返回被删通知此前是否未读（调用方据此修正未读数）；通知不存在返回 None。"""
    row = (
        db.query(SddUserNotification)
        .filter(
            SddUserNotification.id == notification_id,
            SddUserNotification.recipient_user_id == user_id,
        )
        .first()
    )
    if not row:
        return None
    was_unread = row.read_at is None
    db.delete(row)
    db.commit()
    return was_unread


def delete_all_notifications(db: Session, user_id: str) -> tuple[int, int]:
    """清空用户全部通知。返回 (删除总数, 其中未读条数)。"""
    # Two set-based deletes avoid materialising every notification body/JSON.
    # Count unread rows from DELETE rowcount so concurrent inserts cannot make
    # a separate COUNT disagree with the rows actually consumed.
    query = db.query(SddUserNotification).filter(SddUserNotification.recipient_user_id == user_id)
    unread = query.filter(SddUserNotification.read_at.is_(None)).delete(synchronize_session=False)
    read = query.filter(SddUserNotification.read_at.isnot(None)).delete(synchronize_session=False)
    db.commit()
    return unread + read, unread

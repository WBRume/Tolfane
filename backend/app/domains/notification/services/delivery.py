"""Queue realtime inbox notifications and publish them after the outer commit."""

from sqlalchemy import event
from sqlalchemy.orm import Session, SessionTransaction

from app.domains.notification.services.notification_service import create_notifications, serialize_notification
from app.domains.notification.ws.notification_manager import notification_ws_manager

_PENDING = "committed_inbox_pushes"


def queue_notifications(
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
) -> None:
    rows = create_notifications(
        db,
        recipient_user_ids,
        type=type,
        title=title,
        body=body,
        payload_json=payload_json,
        workspace_id=workspace_id,
        actor_id=actor_id,
        dedupe_key=dedupe_key,
    )
    if rows:
        transaction = db.get_nested_transaction() or db.get_transaction()
        pending = db.info.setdefault(_PENDING, {}).setdefault(transaction, [])
        pending.extend({**serialize_notification(row), "recipient_user_id": row.recipient_user_id} for row in rows)


@event.listens_for(Session, "after_commit")
def _publish_inbox(db: Session) -> None:
    transaction = db.get_nested_transaction() or db.get_transaction()
    pending = db.info.get(_PENDING, {})
    items = pending.pop(transaction, [])
    if not items:
        return
    if transaction is not None and transaction.parent is not None:
        # Releasing a savepoint can still be followed by an outer rollback.
        pending.setdefault(transaction.parent, []).extend(items)
    else:
        notification_ws_manager.publish_committed_inbox(items)


@event.listens_for(Session, "after_transaction_end")
def _discard_uncommitted_inbox(db: Session, transaction: SessionTransaction) -> None:
    pending = db.info.get(_PENDING, {})
    pending.pop(transaction, None)
    if not pending:
        db.info.pop(_PENDING, None)

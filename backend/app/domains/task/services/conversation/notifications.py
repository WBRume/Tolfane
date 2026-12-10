"""Follower notification policy for persisted conversation messages."""

from sqlalchemy.orm import Session

from app.core.logging import get_logger
from app.domains.notification.models.notification import SddUserNotification
from app.domains.notification.services.delivery import queue_notifications
from app.domains.task.models.chat import ChatMessage, MessageRole
from app.domains.task.models.task import SddTask, SddTaskFollower

logger = get_logger(__name__, category="task_execution")


def notify_followers(db: Session, message: ChatMessage) -> None:
    try:
        role = getattr(message.role, "value", message.role)
        followers = db.query(SddTaskFollower.user_id).filter_by(
            task_id=message.task_id, workspace_id=message.workspace_id
        )
        if str(role or "").lower() == MessageRole.USER.value:
            followers = followers.filter(SddTaskFollower.user_id != message.creator_id)
        follower_ids = [user_id for (user_id,) in followers]
        if not follower_ids:
            return

        # Serialize the unread check and insert for simultaneous messages on the same task.
        task = db.query(SddTask.name).filter_by(id=message.task_id).with_for_update().one_or_none()
        if task is None:
            return
        unread = {
            user_id
            for (user_id,) in db.query(SddUserNotification.recipient_user_id).filter(
                SddUserNotification.workspace_id == message.workspace_id,
                SddUserNotification.type == "task_message",
                SddUserNotification.read_at.is_(None),
                SddUserNotification.recipient_user_id.in_(follower_ids),
                SddUserNotification.payload_json["task_id"].as_string() == message.task_id,
            )
        }
        task_name = task.name or "任务"
        queue_notifications(
            db,
            [user_id for user_id in follower_ids if user_id not in unread],
            type="task_message",
            title=f"「{task_name}」有新消息",
            body=str(message.content or "")[:120],
            payload_json={
                "task_id": message.task_id,
                "task_name": task_name,
                "workspace_id": message.workspace_id,
                "message_id": message.id,
                "message_type": message.message_type,
            },
            workspace_id=message.workspace_id,
            actor_id=message.creator_id,
            dedupe_key=message.id,
        )
        db.commit()
    except Exception:
        db.rollback()
        logger.exception("Failed to create task message notifications")

"""Bounded, bidirectional index of the inputs in a task conversation."""

import time

from fastapi import HTTPException
from sqlalchemy import and_, func, literal, or_, select, text, union_all
from sqlalchemy.orm import Session, aliased

from app.core.server_paths import redact_server_text
from app.core.timestamps import utc_isoformat
from app.domains.auth.models.user import User
from app.domains.search.sessions import sign, unsign
from app.domains.task.models.chat import ChatMessage, ChatTurnBookmark, MessageRole, MessageType
from app.domains.task.services.history_window_service import history_keyset, history_order_columns, parse_order_key
from app.domains.workspace_asset.models.workspace_asset import SddDecision

CURSOR_PURPOSE = "task-chat-turns"
RAW_EXCERPT_LENGTH = 1024
EXCERPT_LENGTH = 220


def _effective_input():
    metadata = ChatMessage.metadata_json
    steering = metadata["steering"]["status"].as_string()
    return and_(
        ChatMessage.role == MessageRole.USER,
        ChatMessage.message_type != MessageType.INIT_REASON,
        or_(steering.is_(None), steering == "delivered"),
        or_(
            func.length(func.trim(ChatMessage.content)) > 0,
            metadata["chat_images"][0]["id"].as_string().is_not(None),
            metadata["interaction_id"].as_string().is_not(None),
            ChatMessage.message_type == MessageType.FILE_UPLOAD,
        ),
    )


def _key(row):
    return row.created_at, row.sequence, row.id


def _excerpt(content, show_paths):
    if not content:
        return ""
    if not show_paths:
        content = redact_server_text(content)
    text = " ".join(content.split())
    return text if len(text) <= EXCERPT_LENGTH else text[:EXCERPT_LENGTH].rstrip() + "…"


def _related_messages(task_id, row, next_input):
    """One input's range ends at the next effective input or session divider."""
    key = _key(row)
    divider = aliased(ChatMessage)
    separated = (
        select(divider.id)
        .where(
            divider.task_id == task_id,
            divider.message_type == MessageType.INIT_REASON,
            history_keyset(key, "after", model=divider),
            history_keyset(history_order_columns(), "before", model=divider),
        )
        .correlate(ChatMessage)
        .exists()
    )
    related = [
        ChatMessage.task_id == task_id,
        ChatMessage.role == MessageRole.ASSISTANT,
        history_keyset(key, "after"),
        ~separated,
    ]
    if row.session_generation is not None:
        related.append(
            or_(ChatMessage.session_generation == row.session_generation, ChatMessage.session_generation.is_(None))
        )
    if next_input is not None:
        related.append(history_keyset(_key(next_input), "before"))
    return and_(*related)


def _previews(db, task_id, workspace_id, rows, following):
    # Batch the bounded lookups into one round trip. Each assistant lookup can
    # stop after its most recent substantive reply instead of loading its turn.
    selects = []
    for row, next_input in zip(rows, [*rows[1:], following], strict=True):
        related = _related_messages(task_id, row, next_input)
        answer = (
            select(func.substr(ChatMessage.content, 1, RAW_EXCERPT_LENGTH))
            .where(
                related,
                ChatMessage.message_type.in_((MessageType.TEXT, MessageType.DIAGNOSIS_RESULT)),
                ChatMessage.metadata_json["confirmation_resolution"]["status"].as_string().is_(None),
                func.length(func.trim(ChatMessage.content)) > 0,
            )
            .order_by(*[column.desc() for column in history_order_columns()])
            .limit(1)
            .scalar_subquery()
        )
        decision = (
            select(SddDecision.id)
            .join(ChatMessage, ChatMessage.id == SddDecision.source_chat_message_id)
            .where(
                SddDecision.task_id == task_id,
                SddDecision.workspace_id == workspace_id,
                or_(ChatMessage.id == row.id, related),
            )
            .limit(1)
            .exists()
        )
        selects.append(select(literal(row.id).label("id"), answer.label("answer"), decision.label("decision")))
    statement = selects[0] if len(selects) == 1 else union_all(*selects)
    if db.get_bind().dialect.name == "postgresql":
        # PostgreSQL can spend more time compiling the batch than reading its
        # bounded ranges. The setting expires with this request's transaction.
        db.execute(text("SET LOCAL jit = off"))
    return {row.id: row for row in db.execute(statement)}


def _pack_item(row, preview, show_paths):
    participants = row.participants if row.pre_input_id and isinstance(row.participants, list) else []
    return {
        "message_id": row.id,
        "created_at": utc_isoformat(row.created_at),
        "input_excerpt": _excerpt(row.content, show_paths),
        "reply_excerpt": _excerpt(preview.answer, show_paths),
        "author": {"id": row.creator_id, "name": row.display_name, "avatar_url": row.avatar_url},
        "participants": [
            {"id": item.get("user_id"), "name": item.get("display_name")}
            for item in participants
            if isinstance(item, dict) and item.get("user_id")
        ],
        "is_pre_input": bool(row.pre_input_id),
        "is_steering": row.steering == "delivered",
        "is_confirmation": bool(row.interaction_id),
        "has_image": bool(row.image_id),
        "has_attachment": row.message_type == MessageType.FILE_UPLOAD,
        "bookmarked": row.bookmark is not None,
        "has_decision": bool(preview.decision),
    }


def page(
    db: Session,
    *,
    task_id: str,
    workspace_id: str,
    user_id: str,
    show_paths: bool,
    limit: int,
    direction: str,
    cursor: str | None,
    anchor_message_id: str | None,
) -> dict:
    columns = history_order_columns()
    metadata = ChatMessage.metadata_json
    eligible = db.query(ChatMessage.id, ChatMessage.created_at, columns[1].label("sequence")).filter(
        ChatMessage.task_id == task_id, _effective_input()
    )
    query = (
        eligible.add_columns(
            ChatMessage.session_generation,
            ChatMessage.creator_id,
            ChatMessage.message_type,
            func.substr(ChatMessage.content, 1, RAW_EXCERPT_LENGTH).label("content"),
            metadata["pre_input_id"].as_string().label("pre_input_id"),
            metadata["participants"].label("participants"),
            metadata["steering"]["status"].as_string().label("steering"),
            metadata["interaction_id"].as_string().label("interaction_id"),
            metadata["chat_images"][0]["id"].as_string().label("image_id"),
            User.display_name,
            User.avatar_url,
            ChatTurnBookmark.message_id.label("bookmark"),
        )
        .outerjoin(User, User.id == ChatMessage.creator_id)
        .outerjoin(
            ChatTurnBookmark,
            and_(ChatTurnBookmark.message_id == ChatMessage.id, ChatTurnBookmark.user_id == user_id),
        )
    )

    def fetch(way, count, key=None):
        source = query.filter(history_keyset(key, way)) if key is not None else query
        return source.order_by(*[c.desc() if way == "before" else c.asc() for c in columns]).limit(count).all()

    if cursor:
        payload = unsign(cursor, CURSOR_PURPOSE, user_id)
        if (payload["workspace"], payload["task"], payload["direction"]) != (workspace_id, task_id, direction):
            raise HTTPException(410, "SEARCH_CURSOR_EXPIRED")
        rows = fetch(direction, limit, parse_order_key(payload["key"]))
        if direction == "before":
            rows.reverse()
    elif anchor_message_id:
        anchor = query.filter(ChatMessage.id == anchor_message_id).first()
        if anchor is None:
            raise HTTPException(404, "Conversation input not found")
        left = fetch("before", limit // 2, _key(anchor))
        right = fetch("after", limit - len(left) - 1, _key(anchor))
        if len(left) + len(right) + 1 < limit and len(left) == limit // 2:
            left = fetch("before", limit - len(right) - 1, _key(anchor))
        rows = [*reversed(left), anchor, *right]
    else:
        rows = list(reversed(fetch("before", limit)))

    if not rows:
        return {"items": [], "before_cursor": None, "after_cursor": None}

    def neighbor(row, way):
        return (
            eligible.filter(history_keyset(_key(row), way))
            .order_by(*[c.desc() if way == "before" else c.asc() for c in columns])
            .first()
        )

    def cursor_for(row, way):
        created_at, sequence, message_id = _key(row)
        return sign(
            {
                "purpose": CURSOR_PURPOSE,
                "user": user_id,
                "workspace": workspace_id,
                "task": task_id,
                "direction": way,
                "key": [created_at.isoformat(), sequence, message_id],
                "expires": int(time.time()) + 1800,
            }
        )

    previous = neighbor(rows[0], "before")
    following = neighbor(rows[-1], "after")
    previews = _previews(db, task_id, workspace_id, rows, following)
    return {
        "items": [_pack_item(row, previews[row.id], show_paths) for row in rows],
        "before_cursor": cursor_for(rows[0], "before") if previous else None,
        "after_cursor": cursor_for(rows[-1], "after") if following else None,
    }


def set_bookmark(db: Session, task_id: str, message_id: str, user_id: str, bookmarked: bool) -> dict:
    message = (
        db.query(ChatMessage.id)
        .filter(ChatMessage.task_id == task_id, ChatMessage.id == message_id, _effective_input())
        .with_for_update()
        .first()
    )
    if message is None:
        raise HTTPException(404, "Conversation input not found")
    current = db.get(ChatTurnBookmark, (message_id, user_id))
    if bookmarked and current is None:
        db.add(ChatTurnBookmark(message_id=message_id, user_id=user_id))
    elif not bookmarked and current is not None:
        db.delete(current)
    db.commit()
    return {"message_id": message_id, "bookmarked": bookmarked}

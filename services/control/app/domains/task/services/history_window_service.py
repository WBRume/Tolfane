"""任务域共享的历史消息 keyset 窗口服务。

搜索定位、续读和轮次索引共用会话顺序。签名和授权由各调用方处理。
"""

from __future__ import annotations

from collections.abc import Sequence
from datetime import datetime

from sqlalchemy import and_, func, tuple_
from sqlalchemy.orm import Session

from app.domains.task.models.chat import ChatMessage


def history_order_columns(model=ChatMessage):
    return (
        model.created_at,
        func.coalesce(model.sort_seq, model.metadata_json["order_index"].as_integer(), 0),
        model.id,
    )


def history_keyset(key, direction, *, model=ChatMessage):
    columns = history_order_columns(model)
    values = tuple_(*key)
    ordered = tuple_(*columns)
    # The timestamp condition lets the existing task/timestamp index seek even
    # when the next sort column uses the legacy order_index fallback.
    if direction == "before":
        return and_(columns[0] <= key[0], ordered < values)
    return and_(columns[0] >= key[0], ordered > values)


def order_key_of(message: ChatMessage) -> tuple[datetime, int, str]:
    sequence = message.sort_seq
    if sequence is None:
        metadata = message.metadata_json if isinstance(message.metadata_json, dict) else {}
        try:
            sequence = int(metadata.get("order_index") or 0)
        except (TypeError, ValueError):
            sequence = 0
    return message.created_at or datetime.min, sequence, str(message.id)


def parse_order_key(raw: Sequence) -> tuple[datetime, int, str]:
    created, seq, identity = raw[0], raw[1], raw[2]
    if isinstance(created, str):
        created = datetime.fromisoformat(created)
    return created, int(seq) if seq is not None else 0, str(identity)


def find_neighbor_message(
    db: Session,
    task_id: str,
    key: tuple[datetime, int, str],
    direction: str,
) -> ChatMessage | None:
    """同任务内按历史排序键找最近的一条仍存在消息（源被删后的邻域定位）。"""
    return (
        db.query(ChatMessage)
        .filter(ChatMessage.task_id == task_id, history_keyset(key, direction))
        .order_by(*[c.desc() if direction == "before" else c.asc() for c in history_order_columns()])
        .first()
    )


def fetch_bounded_window(
    db: Session,
    task_id: str,
    *,
    anchor: ChatMessage,
    before: int = 15,
    after: int = 15,
) -> dict:
    """以 anchor 为中心的双向有界窗口（与旧搜索 window 相同语义）。"""
    query = db.query(ChatMessage).filter(ChatMessage.task_id == task_id)

    def fetch(key, way, count):
        rows = (
            query.filter(history_keyset(key, way))
            .order_by(*[c.desc() if way == "before" else c.asc() for c in history_order_columns()])
            .limit(count + 1)
            .all()
        )
        more = len(rows) > count
        return (list(reversed(rows[:count])) if way == "before" else rows[:count]), more

    key = order_key_of(anchor)
    left, has_before = fetch(key, "before", before)
    right, has_after = fetch(key, "after", after)
    rows: list[ChatMessage] = [*left, anchor, *right]
    return {
        "anchor": anchor,
        "rows": rows,
        "has_before": has_before,
        "has_after": has_after,
    }

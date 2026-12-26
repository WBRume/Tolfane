"""Catalog for runtime signals, task events and directed inbox notifications."""

from dataclasses import dataclass
from typing import Literal

Scope = Literal["personal", "workspace", "system"]
Category = Literal["runtime", "business", "inbox"]
MatchStrategy = Literal["initiator", "recipients"]

_TEAM_SCOPES: tuple[Scope, ...] = ("personal", "workspace", "system")
_INBOX_SCOPES: tuple[Scope, ...] = ("personal", "system")


@dataclass(frozen=True, slots=True)
class NotificationTypeInfo:
    code: str
    category: str
    description: str
    payload_keys: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class EventDefinition:
    event_type: str
    category: Category
    allowed_scopes: tuple[Scope, ...] = _TEAM_SCOPES
    match_strategy: MatchStrategy = "initiator"
    requires_long_run_gate: bool = False
    default_subscription: bool = False
    inbox: NotificationTypeInfo | None = None


def _inbox(info: NotificationTypeInfo) -> EventDefinition:
    return EventDefinition(info.code.upper(), "inbox", _INBOX_SCOPES, "recipients", inbox=info)


_DEFINITIONS = (
    EventDefinition("AI_HITL_SUSPENDED", "runtime", requires_long_run_gate=True, default_subscription=True),
    EventDefinition("AI_RUN_FINISHED", "runtime", requires_long_run_gate=True, default_subscription=True),
    EventDefinition("AI_RUN_ERROR", "runtime", default_subscription=True),
    EventDefinition("AI_RUN_INTERRUPTED", "runtime", requires_long_run_gate=True),
    # Desktop run recovery still needs these signals, which have no subscription scope.
    EventDefinition("AI_RUNNING", "runtime", ()),
    EventDefinition("AI_RUN_STOPPED", "runtime", ()),
    EventDefinition("TASK_INITIALIZED", "business"),
    EventDefinition("TASK_COMPLETED", "business"),
    EventDefinition("TASK_FAILED", "business"),
    _inbox(
        NotificationTypeInfo(
            "joint_expert_review",
            "collab",
            "互斥变更专家验收与结论",
            ("workspace_id", "task_id", "version"),
        )
    ),
    _inbox(
        NotificationTypeInfo(
            "pre_input_mention",
            "collab",
            "协作预输入 @提醒：邀请被 @ 成员参与会话预输入",
            ("task_id", "task_name", "workspace_id", "pre_input_id", "deadline_at"),
        )
    ),
    _inbox(
        NotificationTypeInfo(
            "pre_input_submitted",
            "collab",
            "协作预输入已提交执行：通知发起人与参与成员",
            ("task_id", "task_name", "workspace_id", "pre_input_id", "submit_reason"),
        )
    ),
    _inbox(
        NotificationTypeInfo(
            "task_message",
            "task",
            "任务消息关注：关注者收到任务新消息提醒",
            ("task_id", "task_name", "workspace_id", "message_id", "message_type"),
        )
    ),
)

EVENT_CATALOG = {event.event_type: event for event in _DEFINITIONS}
DEFAULT_EVENTS = [event.event_type for event in _DEFINITIONS if event.default_subscription]
RUNTIME_EVENTS = [event.event_type for event in _DEFINITIONS if event.category == "runtime" and event.allowed_scopes]
BUSINESS_EVENTS = [event.event_type for event in _DEFINITIONS if event.category == "business"]
SUBSCRIPTION_EVENTS = frozenset(
    event.event_type for event in _DEFINITIONS if {"personal", "workspace"}.intersection(event.allowed_scopes)
)
_INBOX_CATALOG = {event.inbox.code: event for event in _DEFINITIONS if event.inbox is not None}


def inbox_event(code: str) -> EventDefinition | None:
    return _INBOX_CATALOG.get(code)


def get_notification_type(code: str) -> NotificationTypeInfo | None:
    event = inbox_event(code)
    return event.inbox if event else None


def list_notification_types() -> list[NotificationTypeInfo]:
    return sorted(
        (event.inbox for event in _DEFINITIONS if event.inbox is not None), key=lambda info: (info.category, info.code)
    )


def is_registered(code: str) -> bool:
    return code in _INBOX_CATALOG

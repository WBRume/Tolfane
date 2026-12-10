"""Match outbox events to authorized endpoints and manage delivery leases."""

from datetime import datetime, timedelta
from uuid import uuid4

from sqlalchemy import or_

from app.domains.ai.models.ai_job import SddAiJob
from app.domains.auth.models.user import Workspace, WorkspaceMember
from app.domains.notification.models.task_awareness import TaskAwarenessEvent, TaskWebhookDelivery, TaskWebhookEndpoint
from app.domains.notification.services.task_awareness import LONG_RUN_SECONDS, webhook_eligible
from app.domains.notification.transports import registry
from app.domains.notification.transports.http import WEBHOOK_CHANNEL
from app.domains.notification.types import EVENT_CATALOG, Scope
from app.domains.task.models.task import SddTask

MAX_ATTEMPTS = 3
LEASE_SECONDS = 30
TASK_CREATOR_EVENTS = {"TASK_COMPLETED", "TASK_FAILED"}


def workspace_user_is_member(db, workspace, user_id):
    return bool(
        workspace.owner_id == user_id
        or db.query(WorkspaceMember.id)
        .filter(WorkspaceMember.workspace_id == workspace.id, WorkspaceMember.user_id == user_id)
        .first()
        is not None
    )


def _endpoint_scope(endpoint: TaskWebhookEndpoint) -> Scope | None:
    if endpoint.user_id and not endpoint.workspace_id:
        return "personal"
    if endpoint.workspace_id and not endpoint.user_id:
        return "workspace"
    if (
        not endpoint.workspace_id
        and not endpoint.user_id
        and endpoint.scope_key.startswith("system:")
        and endpoint.delivery_location == "server"
        and endpoint.channel_type != WEBHOOK_CHANNEL
        and registry.get_transport(endpoint.channel_type) is not None
    ):
        return "system"
    return None


def _recipients(event: TaskAwarenessEvent) -> list[str]:
    return event.recipient_user_ids_json if isinstance(event.recipient_user_ids_json, list) else []


def endpoint_authorized(db, endpoint, event):
    definition = EVENT_CATALOG.get(event.event_type)
    if not definition or not endpoint.enabled or event.event_type not in (endpoint.events_json or []):
        return False
    scope = _endpoint_scope(endpoint)
    if scope not in definition.allowed_scopes or endpoint.created_at > event.created_at:
        return False
    if definition.match_strategy == "recipients" and (not _recipients(event) or endpoint.updated_at > event.created_at):
        # A new subscription/configuration must not disclose previously queued inbox notifications.
        return False

    workspace = db.get(Workspace, event.workspace_id) if event.workspace_id else None
    if event.workspace_id and not workspace:
        return False
    if scope == "system":
        return True
    if scope == "workspace":
        return bool(
            workspace
            and endpoint.workspace_id == workspace.id
            and workspace_user_is_member(db, workspace, event.creator_id)
        )
    if endpoint.workspace_filter_ids and event.workspace_id not in endpoint.workspace_filter_ids:
        return False
    if definition.match_strategy == "recipients":
        return endpoint.user_id in _recipients(event) and (
            workspace is None or workspace_user_is_member(db, workspace, endpoint.user_id)
        )
    if not workspace or not workspace_user_is_member(db, workspace, endpoint.user_id):
        return False
    if endpoint.user_id == event.creator_id:
        return True
    if endpoint.notify_task_creator and event.event_type in TASK_CREATOR_EVENTS and event.task_id:
        task = db.get(SddTask, event.task_id)
        return bool(task and task.creator_id == endpoint.user_id)
    return False


def prepare_deliveries(db, event, now):
    definition = EVENT_CATALOG.get(event.event_type)
    if not definition or not definition.allowed_scopes:
        return
    job = db.get(SddAiJob, event.job_id) if event.job_id else None
    pending_hitl = (
        event.event_type == "AI_HITL_SUSPENDED"
        and job
        and job.started_at
        and job.awareness_state == "AI_HITL_SUSPENDED"
        and event.payload_json.get("run", {}).get("version") == job.awareness_version
    )
    if not webhook_eligible(event, job, now) and not pending_hitl:
        return

    if definition.match_strategy == "recipients":
        recipient_ids = _recipients(event)
        if not recipient_ids:
            return
        endpoint_filters = [TaskWebhookEndpoint.user_id.in_(recipient_ids)]
    else:
        endpoint_filters = [TaskWebhookEndpoint.user_id == event.creator_id]
        if event.workspace_id:
            endpoint_filters.append(TaskWebhookEndpoint.workspace_id == event.workspace_id)
        if event.event_type in TASK_CREATOR_EVENTS and not event.job_id and event.task_id:
            task = db.get(SddTask, event.task_id)
            if task and task.creator_id != event.creator_id:
                endpoint_filters.append(TaskWebhookEndpoint.user_id == task.creator_id)

    system_channels = [channel for channel in registry.list_transports() if channel != WEBHOOK_CHANNEL]
    if system_channels:
        endpoint_filters.append(
            TaskWebhookEndpoint.scope_key.like("system:%") & TaskWebhookEndpoint.channel_type.in_(system_channels)
        )
    endpoints = (
        db.query(TaskWebhookEndpoint).filter(TaskWebhookEndpoint.enabled.is_(True), or_(*endpoint_filters)).all()
    )
    if not endpoints:
        return
    existing = {
        endpoint_id for (endpoint_id,) in db.query(TaskWebhookDelivery.endpoint_id).filter_by(event_id=event.id)
    }
    available_at = max(now, job.started_at + timedelta(seconds=LONG_RUN_SECONDS)) if pending_hitl else now
    for endpoint in endpoints:
        if endpoint.id not in existing and endpoint_authorized(db, endpoint, event):
            db.add(TaskWebhookDelivery(event_id=event.id, endpoint_id=endpoint.id, available_at=available_at))


def claim_deliveries(db, *, location, user_id=None, limit=20):
    now = datetime.utcnow()
    query = (
        db.query(TaskWebhookDelivery)
        .join(TaskWebhookEndpoint)
        .filter(
            TaskWebhookEndpoint.delivery_location == location,
            TaskWebhookDelivery.status.in_(["PENDING", "SENDING"]),
            TaskWebhookDelivery.available_at <= now,
            or_(TaskWebhookDelivery.lease_expires_at.is_(None), TaskWebhookDelivery.lease_expires_at <= now),
        )
    )
    if location == "desktop":
        if not user_id:
            return []
        query = query.filter(TaskWebhookEndpoint.channel_type == WEBHOOK_CHANNEL)
    if user_id:
        query = query.filter(TaskWebhookEndpoint.user_id == user_id)
    claimed = []
    for row in (
        query.order_by(TaskWebhookDelivery.available_at)
        .limit(limit)
        .with_for_update(of=TaskWebhookDelivery, skip_locked=True)
        .all()
    ):
        event = db.get(TaskAwarenessEvent, row.event_id)
        endpoint = db.get(TaskWebhookEndpoint, row.endpoint_id)
        job = db.get(SddAiJob, event.job_id) if event.job_id else None
        if row.attempts >= MAX_ATTEMPTS:
            row.status = "FAILED"
            continue
        if not endpoint_authorized(db, endpoint, event) or not webhook_eligible(event, job, now):
            row.status = "SKIPPED"
            continue
        row.status = "SENDING"
        row.attempts += 1
        row.lease_token = str(uuid4())
        row.lease_expires_at = now + timedelta(seconds=LEASE_SECONDS)
        item = {
            "id": row.id,
            "lease_token": row.lease_token,
            "url": endpoint.url,
            "body": event.payload_json,
            "event_id": event.id,
        }
        if location == "server":
            item.update(channel_type=endpoint.channel_type, config=endpoint.config_json)
        claimed.append(item)
    return claimed


def finish_delivery(db, delivery_id, token, ok, error=None, *, user_id=None):
    row = (
        db.query(TaskWebhookDelivery)
        .filter(
            TaskWebhookDelivery.id == delivery_id,
            TaskWebhookDelivery.lease_token == token,
            TaskWebhookDelivery.status == "SENDING",
        )
        .with_for_update()
        .first()
    )
    if not row:
        return False
    if user_id:
        endpoint = db.get(TaskWebhookEndpoint, row.endpoint_id)
        if (
            endpoint.user_id != user_id
            or endpoint.delivery_location != "desktop"
            or endpoint.channel_type != WEBHOOK_CHANNEL
        ):
            return False
    row.status = "SENT" if ok else ("FAILED" if row.attempts >= MAX_ATTEMPTS else "PENDING")
    row.last_error = None if ok else str(error or "Delivery failed")[:300]
    row.available_at = datetime.utcnow() + timedelta(seconds=(2, 10, 30)[min(row.attempts - 1, 2)])
    row.lease_token = row.lease_expires_at = None
    row.notified_at = None
    return True

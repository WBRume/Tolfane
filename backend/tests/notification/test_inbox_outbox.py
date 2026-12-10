"""Transactional inbox capture, personal routing and transport boundaries."""

from datetime import datetime

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy import update

from app.domains.auth.models.user import User, WorkspaceMember, WorkspaceRole
from app.domains.notification.models.notification import SddUserNotification
from app.domains.notification.models.task_awareness import TaskAwarenessEvent, TaskWebhookDelivery
from app.domains.notification.routers import task_awareness as routes
from app.domains.notification.services import delivery, task_awareness_worker, task_webhooks
from app.domains.notification.transports.base import OutboundEndpoint, TransportRegistry
from app.domains.task.models.task import SddTask, SddTaskFollower
from app.domains.task.services.conversation.messages import save_chat_message
from app.domains.task.services.conversation.notifications import notify_followers
from tests.notification.test_task_awareness import endpoint
from tests.notification.test_task_awareness import seeded as seeded

INBOX_EVENTS = ["PRE_INPUT_MENTION", "PRE_INPUT_SUBMITTED", "TASK_MESSAGE"]


def _member(db, workspace, email):
    user = User(email=email, hashed_password="x", display_name=email)
    db.add(user)
    db.flush()
    db.add(WorkspaceMember(workspace_id=workspace.id, user_id=user.id, role=WorkspaceRole.DEVELOPER))
    db.commit()
    return user


def _notice(db, workspace, task, actor, recipients, *, source="source"):
    delivery.queue_notifications(
        db,
        recipients,
        type="pre_input_mention",
        title="A directed mention",
        body="Preview shown in the inbox",
        payload_json={"task_id": task.id, "pre_input_id": source},
        workspace_id=workspace.id,
        actor_id=actor.id,
        dedupe_key=source,
    )


def test_inbox_and_outbox_commit_together_and_deduplicate_replay(seeded, monkeypatch):
    db, _, actor, workspace, task = seeded
    recipient = _member(db, workspace, "recipient@example.test")
    pushed = []
    monkeypatch.setattr(delivery.notification_ws_manager, "publish_committed_inbox", pushed.extend)

    _notice(db, workspace, task, actor, [recipient.id])
    db.rollback()
    assert not pushed
    assert db.query(SddUserNotification).count() == db.query(TaskAwarenessEvent).count() == 0

    # Ensure a real outer transaction exists before the SQLite savepoint.
    db.execute(update(SddTask).where(SddTask.id == task.id).values(name=task.name))
    with db.begin_nested():
        _notice(db, workspace, task, actor, [recipient.id, recipient.id, ""])
    assert not pushed
    db.commit()

    _notice(db, workspace, task, actor, [recipient.id])
    db.commit()
    inbox = db.query(SddUserNotification).one()
    event = db.query(TaskAwarenessEvent).one()
    assert [item["id"] for item in pushed] == [inbox.id]
    assert event.recipient_user_ids_json == [recipient.id]
    assert event.creator_id == actor.id
    assert event.payload_json["actor"]["id"] == actor.id
    assert event.payload_json["event_id"] == event.id and event.payload_json["run"] is None
    assert event.payload_json["data"] == {"task_id": task.id, "pre_input_id": "source"}
    assert "recipient_user_ids" not in event.payload_json and "body" not in event.payload_json


def test_inbox_relay_only_targets_recipients_and_rechecks_membership(seeded):
    db, _, actor, workspace, task = seeded
    member = _member(db, workspace, "member@example.test")
    filtered = _member(db, workspace, "filtered@example.test")
    personal = endpoint(db, "user:member", user_id=member.id, location="desktop", events=INBOX_EVENTS)
    endpoint(db, "user:filtered", user_id=filtered.id, events=INBOX_EVENTS, workspace_filter_ids=["other"])
    endpoint(db, "user:creator", user_id=actor.id, events=INBOX_EVENTS, notify_task_creator=True)
    endpoint(db, "workspace:team", workspace_id=workspace.id, events=INBOX_EVENTS)

    _notice(db, workspace, task, actor, [member.id, filtered.id])
    db.commit()
    events = task_awareness_worker._claim_events(db)
    db.commit()
    assert len(events) == 1 and not events[0]["notify"]
    assert db.query(TaskWebhookDelivery).one().endpoint_id == personal.id

    db.query(WorkspaceMember).filter_by(workspace_id=workspace.id, user_id=member.id).delete()
    db.commit()
    assert task_webhooks.claim_deliveries(db, location="desktop", user_id=member.id) == []
    assert db.query(TaskWebhookDelivery).one().status == "SKIPPED"


def test_opt_in_does_not_replay_older_inbox_events(seeded):
    db, _, actor, workspace, task = seeded
    member = _member(db, workspace, "late@example.test")
    personal = endpoint(db, "user:late", user_id=member.id, events=["TASK_MESSAGE"])
    _notice(db, workspace, task, actor, [member.id], source="old")
    db.commit()
    personal.events_json = INBOX_EVENTS
    db.commit()
    _notice(db, workspace, task, actor, [member.id], source="new")
    db.commit()
    task_awareness_worker._claim_events(db)
    db.commit()
    item = db.query(TaskWebhookDelivery).one()
    assert db.get(TaskAwarenessEvent, item.event_id).payload_json["data"]["pre_input_id"] == "new"


def test_subscription_routes_enable_inbox_only_for_personal_webhooks(seeded):
    db, _, actor, workspace, _ = seeded
    app = FastAPI()
    app.include_router(routes.router)
    app.dependency_overrides[routes.get_db] = lambda: db
    app.dependency_overrides[routes.get_current_user] = lambda: actor
    with TestClient(app) as client:
        draft = {"events": INBOX_EVENTS, "url": "https://hooks.example/test"}
        response = client.put("/users/me/task-webhook", json=draft)
        assert response.is_success and response.json()["events"] == INBOX_EVENTS
        assert client.put(f"/workspaces/{workspace.id}/task-webhook", json=draft).status_code == 422
        assert client.post(f"/workspaces/{workspace.id}/task-webhook/test", json=draft).status_code == 422
        assert client.put("/users/me/task-webhook", json={"events": ["AI_RUNNING"]}).status_code == 422


def test_followed_messages_keep_one_unread_then_allow_a_new_notice(seeded, monkeypatch):
    db, _, actor, workspace, task = seeded
    member = _member(db, workspace, "follower@example.test")
    db.add(SddTaskFollower(task_id=task.id, workspace_id=workspace.id, user_id=member.id))
    db.commit()
    pushed = []
    monkeypatch.setattr(delivery.notification_ws_manager, "publish_committed_inbox", pushed.extend)
    first = save_chat_message(db, task.id, workspace.id, actor.id, "assistant", "First message")
    save_chat_message(db, task.id, workspace.id, actor.id, "assistant", "Next chunk")
    assert db.query(SddUserNotification).count() == db.query(TaskAwarenessEvent).count() == len(pushed) == 1

    db.query(SddUserNotification).one().read_at = datetime.utcnow()
    db.commit()
    notify_followers(db, first)
    assert db.query(TaskAwarenessEvent).count() == 1
    save_chat_message(db, task.id, workspace.id, actor.id, "assistant", "Next message after reading")
    assert db.query(SddUserNotification).count() == db.query(TaskAwarenessEvent).count() == len(pushed) == 2


@pytest.mark.asyncio
async def test_system_transport_is_opt_in_and_receives_its_config(seeded, monkeypatch):
    db, _, actor, workspace, task = seeded
    member = _member(db, workspace, "broker-recipient@example.test")
    system = endpoint(db, "system:broker", events=INBOX_EVENTS)
    outbound = TransportRegistry()
    receipts = []

    class Broker:
        channel_type = "test-broker"

        def validate_config(self, target: OutboundEndpoint) -> None:
            assert target.config == {"connection_ref": "notification", "topic": "personal-notices"}

        async def send(self, target, *, event_id, body):
            receipts.append((event_id, body["event_type"]))
            return True, None

    outbound.register_transport(Broker())
    monkeypatch.setattr(task_webhooks, "registry", outbound)
    monkeypatch.setattr(task_awareness_worker, "registry", outbound)
    _notice(db, workspace, task, actor, [member.id], source="before-plugin")
    db.commit()
    task_awareness_worker._claim_events(db)
    db.commit()
    assert db.query(TaskWebhookDelivery).count() == 0

    system.channel_type = "test-broker"
    system.config_json = {"connection_ref": "notification", "topic": "personal-notices"}
    db.commit()
    _notice(db, workspace, task, actor, [member.id], source="after-plugin")
    db.commit()
    task_awareness_worker._claim_events(db)
    db.commit()
    (item,) = task_webhooks.claim_deliveries(db, location="server")
    assert await task_awareness_worker._send_outbound(item) == (True, None)
    assert receipts == [(item["event_id"], "PRE_INPUT_MENTION")]

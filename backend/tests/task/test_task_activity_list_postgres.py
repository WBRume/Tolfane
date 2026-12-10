"""The sidebar ranking, migration and live refresh use PostgreSQL's real behavior."""

import asyncio
from contextlib import asynccontextmanager, suppress
from datetime import datetime, timedelta, timezone
from pathlib import Path
from threading import Event
from types import SimpleNamespace

import pytest
from alembic.migration import MigrationContext
from alembic.operations import Operations
from alembic.util import load_python_file
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy.orm import Session

from app.database import Base
from app.dependencies import get_current_user, get_db
from app.domains.auth.models.user import User, Workspace, WorkspaceMember, WorkspaceRole
from app.domains.notification.services import task_list_listener
from app.domains.notification.ws.notification_manager import NotificationConnectionManager
from app.domains.task.models.chat import ChatMessage, MessageRole
from app.domains.task.models.pre_input import PreInputStatus, SddTaskPreInput, SddTaskPreInputContribution
from app.domains.task.models.task import SddTask, TaskSessionVisit, TaskStatus
from app.domains.task.models.task_status_event import TaskStatusEvent
from app.domains.task.routers.task.crud import router as task_router
from app.domains.task.services.task_records.activity_list import ActivityCursorExpired, list_activity_tasks
from tests.postgres_support import temporary_postgres_schema

VIEWER = "viewer"
COLLEAGUE = "colleague"
WORKSPACE = "ws-activity"
HISTORICAL_STATUS_AT = datetime(2025, 1, 3)


@pytest.fixture
def activity_db():
    with temporary_postgres_schema() as engine:
        Base.metadata.create_all(engine)
        with Session(engine) as db:
            db.add_all(
                [
                    User(id=user_id, email=f"{user_id}@example.com", hashed_password="x", display_name=user_id)
                    for user_id in (VIEWER, COLLEAGUE)
                ]
            )
            db.add(Workspace(id=WORKSPACE, name="Activity", owner_id=VIEWER))
            db.add(Workspace(id="ws-history", name="History", owner_id=VIEWER))
            db.add(WorkspaceMember(workspace_id=WORKSPACE, user_id=VIEWER, role=WorkspaceRole.DEVELOPER))
            db.add(
                SddTask(
                    id="historical",
                    workspace_id="ws-history",
                    creator_id=VIEWER,
                    name="Historical",
                    created_at=datetime(2025, 1, 1),
                    status=TaskStatus.COMPLETED,
                )
            )
            db.flush()
            db.add_all(
                [
                    ChatMessage(
                        task_id="historical",
                        workspace_id="ws-history",
                        creator_id=VIEWER,
                        role=MessageRole.USER,
                        content="Prior message",
                        created_at=datetime(2025, 1, 2),
                    ),
                    TaskStatusEvent(
                        task_id="historical",
                        event_key="historical-change",
                        fingerprint="historical",
                        trigger="complete",
                        from_status="RUNNING",
                        to_status="COMPLETED",
                        status_seq=1,
                        outcome="APPLIED",
                        session_generation=0,
                        session_revision=0,
                        result_json={},
                        created_at=HISTORICAL_STATUS_AT,
                    ),
                ]
            )
            db.commit()
        with engine.begin() as conn:
            conn.exec_driver_sql("DROP TABLE task_session_visits")
            conn.exec_driver_sql("DROP INDEX ix_chat_messages_workspace_sender_created")
            conn.exec_driver_sql("ALTER TABLE sdd_tasks DROP COLUMN last_activity_at")
            migration_path = Path(__file__).resolve().parents[2] / "alembic" / "versions"
            migration = load_python_file(str(migration_path), "6bce7102de4a_task_list_activity.py")
            with Operations.context(MigrationContext.configure(conn)):
                migration.upgrade()
        yield engine


def _task(task_id, created_at, creator=COLLEAGUE):
    return SddTask(
        id=task_id,
        workspace_id=WORKSPACE,
        creator_id=creator,
        name=task_id,
        created_at=created_at,
        status=TaskStatus.RUNNING,
    )


def _message(task_id, when, creator=VIEWER, role=MessageRole.USER):
    return ChatMessage(
        task_id=task_id, workspace_id=WORKSPACE, creator_id=creator, role=role, content="Activity", created_at=when
    )


def _mention(task_id, created_at, deadline, *, timed_out=False, mentioned_user=VIEWER):
    return SddTaskPreInput(
        task_id=task_id,
        workspace_id=WORKSPACE,
        creator_id=COLLEAGUE,
        main_text="Review",
        mentioned_user_ids=[mentioned_user],
        created_at=created_at,
        deadline_at=deadline,
        status=PreInputStatus.SUBMITTED if timed_out else PreInputStatus.COLLECTING,
        submit_reason="timeout" if timed_out else None,
    )


def _page(db, now, cursor=None, size=2, **filters):
    return list_activity_tasks(db, WORKSPACE, VIEWER, size, cursor, now=now, **filters)


def test_migration_backfills_existing_activity(activity_db):
    with Session(activity_db) as db:
        assert db.get(SddTask, "historical").last_activity_at == HISTORICAL_STATUS_AT


def test_personal_activity_cursor_and_natural_expiry(activity_db):
    now = datetime.now(timezone.utc).replace(tzinfo=None)
    with Session(activity_db) as db:
        db.add_all(
            [
                _task("authored", now - timedelta(days=7)),
                _task("active-viewed", now - timedelta(days=3)),
                _task("timeout-unseen", now - timedelta(days=4)),
                _task("timeout-seen", now - timedelta(hours=1)),
                _task("handled", now - timedelta(hours=2)),
                _task("expired-message", now - timedelta(days=5)),
                _task("owned", now - timedelta(minutes=5), VIEWER),
                _task("busy", now - timedelta(days=10)),
                _task("tie-a", now - timedelta(days=1)),
                _task("tie-z", now - timedelta(days=1)),
            ]
        )
        db.flush()
        active = _mention("active-viewed", now - timedelta(hours=4), now + timedelta(minutes=30))
        unhandled = _mention("timeout-unseen", now - timedelta(days=3), now - timedelta(days=2), timed_out=True)
        seen = _mention("timeout-seen", now - timedelta(minutes=55), now - timedelta(minutes=40), timed_out=True)
        handled = _mention("handled", now - timedelta(hours=1), now + timedelta(hours=2))
        db.add_all([active, unhandled, seen, handled])
        db.flush()
        db.add_all(
            [
                SddTaskPreInputContribution(pre_input_id=handled.id, user_id=VIEWER, content=""),
                TaskSessionVisit(user_id=VIEWER, task_id="active-viewed", last_entered_at=now - timedelta(hours=3)),
                TaskSessionVisit(user_id=VIEWER, task_id="timeout-unseen", last_entered_at=now - timedelta(days=4)),
                TaskSessionVisit(user_id=VIEWER, task_id="timeout-seen", last_entered_at=now - timedelta(minutes=25)),
                _message("authored", now - timedelta(days=2, hours=23)),
                _message("authored", now - timedelta(minutes=10), COLLEAGUE, MessageRole.ASSISTANT),
                _message("expired-message", now - timedelta(days=3)),
                _message("busy", now - timedelta(minutes=1), COLLEAGUE),
            ]
        )
        db.commit()

        page = _page(db, now)
        first_cursor = page.next_cursor
        assert page.next_priority_change_at == now + timedelta(minutes=30)
        ordered = [task.id for task in page.items]
        while page.next_cursor:
            page = _page(db, now, page.next_cursor)
            ordered.extend(task.id for task in page.items)
        assert ordered == [
            "authored",
            "active-viewed",
            "timeout-unseen",
            "busy",
            "owned",
            "timeout-seen",
            "handled",
            "tie-z",
            "tie-a",
            "expired-message",
        ]
        assert [task.id for task in _page(db, now, search="tie").items] == ["tie-z", "tie-a"]
        with pytest.raises(ActivityCursorExpired):
            _page(db, now + timedelta(minutes=31), first_cursor)
        assert [task.id for task in _page(db, now + timedelta(minutes=31)).items] == ["authored", "timeout-unseen"]
        assert [task.id for task in _page(db, now + timedelta(minutes=61)).items] == ["timeout-unseen", "busy"]


@pytest.fixture
def activity_client(activity_db, monkeypatch):
    import app.main as main

    def databases():
        with Session(activity_db) as db:
            yield db

    async def ws_user(_socket):
        return {"user_id": VIEWER}

    async def run_transaction(callback):
        with Session(activity_db) as db:
            return callback(db)

    monkeypatch.setattr(main, "_authenticate_user_ws", ws_user)
    monkeypatch.setattr(main, "run_db_txn", run_transaction)
    manager = NotificationConnectionManager()
    monkeypatch.setattr(main, "notification_ws_manager", manager)
    monkeypatch.setattr(task_list_listener, "notification_ws_manager", manager)
    monkeypatch.setattr(
        task_list_listener,
        "settings",
        SimpleNamespace(
            DATABASE_URL=activity_db.url.render_as_string(hide_password=False),
        ),
    )
    listening = Event()
    notify = manager.notify_task_lists

    def observed_notify(changes):
        notify(changes)
        if changes is None:
            listening.set()

    monkeypatch.setattr(manager, "notify_task_lists", observed_notify)

    @asynccontextmanager
    async def lifespan(_app):
        listener = asyncio.create_task(task_list_listener.run_listener())
        try:
            assert await asyncio.to_thread(listening.wait, 5)
            yield
        finally:
            listener.cancel()
            with suppress(asyncio.CancelledError):
                await listener
            await manager.shutdown()

    app = FastAPI(lifespan=lifespan)
    app.include_router(task_router)
    app.websocket("/ws/notifications")(main.notification_websocket_endpoint)
    app.dependency_overrides[get_db] = databases
    app.dependency_overrides[get_current_user] = lambda: SimpleNamespace(id=VIEWER, is_admin=False)
    with TestClient(app) as client:
        yield client


def _subscribe(socket):
    handshake = socket.receive_json()
    assert handshake["type"] == "resync_required"
    socket.send_json(
        {"type": "resync_complete", "epoch": handshake["epoch"], "barrier_sequence": handshake["barrier_sequence"]}
    )
    assert socket.receive_json()["type"] == "resync_ok"
    socket.send_json({"type": "task_list_subscribe", "workspace_id": WORKSPACE})
    assert socket.receive_json() == {"type": "task_list_changed", "workspace_id": WORKSPACE}


def test_postgresql_updates_reach_notification_socket_and_reconnect(activity_db, activity_client):
    now = datetime.now(timezone.utc).replace(tzinfo=None)
    with Session(activity_db) as db:
        db.add_all([_task("task-new", now - timedelta(hours=1)), _task("task-old", now - timedelta(days=1))])
        db.flush()
        db.add(_mention("task-old", now - timedelta(hours=8), now - timedelta(hours=7), timed_out=True))
        db.commit()
    path = f"/workspaces/{WORKSPACE}/tasks"

    def fetch(cursor=None):
        params = {"ordering": "activity", "page_size": 1, **({"cursor": cursor} if cursor else {})}
        result = activity_client.get(path, params=params)
        assert result.status_code == 200, result.text
        return result.json()

    with activity_client.websocket_connect("/ws/notifications") as socket:
        _subscribe(socket)
        first = fetch()
        assert first["items"][0]["id"] == "task-old"
        assert fetch(first["next_cursor"])["items"][0]["id"] == "task-new"

        assert activity_client.post(path + "/task-old/visit").json() == {"priority_affected": True}
        assert socket.receive_json() == {"type": "task_list_changed", "workspace_id": WORKSPACE}
        assert fetch()["items"][0]["id"] == "task-new"

        with Session(activity_db) as db:
            db.add(_message("task-old", datetime.now(timezone.utc).replace(tzinfo=None), COLLEAGUE))
            db.commit()
        assert socket.receive_json() == {"type": "task_list_changed", "workspace_id": WORKSPACE}
        assert fetch()["items"][0]["id"] == "task-old"

        with Session(activity_db) as db:
            db.get(SddTask, "task-new").status = TaskStatus.COMPLETED
            db.commit()
        assert socket.receive_json() == {"type": "task_list_changed", "workspace_id": WORKSPACE}
        assert fetch()["items"][0]["id"] == "task-new"

    with Session(activity_db) as db:
        db.get(SddTask, "task-old").status = TaskStatus.COMPLETED
        db.commit()
    with activity_client.websocket_connect("/ws/notifications") as socket:
        _subscribe(socket)
        first = fetch()
        assert first["items"][0]["id"] == "task-old"
        assert fetch(first["next_cursor"])["items"][0]["id"] == "task-new"

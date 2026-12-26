import json
from datetime import datetime, timedelta
from unittest.mock import AsyncMock, MagicMock

import pytest
from sqlalchemy import create_engine
from sqlalchemy.orm import sessionmaker
from sqlalchemy.pool import StaticPool

import app.domains.ai.models.ai_job
import app.domains.api_mock.models.api_mock
import app.domains.task.models.test_result
import app.domains.workflow.models.provision_job
import app.domains.workflow.models.task_change
import app.domains.workspace_asset.models.workspace_asset  # noqa: F401
from app.agents.adapters.claude_code.event_mapper import map_claude_event
from app.agents.events import AgentEvent
from app.database import Base
from app.domains.auth.models.user import User, Workspace, WorkspaceMember
from app.domains.search.context import window
from app.domains.task.models.chat import ChatMessage, MessageType
from app.domains.task.models.log import ExecutionLog, LogType
from app.domains.task.models.task import Task
from app.domains.task.schemas.diagnosis import DiagnosisResultPayload
from app.domains.task.services import diagnosis_result_service
from app.domains.task.services.conversation import history as task_conversation_history
from app.domains.task.services.conversation import messages as task_conversation_messages
from app.domains.task.services.conversation import turn_index
from app.domains.task.services.history_window_service import fetch_bounded_window
from app.domains.workspace_asset.models.workspace_asset import Decision
from app.engine.session import TaskAgentEngine
from app.engine.session import persistence as session_persistence


@pytest.fixture()
def db_session():
    engine = create_engine(
        "sqlite://",
        connect_args={"check_same_thread": False},
        poolclass=StaticPool,
    )
    Base.metadata.create_all(engine)
    db = sessionmaker(bind=engine, expire_on_commit=False)()
    try:
        yield db
    finally:
        db.close()


def _seed_task(db):
    user = User(id="user-1", email="user@example.com", hashed_password="x", display_name="User")
    workspace = Workspace(id="ws-1", name="Workspace", owner_id=user.id)
    task = Task(
        id="task-1",
        workspace_id=workspace.id,
        creator_id=user.id,
        name="Task",
        project_path="G:/tmp/task-1",
        status="RUNNING",
    )
    db.add_all([user, workspace, task])
    db.commit()
    return task


def test_task_history_keeps_streamed_bubbles_in_insertion_order(db_session):
    db = db_session
    task = _seed_task(db)

    for index in range(3):
        task_conversation_messages.save_chat_message(
            db,
            task_id=task.id,
            workspace_id=task.workspace_id,
            creator_id=task.creator_id,
            role="assistant",
            content=f"stream-chunk-{index}",
            message_type="text",
        )

    # Simulate the real streaming case: every chunk lands within the same second.
    same_time = datetime.utcnow()
    db.query(ChatMessage).filter(ChatMessage.task_id == task.id).update({"created_at": same_time})
    db.commit()

    history = task_conversation_history.get_task_history(db, task.id, task.workspace_id)
    contents = [m["content"] for m in history["messages"]]
    assert contents == ["stream-chunk-0", "stream-chunk-1", "stream-chunk-2"]
    assert len(history["messages"]) == 3


def test_task_history_pagination_returns_latest_page_first(db_session):
    db = db_session
    task = _seed_task(db)

    total = 120
    for index in range(total):
        task_conversation_messages.save_chat_message(
            db,
            task_id=task.id,
            workspace_id=task.workspace_id,
            creator_id=task.creator_id,
            role="assistant",
            content=f"msg-{index}",
            message_type="text",
        )

    # 同一秒写入，确保分页依据 order_index 而不是 created_at 秒级精度
    same_time = datetime.utcnow()
    db.query(ChatMessage).filter(ChatMessage.task_id == task.id).update({"created_at": same_time})
    db.commit()

    page1 = task_conversation_history.get_task_history(db, task.id, task.workspace_id, page=1, page_size=50)
    assert len(page1["messages"]) == 50
    assert page1["has_more"] is True
    assert [m["content"] for m in page1["messages"]] == [f"msg-{i}" for i in range(70, 120)]

    page2 = task_conversation_history.get_task_history(db, task.id, task.workspace_id, page=2, page_size=50)
    assert len(page2["messages"]) == 50
    assert page2["has_more"] is True
    assert [m["content"] for m in page2["messages"]] == [f"msg-{i}" for i in range(20, 70)]

    page3 = task_conversation_history.get_task_history(db, task.id, task.workspace_id, page=3, page_size=50)
    assert len(page3["messages"]) == 20
    assert page3["has_more"] is False
    assert [m["content"] for m in page3["messages"]] == [f"msg-{i}" for i in range(20)]


def test_turn_index_http_errors_preserve_status_and_detail(db_session):
    from fastapi import FastAPI
    from fastapi.testclient import TestClient

    from app.dependencies import get_current_user, get_db
    from app.domains.task.routers.task import crud

    db = db_session
    task = _seed_task(db)
    db.add(WorkspaceMember(workspace_id=task.workspace_id, user_id=task.creator_id, role="OWNER"))
    db.commit()
    app = FastAPI()
    app.include_router(crud.router)
    app.dependency_overrides[get_db] = lambda: db
    app.dependency_overrides[get_current_user] = lambda: db.get(User, task.creator_id)
    path = f"/workspaces/{task.workspace_id}/tasks/{task.id}/history/turns"
    with TestClient(app) as client:
        expired = client.get(path, params={"cursor": "invalid"})
        assert expired.status_code == 410 and expired.json()["detail"] == "SEARCH_CURSOR_EXPIRED"
        missing = client.get(path, params={"anchor_message_id": "missing"})
        bookmark = client.put(f"{path}/missing/bookmark", json={"bookmarked": True})
        for response in (missing, bookmark):
            assert response.status_code == 404 and response.json()["detail"] == "Conversation input not found"


def test_turn_index_keeps_consecutive_authors_and_response_boundaries(db_session):
    db = db_session
    task = _seed_task(db)
    other = User(id="user-2", email="other@example.com", hashed_password="x", display_name="Colleague")
    db.add(other)
    db.add(WorkspaceMember(workspace_id=task.workspace_id, user_id=task.creator_id, role="OWNER"))
    db.flush()
    now = datetime(2026, 12, 1, 12)

    def message(id_, number, role, content, *, meta=None, kind="text", generation=None):
        db.add(
            ChatMessage(
                id=id_,
                task_id=task.id,
                workspace_id=task.workspace_id,
                creator_id=other.id if id_ == "shared" else task.creator_id,
                role=role,
                content=content,
                message_type=kind,
                metadata_json={"order_index": number, **(meta or {})},
                created_at=now,
                session_generation=generation,
                sort_seq=number if number % 2 == 0 else None,
            )
        )

    message("first", 1, "user", "First input")
    message(
        "shared",
        2,
        "user",
        "Merged input",
        meta={"pre_input_id": "pre", "participants": [{"user_id": other.id, "display_name": other.display_name}]},
    )
    message("failed", 3, "user", "Not delivered", meta={"steering": {"status": "failed"}})
    message("pending", 4, "user", "Not yet delivered", meta={"steering": {"status": "pending"}})
    message("before-steering", 5, "assistant", "Response to merged input")
    message("steered", 6, "user", "Focus on one detail", meta={"steering": {"status": "delivered"}})
    message("answer", 7, "assistant", "Response to steering")
    message("thought", 8, "assistant", "Do not show this", kind="thinking")
    message(
        "answer-user",
        9,
        "user",
        "Yes",
        meta={"interaction_id": "ask-1", "reply_to_message_id": "thought"},
    )
    message("receipt", 10, "assistant", "Hidden receipt", meta={"confirmation_resolution": {"status": "answered"}})
    message("separator", 11, "system", "New session", kind="init_reason")
    message("greeting", 12, "assistant", "Only the new session should see this")
    message("image-only", 13, "user", "", meta={"chat_images": [{"id": "img"}]}, generation=2)
    message("image-answer", 14, "assistant", "Image response", generation=2)
    db.flush()
    db.add(Decision(workspace_id=task.workspace_id, task_id=task.id, source_chat_message_id="answer", title="Decision"))
    db.commit()

    def page(*, cursor=None, direction="before", anchor=None, user=None):
        return turn_index.page(
            db,
            workspace_id=task.workspace_id,
            task_id=task.id,
            user_id=user or task.creator_id,
            show_paths=False,
            limit=2,
            direction=direction,
            cursor=cursor,
            anchor_message_id=anchor,
        )

    recent = page()
    confirmation, image = recent["items"]
    assert confirmation["message_id"] == "answer-user" and confirmation["is_confirmation"]
    assert confirmation["reply_excerpt"] == ""
    assert image["has_image"] and image["reply_excerpt"] == "Image response"
    middle = page(cursor=recent["before_cursor"])
    shared, steered = middle["items"]
    assert shared["reply_excerpt"] == "Response to merged input"
    assert shared["is_pre_input"] and shared["participants"] == [{"id": other.id, "name": other.display_name}]
    assert shared["author"]["id"] == other.id and not shared["has_decision"]
    assert steered["is_steering"] and steered["has_decision"]
    assert steered["reply_excerpt"] == "Response to steering"
    first = page(cursor=middle["before_cursor"])
    assert first["items"][0]["message_id"] == "first"
    assert first["items"][0]["reply_excerpt"] == ""
    assert first["before_cursor"] is None
    assert page(cursor=first["after_cursor"], direction="after")["items"] == middle["items"]
    with pytest.raises(turn_index.InvalidCursor):
        page(cursor=recent["before_cursor"], user=other.id)
    with pytest.raises(turn_index.InvalidCursor):
        page(cursor=recent["before_cursor"], direction="after")

    anchor = window(db, task.creator_id, task.workspace_id, task.id, message_id="steered", before=1, after=1)
    assert [m["id"] for m in anchor["messages"]] == ["before-steering", "steered", "answer"]
    resume_window = fetch_bounded_window(db, task.id, anchor=db.get(ChatMessage, "before-steering"), before=1, after=1)
    assert [message.id for message in resume_window["rows"]] == ["pending", "before-steering", "steered"]
    assert turn_index.set_bookmark(db, task.id, "steered", task.creator_id, True)["bookmarked"]
    turn_index.set_bookmark(db, task.id, "steered", task.creator_id, True)
    assert next(item for item in page(anchor="steered")["items"] if item["is_steering"])["bookmarked"]
    assert not next(item for item in page(anchor="steered", user=other.id)["items"] if item["is_steering"])[
        "bookmarked"
    ]
    turn_index.set_bookmark(db, task.id, "steered", task.creator_id, False)
    assert not next(item for item in page(anchor="steered")["items"] if item["is_steering"])["bookmarked"]

    db.query(ChatMessage).filter_by(id="steered").delete()
    db.commit()
    after_undo = page(cursor=recent["before_cursor"])
    assert [item["message_id"] for item in after_undo["items"]] == ["first", "shared"]
    with pytest.raises(turn_index.InputNotFound):
        page(anchor="steered")
    with pytest.raises(turn_index.InputNotFound):
        turn_index.set_bookmark(db, task.id, "steered", task.creator_id, True)


def test_task_history_limits_terminal_logs_and_excludes_provider_noise(db_session):
    db = db_session
    task = _seed_task(db)
    base_time = datetime.utcnow()

    for index in range(8):
        db.add(
            ExecutionLog(
                id=f"log-{index}",
                task_id=task.id,
                workspace_id=task.workspace_id,
                creator_id=task.creator_id,
                log_type=LogType.STDOUT,
                content=json.dumps(
                    {
                        "contract_version": 2,
                        "event_type": "tool_use",
                        "event_id": f"log-{index}",
                        "payload": {"task_id": task.id, "tool_name": "read_file", "tool_use_id": f"call-{index}"},
                    }
                ),
                event_order=index + 1,
                created_at=base_time + timedelta(milliseconds=index),
            )
        )
    db.add_all(
        [
            ExecutionLog(
                id="debug-log",
                task_id=task.id,
                workspace_id=task.workspace_id,
                creator_id=task.creator_id,
                log_type=LogType.STDOUT,
                content='[opencode:session.status] {"type": "busy"}',
                event_order=100,
                created_at=base_time + timedelta(seconds=1),
            ),
            ExecutionLog(
                id="assistant-copy",
                task_id=task.id,
                workspace_id=task.workspace_id,
                creator_id=task.creator_id,
                log_type=LogType.STDOUT,
                content="duplicate assistant response",
                event_order=101,
                created_at=base_time + timedelta(seconds=2),
            ),
        ]
    )
    db.commit()

    history = task_conversation_history.get_task_history(
        db,
        task.id,
        task.workspace_id,
        log_limit=5,
    )

    assert history["logs_has_more"] is True
    assert len(history["logs"]) == 5
    assert [json.loads(log["content"])["payload"]["tool_use_id"] for log in history["logs"]] == [
        "call-3",
        "call-4",
        "call-5",
        "call-6",
        "call-7",
    ]


@pytest.mark.asyncio
async def test_tool_activity_is_replayable_even_when_output_is_truncated(db_session, monkeypatch):
    task = _seed_task(db_session)
    monkeypatch.setattr(TaskAgentEngine, "_create_engine_backend", MagicMock())
    engine = TaskAgentEngine(task.id, task.workspace_id, task.creator_id, job_id="job-1")
    engine.session_turn_id = "turn-1"
    engine.frontend.push = AsyncMock()
    monkeypatch.setattr(engine.logs, "flush_soon", MagicMock())
    monkeypatch.setattr(engine.segments, "record", MagicMock())
    monkeypatch.setattr("app.engine.session.engine.skill_runtime_trace_service.enqueue_tool_result_trace", MagicMock())
    monkeypatch.setattr(session_persistence, "SessionLocal", sessionmaker(bind=db_session.get_bind()))

    blocks = [
        {"type": "mcp_tool_use", "id": "mcp-1", "name": "get_item", "server_name": "example", "input": {}},
        {"type": "mcp_tool_result", "tool_use_id": "mcp-1", "content": [{"text": '\n\\"' * 5000}]},
        {"type": "server_tool_use", "id": "web-1", "name": "web_search", "input": {"query": "example"}},
        {
            "type": "web_search_tool_result",
            "tool_use_id": "web-1",
            "content": {"type": "web_search_tool_result_error", "error_code": "unavailable"},
        },
    ]
    for event in map_claude_event({"type": "assistant", "message": {"content": blocks}}):
        event.time = "2026-05-01T08:00:00.123456+08:00"
        await engine.handle_agent_event(event)

    engine.session_turn_id = "turn-2"
    engine.current_job_id = "job-2"
    engine.tool_activity.reset()
    for provider, name in [("dsh", "skill"), ("new-agent", "web_search")]:
        await engine.handle_agent_event(
            AgentEvent(
                type="tool_use",
                provider=provider,
                payload={"tool_use_id": "same-id", "tool_name": name, "tool_input": {}},
            )
        )

    entries = engine.logs._collect()
    engine.logs._persist_sync(entries)
    engine.logs._persist_sync(entries)
    assert db_session.query(ExecutionLog).count() == 6

    first_turn = {
        "task_id": task.id,
        "workspace_id": task.workspace_id,
        "log_session_turn_id": "turn-1",
        "log_limit": 2,
    }
    latest_page = task_conversation_history.get_task_history(db_session, **first_turn)
    earlier_page = task_conversation_history.get_task_history(db_session, **first_turn, log_page=2)
    assert latest_page["logs_has_more"] is True
    assert earlier_page["logs_has_more"] is False
    payloads = [json.loads(log["content"])["payload"] for log in earlier_page["logs"] + latest_page["logs"]]
    assert [p["activity"]["kind"] for p in payloads] == ["mcp", "mcp", "web_search", "web_search"]
    assert [p["tool_use_id"] for p in payloads] == ["mcp-1", "mcp-1", "web-1", "web-1"]
    assert payloads[1]["activity"]["mcp_server"] == "example"
    assert payloads[1]["activity"]["occurred_at"] == "2026-05-01T00:00:00.123456+00:00"
    assert payloads[1]["activity"]["truncated"] is True
    assert payloads[3]["is_error"] is True
    assert {p["activity"]["ai_job_id"] for p in payloads} == {"job-1"}

    later_logs = task_conversation_history.get_task_history(
        db_session, task.id, task.workspace_id, log_session_turn_id="turn-2"
    )["logs"]
    later_payloads = [json.loads(log["content"])["payload"] for log in later_logs]
    assert [p["activity"]["kind"] for p in later_payloads] == ["skill", "tool"]
    assert {p["activity"]["time_source"] for p in later_payloads} == {"server"}


def test_diagnosis_result_card_comes_after_last_assistant_bubble(db_session):
    db = db_session
    task = _seed_task(db)
    task.task_type = "DIAGNOSIS"
    db.commit()

    for index in range(3):
        task_conversation_messages.save_chat_message(
            db,
            task_id=task.id,
            workspace_id=task.workspace_id,
            creator_id=task.creator_id,
            role="assistant",
            content=f"stream-chunk-{index}",
            message_type="text",
        )

    diagnosis_result_service.upsert_diagnosis_result_from_ai(
        db,
        task=task,
        payload=DiagnosisResultPayload(summary="root cause confirmed", root_cause="R1"),
        actor_user_id=task.creator_id,
    )

    # 把所有消息压到同一秒，复现真实流式回复场景
    same_time = datetime.utcnow()
    db.query(ChatMessage).filter(ChatMessage.task_id == task.id).update({"created_at": same_time})
    db.commit()

    history = task_conversation_history.get_task_history(db, task.id, task.workspace_id)
    types = [m["type"] for m in history.get("messages", [])]
    # 最后一条必须是定位结果卡片，而不是与上一个 assistant 文本气泡倒转
    assert types[-1] == MessageType.DIAGNOSIS_RESULT.value
    assert types[:-1] == ["text", "text", "text"]


def test_diagnosis_result_card_moves_to_end_when_updated_again(db_session):
    db = db_session
    task = _seed_task(db)
    task.task_type = "DIAGNOSIS"
    db.commit()

    for index in range(3):
        task_conversation_messages.save_chat_message(
            db,
            task_id=task.id,
            workspace_id=task.workspace_id,
            creator_id=task.creator_id,
            role="assistant",
            content=f"stream-chunk-{index}",
            message_type="text",
        )

    diagnosis_result_service.upsert_diagnosis_result_from_ai(
        db,
        task=task,
        payload=DiagnosisResultPayload(summary="first result", root_cause="R1"),
        actor_user_id=task.creator_id,
    )

    # 卡片生成后，会话又追加了两条回复
    for index in range(2):
        task_conversation_messages.save_chat_message(
            db,
            task_id=task.id,
            workspace_id=task.workspace_id,
            creator_id=task.creator_id,
            role="assistant",
            content=f"later-chunk-{index}",
            message_type="text",
        )

    # 一键总结再次更新定位结果，卡片应移动到会话最后
    diagnosis_result_service.upsert_diagnosis_result_from_ai(
        db,
        task=task,
        payload=DiagnosisResultPayload(summary="updated summary", root_cause="R2"),
        actor_user_id=task.creator_id,
    )

    same_time = datetime.utcnow()
    db.query(ChatMessage).filter(ChatMessage.task_id == task.id).update({"created_at": same_time})
    db.commit()

    history = task_conversation_history.get_task_history(db, task.id, task.workspace_id)
    types = [m["type"] for m in history.get("messages", [])]
    assert types == [
        "text",
        "text",
        "text",
        "text",
        "text",
        MessageType.DIAGNOSIS_RESULT.value,
    ]
    assert history["messages"][-1]["metadata"]["summary"] == "updated summary"

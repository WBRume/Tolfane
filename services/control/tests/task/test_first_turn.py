"""The first user command and the file capability have independent lifetimes."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from app.domains.ai.models.ai_job import AiJob
from app.domains.auth.models.user import User, Workspace, WorkspaceMember, WorkspaceRole
from app.domains.task.models.chat import ChatMessage
from app.domains.task.models.task import Task, TaskStatus
from app.domains.task.services import status_machine as sm
from app.domains.task.services import task_session_control_service as control
from app.domains.task.services.provisioning import first_turn
from app.domains.workspace_collaboration import launch


@pytest.fixture
def preparing(db):
    db.add(User(id="u", email="early@test.local", hashed_password="x", display_name="User"))
    db.add(Workspace(id="w", name="Workspace", owner_id="u"))
    db.add(WorkspaceMember(workspace_id="w", user_id="u", role=WorkspaceRole.OWNER))
    task = Task(
        id="t",
        workspace_id="w",
        creator_id="u",
        name="Task",
        project_path="/unused",
        status=TaskStatus.PROVISIONING,
        task_meta_json={"early_session": True},
        agent_backend="mock",
    )
    db.add(task)
    db.commit()
    return task


def confirm(db, text="first", actor="u"):
    return first_turn.accept(db, workspace="w", task_id="t", actor=actor, command="cmd", prompt=text, auto=None)


def test_confirmed_once_before_files(db, preparing):
    receipt = confirm(db)
    db.commit()
    assert receipt == confirm(db)
    assert receipt["start_queued"] and receipt["message_id"]
    with pytest.raises(control.TaskSessionControlError):
        confirm(db, "different")
    db.rollback()
    assert db.query(AiJob).count() == 0 and db.query(ChatMessage).count() == 1
    sm.dispatch(db, preparing, sm.Trigger.RESOURCES_READY, event_key="resources-ready")
    job_id = first_turn.release(db, preparing)
    db.commit()
    assert db.get(AiJob, job_id).context_json["chat_message_id"] == receipt["message_id"]
    assert db.query(ChatMessage).count() == 1 and "launch_job" not in preparing.task_meta_json
    assert preparing.status == TaskStatus.RUNNING and preparing.status_run_id == job_id
    assert control._replay_start(db, "t", "cmd", "u", '["first", null]')["job_id"] == job_id
    assert db.query(AiJob).count() == 1


def test_chat_job_is_independent_of_git_registration(db, preparing, monkeypatch):
    from app.domains.task.services.provisioning import resources

    monkeypatch.setattr(first_turn, "supports_inference", lambda *_: True)
    job = confirm(db)["job_id"]
    db.commit()
    assert preparing.task_meta_json["launch_job"] == job
    assert preparing.status == TaskStatus.RUNNING and preparing.status_run_id == job
    assert control._replay_start(db, "t", "cmd", "u", '["first", null]')["job_id"] == job
    assert not resources.rollback_provision_task(db, workspace_id="w", task_id="t")
    assert preparing.current_phase == "PREPARE_FAILED"
    assert db.get(AiJob, job) and db.query(ChatMessage).count() == 1


def test_ready_commit_preserves_running_turn_and_identity(db, preparing, monkeypatch):
    from app.domains.task.services.provisioning import resources

    monkeypatch.setattr(first_turn, "supports_inference", lambda *_: True)
    job = confirm(db)["job_id"]
    db.commit()

    def snapshot(_db, _ws, task):
        task.task_meta_json = {**task.task_meta_json, "initial_workspace_checkpoint": "sealed"}
        _db.commit()

    monkeypatch.setattr(resources, "_prepare_server_workspace", lambda *_: None)
    monkeypatch.setattr(resources, "_prepare_initial_workspace_checkpoint", snapshot)
    task = resources.prepare_task_resources_for_provision(db, workspace_id="w", task_id="t")
    assert task.status == TaskStatus.RUNNING and task.status_run_id == job
    assert task.task_meta_json["launch_ready"] and not first_turn.input_pending(task)
    assert db.query(AiJob).count() == 1 and db.query(ChatMessage).count() == 1


def test_unregistered_turn_never_replaces_empty_skills(monkeypatch):
    from app.engine.session import turn_setup

    task = SimpleNamespace(task_meta_json={"joint": {"pending": True}}, skill_links=[])
    monkeypatch.setattr(
        turn_setup,
        "SessionLocal",
        lambda: SimpleNamespace(
            get=lambda *_: task,
            close=lambda: None,
        ),
    )
    monkeypatch.setattr(
        turn_setup.skill_runtime_materialization,
        "materialize_task_skills",
        lambda *_: pytest.fail("storage before registration"),
    )
    turn_setup.materialize_task_skills_sync("t")
    monkeypatch.setattr(
        turn_setup.skill_runtime_trace_service,
        "build_runtime_skill_index",
        lambda *_: pytest.fail("skill index before registration"),
    )
    assert turn_setup.build_runtime_skill_index_sync("t") == []
    task.skill_links.append("new")
    with pytest.raises(ValueError, match="skills changed"):
        turn_setup.materialize_task_skills_sync("t")


def test_unauthorised_or_not_opted_in(db, preparing):
    with pytest.raises(control.TaskSessionControlError):
        confirm(db, actor="not_owner")
    preparing.task_meta_json = {}
    db.flush()
    assert confirm(db) is None
    assert not first_turn.pending(db, preparing)
    assert db.query(ChatMessage).count() == 0


def test_permission_revoked_before_release(db, preparing, monkeypatch):
    confirm(db)
    db.commit()
    sm.dispatch(db, preparing, sm.Trigger.RESOURCES_READY, event_key="resources-ready")
    monkeypatch.setattr("app.domains.workspace.services.workspace_service.user_has_permission", lambda *a: False)
    with pytest.raises(ValueError, match="revoked"):
        first_turn.release(db, preparing)
    db.rollback()
    assert preparing.status == TaskStatus.PROVISIONING and db.query(AiJob).count() == 0


@pytest.mark.asyncio
async def test_session_waits_for_authorized_input_before_prompt(monkeypatch):
    from contextlib import asynccontextmanager

    blocked = asyncio.Event()
    reached = asyncio.Event()
    sequence = []

    async def run(fn, *args):
        if fn is launch._ready:
            reached.set()
            await blocked.wait()
        sequence.append(fn.__name__)
        return True

    @asynccontextmanager
    async def input_cut(_):
        yield {"cloud_input": True}

    monkeypatch.setattr(launch, "run_git_job", run)
    monkeypatch.setattr("app.domains.workspace_collaboration.hooks.execution", input_cut)
    original = AsyncMock()
    engine = SimpleNamespace(on_session=original, running=True, interrupt=AsyncMock())
    async with launch.during_inference(engine, "job", "token") as ready:
        opening = asyncio.create_task(engine.on_session("sid", "job"))
        try:
            await asyncio.wait_for(reached.wait(), 2)
            original.assert_awaited_once_with("sid", "job")
            assert not opening.done()
            assert sequence == []
        finally:
            blocked.set()
            await asyncio.wait_for(opening, 2)
        await asyncio.wait_for(engine.on_session("sid", "job"), 2)
        await asyncio.wait_for(ready(), 2)
    assert engine.on_session is original and original.await_count == 1
    assert sequence == ["_ready", "_account_for_rules", "_publish"]


@pytest.mark.asyncio
async def test_missing_checkpoint_interrupts_pending_engine(monkeypatch):
    async def fail(*args):
        raise ValueError("capture failed")

    monkeypatch.setattr(launch, "run_git_job", fail)
    engine = SimpleNamespace(on_session=AsyncMock(), running=True, interrupt=AsyncMock())
    with pytest.raises(ValueError, match="capture failed"):
        async with launch.during_inference(engine, "job", "token"):
            await asyncio.wait_for(engine.on_session("sid", "job"), 2)
    engine.interrupt.assert_awaited_once()


def test_initial_read_is_scoped_and_never_arms_a_driver(monkeypatch):
    from contextlib import nullcontext

    from app.domains.workspace.services import workspace_service

    meta = {"launch_job": "j", "provision_worktrees": {}}
    task = SimpleNamespace(
        task_meta_json=meta, skill_links=[], workspace_id="w", creator_id="u", current_phase="PREPARING"
    )
    job = SimpleNamespace(attempt_count=2)
    repo = {"repository_id": "r", "base_commit_sha": "c"}
    sent = []
    monkeypatch.setattr(launch, "SessionLocal", nullcontext)
    monkeypatch.setattr(launch, "_owner", lambda *_: (task, job))
    monkeypatch.setattr(launch.service, "repository_metadata", lambda *_: [repo])
    monkeypatch.setattr(launch.joint, "call", lambda t, action, **kw: sent.append((action, kw)))
    monkeypatch.setattr(workspace_service, "user_has_permission", lambda *_: True)
    args = ("j", "token", "sid")
    assert launch._ready(*args) is False
    assert not sent
    meta["provision_worktrees"]["files_ready"] = True
    assert launch._ready(*args) is False
    assert sent == []
    meta["launch_ready"] = True
    # launch_ready and the immutable checkpoint are committed by separate
    # workers. The launch loop must wait through that overlap rather than
    # turning a valid concurrent start into a terminal error.
    assert launch._ready(*args) is False
    meta["initial_workspace_checkpoint"] = "pinned"
    assert launch._ready(*args) is True
    monkeypatch.setattr(workspace_service, "user_has_permission", lambda *_: False)
    with pytest.raises(ValueError, match="permission"):
        launch._ready(*args)
    meta.pop("launch_ready")
    with pytest.raises(ValueError, match="permission"):
        launch._ready(*args)
    monkeypatch.setattr(workspace_service, "user_has_permission", lambda *_: True)
    assert launch._ready(*args) is True
    assert not sent


@pytest.mark.parametrize("superseded", [False, True])
def test_registration_committed_during_reservation_is_not_lost(db, preparing, monkeypatch, superseded):
    from sqlalchemy import update

    monkeypatch.setattr(first_turn, "supports_inference", lambda *_: True)
    job = db.get(AiJob, confirm(db)["job_id"])
    job.attempt_count = 1
    db.commit()
    monkeypatch.setattr(launch, "attempt_is_current_sync", lambda *a, **kw: True)
    registered = {
        **preparing.task_meta_json,
        "repository_checkout_commits": {"repo": {"sha": "fixed"}},
        "provision_worktrees": {"entries": [{"sha": "fixed"}], "files_ready": True},
    }
    if superseded:
        registered["launch_job"] = "next"

    def reserve(task, action, **_):
        assert action == "reserve"
        # The caller's ORM instance still predates the other writer's UPDATE.
        db.execute(
            update(Task)
            .where(Task.id == task.id)
            .values(task_meta_json=registered)
            .execution_options(synchronize_session=False)
        )
        assert "provision_worktrees" not in task.task_meta_json
        return "/joint"

    monkeypatch.setattr(launch.joint, "call", reserve)
    if superseded:
        with pytest.raises(ValueError, match="changed during reservation"):
            launch.reserve(db, preparing, job, "opencode", "token")
    else:
        assert launch.reserve(db, preparing, job, "opencode", "token")
    db.flush()
    db.refresh(preparing)
    meta = dict(preparing.task_meta_json)
    pending = meta.pop("joint", None)
    assert meta == registered
    assert (pending is None) if superseded else pending["pending"]

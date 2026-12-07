from contextlib import asynccontextmanager

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy.orm import sessionmaker

from app.dependencies import get_db
from app.domains.ai.models.ai_job import AiJobChannel, AiJobStatus, SddAiJob
from app.domains.auth.models.user import User, Workspace, WorkspaceMember, WorkspaceRole
from app.domains.auth.services.auth_service import create_access_token
from app.domains.task.models.deletion import TaskDeletionCleanup
from app.domains.task.models.task import SddTask, TaskStatus
from app.domains.task.services.task_records.deletion import ensure_execution_stopped
from app.domains.workspace.routers import workspace


@pytest.fixture
def closed_task(db):
    actor = User(email="owner@example.com", display_name="Owner", hashed_password="x")
    db.add(actor)
    db.flush()
    space = Workspace(name="Workspace", owner_id=actor.id)
    db.add(space)
    db.flush()
    task = SddTask(workspace_id=space.id, creator_id=actor.id, name="Closed task", status=TaskStatus.COMPLETED)
    db.add_all([task, WorkspaceMember(workspace_id=space.id, user_id=actor.id, role=WorkspaceRole.OWNER)])
    db.flush()
    job = SddAiJob(
        workspace_id=space.id,
        task_id=task.id,
        creator_id=actor.id,
        channel=AiJobChannel.TASK_CHAT,
        queue_key=f"TASK_CHAT:{task.id}",
        status=AiJobStatus.INTERRUPTED,
        session_id="retained-session-id",
    )
    db.add(job)
    db.commit()
    return actor, space, task, job


def test_delete_workspace_after_task_interruption_has_settled(db, closed_task, monkeypatch):
    actor, space, task, _ = closed_task
    workspace_id, task_id = space.id, task.id
    factory = sessionmaker(bind=db.bind)

    def database():
        with factory() as session:
            yield session

    @asynccontextmanager
    async def held_lock(_key):
        yield

    monkeypatch.setattr(workspace, "lock_workspace_repo", held_lock)
    monkeypatch.setattr(workspace, "lock_task", held_lock)
    app = FastAPI()
    app.include_router(workspace.router, prefix="/api")
    app.dependency_overrides[get_db] = database
    with TestClient(app, headers={"Authorization": f"Bearer {create_access_token(actor.id)}"}) as client:
        response = client.delete(f"/api/workspaces/{workspace_id}")
    assert response.status_code == 200, response.text
    assert db.get(Workspace, workspace_id, populate_existing=True) is None
    assert db.get(SddTask, task_id, populate_existing=True) is None
    assert db.get(TaskDeletionCleanup, task_id).workspace_id == workspace_id


@pytest.mark.parametrize(
    ("status", "run_token", "hosted_background"),
    [
        (AiJobStatus.INTERRUPTED, "owned-execution", False),
        (AiJobStatus.TERMINATING, None, False),
        (AiJobStatus.ORPHANED, None, False),
        (AiJobStatus.PENDING, None, True),
    ],
)
def test_unsettled_attempt_still_blocks_deletion(db, closed_task, status, run_token, hosted_background):
    _, _, task, job = closed_task
    job.status = status
    job.run_token = run_token
    if hosted_background:
        task.task_meta_json = {"workspace_host": {"strategy": "xfs_reflink"}}
        job.channel = AiJobChannel.BACKGROUND
    db.flush()

    with pytest.raises(ValueError, match="停止"):
        ensure_execution_stopped(db, task.id)

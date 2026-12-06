import json
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy import create_engine
from sqlalchemy.orm import sessionmaker

from app.config import settings
from app.core import workspace_output
from app.database import Base
from app.dependencies import get_db
from app.domains.ai.routers import queue
from app.domains.api_mock.models.api_mock import SddApiMockProject
from app.domains.api_mock.routers import api_mock
from app.domains.auth.models.user import User, Workspace, WorkspaceMember, WorkspaceRole
from app.domains.auth.routers import admin_users, auth
from app.domains.auth.services.auth_service import create_access_token
from app.domains.notification.ws.notification_manager import notification_ws_manager
from app.domains.system_config.routers import system_config
from app.domains.system_config.services import system_config_service as configs
from app.domains.task.models.log import LogType, SddExecutionLog
from app.domains.task.models.task import SddTask
from app.domains.task.routers.task import crud
from app.domains.workflow.models.provision_job import ProvisionJobType
from app.domains.workflow.routers import provision
from app.domains.workflow.services import provision_job_service as jobs
from app.domains.workspace.models.workspace_repository import SddWorkspaceRepository
from app.domains.workspace.routers import workspace
from app.engine.session import frontend as engine_frontend


def client_for(db, actor=None):
    app = FastAPI()
    for module in (admin_users, auth, queue, system_config, crud, provision, workspace, api_mock):
        app.include_router(module.router, prefix="/api")
    factory = sessionmaker(bind=db.bind)

    def database():
        with factory() as session:
            yield session

    app.dependency_overrides[get_db] = database
    headers = {"Authorization": f"Bearer {create_access_token(actor.id)}"} if actor else {}
    return TestClient(app, headers=headers)


def users(db):
    admin = User(email="admin@example.test", display_name="Administrator", hashed_password="x", is_admin=True)
    member = User(email="member@example.test", display_name="Workspace Member", hashed_password="x")
    db.add_all([admin, member])
    db.commit()
    return admin, member


def test_first_email_registrant_has_admin_and_workspace_creation(db):
    with client_for(db) as client:

        def register(email):
            response = client.post(
                "/api/auth/register",
                json={
                    "email": email,
                    "password": "fixture-password",
                    "display_name": "User",
                },
            )
            assert response.status_code == 200, response.text
            return response.json()

        first, second = register("first@example.com"), register("second@example.com")
    assert first["is_admin"] and first["effective_can_create_workspace"]
    assert not first["can_create_workspace"]
    assert not second["is_admin"] and not second["effective_can_create_workspace"]


def test_platform_admin_can_filter_and_update_permissions_with_audit(db, monkeypatch):
    admin, member = users(db)
    db.add(Workspace(name="Owned", owner_id=member.id))
    db.commit()
    captured = []
    monkeypatch.setattr(admin_users, "audit_log", lambda **event: captured.append(event))
    with client_for(db, admin) as admin_client, client_for(db, member) as member_client:
        assert member_client.get("/api/admin/users").status_code == 403
        assert (
            member_client.patch(f"/api/admin/users/{member.id}/permissions", json={"is_admin": True}).status_code == 403
        )
        assert (
            admin_client.patch(f"/api/admin/users/{admin.id}/permissions", json={"is_admin": False}).status_code == 400
        )
        page = admin_client.get(
            "/api/admin/users", params={"keyword": "workSPACE", "filter": "member", "page_size": 1}
        ).json()
        assert page["total"] == 1
        assert page["summary"] == {"total_users": 2, "admin_count": 1, "workspace_creator_count": 0}
        assert page["items"][0]["owned_workspace_count"] == 1
        assert "hashed_password" not in page["items"][0]

        response = admin_client.patch(f"/api/admin/users/{member.id}/permissions", json={"can_create_workspace": True})
        assert response.status_code == 200
        assert response.json()["can_create_workspace"] is True
        assert captured == [
            {
                "action": "update_user_platform_permissions",
                "outcome": "success",
                "resource_type": "user",
                "resource_id": member.id,
                "user_id": admin.id,
                "before": {"is_admin": False, "can_create_workspace": False},
                "after": {"is_admin": False, "can_create_workspace": True},
            }
        ]
        assert not member_client.get("/api/auth/me").json()["effective_can_create_workspace"]
        assert (
            admin_client.put(
                "/api/system-configs/workspace_create_policy", json={"value": "authorized_users"}
            ).status_code
            == 200
        )
        assert member_client.get("/api/auth/me").json()["effective_can_create_workspace"]
        assert (
            admin_client.put("/api/system-configs/workspace_create_policy", json={"value": "everyone"}).status_code
            == 400
        )


def test_concurrent_admin_demotions_leave_one_admin(tmp_path):
    engine = create_engine(f"sqlite:///{(tmp_path / 'admins.sqlite').as_posix()}")
    try:
        Base.metadata.create_all(engine)
        factory = sessionmaker(bind=engine)
        with factory() as db:
            first, second = users(db)
            second.is_admin = True
            db.commit()
            first_id, second_id = first.id, second.id
            clients = [(client_for(db, first), second_id), (client_for(db, second), first_id)]

        def demote(entry):
            client, target = entry
            with client:
                return client.patch(f"/api/admin/users/{target}/permissions", json={"is_admin": False}).status_code

        with ThreadPoolExecutor(max_workers=2) as pool:
            assert sorted(pool.map(demote, clients)) == [200, 403]
        with factory() as db:
            assert db.query(User).filter_by(is_admin=True).count() == 1
    finally:
        engine.dispose()


@pytest.mark.asyncio
@pytest.mark.parametrize(("is_admin", "location"), [(False, "SERVER"), (True, "SERVER"), (False, "LOCAL")])
async def test_job_preview_uses_task_path_visibility(db, monkeypatch, is_admin, location):
    admin, member = users(db)
    actor = admin if is_admin else member
    workspace_row = Workspace(name="Workspace", owner_id=actor.id)
    db.add(workspace_row)
    db.flush()
    task = SddTask(workspace_id=workspace_row.id, creator_id=actor.id, name="Task", execution_location=location)
    db.add(task)
    db.commit()
    monkeypatch.setattr(engine_frontend, "SessionLocal", sessionmaker(bind=db.bind))
    monkeypatch.setattr(engine_frontend.ws_manager, "send_message_to_room", AsyncMock())
    notify = AsyncMock()
    monkeypatch.setattr(notification_ws_manager, "send_message_to_user", notify)
    frontend = engine_frontend.FrontendFeed(SimpleNamespace(task_id=task.id, user_id=actor.id, current_job_id="job"))
    generation, frontend.include_runtime_paths = frontend.load_session_context_sync()
    assert generation == task.session_generation
    await frontend.push("tool_result", {"output": "Reading /srv/workspace/app.py"})
    output = notify.await_args.args[1]["payload"]["output"]
    assert ("/srv/workspace/app.py" in output) == (is_admin or location == "LOCAL")


def test_server_paths_are_private_and_local_task_paths_remain_visible(db, tmp_path, monkeypatch):
    admin, member = users(db)
    root = str(tmp_path / "private-server")
    config_key = configs.CONFIG_WORKSPACE_ROOT_DIR
    configs.set_config_value(db, config_key, root)
    monkeypatch.setattr(settings, "WORKSPACE_HOST_MODE", "inproc")
    from app.workspace_host import client as workspace_host

    monkeypatch.setattr(workspace_host, "enabled", lambda: False)
    ws = Workspace(name="Restricted", owner_id=member.id, project_path=f"{root}/workspace")
    db.add(ws)
    db.flush()
    db.add_all(
        [WorkspaceMember(workspace_id=ws.id, user_id=user.id, role=WorkspaceRole.OWNER) for user in (admin, member)]
    )
    db.add(
        SddWorkspaceRepository(
            workspace_id=ws.id,
            repo_name="Source",
            branch_name="main",
            repo_slug="source",
            repo_url="https://example.test/source.git",
            base_dir=f"{root}/workspace/source",
            error_message=f"Could not read '{root}/workspace/source'",
        )
    )
    server_task = SddTask(
        workspace_id=ws.id,
        creator_id=member.id,
        name="Server task",
        project_path=f"{root}/task",
        spec_doc_path=f"{root}/task/spec.pdf",
        git_repo_url="https://example.test/source.git",
        task_meta_json={"workspace_host": {"data_root": root}},
    )
    local_task = SddTask(
        workspace_id=ws.id,
        creator_id=member.id,
        name="Local task",
        execution_location="LOCAL",
        project_path="D:/developer/local-task",
    )
    db.add_all([server_task, local_task])
    db.flush()
    mock_path = f"{root}/temporary-mock"
    db.add(
        SddApiMockProject(
            workspace_id=ws.id,
            task_id=server_task.id,
            creator_id=member.id,
            temp_workspace_path=mock_path,
        )
    )
    db.add(
        SddExecutionLog(
            workspace_id=ws.id,
            task_id=server_task.id,
            creator_id=member.id,
            log_type=LogType.STDERR,
            content=json.dumps(
                {"content": f"Could not open {root}/task", "url": "/api/file/123", "rel_path": "src/app.py"}
            ),
        )
    )
    db.commit()
    job = jobs.create_job(
        db,
        job_type=ProvisionJobType.CREATE_WORKSPACE,
        creator_id=member.id,
        context_json={"name": ws.name, "project_path": ws.project_path},
        message=f"Preparing '{root}/workspace'",
    )
    job.execution.result_json = {"repositories": [{"base_dir": f"{root}/workspace/source"}]}
    db.commit()
    monkeypatch.setattr(
        workspace_output, "load", lambda _: {"revision": "1", "lines": [f"Cloning into '{root}/workspace'"]}
    )
    ws_url = f"/api/workspaces/{ws.id}"
    server_url = f"{ws_url}/tasks/{server_task.id}"
    local_url = f"{ws_url}/tasks/{local_task.id}"
    with client_for(db, admin) as a, client_for(db, member) as b:
        assert a.get("/api/system-configs").json()["workspace_root_dir"] == root
        public_config = b.get("/api/system-configs").json()
        assert "workspace_root_dir" not in public_config and public_config["workspace_root_configured"]

        admin_ws, member_ws = a.get(ws_url).json(), b.get(ws_url).json()
        assert admin_ws["project_path"] == ws.project_path and admin_ws["repositories"][0]["base_dir"]
        assert member_ws["project_path"] is None and member_ws["repositories"][0]["base_dir"] is None
        assert member_ws["repositories"][0]["repo_url"] == "https://example.test/source.git"
        assert "private-server" not in b.get("/api/workspaces").text
        for endpoint in (
            server_url,
            server_url + "/details",
            server_url + "/export",
            server_url + "/history",
            f"{ws_url}/tasks",
        ):
            response = b.get(endpoint)
            assert response.status_code == 200, response.text
            assert "private-server" not in response.text
        assert b.get(server_url).json()["spec_doc_path"] == "spec.pdf"
        assert b.get(server_url + "/details").json()["repositories"][0]["rel_path"] == "."
        assert a.get(server_url + "/details").json()["project_path"] == server_task.project_path
        assert b.get(local_url).json()["project_path"] == local_task.project_path
        assert b.get(local_url + "/export").json()["project_path"] == local_task.project_path
        terminal = json.loads(b.get(server_url + "/history").json()["logs"][0]["content"])
        assert terminal == {"content": "Could not open <workspace>", "url": "/api/file/123", "rel_path": "src/app.py"}

        mock_url = f"{ws_url}/api-mock/projects/{server_task.id}"
        assert a.get(mock_url).json()["temp_workspace_path"] == mock_path
        assert b.get(mock_url).json()["temp_workspace_path"] is None

        receipt = b.get(f"/api/provision-jobs/{job.id}").json()
        assert "project_path" not in receipt["context_json"]
        assert "base_dir" not in receipt["result_json"]["repositories"][0]
        assert "private-server" not in receipt["message"]
        output = f"/api/queue/jobs/provision/{job.id}/output"
        assert b.get(output).status_code == 403
        # The queue's ownership check still applies to administrators.
        admin_job = jobs.create_job(db, job_type=ProvisionJobType.CREATE_WORKSPACE, creator_id=admin.id)
        assert "private-server" in a.get(f"/api/queue/jobs/provision/{admin_job.id}/output").json()["lines"][0]

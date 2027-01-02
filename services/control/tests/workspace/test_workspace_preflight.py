"""Workspace creation policy through HTTP and during provisioning."""

from concurrent.futures import ThreadPoolExecutor
from datetime import date, datetime, timezone
from pathlib import PurePosixPath, PureWindowsPath

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy import create_engine
from sqlalchemy.orm import sessionmaker

from app.config import settings
from app.database import Base
from app.dependencies import get_db
from app.domains.auth.models.user import User, Workspace
from app.domains.auth.services.auth_service import create_access_token
from app.domains.system_config.services import system_config_service as config
from app.domains.task.services.git_worktree_service import GitWorktreeError, init_git_repository
from app.domains.workflow.models.provision_job import ProvisionJob
from app.domains.workflow.services import provision_job_service as jobs
from app.domains.workflow.services.workspace_files import WorkspaceFiles
from app.domains.workspace.routers import workspace
from app.domains.workspace.services import workspace_creation as creation
from app.workspace_node import client as workspace_host
from app.workspace_node.health import AgentHealthStatus, NodeHealthSnapshot, health_monitor
from app.workspace_node.registry import ExecutionNodeConfig, registry


def register_hosted_node(node_id, profile):
    config = ExecutionNodeConfig(
        id=f"id-{node_id}",
        node_id=node_id,
        display_name=f"Node {node_id}",
        description="",
        storage_strategy=profile["strategy"],
        status="enabled",
        workspace_agent_url="http://node.test:7000",
        workspace_agent_token="token",
        workspace_agent_timeout_seconds=30.0,
        agent_endpoints={"opencode": {"url": "http://node.test:4097", "username": "opencode", "password": ""}},
        max_workspaces=10,
        max_concurrent_sessions=4,
        data_root=profile["data_root"],
        path_style=profile["path_style"],
        agent_address_generations={"opencode": 1},
        revision=1,
    )
    registry.register(config)
    now = datetime.now(timezone.utc).isoformat()
    health_monitor.record_snapshot(
        NodeHealthSnapshot(
            node_id=node_id,
            health_status="healthy",
            workspace_agent_ok=True,
            agents={"opencode": AgentHealthStatus(ok=True)},
            latency_ms=1,
            identity={
                "node_id": node_id,
                "strategy": profile["strategy"],
                "data_root": profile["data_root"],
                "path_style": profile["path_style"],
            },
            last_checked_at=now,
            last_healthy_at=now,
        )
    )
    return config


@pytest.fixture(autouse=True)
def local_node(monkeypatch):
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_URL", "")
    monkeypatch.setattr(settings, "WORKSPACE_STORAGE_STRATEGY", "worktree")
    monkeypatch.setattr(settings, "WORKSPACE_ROOT_DIR", "")
    monkeypatch.setattr(settings, "WORKSPACE_HIBERNATE_ENABLED", False)
    monkeypatch.setattr(jobs, "schedule_job", lambda _: None)


def seed_user(db, *, is_admin=False, can_create_workspace=False):
    actor = User(
        email=f"actor-{db.query(User).count()}@example.test",
        hashed_password="fixture",
        display_name="Workspace actor",
        is_admin=is_admin,
        can_create_workspace=can_create_workspace,
    )
    db.add(actor)
    db.commit()
    return actor


def make_client(factory, actor):
    app = FastAPI()
    app.include_router(workspace.router, prefix="/api")

    def database():
        with factory() as session:
            yield session

    app.dependency_overrides[get_db] = database
    return TestClient(app, headers={"Authorization": f"Bearer {create_access_token(actor.id)}"})


def payload(name):
    return {"name": name, "project_name": "Team", "product_name": "Product", "repositories": []}


@pytest.mark.parametrize(
    ("is_admin", "grant", "policy", "allowed"),
    [
        (True, False, "admin_only", True),
        (False, True, "admin_only", False),
        (False, False, "admin_only", False),
        (True, False, "authorized_users", True),
        (False, True, "authorized_users", True),
        (False, False, "authorized_users", False),
    ],
)
def test_workspace_creation_permission(db, tmp_path, is_admin, grant, policy, allowed):
    actor = seed_user(db, is_admin=is_admin, can_create_workspace=grant)
    config.set_config_value(db, config.CONFIG_WORKSPACE_ROOT_DIR, str(tmp_path))
    if policy != "admin_only":
        config.set_config_value(db, config.CONFIG_WORKSPACE_CREATE_POLICY, policy)
    with make_client(sessionmaker(bind=db.bind), actor) as client:
        preview = client.post("/api/workspaces/preflight", json={"name": "Demo"})
        submission = client.post("/api/workspaces", json=payload("Demo"))
    assert preview.status_code == (200 if allowed else 403), preview.text
    assert submission.status_code == (202 if allowed else 403), submission.text
    if allowed:
        expected = str(tmp_path / "workspace" / "Demo") if is_admin else None
        assert preview.json()["resolved_project_path"] == expected
        assert ("path_auto_suffixed" in preview.json()) == is_admin


def test_workspace_creation_requires_root(db):
    actor = seed_user(db, is_admin=True)
    with make_client(sessionmaker(bind=db.bind), actor) as client:
        for route in ("", "/preflight"):
            response = client.post("/api/workspaces" + route, json=payload("Demo"))
            assert response.status_code == 400
            assert response.json() == {
                "code": "WORKSPACE_ROOT_DIR_NOT_CONFIGURED",
                "detail": "请管理员先配置工作区根目录",
            }


def test_active_reservations_block_duplicate_names_and_ignore_input_path(db, tmp_path):
    actor = seed_user(db, is_admin=True)
    config.set_config_value(db, config.CONFIG_WORKSPACE_ROOT_DIR, str(tmp_path))
    with make_client(sessionmaker(bind=db.bind), actor) as client:
        first = client.post("/api/workspaces", json={**payload(" Demo "), "project_path": "G:/untrusted/root"})
        assert first.status_code == 202, first.text
        path = db.get(ProvisionJob, first.json()["job_id"]).context_json["project_path"]
        assert path == str(tmp_path / "workspace" / "Demo")
        preview = client.post("/api/workspaces/preflight", json={"name": "demo"}).json()
        assert preview["name_blocked"] and preview["name_conflict"]
        duplicate = client.post("/api/workspaces", json=payload("DEMO"))
        assert duplicate.status_code == 409
        assert duplicate.json()["code"] == "WORKSPACE_NAME_DUPLICATE"


def test_duplicate_names_allocate_daily_sequences_and_recheck_disk_in_worker(db, tmp_path, monkeypatch):
    actor = seed_user(db, is_admin=True)
    config.set_config_value(db, config.CONFIG_WORKSPACE_ROOT_DIR, str(tmp_path))
    config.set_config_value(db, config.CONFIG_WORKSPACE_ALLOW_DUPLICATE_NAME, "true")
    factory = sessionmaker(bind=db.bind)
    monkeypatch.setattr(jobs, "SessionLocal", factory)
    day = date.today().strftime("%Y%m%d")
    with make_client(factory, actor) as client:
        records = []
        for suffix in ("", f"-{day}-2", f"-{day}-3"):
            response = client.post("/api/workspaces", json=payload("demo"))
            assert response.status_code == 202, response.text
            job = db.get(ProvisionJob, response.json()["job_id"])
            path = tmp_path / "workspace" / f"demo{suffix}"
            assert job.context_json["project_path"] == str(path)
            records.append((job.id, dict(job.context_json), path))
        job_id, context, occupied = records[0]
        occupied.mkdir(parents=True)
        created = jobs._create_workspace_sync(job_id=job_id, creator_id=actor.id, context=context)
        assert created["project_path"] == str(tmp_path / "workspace" / f"demo-{day}-4")
        assert occupied.is_dir()


def test_worker_rechecks_revoked_creation_permission(db, tmp_path, monkeypatch):
    actor = seed_user(db, can_create_workspace=True)
    config.set_config_value(db, config.CONFIG_WORKSPACE_ROOT_DIR, str(tmp_path))
    config.set_config_value(db, config.CONFIG_WORKSPACE_CREATE_POLICY, "authorized_users")
    factory = sessionmaker(bind=db.bind)
    monkeypatch.setattr(jobs, "SessionLocal", factory)
    with make_client(factory, actor) as client:
        response = client.post("/api/workspaces", json=payload("Demo"))
    assert response.status_code == 202
    job = db.get(ProvisionJob, response.json()["job_id"])
    actor.can_create_workspace = False
    db.commit()
    with pytest.raises(GitWorktreeError) as error:
        jobs._create_workspace_sync(job_id=job.id, creator_id=actor.id, context=job.context_json)
    assert (error.value.status_code, error.value.code) == (403, "WORKSPACE_CREATE_FORBIDDEN")
    assert db.query(Workspace).count() == 0


def test_repo_free_workspace_initializes_its_own_git_directory(tmp_path):
    init_git_repository(str(tmp_path))
    destination = tmp_path / "workspace" / "nested"
    WorkspaceFiles(str(destination), "workspace-1", exclusive=True).prepare_unbound(None)
    assert (destination / ".git").is_dir()


def test_managed_path_name_fits_remaining_path_budget(db, monkeypatch):
    actor = seed_user(db, is_admin=True)
    base = "/" + "/".join(["data" * 30] * 3) + "/" + "sub" * 35
    profile = {"node_id": "node", "strategy": "worktree", "path_style": "posix", "data_root": base}
    register_hosted_node("node", profile)
    monkeypatch.setattr(workspace_host, "call", lambda _action, **args: args["names"][:1])
    result = creation.plan_workspace_creation(db, actor, "workspace" * 20, preflight=True)
    path = PurePosixPath(result["resolved_project_path"])
    assert len(str(path)) <= 500
    assert path.name.endswith("-2") and result["path_auto_suffixed"]


@pytest.mark.parametrize(
    ("strategy", "path_style", "base"),
    [
        ("worktree", "windows", "D:/workspace-agent"),
        ("worktree", "posix", "/srv/node"),
        ("xfs_reflink", "posix", "/mnt/xfs/node"),
    ],
)
def test_hosted_path_allocation_batches_candidate_names(db, monkeypatch, strategy, path_style, base):
    actor = seed_user(db, is_admin=True)
    profile = {"node_id": "node", "strategy": strategy, "path_style": path_style, "data_root": base}
    register_hosted_node("node", profile)
    observations = []

    def existing_dirs(action, **args):
        assert action == "workspace.existing_dirs"
        assert args["profile"] == profile
        observations.append(args["names"])
        return ["财务-分析"]

    def no_local_paths(*_args):
        pytest.fail("The API must leave node directory access to workspace_host")

    monkeypatch.setattr(workspace_host, "call", existing_dirs)
    monkeypatch.setattr(creation, "Path", no_local_paths)
    result = creation.plan_workspace_creation(db, actor, "财务/分析", preflight=True)
    typ = PureWindowsPath if path_style == "windows" else PurePosixPath
    day = date.today().strftime("%Y%m%d")
    assert result["resolved_project_path"] == typ(base, "workspaces", f"财务-分析-{day}-2").as_posix()
    assert result["path_auto_suffixed"] is True
    assert len(observations) == 1


def test_concurrent_same_name_submissions_have_one_reservation(tmp_path):
    engine = create_engine(f"sqlite:///{(tmp_path / 'concurrent.sqlite').as_posix()}")
    try:
        Base.metadata.create_all(engine)
        factory = sessionmaker(bind=engine)
        with factory() as db:
            actor = seed_user(db, is_admin=True)
            config.set_config_value(db, config.CONFIG_WORKSPACE_ROOT_DIR, str(tmp_path))
            headers = make_client(factory, actor)
        with headers as client, ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(lambda _: client.post("/api/workspaces", json=payload("Concurrent")), range(2)))
        assert sorted(r.status_code for r in results) == [202, 409]
        with factory() as db:
            assert db.query(ProvisionJob).count() == 1
    finally:
        engine.dispose()

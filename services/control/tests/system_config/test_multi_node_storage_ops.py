"""Multi-node background maintenance, deletion isolation and admin storage APIs."""

import asyncio
import json
import threading
import time
import uuid
from datetime import datetime, timedelta
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy.orm import sessionmaker

from app.config import settings
from app.core import distributed_lock as dl
from app.core.source_validation import repo_key
from app.dependencies import get_current_user
from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.asset.models.asset import AssetVersion
from app.domains.auth.models.user import User, Workspace
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.system_config.routers import admin_storage
from app.domains.system_config.services import admin_storage_service as storage
from app.domains.task.models.deletion import TaskDeletionCleanup
from app.domains.task.models.task import Task, TaskStatus
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.task.services.task_records import deletion
from app.domains.workspace.models.workspace_repository import WorkspaceRepository, WorkspaceRepositoryState
from app.workspace_node import maintenance
from app.workspace_node.agent_endpoints import encrypt_agent_endpoints
from app.workspace_node.health import AgentHealthStatus, NodeHealthSnapshot, health_monitor
from app.workspace_node.registry import (
    ExecutionNodeConfig,
    decrypt_secret,
    encrypt_secret,
    registry,
)
from tests.ai.jobs.ai_job_test_utils import patch_ai_job_db
from tests.lock_fakes import TestLockProvider


def _profile(node_id, *, strategy="worktree", data_root=None):
    return {
        "node_id": node_id,
        "strategy": strategy,
        "data_root": data_root or f"/data/{node_id}",
        "path_style": "posix",
    }


def add_node(
    db,
    node_id,
    *,
    status="enabled",
    strategy="worktree",
    data_root=None,
    max_sessions=4,
    timeout=0.05,
    address_generation=1,
):
    data_root = data_root or f"/data/{node_id}"
    endpoints = {
        "opencode": {
            "url": f"http://{node_id}.test:4097",
            "username": "opencode",
            "password": f"password-{node_id}",
        }
    }
    generations = {"opencode": address_generation}
    row = db.query(ExecutionNode).filter_by(node_id=node_id).first()
    if row is None:
        row = ExecutionNode(
            id=str(uuid.uuid4()),
            node_id=node_id,
            display_name=f"Node {node_id}",
            description="",
            storage_strategy=strategy,
            status=status,
            workspace_agent_url=f"http://{node_id}.test:7000",
            workspace_agent_token_encrypted=encrypt_secret(f"token-{node_id}"),
            workspace_agent_timeout_seconds=timeout,
            agent_endpoints_encrypted=encrypt_agent_endpoints(endpoints),
            agent_address_generations=generations,
            max_workspaces=10,
            max_concurrent_sessions=max_sessions,
            data_root=data_root,
            path_style="posix",
            revision=1,
        )
        db.add(row)
        db.commit()
    config = ExecutionNodeConfig(
        id=row.id,
        node_id=node_id,
        display_name=row.display_name,
        description=row.description,
        storage_strategy=row.storage_strategy,
        status=row.status,
        workspace_agent_url=row.workspace_agent_url,
        workspace_agent_token=decrypt_secret(row.workspace_agent_token_encrypted),
        workspace_agent_timeout_seconds=row.workspace_agent_timeout_seconds,
        max_workspaces=row.max_workspaces,
        max_concurrent_sessions=row.max_concurrent_sessions,
        data_root=row.data_root,
        path_style=row.path_style,
        revision=row.revision,
        agent_endpoints=endpoints,
        agent_address_generations=generations,
    )
    registry.register(config)
    return config, row


def add_workspace(db, user, node_id=None, *, name=None, strategy="worktree", repo_url=None):
    suffix = uuid.uuid4().hex[:8]
    host = _profile(node_id, strategy=strategy) if node_id else None
    workspace = Workspace(
        id=str(uuid.uuid4()),
        name=name or f"ws-{suffix}",
        owner_id=user.id,
        workspace_host=host,
        project_path=f"{host['data_root']}/workspaces/{suffix}" if host else f"/tmp/workspaces/{suffix}",
        git_repo_url=repo_url,
    )
    db.add(workspace)
    db.flush()
    return workspace


def add_user(db):
    user = User(
        id=str(uuid.uuid4()),
        email=f"storage-{uuid.uuid4().hex[:8]}@test.local",
        hashed_password="x",
        display_name="Storage User",
    )
    db.add(user)
    db.flush()
    return user


def add_task(db, user, workspace, task_id, status=TaskStatus.COMPLETED, backend="opencode"):
    task = Task(
        id=task_id,
        workspace_id=workspace.id,
        creator_id=user.id,
        name=f"Task {task_id}",
        project_path=f"{workspace.project_path}/tasks/{task_id}",
        status=status,
        agent_backend=backend,
        task_meta_json={"workspace_host": workspace.workspace_host} if workspace.workspace_host else {},
    )
    db.add(task)
    db.flush()
    return task


def snapshot(
    node_id,
    health_status,
    *,
    capacity=None,
    workspace_agent_ok=None,
    opencode_ok=None,
    workspace_agent_error_code=None,
):
    now = datetime.utcnow().isoformat()
    agent_ok = health_status in {"healthy", "degraded"} if workspace_agent_ok is None else workspace_agent_ok
    oc_ok = health_status == "healthy" if opencode_ok is None else opencode_ok
    if workspace_agent_error_code is None and health_status == "unhealthy":
        workspace_agent_error_code = "WORKSPACE_AGENT_UNREACHABLE"
    return NodeHealthSnapshot(
        node_id=node_id,
        health_status=health_status,
        workspace_agent_ok=agent_ok,
        workspace_agent_error_code=workspace_agent_error_code,
        agents={
            "opencode": AgentHealthStatus(
                ok=oc_ok,
                error_code=None if oc_ok else "OPENCODE_UNREACHABLE",
            )
        },
        capacity=capacity,
        last_checked_at=now,
        last_healthy_at=now if health_status == "healthy" else None,
    )


@pytest.fixture
def patched_db(db, monkeypatch):
    factory = sessionmaker(bind=db.get_bind(), expire_on_commit=False, autoflush=False)
    patch_ai_job_db(monkeypatch, factory)
    return factory


def make_config(node_id, *, timeout=0.05):
    return ExecutionNodeConfig(
        id=f"id-{node_id}",
        node_id=node_id,
        display_name=f"Node {node_id}",
        description="",
        storage_strategy="worktree",
        status="enabled",
        workspace_agent_url=f"http://{node_id}.test:7000",
        workspace_agent_token=f"token-{node_id}",
        workspace_agent_timeout_seconds=timeout,
        max_workspaces=10,
        max_concurrent_sessions=4,
        data_root=f"/data/{node_id}",
        path_style="posix",
        revision=1,
        agent_endpoints={
            "opencode": {
                "url": f"http://{node_id}.test:4097",
                "username": "opencode",
                "password": "",
            }
        },
        agent_address_generations={"opencode": 1},
    )


@pytest.mark.asyncio
async def test_maintenance_node_timeout_backoff_and_worker_isolation(monkeypatch):
    config_a = make_config("node-a", timeout=0.05)
    config_b = make_config("node-b", timeout=0.05)
    monkeypatch.setattr(maintenance, "NODE_ROUND_TIMEOUT_SECONDS", 0.05)
    calls = []

    async def fake_round(config, state):
        calls.append(config.node_id)
        if config.node_id == "node-a":
            await asyncio.sleep(5)

    monkeypatch.setattr(maintenance, "_maintain_node_once", fake_round)
    state_a = maintenance._NodeMaintenanceState()
    state_b = maintenance._NodeMaintenanceState()
    result_a, result_b = await asyncio.gather(
        maintenance._run_node_guarded(config_a, state_a),
        maintenance._run_node_guarded(config_b, state_b),
    )
    assert result_b is True and result_a is False
    assert set(calls) == {"node-a", "node-b"}
    assert state_a.failures == 1 and state_a.backoff_until > datetime.utcnow()
    assert state_b.failures == 0

    calls.clear()
    assert await maintenance._run_node_guarded(config_a, state_a) is False
    assert calls == []
    state_b.failures = 2
    state_b.backoff_until = datetime.utcnow() - timedelta(seconds=1)
    assert await maintenance._run_node_guarded(config_b, state_b) is True
    assert state_b.failures == 0 and state_b.backoff_until == datetime.min

    registry.clear()
    registry.register(config_a)
    registry.register(config_b)
    calls.clear()
    worker_calls = []

    async def worker_round(config, state):
        worker_calls.append(config.node_id)
        if config.node_id == "node-a":
            await asyncio.sleep(5)

    monkeypatch.setattr(maintenance, "_maintain_node_once", worker_round)
    monkeypatch.setattr(settings, "WORKSPACE_MAINTENANCE_INTERVAL_SECONDS", 0.02)
    worker = asyncio.create_task(maintenance.run_worker())
    try:
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            if worker_calls.count("node-b") >= 2:
                break
            await asyncio.sleep(0.01)
        assert worker_calls.count("node-b") >= 2
    finally:
        worker.cancel()
        await asyncio.gather(worker, return_exceptions=True)


@pytest.mark.asyncio
async def test_collect_node_references_scopes_urls_assets_and_pins(db, monkeypatch, patched_db):
    add_node(db, "node-a")
    add_node(db, "node-b")
    user = add_user(db)
    url_a = "https://git.example/team/repo-a.git"
    url_b = "https://git.example/team/repo-b.git"
    ws_a = add_workspace(db, user, "node-a", repo_url=url_a)
    ws_b = add_workspace(db, user, "node-b", repo_url=url_b)
    db.add_all(
        [
            WorkspaceRepository(
                workspace_id=ws_a.id,
                repo_url=url_a,
                repo_name="repo-a",
                repo_slug="repo-a",
                branch_name="main",
                base_commit_sha="a" * 40,
                state=WorkspaceRepositoryState.READY,
            ),
            WorkspaceRepository(
                workspace_id=ws_b.id,
                repo_url=url_b,
                repo_name="repo-b",
                repo_slug="repo-b",
                branch_name="main",
                base_commit_sha="b" * 40,
                state=WorkspaceRepositoryState.READY,
            ),
            AssetVersion(
                asset_id=str(uuid.uuid4()),
                version_no=1,
                original_path="workspace-asset://node-a/task/asset/v1/spec.md",
                created_by=user.id,
            ),
            AssetVersion(
                asset_id=str(uuid.uuid4()),
                version_no=1,
                original_path="workspace-asset://node-b/task/asset/v1/spec.md",
                created_by=user.id,
            ),
        ]
    )
    db.commit()
    calls = []

    def fake_call(name, **kwargs):
        calls.append((name, kwargs))
        return {}

    monkeypatch.setattr(maintenance.client, "call", fake_call)
    await maintenance.collect_node_references("node-b")
    assert len(calls) == 1
    name, kwargs = calls[0]
    assert name == "node.collect"
    assert kwargs["node_id"] == "node-b"
    assert kwargs["bound_urls"] == [url_b]
    assert kwargs["asset_refs"] == ["workspace-asset://node-b/task/asset/v1/spec.md"]
    assert kwargs["repo_pins"] == {repo_key(url_b): ["b" * 40]}
    urls, assets, pins = maintenance._node_references(db, "node-a", "worktree")
    assert urls == [url_a]
    assert assets == ["workspace-asset://node-a/task/asset/v1/spec.md"]
    assert pins == {repo_key(url_a): ["a" * 40]}
    assert kwargs["references_at"] > 0
    assert ws_a.id and ws_b.id


@pytest.mark.asyncio
async def test_deletion_worker_isolates_failed_node_backoff_and_fair_batches(db, monkeypatch, patched_db):
    deletion._node_cleanup_state.clear()
    monkeypatch.setattr(deletion, "RELEASE_HOST_TIMEOUT_SECONDS", 0.05)
    now = datetime.utcnow()
    for index in range(25):
        db.add(
            TaskDeletionCleanup(
                task_id=f"a-{index:02d}",
                workspace_id="ws-a",
                resource_profile={"workspace_host": _profile("node-a")},
                retry_at=now - timedelta(seconds=1),
            )
        )
    db.add(
        TaskDeletionCleanup(
            task_id="b-00",
            workspace_id="ws-b",
            resource_profile={"workspace_host": _profile("node-b")},
            retry_at=now - timedelta(seconds=1),
        )
    )
    db.commit()
    pending = deletion._pending(db)
    assert len(pending) == 20 and "b-00" in pending

    deletion._node_cleanup_state["node:node-a"] = {"failures": 1, "backoff_until": time.monotonic() + 60}
    assert deletion._pending(db) == ["b-00"]
    deletion._node_cleanup_state.clear()

    released = []

    def fake_release(task_id, workspace_id, profile):
        node_id = profile["workspace_host"]["node_id"]
        released.append((task_id, node_id))
        if node_id == "node-a":
            time.sleep(0.2)

    monkeypatch.setattr(deletion, "_release_host", fake_release)
    monkeypatch.setattr(deletion, "_cleanup_files", lambda workspace_id, task_id: None)
    worker = asyncio.create_task(deletion.run_worker())
    try:
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            db.expire_all()
            row_b = db.query(TaskDeletionCleanup).filter_by(task_id="b-00").first()
            if row_b is None and deletion._node_cleanup_state.get("node:node-a", {}).get("failures", 0) >= 1:
                break
            await asyncio.sleep(0.02)
        assert db.query(TaskDeletionCleanup).filter_by(task_id="b-00").first() is None
        state_a = deletion._node_cleanup_state.get("node:node-a")
        assert state_a and state_a["failures"] >= 1 and state_a["backoff_until"] > time.monotonic()
        db.expire_all()
        remaining_a = db.query(TaskDeletionCleanup).filter_by(task_id="a-00").one()
        assert remaining_a.retry_at > datetime.utcnow()
        assert any(node_id == "node-b" for _task_id, node_id in released)
        assert any(node_id == "node-a" for _task_id, node_id in released)
        assert deletion._pending(db) == []
    finally:
        worker.cancel()
        await asyncio.gather(worker, return_exceptions=True)
        deletion._node_cleanup_state.clear()


@pytest.mark.asyncio
async def test_admin_storage_overview_multi_node_selection_enrichment_and_unreachable(db, monkeypatch, patched_db):
    add_node(db, "node-a", max_sessions=2)
    add_node(db, "node-b", max_sessions=2)
    health_monitor.record_snapshot(snapshot("node-a", "unhealthy", capacity={"total": 2000, "used": 500, "free": 1500}))
    health_monitor.record_snapshot(snapshot("node-b", "healthy", capacity={"total": 1000, "used": 100, "free": 900}))
    user = add_user(db)
    ws_a = add_workspace(db, user, "node-a", repo_url="https://git.example/team/repo-a.git")
    ws_b = add_workspace(db, user, "node-b", repo_url="https://git.example/team/repo-b.git")
    task_foreign = add_task(db, user, ws_a, "foreign-task")
    task_b = add_task(db, user, ws_b, "selected-task")
    job_b = AiJob(
        id=str(uuid.uuid4()),
        workspace_id=ws_b.id,
        task_id=task_b.id,
        channel=AiJobChannel.TASK_CHAT,
        queue_key=f"TASK_CHAT:{task_b.id}",
        status=AiJobStatus.RUNNING,
        process_execution_kind="REMOTE_SESSION",
        creator_id=user.id,
    )
    db.add(job_b)
    db.commit()
    node_stats_calls = []
    stats_result = {
        "strategy": "worktree",
        "data_root": "/data/node-b",
        "capacity": {
            "total_bytes": 4000,
            "used_bytes": 3000,
            "free_bytes": 1000,
            "used_percent": 75.0,
        },
        "usage": {"status": "ready", "scanned_at": 123, "retry_after_seconds": 60},
        "tasks": {"total": 1, "hot": 1},
        "hot_tasks": [{"task_id": task_b.id, "cold_phase": "HOT"}],
        "hibernate_retries": [{"task_id": task_foreign.id, "retry_count": 1}],
        "top_tasks": [],
        "repositories": [{"repo_key": repo_key(ws_b.git_repo_url), "bytes": 100}],
    }

    def fake_call(name, **kwargs):
        assert name == "node.stats"
        node_stats_calls.append((kwargs["node_id"], kwargs["refresh_usage"]))
        return {**stats_result, "node_id": kwargs["node_id"]}

    monkeypatch.setattr(storage.client, "call", fake_call)
    monkeypatch.setattr(
        storage,
        "_local_stats",
        lambda refresh_usage: {"usage": {"status": "ready", "scanned_at": 1, "retry_after_seconds": 60}},
    )
    result = await storage.overview(False)
    assert result["selected_node_id"] == "node-b"
    assert result["storage_strategy"] == "worktree"
    assert result["host_mode"] == "agent" and result["automatic_hibernation"] is settings.WORKSPACE_HIBERNATE_ENABLED
    assert node_stats_calls == [("node-b", False)]
    assert result["node"]["status"] == "online" and result["node"]["node_id"] == "node-b"
    assert {item["node_id"] for item in result["nodes"]} == {"node-a", "node-b"}
    required = {
        "node_id",
        "display_name",
        "storage_strategy",
        "status",
        "health_status",
        "online",
        "workspace_count",
        "pending_workspace_count",
        "max_workspaces",
        "active_sessions",
        "max_concurrent_sessions",
        "hot_task_count",
        "disk_used_ratio",
        "disk_total_bytes",
        "disk_used_bytes",
        "disk_free_bytes",
        "heat_score",
        "heat_level",
        "error_code",
    }
    cards = {item["node_id"]: item for item in result["nodes"]}
    assert set(cards["node-a"]) == set(cards["node-b"]) == required
    assert cards["node-a"]["online"] is False and cards["node-a"]["error_code"] == "WORKSPACE_AGENT_UNREACHABLE"
    assert cards["node-a"]["disk_total_bytes"] == 2000 and cards["node-a"]["disk_used_bytes"] == 500
    assert cards["node-b"]["online"] is True and cards["node-b"]["active_sessions"] == 1
    assert cards["node-b"]["hot_task_count"] == 1
    assert cards["node-b"]["disk_total_bytes"] == 4000 and cards["node-b"]["disk_used_bytes"] == 3000
    assert cards["node-b"]["disk_used_ratio"] == 0.75
    assert result["database"]["server"] == 2
    assert [row["task_id"] for row in result["node"]["hot_tasks"]] == [task_b.id]
    assert result["node"]["hot_tasks"][0]["task_name"] == task_b.name
    assert [row["task_id"] for row in result["node"]["hibernate_retries"]] == []
    assert result["node"]["repositories"][0]["repo_url"] == redact_url(ws_b.git_repo_url)

    node_stats_calls.clear()
    explicit = await storage.overview(True, node_id="node-a")
    assert explicit["selected_node_id"] == "node-a"
    # node-a is selected (refresh_usage=True); healthy node-b card is also probed with refresh_usage=False.
    assert sorted(node_stats_calls) == [("node-a", True), ("node-b", False)]
    explicit_cards = {item["node_id"]: item for item in explicit["nodes"]}
    assert explicit_cards["node-a"]["online"] is True and explicit_cards["node-a"]["hot_task_count"] == 1
    assert explicit_cards["node-b"]["online"] is True and explicit_cards["node-b"]["hot_task_count"] == 1

    def offline_call(name, **kwargs):
        node_stats_calls.append((kwargs["node_id"], kwargs["refresh_usage"]))
        raise GitWorktreeError("offline", status_code=503, code="WORKSPACE_AGENT_UNREACHABLE")

    node_stats_calls.clear()
    monkeypatch.setattr(storage.client, "call", offline_call)
    unreachable = await storage.overview(False, node_id="node-a")
    assert unreachable["node"] == {
        "status": "unreachable",
        "error_code": "WORKSPACE_AGENT_UNREACHABLE",
        "node_id": "node-a",
    }
    assert unreachable["selected_node_id"] == "node-a"
    # Both cards stay isolated and unreachable: selected node-a and healthy non-selected node-b.
    assert sorted(node_stats_calls) == [("node-a", False), ("node-b", False)]
    offline_cards = {item["node_id"]: item for item in unreachable["nodes"]}
    assert offline_cards["node-a"]["online"] is False
    assert offline_cards["node-a"]["error_code"] == "WORKSPACE_AGENT_UNREACHABLE"
    assert offline_cards["node-b"]["online"] is False
    assert offline_cards["node-b"]["error_code"] == "WORKSPACE_AGENT_UNREACHABLE"

    with pytest.raises(GitWorktreeError) as exc:
        await storage.overview(False, node_id="node-missing")
    assert exc.value.status_code == 404 and exc.value.code == "EXECUTION_NODE_NOT_FOUND"

    app = FastAPI()
    app.include_router(admin_storage.router)
    app.dependency_overrides[get_current_user] = lambda: SimpleNamespace(id="admin", is_admin=True)
    monkeypatch.setattr(
        admin_storage.storage,
        "overview",
        AsyncMock(side_effect=GitWorktreeError("执行节点不存在。", status_code=404, code="EXECUTION_NODE_NOT_FOUND")),
    )
    with TestClient(app) as client:
        response = client.get("/admin/storage/overview?node_id=node-x")
    assert response.status_code == 404 and response.json()["detail"]["code"] == "EXECUTION_NODE_NOT_FOUND"


def redact_url(url):
    from app.core.git_failures import redact

    return redact(url)


def _local_usage_stub():
    return {"usage": {"status": "ready", "scanned_at": 1, "retry_after_seconds": 60}}


@pytest.mark.asyncio
async def test_admin_storage_overview_fills_hot_counts_for_all_healthy_cards(db, monkeypatch, patched_db):
    add_node(db, "node-a", max_sessions=4)
    add_node(db, "node-b", max_sessions=4)
    health_monitor.record_snapshot(snapshot("node-a", "healthy", capacity={"total": 1000, "used": 100, "free": 900}))
    health_monitor.record_snapshot(snapshot("node-b", "healthy", capacity={"total": 1000, "used": 100, "free": 900}))
    capacity = {"total_bytes": 1000, "used_bytes": 100, "free_bytes": 900}
    node_stats_calls = []
    payloads = {
        "node-a": {
            "capacity": capacity,
            "tasks": {"total": 1},
            "hot_tasks": [{"task_id": "hot-a"}],
        },
        "node-b": {
            "capacity": capacity,
            "tasks": {"total": 3, "hot": 3},
            "hot_tasks": [{"task_id": "hot-b"}],
        },
    }

    def fake_call(name, **kwargs):
        assert name == "node.stats"
        node_stats_calls.append((kwargs["node_id"], kwargs["refresh_usage"]))
        return {"node_id": kwargs["node_id"], **payloads[kwargs["node_id"]]}

    monkeypatch.setattr(storage.client, "call", fake_call)
    monkeypatch.setattr(storage, "_local_stats", lambda refresh_usage: _local_usage_stub())

    overview_a = await storage.overview(False, node_id="node-a")
    assert sorted(node_stats_calls) == [("node-a", False), ("node-b", False)]
    cards_a = {item["node_id"]: item for item in overview_a["nodes"]}
    assert cards_a["node-a"]["hot_task_count"] == 1
    assert cards_a["node-b"]["hot_task_count"] == 3

    node_stats_calls.clear()
    overview_b = await storage.overview(True, node_id="node-b")
    assert sorted(node_stats_calls) == [("node-a", False), ("node-b", True)]
    cards_b = {item["node_id"]: item for item in overview_b["nodes"]}
    assert cards_b["node-a"]["hot_task_count"] == 1
    assert cards_b["node-b"]["hot_task_count"] == 3
    assert cards_a["node-a"]["heat_score"] != cards_a["node-b"]["heat_score"]
    for node_id in ("node-a", "node-b"):
        assert cards_a[node_id]["hot_task_count"] == cards_b[node_id]["hot_task_count"]
        assert cards_a[node_id]["heat_score"] == cards_b[node_id]["heat_score"]
        assert cards_a[node_id]["heat_level"] == cards_b[node_id]["heat_level"]


@pytest.mark.asyncio
async def test_admin_storage_overview_keeps_agent_down_node_offline_without_probing(db, monkeypatch, patched_db):
    add_node(db, "node-a", max_sessions=2)
    add_node(db, "node-b", max_sessions=2)
    health_monitor.record_snapshot(
        snapshot(
            "node-a",
            "degraded",
            capacity={"total": 2000, "used": 500, "free": 1500},
            workspace_agent_ok=False,
            opencode_ok=True,
            workspace_agent_error_code="WORKSPACE_AGENT_UNREACHABLE",
        )
    )
    health_monitor.record_snapshot(snapshot("node-b", "healthy", capacity={"total": 1000, "used": 100, "free": 900}))
    calls = []

    def fake_call(name, **kwargs):
        assert name == "node.stats"
        calls.append((kwargs["node_id"], kwargs["refresh_usage"]))
        return {
            "node_id": kwargs["node_id"],
            "capacity": {"total_bytes": 1000, "used_bytes": 100, "free_bytes": 900},
            "tasks": {"total": 0, "hot": 0},
            "hot_tasks": [],
        }

    monkeypatch.setattr(storage.client, "call", fake_call)
    monkeypatch.setattr(storage, "_local_stats", lambda refresh_usage: _local_usage_stub())
    result = await storage.overview(False)
    assert result["selected_node_id"] == "node-b"
    assert calls == [("node-b", False)]
    cards = {item["node_id"]: item for item in result["nodes"]}
    assert cards["node-a"]["health_status"] == "degraded"
    assert cards["node-a"]["online"] is False
    assert cards["node-a"]["error_code"] == "WORKSPACE_AGENT_UNREACHABLE"
    assert cards["node-a"]["disk_total_bytes"] == 2000 and cards["node-a"]["disk_used_bytes"] == 500
    assert cards["node-a"]["hot_task_count"] == 0
    assert cards["node-b"]["online"] is True and cards["node-b"]["error_code"] is None

    health_monitor.record_snapshot(
        snapshot(
            "node-b",
            "degraded",
            capacity={"total": 1000, "used": 100, "free": 900},
            workspace_agent_ok=True,
            opencode_ok=False,
            workspace_agent_error_code=None,
        )
    )
    calls.clear()
    fallback_agent = await storage.overview(False)
    assert fallback_agent["selected_node_id"] == "node-b"
    assert calls == [("node-b", False)]
    fallback_cards = {item["node_id"]: item for item in fallback_agent["nodes"]}
    assert fallback_cards["node-a"]["online"] is False
    assert fallback_cards["node-b"]["online"] is True

    health_monitor.record_snapshot(
        snapshot(
            "node-b",
            "unhealthy",
            workspace_agent_ok=False,
            opencode_ok=False,
            workspace_agent_error_code="WORKSPACE_AGENT_UNREACHABLE",
        )
    )
    calls.clear()
    fallback_first = await storage.overview(False)
    assert fallback_first["selected_node_id"] == "node-a"
    assert calls == [("node-a", False)]


@pytest.mark.asyncio
async def test_admin_storage_overview_times_out_non_selected_node_without_blocking(db, monkeypatch, patched_db):
    add_node(db, "node-a", max_sessions=4)
    add_node(db, "node-b", max_sessions=4)
    health_monitor.record_snapshot(snapshot("node-a", "healthy", capacity={"total": 1000, "used": 100, "free": 900}))
    health_monitor.record_snapshot(snapshot("node-b", "healthy", capacity={"total": 2000, "used": 500, "free": 1500}))
    monkeypatch.setattr(storage, "NODE_CARD_STATS_TIMEOUT_SECONDS", 0.05)
    release = threading.Event()
    calls = []

    def fake_call(name, **kwargs):
        assert name == "node.stats"
        calls.append((kwargs["node_id"], kwargs["refresh_usage"]))
        if kwargs["node_id"] == "node-b":
            release.wait(2.0)
            return {
                "node_id": "node-b",
                "capacity": {"total_bytes": 2000, "used_bytes": 500, "free_bytes": 1500},
                "tasks": {"total": 3, "hot": 3},
                "hot_tasks": [],
            }
        return {
            "node_id": "node-a",
            "capacity": {"total_bytes": 1000, "used_bytes": 100, "free_bytes": 900},
            "tasks": {"total": 2, "hot": 2},
            "hot_tasks": [],
        }

    monkeypatch.setattr(storage.client, "call", fake_call)
    monkeypatch.setattr(storage, "_local_stats", lambda refresh_usage: _local_usage_stub())
    try:
        started = time.monotonic()
        result = await storage.overview(False, node_id="node-a")
        elapsed = time.monotonic() - started
    finally:
        release.set()
    assert elapsed < 1.0
    assert result["selected_node_id"] == "node-a"
    assert result["node"]["status"] == "online" and result["node"]["node_id"] == "node-a"
    assert sorted(calls) == [("node-a", False), ("node-b", False)]
    cards = {item["node_id"]: item for item in result["nodes"]}
    assert cards["node-a"]["online"] is True and cards["node-a"]["hot_task_count"] == 2
    assert cards["node-a"]["error_code"] is None
    assert cards["node-b"]["online"] is False
    assert cards["node-b"]["error_code"] == "WORKSPACE_AGENT_READ_TIMEOUT"
    assert cards["node-b"]["hot_task_count"] == 0


@pytest.mark.asyncio
async def test_admin_storage_overview_without_nodes_and_action_node_validation(db, monkeypatch, patched_db):
    monkeypatch.setattr(
        storage,
        "_local_stats",
        lambda refresh_usage: {"usage": {"status": "ready", "scanned_at": 1, "retry_after_seconds": 60}},
    )
    empty = await storage.overview(False)
    assert empty["selected_node_id"] is None
    assert empty["node"] == {"status": "disabled"} and empty["nodes"] == []
    with pytest.raises(GitWorktreeError) as exc:
        await storage.collect()
    assert exc.value.status_code == 409 and exc.value.code == "STORAGE_NODE_DISABLED"
    with pytest.raises(GitWorktreeError) as exc:
        await storage.purge_expired()
    assert exc.value.status_code == 409 and exc.value.code == "STORAGE_NODE_DISABLED"

    add_node(db, "node-a")
    add_node(db, "node-b")
    with pytest.raises(GitWorktreeError) as exc:
        await storage.collect()
    assert exc.value.status_code == 400 and exc.value.code == "STORAGE_NODE_REQUIRED"
    with pytest.raises(GitWorktreeError) as exc:
        await storage.purge_expired(node_id="missing-node")
    assert exc.value.status_code == 404 and exc.value.code == "EXECUTION_NODE_NOT_FOUND"


@pytest.mark.asyncio
async def test_admin_storage_actions_are_isolated_per_node_lock_cooldown_and_audit(db, monkeypatch, patched_db):
    add_node(db, "node-a")
    add_node(db, "node-b")
    monkeypatch.setattr(dl, "_PROVIDER", TestLockProvider(backend_name="redis"))
    keys = set()

    async def redis_set(key, value, *, nx=False, ex=None):
        assert value == "1" and nx is True and ex == storage.SCAN_INTERVAL_SECONDS
        if key in keys:
            return False
        keys.add(key)
        return True

    monkeypatch.setattr(
        storage,
        "get_redis_client",
        AsyncMock(return_value=SimpleNamespace(set=redis_set)),
    )
    collected = []

    async def fake_collect(node_id):
        collected.append(node_id)

    monkeypatch.setattr(storage.maintenance, "collect_node_references", fake_collect)
    result_a = await storage.collect("node-a")
    assert result_a["node_id"] == "node-a" and result_a["status"] == "completed"
    result_b = await storage.collect("node-b")
    assert result_b["node_id"] == "node-b"
    assert collected == ["node-a", "node-b"]
    assert keys == {"storage-admin:node-a:collect", "storage-admin:node-b:collect"}
    with pytest.raises(GitWorktreeError) as exc:
        await storage.collect("node-a")
    assert exc.value.status_code == 429 and exc.value.code == "STORAGE_ACTION_COOLDOWN"

    purged = []
    response = {
        "trash": {"removed": 2, "retained": 0},
        "previews": {"removed": 1, "retained": 0},
    }

    def fake_call(name, **kwargs):
        purged.append((name, kwargs))
        return response

    monkeypatch.setattr(storage.client, "call", fake_call)
    purge_result = await storage.purge_expired("node-b")
    assert purge_result == {**response, "node_id": "node-b"}
    assert purged == [("node.purge_expired", {"node_id": "node-b"})]
    assert "storage-admin:node-b:purge-expired" in keys

    app = FastAPI()
    app.include_router(admin_storage.router)
    admin = SimpleNamespace(id="admin", is_admin=True)
    app.dependency_overrides[get_current_user] = lambda: admin
    audit_events = []
    monkeypatch.setattr(admin_storage, "audit_log", lambda *args, **kw: audit_events.append((args, kw)))
    calls = []

    async def fake_collect_service(node_id=None):
        calls.append(node_id)
        return {"status": "completed", "node_id": node_id or "node-a"}

    monkeypatch.setattr(admin_storage.storage, "collect", fake_collect_service)
    with TestClient(app) as client:
        by_query = client.post("/admin/storage/collect?node_id=node-a")
        by_body = client.post("/admin/storage/collect", json={"node_id": "node-b"})
    assert by_query.status_code == 200 and by_body.status_code == 200
    assert calls == ["node-a", "node-b"]
    assert [event[1]["resource_id"] for event in audit_events] == ["node-a", "node-b"]


@pytest.mark.asyncio
@pytest.mark.parametrize("node_status", ["draining", "disabled"])
async def test_hibernate_uses_task_node_profile_for_draining_and_disabled_nodes(
    db, monkeypatch, patched_db, node_status
):
    add_node(db, "node-a", status=node_status)
    user = add_user(db)
    workspace = add_workspace(db, user, "node-a")
    task = add_task(db, user, workspace, "hibernate-task", status=TaskStatus.COMPLETED)
    db.commit()

    profile, workspace_id, finished, keep, update_id = maintenance.hibernation_candidate(db, task.id, manual=True)
    assert profile["node_id"] == "node-a" and workspace_id == workspace.id and finished is True
    assert maintenance.hibernation_candidate(db, task.id, manual=True, expected_node_id="node-a")[0] == profile
    with pytest.raises(maintenance.HibernateBlocked) as exc:
        maintenance.hibernation_candidate(db, task.id, manual=True, expected_node_id="node-b")
    assert exc.value.code == "STORAGE_TASK_NOT_MANAGED"

    calls = []

    def fake_call(name, **kwargs):
        calls.append((name, kwargs))
        return True

    monkeypatch.setattr(storage.client, "call", fake_call)
    monkeypatch.setattr(storage.maintenance, "prune_task", AsyncMock())
    result = await storage.hibernate(task.id)
    assert result == {"status": "cold"}
    assert calls[0][0] == "task.hibernate"
    assert calls[0][1]["profile"]["node_id"] == "node-a"
    assert calls[0][1]["task_id"] == task.id and calls[0][1]["idle_seconds"] == 0
    storage.maintenance.prune_task.assert_awaited_once_with(task.id, profile, workspace.id, keep, update_id)
    assert isinstance(update_id, (str, type(None)))
    assert json.dumps(profile)

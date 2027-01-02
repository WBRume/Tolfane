"""Execution node registry, health probing, scheduling and admin API tests."""

import asyncio
import base64
import json
import uuid
from dataclasses import replace
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import AsyncMock, Mock

import httpx
import pytest
from alembic.config import Config
from alembic.migration import MigrationContext
from alembic.operations import Operations
from alembic.script import ScriptDirectory
from fastapi import FastAPI
from fastapi.testclient import TestClient
from pydantic import SecretStr
from sqlalchemy import create_engine, inspect, text
from sqlalchemy.orm import sessionmaker

from app import main
from app.config import settings
from app.dependencies import get_db
from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.auth.models.user import Workspace
from app.domains.notification.services import task_awareness_worker, task_list_listener
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.system_config.routers import admin_execution_nodes
from app.domains.system_config.services import execution_node_service as service
from app.domains.system_config.services import feature_runtime
from app.domains.task.models.deletion import TaskDeletionCleanup
from app.domains.task.services.task_records import deletion as task_deletion
from app.domains.workflow.models.provision_job import ProvisionJob, ProvisionJobType
from app.workspace_node import health as node_health
from app.workspace_node import maintenance, scheduler
from app.workspace_node.endpoint_store import (
    decrypt_agent_endpoints,
    encrypt_agent_endpoints,
    probe_agent_endpoint,
)
from app.workspace_node.health import AgentHealthStatus, NodeHealthSnapshot, compute_node_heat, health_monitor
from app.workspace_node.registry import (
    ExecutionNodeConfig,
    ExecutionNodeConfigError,
    ExecutionNodeError,
    decrypt_secret,
    encrypt_secret,
    mask_secret,
    registry,
    sanitize_url,
    validate_http_url,
    validate_node_id,
    validate_secret_input,
)
from tests.conftest import auth_headers, make_user

ORIGINAL_HTTPX_ASYNC_CLIENT = httpx.AsyncClient


@pytest.fixture(autouse=True)
def clean_execution_node_state(monkeypatch):
    registry.clear()
    health_monitor.clear()
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_URL", "")
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_TOKEN", SecretStr(""))
    monkeypatch.setattr(settings, "WORKSPACE_NODE_ID", "default")
    monkeypatch.setattr(settings, "WORKSPACE_STORAGE_STRATEGY", "worktree")
    monkeypatch.setattr(settings, "OPENCODE_SERVER_URL", "http://127.0.0.1:4097")
    monkeypatch.setattr(settings, "OPENCODE_SERVER_USERNAME", "opencode")
    monkeypatch.setattr(settings, "OPENCODE_SERVER_PASSWORD", "")
    monkeypatch.setattr(settings, "DSH_SERVER_URL", "")
    monkeypatch.setattr(settings, "DSH_BROWSER_TOKEN", "")
    monkeypatch.setattr(settings, "DSH_BROWSER_COOKIE", "")
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_TIMEOUT_SECONDS", 300.0)
    monkeypatch.setattr(settings, "FEATURE_CONFIG_MASTER_KEY", SecretStr(""))
    yield
    registry.clear()
    health_monitor.clear()


@pytest.fixture
def admin(db):
    return make_user(db, email="execution-admin@example.com", is_admin=True, display_name="Execution Admin")


@pytest.fixture
def api(db, monkeypatch, admin):
    app = FastAPI()
    app.include_router(admin_execution_nodes.router, prefix="/api")
    app.dependency_overrides[get_db] = lambda: db

    async def fake_probe(node, *, timeout=4.0, previous=None):
        now = datetime.now(timezone.utc).isoformat()
        return NodeHealthSnapshot(
            node_id=node.node_id,
            health_status="healthy",
            workspace_agent_ok=True,
            agents={name: AgentHealthStatus(ok=True) for name in node.configured_backends()},
            latency_ms=3,
            last_checked_at=now,
            last_healthy_at=now,
        )

    monkeypatch.setattr(node_health, "probe_node_endpoints", fake_probe)
    with TestClient(app) as client:
        yield client, app, db, admin


def node_payload(node_id="node-a", **overrides):
    payload = {
        "node_id": node_id,
        "display_name": f"Node {node_id}",
        "description": "test node",
        "storage_strategy": "worktree",
        "workspace_agent_url": f"http://{node_id}.test:7000",
        "workspace_agent_token": "agent-token-secret-1234567890",
        "workspace_agent_timeout_seconds": 45.0,
        "agent_endpoints": {
            "opencode": {
                "url": f"http://{node_id}.test:4097",
                "username": "opencode",
                "password": "opencode-password-secret-1234",
            }
        },
        "max_workspaces": 10,
        "max_concurrent_sessions": 4,
    }
    payload.update(overrides)
    return payload


def make_config(node_id="node-a", **overrides):
    values = {
        "id": f"id-{node_id}",
        "node_id": node_id,
        "display_name": f"Node {node_id}",
        "description": "",
        "storage_strategy": "worktree",
        "status": "enabled",
        "workspace_agent_url": f"http://{node_id}.test:7000",
        "workspace_agent_token": "agent-token-secret-1234567890",
        "workspace_agent_timeout_seconds": 30.0,
        "max_workspaces": 10,
        "max_concurrent_sessions": 4,
        "data_root": None,
        "path_style": None,
        "revision": 1,
        "agent_endpoints": {
            "opencode": {
                "url": f"http://{node_id}.test:4097",
                "username": "opencode",
                "password": "opencode-password-secret-1234",
            }
        },
        "agent_address_generations": {"opencode": 1},
    }
    values.update(overrides)
    return ExecutionNodeConfig(**values)


def healthy_snapshot(node_id, *, identity=None, capacity=None):
    now = datetime.now(timezone.utc).isoformat()
    return NodeHealthSnapshot(
        node_id=node_id,
        health_status="healthy",
        workspace_agent_ok=True,
        agents={"opencode": AgentHealthStatus(ok=True)},
        latency_ms=4,
        identity=identity,
        capacity=capacity,
        last_checked_at=now,
        last_healthy_at=now,
        consecutive_failures=0,
    )


def unhealthy_snapshot(node_id, *, agent_ok=False, backend_ok=False, backend="opencode"):
    now = datetime.now(timezone.utc).isoformat()
    return NodeHealthSnapshot(
        node_id=node_id,
        health_status="unhealthy",
        workspace_agent_ok=agent_ok,
        workspace_agent_error_code=None if agent_ok else "WORKSPACE_AGENT_UNREACHABLE",
        workspace_agent_error=None if agent_ok else "无法连接工作区执行节点。",
        agents={
            backend: AgentHealthStatus(
                ok=backend_ok,
                error_code=None if backend_ok else "OPENCODE_UNREACHABLE",
                error=None if backend_ok else "无法连接 OpenCode 服务。",
            )
        },
        latency_ms=1,
        last_checked_at=now,
        consecutive_failures=1,
    )


def opencode_endpoint(url, *, password="opencode-password-secret-1234", username="opencode", **extra):
    entry = {"url": url, "username": username, "password": password}
    entry.update(extra)
    return {"opencode": entry}


def install_httpx_mock(monkeypatch, handler):
    calls = []

    def factory(*args, **kwargs):
        captured = dict(kwargs)

        def wrapped(request):
            calls.append((request, captured))
            return handler(request)

        return ORIGINAL_HTTPX_ASYNC_CLIENT(*args, transport=httpx.MockTransport(wrapped), **kwargs)

    monkeypatch.setattr(httpx, "AsyncClient", factory)
    return calls


def bind_startup_session(db, monkeypatch):
    factory = sessionmaker(autocommit=False, autoflush=False, bind=db.get_bind())
    monkeypatch.setattr(service, "SessionLocal", factory)


def configure_env(monkeypatch, **values):
    for key, value in values.items():
        if key == "WORKSPACE_AGENT_TOKEN":
            value = SecretStr(value)
        monkeypatch.setattr(settings, key, value)


def create_workspace(db, owner, node_id, name="workspace"):
    workspace = Workspace(
        id=str(uuid.uuid4()),
        name=name,
        owner_id=owner.id,
        workspace_host={
            "node_id": node_id,
            "strategy": "worktree",
            "data_root": "/srv/nodes/data",
            "path_style": "posix",
        },
    )
    db.add(workspace)
    db.commit()
    return workspace


def create_ai_job(db, owner, workspace_id, *, status=AiJobStatus.RUNNING, execution_kind="REMOTE_SESSION"):
    job = AiJob(
        id=str(uuid.uuid4()),
        channel=AiJobChannel.TASK_CHAT,
        queue_key="test-queue",
        status=status,
        creator_id=owner.id,
        workspace_id=workspace_id,
        process_execution_kind=execution_kind,
    )
    db.add(job)
    db.commit()
    return job


def create_pending_provision(db, owner, node_id):
    job_id = str(uuid.uuid4())
    job = AiJob(
        id=job_id,
        channel=AiJobChannel.BACKGROUND,
        queue_key="provision",
        status=AiJobStatus.PENDING,
        creator_id=owner.id,
    )
    provision = ProvisionJob(
        id=job_id,
        job_type=ProvisionJobType.CREATE_WORKSPACE,
        context_json={"target_node_id": node_id},
        creator_id=owner.id,
        workspace_id=None,
    )
    db.add_all([job, provision])
    db.commit()
    return job, provision


def create_node(db, admin, node_id="node-a", **overrides):
    detail = service.create_node(db, node_payload(node_id, **overrides), admin.id)
    db.commit()
    registry.reload(db)
    return detail


def test_execution_node_validation_and_secret_helpers():
    assert validate_node_id("  node-1.a  ") == "node-1.a"
    for bad in ("", "   ", "auto", "AUTO", "-bad", "bad space", "bad/node", "x" * 161):
        with pytest.raises(ExecutionNodeConfigError):
            validate_node_id(bad)
    assert validate_http_url("https://host:8443/path/", "地址") == "https://host:8443/path"
    for bad in (
        "ftp://host",
        "http://user:pass@host",
        "http://host?x=1",
        "http://host#frag",
        "http://",
        "not-a-url",
        "http://host/white space",
    ):
        with pytest.raises(ExecutionNodeConfigError):
            validate_http_url(bad, "地址")
    assert validate_secret_input("", required=False, label="凭据") == ""
    with pytest.raises(ExecutionNodeConfigError):
        validate_secret_input("   ", required=False, label="凭据")
    with pytest.raises(ExecutionNodeConfigError):
        validate_secret_input("abc********def", required=False, label="凭据")
    with pytest.raises(ExecutionNodeConfigError):
        validate_secret_input("", required=True, label="凭据")
    assert encrypt_secret("") == "" and decrypt_secret("") == ""
    encrypted = encrypt_secret("very-secret-token")
    assert encrypted and "very-secret-token" not in encrypted
    assert decrypt_secret(encrypted) == "very-secret-token"
    assert mask_secret("") == ""
    assert mask_secret("short") == "********"
    assert mask_secret("123456789012") == "********"
    assert mask_secret("1234567890123", show_edges=True) == "1234********0123"
    assert mask_secret("1234567890123") == "********"
    assert sanitize_url("https://user:pass@host:9000/a?token=1#x") == "https://host:9000/a"
    assert sanitize_url("") == ""


def test_execution_node_config_repr_hides_credentials_and_profile():
    config = make_config()
    rendered = repr(config)
    assert "agent-token-secret-1234567890" not in rendered
    assert "opencode-password-secret-1234" not in rendered
    assert config.profile() is None
    with_identity = replace(config, data_root="/srv/nodes/a", path_style="posix")
    assert with_identity.profile() == {
        "node_id": "node-a",
        "strategy": "worktree",
        "data_root": "/srv/nodes/a",
        "path_style": "posix",
    }


def test_execution_nodes_migration_is_reversible_on_sqlite(monkeypatch):
    monkeypatch.chdir(Path(__file__).parents[2])
    script = ScriptDirectory.from_config(Config("alembic.ini")).get_revision("b7c8d9e0f1a2")
    assert script is not None and script.down_revision == "a1b2c3d4e5f6"
    with create_engine("sqlite://").begin() as connection:
        connection.execute(text("CREATE TABLE users (id VARCHAR(36) PRIMARY KEY)"))
        with Operations.context(MigrationContext.configure(connection)):
            script.module.upgrade()
            columns = {column["name"] for column in inspect(connection).get_columns("execution_nodes")}
            assert {
                "id",
                "node_id",
                "display_name",
                "description",
                "storage_strategy",
                "status",
                "workspace_agent_url",
                "workspace_agent_token_encrypted",
                "workspace_agent_timeout_seconds",
                "opencode_url",
                "opencode_username",
                "opencode_password_encrypted",
                "max_workspaces",
                "max_concurrent_sessions",
                "data_root",
                "path_style",
                "address_generation",
                "revision",
                "updated_by",
                "created_at",
                "updated_at",
            } <= columns
            indexes = inspect(connection).get_indexes("execution_nodes")
            assert any(index["name"] == "ix_execution_nodes_node_id" and index["unique"] for index in indexes)
            script.module.downgrade()
            assert "execution_nodes" not in inspect(connection).get_table_names()


def test_node_crud_encrypts_masks_preserves_and_tracks_address_generation(api, db, admin):
    client, _, _, _ = api
    headers = auth_headers(admin)
    payload = node_payload()
    response = client.post("/api/admin/execution-nodes", json=payload, headers=headers)
    assert response.status_code == 201, response.text
    body = response.json()
    assert body["node_id"] == "node-a"
    assert body["workspace_agent_url"] == "http://node-a.test:7000"
    assert body["workspace_agent_token_masked"] == "********"
    opencode = body["agent_endpoints"]["opencode"]
    assert opencode == {
        "url": "http://node-a.test:4097",
        "username": "opencode",
        "has_password": True,
        "password_masked": "********",
        "address_generation": 1,
    }
    password_secret = payload["agent_endpoints"]["opencode"]["password"]
    assert payload["workspace_agent_token"] not in response.text
    assert password_secret not in response.text
    assert body["health"]["health_status"] == "healthy"
    assert body["health"]["agents"]["opencode"]["ok"] is True
    assert body["revision"] == 1
    assert body["usage"]["workspace_count"] == 0
    row = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    assert row.workspace_agent_token_encrypted != payload["workspace_agent_token"]
    assert payload["workspace_agent_token"] not in row.workspace_agent_token_encrypted
    assert decrypt_secret(row.workspace_agent_token_encrypted) == payload["workspace_agent_token"]
    assert password_secret not in row.agent_endpoints_encrypted
    stored = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert stored["opencode"]["password"] == password_secret
    assert row.agent_address_generations == {"opencode": 1}

    listed = client.get("/api/admin/execution-nodes", headers=headers)
    assert listed.status_code == 200
    assert payload["workspace_agent_token"] not in listed.text
    assert password_secret not in listed.text
    assert len(listed.json()["items"]) == 1

    updated = client.put(
        "/api/admin/execution-nodes/node-a",
        headers=headers,
        json={
            "revision": 1,
            "display_name": "Renamed",
            "description": "updated",
            "workspace_agent_token": "",
            "agent_endpoints": {
                "opencode": {
                    "url": "http://node-a.test:4097",
                    "username": "opencode",
                    "password": "",
                }
            },
        },
    )
    assert updated.status_code == 200, updated.text
    assert updated.json()["revision"] == 2
    assert updated.json()["agent_endpoints"]["opencode"]["address_generation"] == 1
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    assert decrypt_secret(row.workspace_agent_token_encrypted) == payload["workspace_agent_token"]
    assert decrypt_agent_endpoints(row.agent_endpoints_encrypted)["opencode"]["password"] == password_secret
    assert row.display_name == "Renamed"

    changed_url = client.put(
        "/api/admin/execution-nodes/node-a",
        headers=headers,
        json={
            "revision": 2,
            "agent_endpoints": {
                "opencode": {
                    "url": "http://node-a.test:4098/",
                    "username": "opencode",
                    "password": "",
                }
            },
        },
    )
    assert changed_url.status_code == 200
    assert changed_url.json()["agent_endpoints"]["opencode"]["address_generation"] == 2
    assert changed_url.json()["revision"] == 3
    assert changed_url.json()["agent_endpoints"]["opencode"]["url"] == "http://node-a.test:4098"
    same_url = client.put(
        "/api/admin/execution-nodes/node-a",
        headers=headers,
        json={
            "revision": 3,
            "agent_endpoints": {
                "opencode": {
                    "url": "http://node-a.test:4098",
                    "username": "opencode",
                }
            },
        },
    )
    assert same_url.status_code == 200
    assert same_url.json()["agent_endpoints"]["opencode"]["address_generation"] == 2
    assert same_url.json()["revision"] == 4

    new_password = client.put(
        "/api/admin/execution-nodes/node-a",
        headers=headers,
        json={
            "revision": 4,
            "agent_endpoints": {
                "opencode": {
                    "url": "http://node-a.test:4098",
                    "username": "opencode",
                    "password": "replacement-password-xyz",
                }
            },
        },
    )
    assert new_password.status_code == 200 and new_password.json()["revision"] == 5
    assert "replacement-password-xyz" not in new_password.text
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    assert decrypt_agent_endpoints(row.agent_endpoints_encrypted)["opencode"]["password"] == "replacement-password-xyz"

    cleared = client.put(
        "/api/admin/execution-nodes/node-a",
        headers=headers,
        json={
            "revision": 5,
            "agent_endpoints": {
                "opencode": {
                    "url": "http://node-a.test:4098",
                    "username": "opencode",
                    "clear_password": True,
                }
            },
        },
    )
    assert cleared.status_code == 200 and cleared.json()["revision"] == 6
    assert cleared.json()["agent_endpoints"]["opencode"]["has_password"] is False
    assert cleared.json()["agent_endpoints"]["opencode"]["password_masked"] == ""
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    assert decrypt_agent_endpoints(row.agent_endpoints_encrypted)["opencode"]["password"] == ""

    for bad in (
        {"revision": 6, "workspace_agent_token": "agent-********-mask"},
        {
            "revision": 6,
            "agent_endpoints": {
                "opencode": {
                    "url": "http://node-a.test:4098",
                    "username": "opencode",
                    "password": "sk-0********abcd",
                }
            },
        },
        {
            "revision": 6,
            "agent_endpoints": {
                "opencode": {
                    "url": "http://node-a.test:4098",
                    "username": "opencode",
                    "clear_password": True,
                    "password": "conflicting",
                }
            },
        },
        {"revision": 6, "workspace_agent_token": "   "},
        {"revision": 6, "agent_endpoints": {}},
    ):
        rejected = client.put("/api/admin/execution-nodes/node-a", headers=headers, json=bad)
        assert rejected.status_code == 422
        assert "********" not in rejected.text
    stale = client.put(
        "/api/admin/execution-nodes/node-a",
        headers=headers,
        json={"revision": 5, "display_name": "Stale"},
    )
    assert stale.status_code == 409
    assert stale.json()["detail"]["code"] == "EXECUTION_NODE_CONFLICT"
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    assert row.revision == 6
    assert decrypt_secret(row.workspace_agent_token_encrypted) == payload["workspace_agent_token"]


def test_probe_workspace_agent_success_mismatch_auth_and_timeout(monkeypatch):
    seen = {}

    def success(request):
        seen["auth"] = request.headers.get("authorization")
        return httpx.Response(
            200,
            json={
                "node_id": "node-a",
                "strategy": "worktree",
                "data_root": "/srv/a",
                "path_style": "posix",
                "capacity": {"total": 100, "used": 25, "free": 75},
            },
        )

    calls = install_httpx_mock(monkeypatch, success)
    result = asyncio.run(
        node_health.probe_workspace_agent(
            "http://node-a.test:7000/",
            "secret-token",
            expected_node_id="node-a",
            expected_strategy="worktree",
            timeout=1.0,
        )
    )
    assert result["ok"] is True
    assert result["identity"] == {
        "node_id": "node-a",
        "strategy": "worktree",
        "data_root": "/srv/a",
        "path_style": "posix",
    }
    assert result["capacity"] == {"total": 100, "used": 25, "free": 75}
    assert seen["auth"] == "Bearer secret-token"
    assert calls[0][1]["trust_env"] is False

    install_httpx_mock(monkeypatch, lambda request: httpx.Response(401, json={"detail": "no"}))
    auth_failed = asyncio.run(
        node_health.probe_workspace_agent(
            "http://node-a.test:7000",
            "secret-token",
            expected_node_id="node-a",
            expected_strategy="worktree",
        )
    )
    assert auth_failed["ok"] is False and auth_failed["error_code"] == "WORKSPACE_AGENT_AUTH_FAILED"
    assert "secret-token" not in json.dumps(auth_failed)

    for payload in (
        {"node_id": "other", "strategy": "worktree"},
        {"node_id": "node-a", "strategy": "xfs_reflink"},
    ):
        install_httpx_mock(monkeypatch, lambda request, body=payload: httpx.Response(200, json=body))
        mismatch = asyncio.run(
            node_health.probe_workspace_agent(
                "http://node-a.test:7000",
                "secret-token",
                expected_node_id="node-a",
                expected_strategy="worktree",
            )
        )
        assert mismatch["ok"] is False and mismatch["error_code"] == "WORKSPACE_AGENT_MISMATCH"

    def timeout(request):
        raise httpx.ReadTimeout("secret-upstream-detail", request=request)

    install_httpx_mock(monkeypatch, timeout)
    timed_out = asyncio.run(
        node_health.probe_workspace_agent(
            "http://node-a.test:7000",
            "secret-token",
            expected_node_id="node-a",
            expected_strategy="worktree",
        )
    )
    assert timed_out["ok"] is False and timed_out["error_code"] == "WORKSPACE_AGENT_TIMEOUT"
    assert "secret-upstream-detail" not in json.dumps(timed_out)


def test_probe_opencode_success_auth_timeout_and_unreachable(monkeypatch):
    seen = {}
    endpoint = {"url": "http://node-a.test:4097", "username": "opencode", "password": "secret-oc"}

    def success(request):
        seen["path"] = request.url.path
        seen["auth"] = request.headers.get("authorization")
        return httpx.Response(200, json={"version": "2.4.2"})

    calls = install_httpx_mock(monkeypatch, success)
    result = asyncio.run(probe_agent_endpoint("opencode", {**endpoint, "password": "oc-pass"}, timeout=1.0))
    assert result.ok is True and result.version == "2.4.2"
    assert result.details == {"username": "opencode"}
    assert seen["path"] == "/api/info"
    assert seen["auth"] == "Basic " + base64.b64encode(b"opencode:oc-pass").decode()
    assert calls[0][1]["trust_env"] is False
    assert calls[0][1]["auth"] == ("opencode", "oc-pass")

    seen.clear()
    install_httpx_mock(monkeypatch, success)
    no_auth = asyncio.run(probe_agent_endpoint("opencode", {**endpoint, "password": ""}, timeout=1.0))
    assert no_auth.ok is True and seen.get("auth") is None

    install_httpx_mock(monkeypatch, lambda request: httpx.Response(403, json={"error": "denied"}))
    denied = asyncio.run(probe_agent_endpoint("opencode", endpoint))
    assert denied.ok is False and denied.error_code == "OPENCODE_AUTH_FAILED"
    assert "secret-oc" not in json.dumps(denied.as_public_dict())

    def timeout(request):
        raise httpx.ConnectTimeout("timeout", request=request)

    install_httpx_mock(monkeypatch, timeout)
    timed_out = asyncio.run(probe_agent_endpoint("opencode", endpoint))
    assert timed_out.ok is False and timed_out.error_code == "OPENCODE_TIMEOUT"

    def unreachable(request):
        raise httpx.ConnectError("cannot connect", request=request)

    install_httpx_mock(monkeypatch, unreachable)
    offline = asyncio.run(probe_agent_endpoint("opencode", endpoint))
    assert offline.ok is False and offline.error_code == "OPENCODE_UNREACHABLE"
    assert "cannot connect" not in json.dumps(offline.as_public_dict())


def test_probe_node_endpoints_aggregates_health_status_and_failures(monkeypatch):
    config = make_config()

    def both_ok(request):
        if request.url.path == "/health":
            return httpx.Response(
                200,
                json={
                    "node_id": "node-a",
                    "strategy": "worktree",
                    "data_root": "/srv/a",
                    "path_style": "posix",
                    "capacity": {"total": 100, "used": 10, "free": 90},
                },
            )
        return httpx.Response(200, json={"version": "2.4.2"})

    install_httpx_mock(monkeypatch, both_ok)
    healthy = asyncio.run(node_health.probe_node_endpoints(config))
    assert healthy.health_status == "healthy"
    assert healthy.workspace_agent_ok and healthy.agent_ok("opencode")
    assert healthy.agents["opencode"].ok is True
    assert healthy.identity["data_root"] == "/srv/a"
    assert healthy.last_healthy_at == healthy.last_checked_at
    assert healthy.consecutive_failures == 0

    def agent_fail(request):
        if request.url.path == "/health":
            return httpx.Response(401, json={"detail": "no"})
        return httpx.Response(200, json={"version": "2.4.2"})

    install_httpx_mock(monkeypatch, agent_fail)
    degraded = asyncio.run(node_health.probe_node_endpoints(config, previous=healthy))
    assert degraded.health_status == "degraded"
    assert degraded.workspace_agent_ok is False and degraded.agent_ok("opencode") is True
    assert degraded.workspace_agent_error_code == "WORKSPACE_AGENT_AUTH_FAILED"
    assert degraded.identity is None and degraded.capacity is None
    assert degraded.last_healthy_at == healthy.last_healthy_at
    assert degraded.consecutive_failures == 1

    def both_fail(request):
        raise httpx.ConnectError("offline", request=request)

    install_httpx_mock(monkeypatch, both_fail)
    unhealthy = asyncio.run(node_health.probe_node_endpoints(config, previous=degraded))
    assert unhealthy.health_status == "unhealthy"
    assert not unhealthy.workspace_agent_ok and not unhealthy.agent_ok("opencode")
    assert unhealthy.workspace_agent_error_code == "WORKSPACE_AGENT_UNREACHABLE"
    assert unhealthy.agents["opencode"].error_code == "OPENCODE_UNREACHABLE"
    assert unhealthy.consecutive_failures == 2


def test_test_connection_reuses_saved_credentials_and_refreshes_identity(db, admin, monkeypatch):
    create_node(db, admin, "node-a")
    seen = {}

    def handler(request):
        if request.url.path == "/health":
            seen["agent_auth"] = request.headers.get("authorization")
            return httpx.Response(
                200,
                json={
                    "node_id": "node-a",
                    "strategy": "worktree",
                    "data_root": "/srv/nodes/a",
                    "path_style": "posix",
                    "capacity": {"total": 100, "used": 20, "free": 80},
                },
            )
        if request.url.path == "/api/info":
            seen["opencode_auth"] = request.headers.get("authorization")
            return httpx.Response(200, json={"version": "2.4.2"})
        return httpx.Response(404)

    install_httpx_mock(monkeypatch, handler)
    result = asyncio.run(
        service.test_connection(
            db,
            {"existing_node_id": "node-a", "workspace_agent_token": ""},
        )
    )
    assert result["ok"] is True and result["health_status"] == "healthy"
    assert result["workspace_agent"]["identity"]["data_root"] == "/srv/nodes/a"
    assert result["agents"]["opencode"]["ok"] is True
    assert seen["agent_auth"] == "Bearer agent-token-secret-1234567890"
    expected_basic = "Basic " + base64.b64encode(b"opencode:opencode-password-secret-1234").decode()
    assert seen["opencode_auth"] == expected_basic
    assert "agent-token-secret-1234567890" not in json.dumps(result)
    assert "opencode-password-secret-1234" not in json.dumps(result)
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    assert row.data_root == "/srv/nodes/a" and row.path_style == "posix"
    assert registry.require("node-a").profile() == {
        "node_id": "node-a",
        "strategy": "worktree",
        "data_root": "/srv/nodes/a",
        "path_style": "posix",
    }
    snapshot = health_monitor.get("node-a")
    assert snapshot.health_status == "healthy"
    assert snapshot.identity["data_root"] == "/srv/nodes/a"


def test_test_connection_new_node_plaintext_and_degraded_result(db, monkeypatch):
    def both_ok(request):
        if request.url.path == "/health":
            return httpx.Response(
                200,
                json={"node_id": "draft-node", "strategy": "worktree", "data_root": "/srv/d", "path_style": "posix"},
            )
        return httpx.Response(200, json={"version": "2.4.2"})

    install_httpx_mock(monkeypatch, both_ok)
    payload = node_payload("draft-node")
    result = asyncio.run(service.test_connection(db, payload))
    assert result["ok"] is True and result["health_status"] == "healthy"
    assert result["workspace_agent"]["identity"]["data_root"] == "/srv/d"
    assert db.query(ExecutionNode).count() == 0
    assert health_monitor.get("draft-node").health_status == "unknown"

    def degraded(request):
        if request.url.path == "/health":
            return httpx.Response(
                200,
                json={"node_id": "draft-node", "strategy": "worktree", "data_root": "/srv/d", "path_style": "posix"},
            )
        return httpx.Response(401, json={"detail": "denied"})

    install_httpx_mock(monkeypatch, degraded)
    result = asyncio.run(service.test_connection(db, payload))
    assert result["ok"] is False and result["health_status"] == "degraded"
    assert result["workspace_agent"]["ok"] is True and result["agents"]["opencode"]["ok"] is False
    assert result["agents"]["opencode"]["error_code"] == "OPENCODE_AUTH_FAILED"


def test_test_connection_route_backfills_identity_without_echoing_secrets(api, db, admin, monkeypatch):
    client, _, _, _ = api
    create_node(db, admin, "node-a")

    async def fake_probe(node, *, timeout=4.0, previous=None):
        now = datetime.now(timezone.utc).isoformat()
        return NodeHealthSnapshot(
            node_id=node.node_id,
            health_status="healthy",
            workspace_agent_ok=True,
            agents={"opencode": AgentHealthStatus(ok=True)},
            latency_ms=2,
            identity={
                "node_id": node.node_id,
                "strategy": node.storage_strategy,
                "data_root": "/srv/route",
                "path_style": "posix",
            },
            capacity={"total": 100, "used": 10, "free": 90},
            last_checked_at=now,
            last_healthy_at=now,
        )

    monkeypatch.setattr(node_health, "probe_node_endpoints", fake_probe)
    response = client.post(
        "/api/admin/execution-nodes/test-connection",
        headers=auth_headers(admin),
        json={"existing_node_id": "node-a", "workspace_agent_token": ""},
    )
    assert response.status_code == 200, response.text
    assert response.json()["ok"] is True
    assert response.json()["agents"]["opencode"]["ok"] is True
    assert "agent-token-secret-1234567890" not in response.text
    assert "opencode-password-secret-1234" not in response.text
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    assert row.data_root == "/srv/route" and row.path_style == "posix"
    assert registry.require("node-a").profile()["data_root"] == "/srv/route"


def test_node_status_switches_take_effect_immediately_in_registry(db, admin):
    create_node(db, admin, "node-a")
    assert registry.require("node-a").status == "enabled"
    revision = 1
    for status in ("draining", "disabled", "enabled"):
        detail = service.update_node_status(db, "node-a", status, revision, admin.id)
        db.commit()
        registry.reload(db)
        revision += 1
        assert detail["status"] == status and detail["revision"] == revision
        assert registry.require("node-a").status == status
    with pytest.raises(ExecutionNodeError) as exc:
        service.update_node_status(db, "node-a", "draining", 2, admin.id)
    assert exc.value.status_code == 409 and exc.value.code == "EXECUTION_NODE_CONFLICT"
    with pytest.raises(ExecutionNodeError) as exc:
        service.update_node_status(db, "node-a", "unknown", 4, admin.id)
    assert exc.value.status_code == 422 and exc.value.code == "EXECUTION_NODE_INVALID"


def test_delete_node_rejects_in_use_work_and_succeeds_after_cleanup(db, admin):
    create_node(db, admin, "node-a")
    health_monitor.record_snapshot(healthy_snapshot("node-a"))

    def expect_blocked():
        with pytest.raises(ExecutionNodeError) as exc:
            service.delete_node(db, "node-a", admin.id)
        db.rollback()
        assert exc.value.status_code == 409 and exc.value.code == "EXECUTION_NODE_IN_USE"
        assert "执行节点仍在使用中" in str(exc.value)
        assert db.query(ExecutionNode).filter_by(node_id="node-a").one() is not None
        return exc.value.details

    workspace = create_workspace(db, admin, "node-a")
    details = expect_blocked()
    assert details["workspace_count"] == 1
    assert "关联工作区" in service.get_node(db, "node-a")["delete_block_reason"]
    db.delete(workspace)
    db.commit()

    provision_job, provision_ai = create_pending_provision(db, admin, "node-a")
    details = expect_blocked()
    assert details["pending_workspace_count"] == 1
    db.delete(provision_job)
    db.delete(provision_ai)
    db.commit()

    workspace = create_workspace(db, admin, "node-a")
    active_job = create_ai_job(db, admin, workspace.id)
    details = expect_blocked()
    assert details["active_jobs"] == 1 and details["active_sessions"] == 1
    db.delete(active_job)
    db.commit()

    cleanup = TaskDeletionCleanup(
        task_id=str(uuid.uuid4()),
        workspace_id=str(uuid.uuid4()),
        resource_profile={"workspace_host": {"node_id": "node-a"}},
    )
    db.add(cleanup)
    db.commit()
    details = expect_blocked()
    assert details["pending_deletions"] == 1
    db.delete(cleanup)
    db.commit()

    counts = scheduler.node_usage_counts(db, ["node-a"])["node-a"]
    assert counts == {
        "workspace_count": 1,
        "pending_workspace_count": 0,
        "active_sessions": 0,
        "active_jobs": 0,
        "pending_deletions": 0,
    }
    detail = service.get_node(db, "node-a")
    assert detail["can_delete"] is False
    assert "关联工作区 1 个" in detail["delete_block_reason"]
    db.delete(workspace)
    db.commit()
    detail = service.get_node(db, "node-a")
    assert detail["can_delete"] is True and detail["delete_block_reason"] is None
    assert service.delete_node(db, "node-a", admin.id) == {"node_id": "node-a", "deleted": True}
    db.commit()
    registry.reload(db)
    assert db.query(ExecutionNode).count() == 0
    assert registry.get("node-a") is None
    assert health_monitor.get("node-a").health_status == "unknown"


def test_delete_route_returns_structured_usage_conflict(api, db, admin):
    client, _, _, _ = api
    create_node(db, admin, "node-a")
    workspace = create_workspace(db, admin, "node-a")
    response = client.delete("/api/admin/execution-nodes/node-a", headers=auth_headers(admin))
    assert response.status_code == 409
    detail = response.json()["detail"]
    assert detail["code"] == "EXECUTION_NODE_IN_USE"
    assert detail["details"]["workspace_count"] == 1
    assert db.query(ExecutionNode).filter_by(node_id="node-a").one() is not None
    db.delete(workspace)
    db.commit()
    deleted = client.delete("/api/admin/execution-nodes/node-a", headers=auth_headers(admin))
    assert deleted.status_code == 200 and deleted.json()["deleted"] is True
    assert registry.get("node-a") is None


@pytest.mark.parametrize(
    ("method", "path", "body"),
    [
        ("get", "/api/admin/execution-nodes", None),
        ("post", "/api/admin/execution-nodes", node_payload()),
        ("post", "/api/admin/execution-nodes/test-connection", {"node_id": "node-a"}),
        ("put", "/api/admin/execution-nodes/node-a", {"revision": 1}),
        ("patch", "/api/admin/execution-nodes/node-a/status", {"status": "draining", "revision": 1}),
        ("delete", "/api/admin/execution-nodes/node-a", None),
    ],
)
def test_execution_node_routes_require_admin(api, db, method, path, body):
    client, _, _, _ = api
    member = make_user(db, email="execution-member@example.com", is_admin=False)
    kwargs = {"headers": auth_headers(member)}
    if body is not None:
        kwargs["json"] = body
    response = getattr(client, method)(path, **kwargs)
    assert response.status_code == 403, response.text
    assert client.get("/api/admin/execution-nodes").status_code == 401


@pytest.mark.parametrize(
    "env_values",
    [
        {"WORKSPACE_AGENT_URL": "http://env-node.test:7000", "WORKSPACE_AGENT_TOKEN": ""},
        {"WORKSPACE_AGENT_URL": "", "WORKSPACE_AGENT_TOKEN": "orphan-token"},
        {"WORKSPACE_AGENT_URL": "ftp://env-node.test:7000", "WORKSPACE_AGENT_TOKEN": "env-token"},
        {
            "WORKSPACE_AGENT_URL": "http://env-node.test:7000",
            "WORKSPACE_AGENT_TOKEN": "env-token",
            "WORKSPACE_NODE_ID": "auto",
        },
        {
            "WORKSPACE_AGENT_URL": "http://env-node.test:7000",
            "WORKSPACE_AGENT_TOKEN": "env-token",
            "OPENCODE_SERVER_URL": "http://user:pass@env-node.test:4097",
        },
    ],
)
def test_startup_rejects_invalid_env_configuration(db, monkeypatch, env_values):
    bind_startup_session(db, monkeypatch)
    configure_env(monkeypatch, **env_values)
    with pytest.raises(ExecutionNodeConfigError):
        service.initialize_startup_nodes()
    assert db.query(ExecutionNode).count() == 0
    assert registry.has_nodes() is False


def test_startup_bootstraps_first_node_from_env_and_ignores_later_env(db, monkeypatch):
    bind_startup_session(db, monkeypatch)
    configure_env(
        monkeypatch,
        WORKSPACE_AGENT_URL="http://env-node.test:7000/",
        WORKSPACE_AGENT_TOKEN="env-agent-token-123",
        WORKSPACE_NODE_ID="env-node",
        WORKSPACE_STORAGE_STRATEGY="xfs_reflink",
        WORKSPACE_AGENT_TIMEOUT_SECONDS=123.0,
        OPENCODE_SERVER_URL="http://env-node.test:4097/",
        OPENCODE_SERVER_USERNAME="opencode-env",
        OPENCODE_SERVER_PASSWORD="env-opencode-password",
    )
    service.initialize_startup_nodes()
    db.expire_all()
    row = db.query(ExecutionNode).one()
    assert row.node_id == "env-node"
    assert row.display_name == "env-node"
    assert row.storage_strategy == "xfs_reflink"
    assert row.status == "enabled"
    assert row.workspace_agent_url == "http://env-node.test:7000"
    endpoints = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert endpoints["opencode"] == {
        "url": "http://env-node.test:4097",
        "username": "opencode-env",
        "password": "env-opencode-password",
    }
    assert "dsh" not in endpoints
    assert row.agent_address_generations == {"opencode": 1}
    assert row.max_workspaces == 50 and row.max_concurrent_sessions == 10
    assert row.revision == 1 and row.updated_by is None
    assert row.workspace_agent_token_encrypted != "env-agent-token-123"
    assert decrypt_secret(row.workspace_agent_token_encrypted) == "env-agent-token-123"
    config = registry.require("env-node")
    assert config.workspace_agent_token == "env-agent-token-123"
    assert config.storage_strategy == "xfs_reflink"
    assert config.agent_endpoint("opencode")["password"] == "env-opencode-password"
    assert config.agent_generation("opencode") == 1
    configure_env(monkeypatch, WORKSPACE_AGENT_URL="http://other-node.test:7000")
    service.initialize_startup_nodes()
    assert db.query(ExecutionNode).count() == 1
    assert registry.get("env-node") is not None and registry.get("other-node") is None


def test_startup_allows_zero_nodes_when_env_is_empty(db, monkeypatch):
    bind_startup_session(db, monkeypatch)
    service.initialize_startup_nodes()
    assert db.query(ExecutionNode).count() == 0
    assert registry.has_nodes() is False


def test_lifespan_starts_with_one_offline_node_and_marks_it_unhealthy(db, admin, monkeypatch):
    create_node(db, admin, "node-a")
    create_node(db, admin, "node-b")
    bind_startup_session(db, monkeypatch)

    feature = Mock(initialize=AsyncMock(), refresh=AsyncMock(), close=AsyncMock())
    monkeypatch.setattr(feature_runtime, "FeatureRuntime", Mock(return_value=feature))
    for module, attr in (
        (main.search_router, "start"),
        (main.search_router, "stop"),
        (main.ai_job_workers, "start_runtime_workers"),
        (main.ai_job_workers, "shutdown_runtime_workers"),
        (main, "shutdown_active_engines"),
        (main, "_shutdown_websocket_hubs"),
        (main, "close_redis_client"),
    ):
        monkeypatch.setattr(module, attr, AsyncMock())
    main.ai_job_workers.start_runtime_workers.return_value = 0
    monkeypatch.setattr(main, "shutdown_offload_executors", Mock())
    monkeypatch.setattr(main.ai_job_workers, "runtime_worker_health", lambda: {"healthy": True})
    monkeypatch.setattr(main.ai_job_workers, "process_containment_readiness", lambda: {"ok": True})

    async def idle():
        await asyncio.Event().wait()

    monkeypatch.setattr(main.pre_input_deadline_worker, "run_pre_input_worker", idle)
    monkeypatch.setattr(task_awareness_worker, "run_worker", idle)
    monkeypatch.setattr(task_list_listener, "run_listener", idle)
    monkeypatch.setattr(task_deletion, "run_worker", idle)
    monkeypatch.setattr(maintenance, "run_worker", idle)
    monkeypatch.setattr(node_health.health_monitor, "run_worker", idle)

    def handler(request):
        if request.url.host == "node-a.test":
            if request.url.path == "/health":
                return httpx.Response(
                    200,
                    json={
                        "node_id": "node-a",
                        "strategy": "worktree",
                        "data_root": "/srv/nodes/a",
                        "path_style": "posix",
                        "capacity": {"total": 100, "used": 10, "free": 90},
                    },
                )
            if request.url.path == "/api/info":
                return httpx.Response(200, json={"version": "2.4.2"})
        raise httpx.ConnectError("node offline", request=request)

    install_httpx_mock(monkeypatch, handler)

    async def fake_run_db_txn(body):
        result = body(db)
        db.commit()
        return result

    monkeypatch.setattr(node_health, "run_db_txn", fake_run_db_txn)

    async def scenario():
        async with main.app.router.lifespan_context(main.app):
            assert main.app.state.runtime_started is True
            assert health_monitor.get("node-a").health_status == "healthy"
            assert health_monitor.get("node-b").health_status == "unhealthy"
            assert "node_health" in main.app.state.background_workers

    asyncio.run(scenario())
    assert main.app.state.runtime_started is False
    assert registry.require("node-a").profile()["data_root"] == "/srv/nodes/a"


def test_reload_is_atomic_when_persisted_row_is_invalid(db, admin):
    create_node(db, admin, "node-a")
    bad = ExecutionNode(
        id=str(uuid.uuid4()),
        node_id="bad-node",
        display_name="Bad",
        workspace_agent_url="ftp://bad.test",
        workspace_agent_token_encrypted=encrypt_secret("bad-token"),
        agent_endpoints_encrypted=encrypt_agent_endpoints(
            {"opencode": {"url": "http://bad.test:4097", "username": "opencode", "password": ""}}
        ),
        agent_address_generations={"opencode": 1},
    )
    db.add(bad)
    db.flush()
    with pytest.raises(ExecutionNodeConfigError):
        registry.reload(db)
    assert registry.get("node-a") is not None
    assert registry.get("bad-node") is None
    db.rollback()
    assert registry.get("node-a") is not None


def test_registry_caches_clients_by_configuration_and_retires_old_ones(db, admin):
    create_node(db, admin, "node-a")
    first = registry.http_client("node-a")
    assert first.headers["Authorization"] == "Bearer agent-token-secret-1234567890"
    registry.reload(db)
    assert registry.http_client("node-a") is first
    service.update_node(
        db,
        "node-a",
        {"revision": 1, "workspace_agent_token": "rotated-token-1234567890"},
        admin.id,
    )
    db.commit()
    registry.reload(db)
    second = registry.http_client("node-a")
    assert second is not first and not first.is_closed
    assert second.headers["Authorization"] == "Bearer rotated-token-1234567890"
    service.update_node(
        db,
        "node-a",
        {"revision": 2, "workspace_agent_timeout_seconds": 12.0},
        admin.id,
    )
    db.commit()
    registry.reload(db)
    third = registry.http_client("node-a")
    assert third is not second and not second.is_closed
    assert third.timeout.read == 12.0
    registry.update_identity_cache("node-a", "/srv/cache", "posix")
    assert registry.require("node-a").profile()["data_root"] == "/srv/cache"
    with pytest.raises(ExecutionNodeError) as exc:
        registry.http_client("missing-node")
    assert exc.value.status_code == 404 and exc.value.code == "EXECUTION_NODE_NOT_FOUND"
    registry.clear()
    assert third.is_closed


def test_probe_all_nodes_isolates_offline_nodes_and_persists_healthy_identity(db, admin, monkeypatch):
    create_node(db, admin, "node-a")
    create_node(db, admin, "node-b")

    def handler(request):
        if request.url.host == "node-a.test":
            if request.url.path == "/health":
                return httpx.Response(
                    200,
                    json={
                        "node_id": "node-a",
                        "strategy": "worktree",
                        "data_root": "/srv/nodes/a",
                        "path_style": "posix",
                        "capacity": {"total": 100, "used": 10, "free": 90},
                    },
                )
            if request.url.path == "/api/info":
                return httpx.Response(200, json={"version": "2.4.2"})
        raise httpx.ConnectError("node offline", request=request)

    install_httpx_mock(monkeypatch, handler)

    async def fake_run_db_txn(body):
        result = body(db)
        db.commit()
        return result

    monkeypatch.setattr(node_health, "run_db_txn", fake_run_db_txn)
    snapshots = asyncio.run(health_monitor.probe_all_nodes(timeout=0.5))
    assert snapshots["node-a"].health_status == "healthy"
    assert snapshots["node-b"].health_status == "unhealthy"
    assert snapshots["node-b"].workspace_agent_ok is False
    assert snapshots["node-b"].agent_ok("opencode") is False
    assert snapshots["node-b"].workspace_agent_error_code == "WORKSPACE_AGENT_UNREACHABLE"
    assert snapshots["node-b"].agents["opencode"].error_code == "OPENCODE_UNREACHABLE"
    assert snapshots["node-b"].last_healthy_at is None
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    assert row.data_root == "/srv/nodes/a" and row.path_style == "posix"
    assert registry.require("node-a").profile()["data_root"] == "/srv/nodes/a"
    assert registry.require("node-b").data_root is None


def test_probe_all_nodes_turns_probe_exceptions_into_unhealthy_snapshots(db, admin, monkeypatch):
    create_node(db, admin, "node-a")

    async def exploding(node, *, timeout=4.0, previous=None):
        raise RuntimeError("probe exploded")

    monkeypatch.setattr(node_health, "probe_node_endpoints", exploding)
    snapshots = asyncio.run(health_monitor.probe_all_nodes(timeout=0.1))
    snapshot = snapshots["node-a"]
    assert snapshot.health_status == "unhealthy"
    assert snapshot.workspace_agent_error_code == "PROBE_FAILED"
    assert snapshot.agents["opencode"].error_code == "PROBE_FAILED"
    assert snapshot.consecutive_failures == 1


def test_ensure_checked_only_probes_unknown_cached_nodes(db, admin, monkeypatch):
    create_node(db, admin, "node-a")
    create_node(db, admin, "node-b")
    calls = []

    async def fake_probe(node, *, timeout=4.0, previous=None):
        calls.append((node.node_id, timeout))
        return healthy_snapshot(node.node_id)

    monkeypatch.setattr(node_health, "probe_node_endpoints", fake_probe)
    health_monitor.record_snapshot(unhealthy_snapshot("node-b"))
    nodes = registry.list_all()
    result = asyncio.run(health_monitor.ensure_checked(nodes, timeout=1.25))
    assert [call[0] for call in calls] == ["node-a"]
    assert calls[0][1] == 1.25
    assert result["node-a"].health_status == "healthy"
    assert health_monitor.get("node-b").health_status == "unhealthy"
    calls.clear()
    asyncio.run(health_monitor.ensure_checked(nodes, timeout=1.25))
    assert calls == []


def test_evaluate_node_selectability_priority():
    node = make_config(max_workspaces=2)
    healthy = healthy_snapshot("node-a")
    unhealthy = unhealthy_snapshot("node-a")
    full_usage = {"workspace_count": 2, "pending_workspace_count": 0}
    partial_usage = {"workspace_count": 1, "pending_workspace_count": 0}
    assert scheduler.evaluate_node_selectability(replace(node, status="disabled"), full_usage, unhealthy) == (
        False,
        "NODE_DISABLED",
    )
    assert scheduler.evaluate_node_selectability(replace(node, status="draining"), full_usage, unhealthy) == (
        False,
        "NODE_DRAINING",
    )
    assert scheduler.evaluate_node_selectability(node, full_usage, unhealthy) == (False, "NODE_UNHEALTHY")
    assert scheduler.evaluate_node_selectability(node, full_usage, None) == (False, "NODE_UNHEALTHY")
    assert scheduler.evaluate_node_selectability(node, full_usage, healthy) == (
        False,
        "NODE_WORKSPACE_QUOTA_EXCEEDED",
    )
    pending_usage = {"workspace_count": 1, "pending_workspace_count": 1}
    assert scheduler.evaluate_node_selectability(node, pending_usage, healthy) == (
        False,
        "NODE_WORKSPACE_QUOTA_EXCEEDED",
    )
    assert scheduler.evaluate_node_selectability(node, partial_usage, healthy) == (True, None)


def test_manual_node_selection_errors_and_success(db, admin):
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(db, target_node_id="missing", health_snapshots={})
    assert exc.value.status_code == 404 and exc.value.code == "EXECUTION_NODE_NOT_FOUND"
    create_node(db, admin, "node-a", status="disabled")
    healthy = {"node-a": healthy_snapshot("node-a")}
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(db, target_node_id="node-a", health_snapshots=healthy)
    assert exc.value.status_code == 409 and exc.value.code == "NODE_DISABLED"
    service.update_node_status(db, "node-a", "draining", 1, admin.id)
    db.commit()
    registry.reload(db)
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(db, target_node_id="node-a", health_snapshots=healthy)
    assert exc.value.status_code == 409 and exc.value.code == "NODE_DRAINING"
    service.update_node_status(db, "node-a", "enabled", 2, admin.id)
    db.commit()
    registry.reload(db)
    unhealthy = {"node-a": unhealthy_snapshot("node-a")}
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(db, target_node_id="node-a", health_snapshots=unhealthy)
    assert exc.value.status_code == 503 and exc.value.code == "NODE_UNHEALTHY"
    service.delete_node(db, "node-a", admin.id)
    db.commit()
    registry.reload(db)
    create_node(db, admin, "node-b", max_workspaces=1)
    workspace = create_workspace(db, admin, "node-b")
    full_health = {"node-b": healthy_snapshot("node-b")}
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(db, target_node_id="node-b", health_snapshots=full_health)
    assert exc.value.status_code == 409 and exc.value.code == "NODE_WORKSPACE_QUOTA_EXCEEDED"
    db.delete(workspace)
    db.commit()
    selected = scheduler.select_node_for_workspace(db, target_node_id="node-b", health_snapshots=full_health)
    assert isinstance(selected, ExecutionNodeConfig) and selected.node_id == "node-b"


def test_auto_selection_excludes_unavailable_nodes_and_ranks_by_load_and_disk(db, admin):
    create_node(db, admin, "node-draining", status="draining")
    create_node(db, admin, "node-disabled", status="disabled")
    create_node(db, admin, "node-full", max_workspaces=1)
    create_node(db, admin, "node-a")
    create_node(db, admin, "node-b")
    create_workspace(db, admin, "node-full")
    workspaces_a = [create_workspace(db, admin, "node-a", name=f"a-{index}") for index in range(4)]
    for workspace in workspaces_a[:2]:
        create_ai_job(db, admin, workspace.id)
    workspaces_b = [create_workspace(db, admin, "node-b", name=f"b-{index}") for index in range(5)]
    for workspace in workspaces_b[:2]:
        create_ai_job(db, admin, workspace.id)
    counts = scheduler.node_usage_counts(db, ["node-a", "node-b"])
    assert counts["node-a"]["workspace_count"] == 4
    assert counts["node-a"]["active_sessions"] == 2
    assert counts["node-a"]["active_jobs"] == 2
    assert counts["node-b"]["workspace_count"] == 5
    snapshots = {
        "node-draining": healthy_snapshot("node-draining"),
        "node-disabled": healthy_snapshot("node-disabled"),
        "node-full": healthy_snapshot("node-full"),
        "node-a": healthy_snapshot(
            "node-a",
            capacity={"total": 100, "used": 90, "free": 10},
        ),
        "node-b": healthy_snapshot(
            "node-b",
            capacity={"total": 100, "used": 10, "free": 90},
        ),
    }
    selected = scheduler.select_node_for_workspace(db, target_node_id="auto", health_snapshots=snapshots)
    assert selected.node_id == "node-b"
    neutral = {key: healthy_snapshot(key) for key in snapshots}
    selected_neutral = scheduler.select_node_for_workspace(db, health_snapshots=neutral)
    assert selected_neutral.node_id == "node-a"


def test_auto_selection_error_codes(db, admin):
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(db, health_snapshots={})
    assert exc.value.status_code == 503 and exc.value.code == "NO_EXECUTION_NODES"
    create_node(db, admin, "node-disabled", status="disabled")
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(
            db,
            health_snapshots={"node-disabled": healthy_snapshot("node-disabled")},
        )
    assert exc.value.status_code == 503 and exc.value.code == "NO_ENABLED_EXECUTION_NODES"
    service.delete_node(db, "node-disabled", admin.id)
    db.commit()
    registry.reload(db)
    create_node(db, admin, "node-a")
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(db, health_snapshots={"node-a": unhealthy_snapshot("node-a")})
    assert exc.value.status_code == 503 and exc.value.code == "NO_HEALTHY_EXECUTION_NODES"
    create_workspace(db, admin, "node-a")
    workspace = db.query(Workspace).filter(Workspace.name == "workspace").one()
    for index in range(9):
        create_workspace(db, admin, "node-a", name=f"fill-{index}")
    with pytest.raises(ExecutionNodeError) as exc:
        scheduler.select_node_for_workspace(db, health_snapshots={"node-a": healthy_snapshot("node-a")})
    assert exc.value.status_code == 503 and exc.value.code == "ALL_NODES_WORKSPACE_QUOTA_EXCEEDED"
    assert workspace is not None


def test_compute_node_heat_levels_ratios_and_hot_tasks():
    low = compute_node_heat(0, 0, 10, 0, 10)
    assert low["heat_level"] == "low" and 0 <= low["heat_score"] <= 15
    assert low["disk_used_ratio"] is None
    assert low["workspace_usage_ratio"] == 0.0 and low["session_usage_ratio"] == 0.0
    assert low["hot_task_count"] == 0

    medium = compute_node_heat(6, 0, 10, 4, 10, disk_used_ratio=0.5)
    assert medium["heat_level"] == "medium"
    assert medium["workspace_usage_ratio"] == 0.6 and medium["session_usage_ratio"] == 0.4
    assert medium["disk_used_ratio"] == 0.5
    high = compute_node_heat(8, 0, 10, 6, 10, disk_used_ratio=0.8)
    assert high["heat_level"] == "high"
    critical = compute_node_heat(10, 0, 10, 10, 10, disk_used_ratio=1.0)
    assert critical["heat_level"] == "critical" and critical["heat_score"] == 100
    pending = compute_node_heat(0, 5, 10, 0, 10, disk_used_ratio=0.0)
    assert pending["workspace_usage_ratio"] == 0.5
    base = compute_node_heat(2, 0, 10, 0, 10, disk_used_ratio=0.0)
    hotter = compute_node_heat(2, 0, 10, 0, 10, disk_used_ratio=0.0, hot_task_count=4)
    assert hotter["heat_score"] > base["heat_score"]
    assert hotter["hot_task_count"] == 4
    disk_peak = compute_node_heat(0, 0, 10, 0, 10, disk_used_ratio=0.90)
    assert disk_peak["heat_level"] == "critical" and disk_peak["heat_score"] >= 85
    disk_high = compute_node_heat(0, 0, 10, 0, 10, disk_used_ratio=0.75)
    assert disk_high["heat_level"] == "high" and disk_high["heat_score"] >= 70
    workspace_peak = compute_node_heat(8, 0, 10, 0, 10, disk_used_ratio=0.0)
    assert workspace_peak["heat_level"] == "high" and workspace_peak["heat_score"] >= 70
    session_peak = compute_node_heat(0, 0, 10, 9, 10, disk_used_ratio=0.0)
    assert session_peak["heat_level"] == "critical" and session_peak["heat_score"] >= 85
    for result in (
        low,
        medium,
        high,
        critical,
        pending,
        base,
        hotter,
        disk_peak,
        disk_high,
        workspace_peak,
        session_peak,
    ):
        assert 0 <= result["heat_score"] <= 100
        assert result["heat_level"] in {"low", "medium", "high", "critical"}


def test_update_node_rejects_storage_strategy_change_when_in_use(db, admin):
    create_node(db, admin, "node-a")
    create_workspace(db, admin, "node-a")
    with pytest.raises(ExecutionNodeError) as exc:
        service.update_node(db, "node-a", {"revision": 1, "storage_strategy": "xfs_reflink"}, admin.id)
    db.rollback()
    assert exc.value.status_code == 409 and exc.value.code == "EXECUTION_NODE_IN_USE"
    assert service.get_node(db, "node-a")["storage_strategy"] == "worktree"
    assert registry.require("node-a").storage_strategy == "worktree"

    workspace = db.query(Workspace).filter_by(name="workspace").one()
    db.delete(workspace)
    db.commit()
    create_pending_provision(db, admin, "node-a")
    with pytest.raises(ExecutionNodeError) as exc:
        service.update_node(db, "node-a", {"revision": 1, "storage_strategy": "xfs_reflink"}, admin.id)
    db.rollback()
    assert exc.value.code == "EXECUTION_NODE_IN_USE"
    detail = service.update_node(db, "node-a", {"revision": 1, "display_name": "Same strategy"}, admin.id)
    db.commit()
    registry.reload(db)
    assert detail["display_name"] == "Same strategy"


def test_update_node_reloads_registry_only_after_commit(db, admin):
    create_node(db, admin, "node-a")
    service.update_node(db, "node-a", {"revision": 1, "display_name": "Uncommitted"}, admin.id)
    assert registry.require("node-a").display_name == "Node node-a"
    db.rollback()
    assert registry.require("node-a").display_name == "Node node-a"
    service.update_node(db, "node-a", {"revision": 1, "display_name": "Committed"}, admin.id)
    db.commit()
    registry.reload(db)
    assert registry.require("node-a").display_name == "Committed"

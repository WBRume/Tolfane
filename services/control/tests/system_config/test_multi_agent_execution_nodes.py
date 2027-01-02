"""Multi-Agent execution node CRUD, DSH probe, backend removal safety and helpers."""

import asyncio
import json
import threading
import time
import uuid
from dataclasses import replace
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from pydantic import SecretStr
from sqlalchemy.orm import sessionmaker

from app.agents.registry import is_node_hosted_backend, node_hosted_backend_names
from app.config import settings
from app.core.feature_settings import feature_settings
from app.dependencies import get_db
from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.auth.models.user import Workspace
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.system_config.routers import admin_execution_nodes
from app.domains.system_config.services import execution_node_service as service
from app.workspace_node import health as node_health
from app.workspace_node.endpoint_store import (
    compute_next_generations,
    decrypt_agent_endpoints,
    serialize_public_agent_endpoints,
    validate_and_merge_agent_endpoints,
)
from app.workspace_node.registry import (
    ExecutionNodeConfigError,
    ExecutionNodeError,
    registry,
    validate_http_url,
)
from tests.conftest import auth_headers, make_user


class _DshWebHost:
    """Minimal real HTTP DSH WebHost with token exchange, cookie and JSON-RPC."""

    def __init__(self, *, mode: str = "ok"):
        self.mode = mode
        self.requests: list[dict] = []
        host = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format, *args):
                return

            def _json(self, status: int, payload, headers: dict | None = None) -> None:
                body = json.dumps(payload).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                for key, value in (headers or {}).items():
                    self.send_header(key, value)
                self.end_headers()
                try:
                    self.wfile.write(body)
                except (BrokenPipeError, ConnectionAbortedError, ConnectionResetError):
                    pass

            def _record(self, method: str, query: dict, body: str = "") -> None:
                host.requests.append(
                    {
                        "method": method,
                        "path": urlsplit(self.path).path,
                        "query": query,
                        "headers": {key.lower(): value for key, value in self.headers.items()},
                        "body": body,
                    }
                )

            def do_GET(self):
                parsed = urlsplit(self.path)
                self._record("GET", parse_qs(parsed.query))
                if host.mode == "auth":
                    self._json(401, {"error": "unauthorized"})
                    return
                if parsed.path in {"", "/"} and parse_qs(parsed.query).get("token"):
                    self._json(200, {"ok": True}, {"Set-Cookie": "dsh_session=cookie-ok; Path=/"})
                    return
                self._json(404, {"error": "not found"})

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length).decode("utf-8", errors="replace")
                parsed = urlsplit(self.path)
                self._record("POST", parse_qs(parsed.query), body)
                if host.mode == "auth":
                    self._json(401, {"error": "unauthorized"})
                    return
                if host.mode == "http_error":
                    self._json(500, {"error": "server"})
                    return
                if host.mode == "malformed":
                    self._json(200, {"unexpected": True})
                    return
                if host.mode == "invalid_json":
                    body = b"not-json"
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    try:
                        self.wfile.write(body)
                    except (BrokenPipeError, ConnectionAbortedError, ConnectionResetError):
                        pass
                    return
                if host.mode == "timeout":
                    time.sleep(0.6)
                    self._json(500, {"error": "late"})
                    return
                if parsed.path in {"/api/session/list", "/api/session.list"}:
                    self._json(200, {"result": {"ok": True, "value": {"items": []}}})
                    return
                self._json(404, {"error": "not found"})

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        hostname, port = self.server.server_address[:2]
        self.url = f"http://{hostname}:{port}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()


class _WorkspaceAgentServer:
    def __init__(self, *, node_id: str, token: str):
        self.node_id = node_id
        self.token = token
        host = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format, *args):
                return

            def do_GET(self):
                if self.headers.get("Authorization") != f"Bearer {host.token}":
                    self.send_response(401)
                    self.end_headers()
                    return
                payload = {
                    "node_id": host.node_id,
                    "strategy": "worktree",
                    "data_root": "/srv/nodes/dsh",
                    "path_style": "posix",
                    "capacity": {"total": 100, "used": 20, "free": 80},
                }
                body = json.dumps(payload).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        hostname, port = self.server.server_address[:2]
        self.url = f"http://{hostname}:{port}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()


@pytest.fixture(autouse=True)
def clean_multi_agent_state(monkeypatch):
    feature_settings.replace({})
    registry.clear()
    node_health.health_monitor.clear()
    monkeypatch.setattr(settings, "FEATURE_CONFIG_MASTER_KEY", SecretStr(""))
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_URL", "")
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_TOKEN", SecretStr(""))
    monkeypatch.setattr(settings, "OPENCODE_SERVER_URL", "http://127.0.0.1:4097")
    monkeypatch.setattr(settings, "DSH_SERVER_URL", "")
    monkeypatch.setattr(settings, "DSH_BROWSER_TOKEN", "")
    monkeypatch.setattr(settings, "DSH_BROWSER_COOKIE", "")
    yield
    feature_settings.replace({})
    registry.clear()
    node_health.health_monitor.clear()


@pytest.fixture
def admin(db):
    return make_user(db, email="multi-agent-admin@example.com", is_admin=True, display_name="Multi Agent Admin")


@pytest.fixture
def api(db, monkeypatch, admin):
    app = FastAPI()
    app.include_router(admin_execution_nodes.router, prefix="/api")
    app.dependency_overrides[get_db] = lambda: db

    async def fake_probe(node, *, timeout=4.0, previous=None):
        now = datetime.now(timezone.utc).isoformat()
        return node_health.NodeHealthSnapshot(
            node_id=node.node_id,
            health_status="healthy",
            workspace_agent_ok=True,
            agents={name: node_health.AgentHealthStatus(ok=True) for name in node.configured_backends()},
            latency_ms=3,
            last_checked_at=now,
            last_healthy_at=now,
        )

    monkeypatch.setattr(node_health, "probe_node_endpoints", fake_probe)
    with TestClient(app) as client:
        yield client, db, admin


def _opencode(url="http://node-a.test:4097", **extra):
    entry = {"url": url, "username": "opencode", "password": "opencode-password-secret-1234"}
    entry.update(extra)
    return entry


def _dsh(url="http://node-a.test:3080", **extra):
    entry = {
        "url": url,
        "browser_token": "dsh-token-secret-1234",
        "browser_cookie": "dsh_session=secret-cookie",
    }
    entry.update(extra)
    return entry


def node_payload(node_id="node-a", *, endpoints=None, **overrides):
    payload = {
        "node_id": node_id,
        "display_name": f"Node {node_id}",
        "description": "multi agent node",
        "storage_strategy": "worktree",
        "workspace_agent_url": f"http://{node_id}.test:7000",
        "workspace_agent_token": "agent-token-secret-1234567890",
        "workspace_agent_timeout_seconds": 45.0,
        "agent_endpoints": endpoints if endpoints is not None else {"opencode": _opencode()},
        "max_workspaces": 10,
        "max_concurrent_sessions": 4,
    }
    payload.update(overrides)
    return payload


def _create_node(db, admin, node_id="node-a", *, endpoints=None):
    detail = service.create_node(db, node_payload(node_id, endpoints=endpoints), admin.id)
    db.commit()
    registry.reload(db)
    return detail


def _workspace(db, owner, node_id, *, agent_backend=None, name=None):
    workspace = Workspace(
        id=str(uuid.uuid4()),
        name=name or f"ws-{uuid.uuid4().hex[:8]}",
        owner_id=owner.id,
        workspace_host={
            "node_id": node_id,
            "strategy": "worktree",
            "data_root": "/srv/nodes",
            "path_style": "posix",
        },
        agent_backend=agent_backend,
    )
    db.add(workspace)
    db.commit()
    return workspace


def test_agent_endpoint_helpers_validation_generations_and_public_shape():
    assert node_hosted_backend_names() == ("opencode", "dsh")
    assert is_node_hosted_backend("opencode") and is_node_hosted_backend("dsh")
    assert not is_node_hosted_backend("claude-code") and not is_node_hosted_backend(None)

    endpoints = validate_and_merge_agent_endpoints({"opencode": _opencode()})
    assert endpoints == {
        "opencode": {
            "url": "http://node-a.test:4097",
            "username": "opencode",
            "password": "opencode-password-secret-1234",
        }
    }
    merged = validate_and_merge_agent_endpoints(
        {
            "opencode": {
                "url": "http://node-a.test:4098/",
                "username": "opencode",
                "password": "",
            },
            "dsh": {"url": "http://node-a.test:3080", "browser_token": "", "browser_cookie": ""},
        },
        existing_endpoints=endpoints,
    )
    assert merged["opencode"]["url"] == "http://node-a.test:4098"
    assert merged["opencode"]["password"] == "opencode-password-secret-1234"
    assert merged["dsh"] == {"url": "http://node-a.test:3080", "browser_token": "", "browser_cookie": ""}

    generations = compute_next_generations(
        endpoints,
        merged,
        {"opencode": 4},
    )
    assert generations == {"opencode": 5, "dsh": 1}
    same = compute_next_generations(merged, merged, {"opencode": 5, "dsh": 1})
    assert same == {"opencode": 5, "dsh": 1}

    public = serialize_public_agent_endpoints(merged, generations)
    assert public == {
        "opencode": {
            "url": "http://node-a.test:4098",
            "username": "opencode",
            "has_password": True,
            "password_masked": "********",
            "address_generation": 5,
        },
        "dsh": {
            "url": "http://node-a.test:3080",
            "has_browser_token": False,
            "browser_token_masked": "",
            "has_browser_cookie": False,
            "browser_cookie_masked": "",
            "address_generation": 1,
        },
    }

    for raw in (
        {},
        {"opencode": None},
        {"opencode": {"enabled": False}},
        {"unknown": _dsh()},
        {"dsh": {"browser_token": "missing-url"}},
        {"dsh": {"url": "http://node.test", "browser_token": "abc********def"}},
        {"opencode": {"url": "ftp://node.test", "username": "opencode"}},
    ):
        with pytest.raises(ExecutionNodeConfigError):
            validate_and_merge_agent_endpoints(raw)


def test_pure_opencode_and_pure_dsh_nodes_encrypt_mask_and_validate(api):
    client, db, admin = api
    headers = auth_headers(admin)

    created = client.post(
        "/api/admin/execution-nodes",
        json=node_payload("node-opencode", endpoints={"opencode": _opencode("http://oc.test:4097")}),
        headers=headers,
    )
    assert created.status_code == 201, created.text
    body = created.json()
    assert set(body["agent_endpoints"]) == {"opencode"}
    assert body["agent_endpoints"]["opencode"]["password_masked"] == "********"
    assert "opencode-password-secret-1234" not in created.text

    created_dsh = client.post(
        "/api/admin/execution-nodes",
        json=node_payload("node-dsh", endpoints={"dsh": _dsh("http://dsh.test:3080")}),
        headers=headers,
    )
    assert created_dsh.status_code == 201, created_dsh.text
    dsh_body = created_dsh.json()
    assert set(dsh_body["agent_endpoints"]) == {"dsh"}
    assert dsh_body["agent_endpoints"]["dsh"] == {
        "url": "http://dsh.test:3080",
        "has_browser_token": True,
        "browser_token_masked": "********",
        "has_browser_cookie": True,
        "browser_cookie_masked": "********",
        "address_generation": 1,
    }
    assert dsh_body["health"]["agents"]["dsh"]["ok"] is True
    assert "dsh-token-secret-1234" not in created_dsh.text
    assert "dsh_session=secret-cookie" not in created_dsh.text
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-dsh").one()
    assert "dsh-token-secret-1234" not in row.agent_endpoints_encrypted
    stored = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert set(stored) == {"dsh"}
    assert stored["dsh"]["browser_token"] == "dsh-token-secret-1234"
    assert stored["dsh"]["browser_cookie"] == "dsh_session=secret-cookie"
    assert row.agent_address_generations == {"dsh": 1}

    invalid_payloads = [
        node_payload("bad-empty", endpoints={}),
        node_payload("bad-disabled", endpoints={"opencode": {"enabled": False}}),
        node_payload("bad-unknown", endpoints={"future-agent": {"url": "http://x.test"}}),
        node_payload("bad-mask", endpoints={"dsh": _dsh(browser_token="token-********-abc")}),
        node_payload(
            "bad-conflict",
            endpoints={"dsh": _dsh(clear_browser_cookie=True)},
        ),
        node_payload("bad-url", endpoints={"dsh": _dsh(url="http://user:pass@dsh.test:3080")}),
        node_payload(
            "bad-clear",
            endpoints={"opencode": _opencode(password="secret", clear_password=True)},
        ),
    ]
    for payload in invalid_payloads:
        response = client.post("/api/admin/execution-nodes", json=payload, headers=headers)
        assert response.status_code == 422, (payload["node_id"], response.text)
        assert "********" not in response.text


def test_dual_backend_generations_are_independent_and_secrets_preserve_and_clear(api):
    client, db, admin = api
    headers = auth_headers(admin)
    created = client.post(
        "/api/admin/execution-nodes",
        json=node_payload(
            "node-dual",
            endpoints={
                "opencode": _opencode("http://dual.test:4097"),
                "dsh": _dsh("http://dual.test:3080"),
            },
        ),
        headers=headers,
    )
    assert created.status_code == 201, created.text
    body = created.json()
    assert set(body["agent_endpoints"]) == {"opencode", "dsh"}
    assert body["agent_endpoints"]["opencode"]["address_generation"] == 1
    assert body["agent_endpoints"]["dsh"]["address_generation"] == 1

    revision = body["revision"]
    updated = client.put(
        "/api/admin/execution-nodes/node-dual",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {
                "opencode": {"url": "http://dual.test:4097", "username": "opencode", "password": ""},
                "dsh": {"url": "http://dual.test:3081", "browser_token": "", "browser_cookie": ""},
            },
        },
    )
    assert updated.status_code == 200, updated.text
    revision = updated.json()["revision"]
    assert updated.json()["agent_endpoints"]["opencode"]["address_generation"] == 1
    assert updated.json()["agent_endpoints"]["dsh"]["address_generation"] == 2
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-dual").one()
    stored = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert stored["opencode"]["password"] == "opencode-password-secret-1234"
    assert stored["dsh"]["browser_token"] == "dsh-token-secret-1234"
    assert stored["dsh"]["browser_cookie"] == "dsh_session=secret-cookie"
    assert row.agent_address_generations == {"opencode": 1, "dsh": 2}

    opencode_changed = client.put(
        "/api/admin/execution-nodes/node-dual",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {
                "opencode": {"url": "http://dual.test:4098", "username": "opencode", "password": ""},
                "dsh": {"url": "http://dual.test:3081", "browser_token": "", "browser_cookie": ""},
            },
        },
    )
    assert opencode_changed.status_code == 200
    revision = opencode_changed.json()["revision"]
    assert opencode_changed.json()["agent_endpoints"]["opencode"]["address_generation"] == 2
    assert opencode_changed.json()["agent_endpoints"]["dsh"]["address_generation"] == 2

    token_replaced = client.put(
        "/api/admin/execution-nodes/node-dual",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {
                "opencode": {"url": "http://dual.test:4098", "username": "opencode", "password": ""},
                "dsh": {
                    "url": "http://dual.test:3081",
                    "browser_token": "new-dsh-token",
                    "browser_cookie": "",
                },
            },
        },
    )
    assert token_replaced.status_code == 200, token_replaced.text
    revision = token_replaced.json()["revision"]
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-dual").one()
    stored = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert stored["dsh"]["browser_token"] == "new-dsh-token"
    assert stored["dsh"]["browser_cookie"] == "dsh_session=secret-cookie"
    assert row.agent_address_generations["dsh"] == 2

    cleared = client.put(
        "/api/admin/execution-nodes/node-dual",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {
                "opencode": {"url": "http://dual.test:4098", "username": "opencode", "clear_password": True},
                "dsh": {
                    "url": "http://dual.test:3081",
                    "clear_browser_token": True,
                    "clear_browser_cookie": True,
                },
            },
        },
    )
    assert cleared.status_code == 200, cleared.text
    assert cleared.json()["agent_endpoints"]["opencode"]["has_password"] is False
    assert cleared.json()["agent_endpoints"]["dsh"]["has_browser_token"] is False
    assert cleared.json()["agent_endpoints"]["dsh"]["has_browser_cookie"] is False
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-dual").one()
    stored = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert stored["opencode"]["password"] == ""
    assert stored["dsh"]["browser_token"] == ""
    assert stored["dsh"]["browser_cookie"] == ""
    assert row.agent_address_generations == {"opencode": 2, "dsh": 2}


def test_removing_agent_backend_in_use_is_rejected_but_unused_backend_can_be_removed(api, monkeypatch):
    client, db, admin = api
    headers = auth_headers(admin)
    created = client.post(
        "/api/admin/execution-nodes",
        json=node_payload(
            "node-in-use",
            endpoints={
                "opencode": _opencode("http://in-use.test:4097"),
                "dsh": _dsh("http://in-use.test:3080"),
            },
        ),
        headers=headers,
    )
    assert created.status_code == 201, created.text
    workspace = _workspace(db, admin, "node-in-use", agent_backend=None)
    revision = created.json()["revision"]

    rejected = client.put(
        "/api/admin/execution-nodes/node-in-use",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {"dsh": _dsh("http://in-use.test:3080", browser_token="", browser_cookie="")},
        },
    )
    assert rejected.status_code == 409, rejected.text
    assert rejected.json()["detail"]["code"] == "EXECUTION_NODE_IN_USE"
    assert "opencode" in rejected.json()["detail"]["details"]["backends"]

    removed_dsh = client.put(
        "/api/admin/execution-nodes/node-in-use",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {"opencode": _opencode("http://in-use.test:4097", password="")},
        },
    )
    assert removed_dsh.status_code == 200, removed_dsh.text
    assert set(removed_dsh.json()["agent_endpoints"]) == {"opencode"}
    assert "dsh" not in removed_dsh.json()["agent_endpoints"]

    # Re-add DSH, then make the workspace explicitly use DSH and add an active job.
    revision = removed_dsh.json()["revision"]
    readded = client.put(
        "/api/admin/execution-nodes/node-in-use",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {
                "opencode": _opencode("http://in-use.test:4097", password=""),
                "dsh": _dsh("http://in-use.test:3080", browser_token="", browser_cookie=""),
            },
        },
    )
    assert readded.status_code == 200
    revision = readded.json()["revision"]
    workspace.agent_backend = "dsh"
    job = AiJob(
        id=str(uuid.uuid4()),
        channel=AiJobChannel.TASK_CHAT,
        queue_key=f"ws-{workspace.id}",
        status=AiJobStatus.RUNNING,
        creator_id=admin.id,
        workspace_id=workspace.id,
        process_execution_kind="REMOTE_SESSION",
    )
    db.add(job)
    db.commit()
    rejected_dsh = client.put(
        "/api/admin/execution-nodes/node-in-use",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {"opencode": _opencode("http://in-use.test:4097", password="")},
        },
    )
    assert rejected_dsh.status_code == 409
    assert rejected_dsh.json()["detail"]["code"] == "EXECUTION_NODE_IN_USE"
    assert "dsh" in rejected_dsh.json()["detail"]["details"]["backends"]

    # A workspace inheriting the platform default DSH backend also blocks DSH removal.
    feature_settings.replace({"AGENT_BACKEND": "dsh"})
    workspace.agent_backend = None
    job.status = AiJobStatus.SUCCESS
    db.commit()
    inherited = client.put(
        "/api/admin/execution-nodes/node-in-use",
        headers=headers,
        json={
            "revision": revision,
            "agent_endpoints": {"opencode": _opencode("http://in-use.test:4097", password="")},
        },
    )
    assert inherited.status_code == 409
    assert "dsh" in inherited.json()["detail"]["details"]["backends"]


def test_startup_bootstraps_dsh_and_opencode_endpoints_from_env(db, monkeypatch):
    factory = sessionmaker(autocommit=False, autoflush=False, bind=db.get_bind())
    monkeypatch.setattr(service, "SessionLocal", factory)
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_URL", "http://env-node.test:7000")
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_TOKEN", SecretStr("env-agent-token"))
    monkeypatch.setattr(settings, "WORKSPACE_NODE_ID", "env-dsh-node")
    monkeypatch.setattr(settings, "OPENCODE_SERVER_URL", "http://env-node.test:4097")
    monkeypatch.setattr(settings, "OPENCODE_SERVER_USERNAME", "env-user")
    monkeypatch.setattr(settings, "OPENCODE_SERVER_PASSWORD", "env-password")
    monkeypatch.setattr(settings, "DSH_SERVER_URL", "http://env-node.test:3080")
    monkeypatch.setattr(settings, "DSH_BROWSER_TOKEN", "env-dsh-token")
    monkeypatch.setattr(settings, "DSH_BROWSER_COOKIE", "env-dsh-cookie")
    service.initialize_startup_nodes()
    db.expire_all()
    row = db.query(ExecutionNode).one()
    endpoints = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert endpoints == {
        "opencode": {
            "url": "http://env-node.test:4097",
            "username": "env-user",
            "password": "env-password",
        },
        "dsh": {
            "url": "http://env-node.test:3080",
            "browser_token": "env-dsh-token",
            "browser_cookie": "env-dsh-cookie",
        },
    }
    assert row.agent_address_generations == {"opencode": 1, "dsh": 1}
    config = registry.require("env-dsh-node")
    assert config.configured_backends() == ("opencode", "dsh")
    assert config.has_agent("dsh") and config.has_agent("opencode")
    assert config.agent_adapter_kwargs("dsh") == {
        "server_url": "http://env-node.test:3080",
        "browser_token": "env-dsh-token",
        "browser_cookie": "env-dsh-cookie",
    }
    assert config.agent_generation("opencode") == 1 and config.agent_generation("dsh") == 1


def test_dsh_probe_uses_real_webhost_jsonrpc_and_token_exchange_without_leaking_secrets():
    from app.workspace_node.endpoint_store import probe_agent_endpoint

    with _DshWebHost() as host:
        result = asyncio.run(
            probe_agent_endpoint(
                "dsh",
                {"url": host.url, "browser_token": "token-secret-value", "browser_cookie": ""},
                timeout=10.0,
            )
        )
        public = result.as_public_dict()
        assert result.ok is True, public
        assert result.error_code is None
        assert result.details == {"auth_mode": "token"}
        assert any(request["method"] == "GET" and request["path"] == "/" for request in host.requests)
        assert any(request["method"] == "POST" and request["path"] == "/api/session/list" for request in host.requests)
        exchange = next(request for request in host.requests if request["method"] == "GET")
        assert exchange["query"].get("token") == ["token-secret-value"]
        post = next(request for request in host.requests if request["method"] == "POST")
        assert "dsh_session=cookie-ok" in post["headers"].get("cookie", "")
        serialized = json.dumps(public)
        assert "token-secret-value" not in serialized
        assert "cookie-ok" not in serialized

    with _DshWebHost(mode="auth") as host:
        auth_failed = asyncio.run(
            probe_agent_endpoint(
                "dsh",
                {"url": host.url, "browser_token": "token-secret-value", "browser_cookie": ""},
                timeout=10.0,
            )
        )
        assert auth_failed.ok is False and auth_failed.error_code == "DSH_AUTH_FAILED"
        assert "token-secret-value" not in json.dumps(auth_failed.as_public_dict())

    for mode, code in (
        ("http_error", "DSH_HTTP_ERROR"),
        ("malformed", "DSH_INVALID_RESPONSE"),
        ("invalid_json", "DSH_INVALID_RESPONSE"),
        ("timeout", "DSH_TIMEOUT"),
    ):
        with _DshWebHost(mode=mode) as host:
            failed = asyncio.run(
                probe_agent_endpoint(
                    "dsh",
                    {"url": host.url, "browser_token": "", "browser_cookie": "dsh_session=cookie-secret"},
                    timeout=0.15 if mode == "timeout" else 10.0,
                )
            )
            assert failed.ok is False and failed.error_code == code, (mode, failed)
            text = json.dumps(failed.as_public_dict())
            assert "cookie-secret" not in text
            assert "Traceback" not in text and "not-json" not in text


def test_dsh_health_probe_and_connection_test_route_through_real_webhost(db, admin):
    with _DshWebHost() as dsh_host, _WorkspaceAgentServer(node_id="node-dsh", token="agent-token") as agent_host:
        detail = _create_node(
            db,
            admin,
            "node-dsh",
            endpoints={
                "dsh": _dsh(
                    dsh_host.url,
                    browser_token="token-secret-value",
                    browser_cookie="",
                )
            },
        )
        assert detail["agent_endpoints"]["dsh"]["url"] == dsh_host.url

        config = registry.require("node-dsh")
        config = replace(
            config,
            workspace_agent_url=agent_host.url,
            workspace_agent_token="agent-token",
            agent_endpoints={
                "dsh": {
                    "url": dsh_host.url,
                    "browser_token": "token-secret-value",
                    "browser_cookie": "",
                }
            },
        )
        registry.register(config)
        snapshot = asyncio.run(node_health.probe_node_endpoints(config, timeout=10.0))
        assert snapshot.health_status == "healthy"
        assert snapshot.workspace_agent_ok is True
        assert snapshot.agent_ok("dsh") is True
        assert list(snapshot.agents) == ["dsh"]
        assert snapshot.identity["data_root"] == "/srv/nodes/dsh"
        assert snapshot.agents["dsh"].error is None

        result = asyncio.run(
            service.test_connection(
                db,
                {
                    "existing_node_id": "node-dsh",
                    "workspace_agent_url": agent_host.url,
                    "workspace_agent_token": "agent-token",
                },
            )
        )
        assert result["ok"] is True, result
        assert result["health_status"] == "healthy"
        assert result["agents"]["dsh"]["ok"] is True
        assert "token-secret-value" not in json.dumps(result)


def test_agent_endpoint_validation_normalizes_urls_and_rejects_unknown_fields():
    assert validate_http_url("https://Host:8443/a/", "地址") == "https://Host:8443/a"
    with pytest.raises(ExecutionNodeConfigError):
        validate_and_merge_agent_endpoints(
            {"dsh": {"url": "http://node.test:3080", "browser_token": "x", "extra": "no"}}
        )
    with pytest.raises(ExecutionNodeConfigError):
        validate_and_merge_agent_endpoints(None)


def test_test_connection_clear_opencode_password_skips_saved_secret(db, admin, monkeypatch):
    _create_node(db, admin, "node-a")
    seen = []

    async def fake_probe(node, *, timeout=4.0, previous=None):
        seen.append(node.agent_endpoint("opencode")["password"])
        now = datetime.now(timezone.utc).isoformat()
        return node_health.NodeHealthSnapshot(
            node_id=node.node_id,
            health_status="healthy",
            workspace_agent_ok=True,
            agents={"opencode": node_health.AgentHealthStatus(ok=True)},
            latency_ms=2,
            last_checked_at=now,
            last_healthy_at=now,
        )

    monkeypatch.setattr(node_health, "probe_node_endpoints", fake_probe)
    result = asyncio.run(
        service.test_connection(
            db,
            {
                "existing_node_id": "node-a",
                "agent_endpoints": {
                    "opencode": {
                        "url": "http://node-a.test:4097",
                        "username": "opencode",
                        "clear_password": True,
                    }
                },
            },
        )
    )
    assert result["ok"] is True and seen == [""]
    assert result["agents"]["opencode"]["ok"] is True
    with pytest.raises(ExecutionNodeError) as exc:
        asyncio.run(
            service.test_connection(
                db,
                {
                    "existing_node_id": "node-a",
                    "agent_endpoints": {
                        "opencode": {
                            "url": "http://node-a.test:4097",
                            "username": "opencode",
                            "clear_password": True,
                            "password": "conflicting-password",
                        }
                    },
                },
            )
        )
    assert exc.value.status_code == 422 and exc.value.code == "EXECUTION_NODE_INVALID"

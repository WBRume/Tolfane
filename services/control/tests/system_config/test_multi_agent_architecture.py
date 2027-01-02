"""Architecture guards and true pluggable node-hosted Agent end-to-end coverage."""

import asyncio
import json
from datetime import datetime, timezone
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from pydantic import SecretStr

from app.agents import registry
from app.agents.adapters.mock.mock_adapter import MockAdapter
from app.agents.contract import AgentCapabilities, AgentProbeResult
from app.agents.registration import EndpointFieldSchema
from app.agents.selection import create_agent_backend_by_name
from app.agents.service_binding import configured_service
from app.config import settings
from app.core.feature_settings import feature_settings
from app.dependencies import get_db
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.system_config.routers import admin_execution_nodes
from app.domains.system_config.services import capability_probe
from app.domains.system_config.services import execution_node_service as service
from app.workspace_node import health as node_health
from app.workspace_node import scheduler
from app.workspace_node.endpoint_store import decrypt_agent_endpoints
from app.workspace_node.registry import registry as node_registry
from tests.conftest import auth_headers, make_user

CONTROL_ROOT = Path(__file__).resolve().parents[2]
CUSTOM_NAME = "custom-webhost"


class CustomWebHostAdapter(MockAdapter):
    name = CUSTOM_NAME
    capabilities = AgentCapabilities(
        supports_resume=True,
        supports_tool_binding=False,
        preferred_mode="server",
        execution_kind="REMOTE_SESSION",
    )
    probe_calls: list = []
    closed_instances: list = []

    def __init__(
        self,
        server_url: str = "",
        *,
        region: str = "us-east",
        api_token: str = "",
        runtime_credentials: bool = False,
    ) -> None:
        super().__init__()
        self.server_url = server_url
        self.region = region
        self.api_token = api_token
        self.runtime_credentials = runtime_credentials
        self.closed = False

    async def probe_health(self, *, timeout: float = 4.0) -> AgentProbeResult:
        self.__class__.probe_calls.append(self)
        return AgentProbeResult(
            ok=True,
            latency_ms=7,
            version=None,
            details={"region": self.region, "has_token": bool(self.api_token)},
        )

    async def close(self) -> None:
        self.closed = True
        self.__class__.closed_instances.append(self)
        await super().close()


@pytest.fixture(autouse=True)
def clean_architecture_state(monkeypatch):
    feature_settings.replace({})
    monkeypatch.setattr(settings, "FEATURE_CONFIG_MASTER_KEY", SecretStr(""))
    yield
    feature_settings.replace({})


@pytest.fixture
def custom_backend(monkeypatch):
    registered = registry.registered_backends()
    monkeypatch.setattr(registry, "AGENT_BACKENDS", dict(registered))
    CustomWebHostAdapter.probe_calls = []
    CustomWebHostAdapter.closed_instances = []
    registry.register_backend(
        CUSTOM_NAME,
        CustomWebHostAdapter,
        label="Custom WebHost (Server)",
        short_label="Custom",
        description="测试用可插拔节点托管 Agent。",
        node_hosted=True,
        status="active",
        endpoint_fields=(
            EndpointFieldSchema(
                key="url",
                parameter="server_url",
                label="Custom 服务地址",
                kind="url",
                required=True,
                max_length=500,
                placeholder="http://127.0.0.1:8080",
                env="CUSTOM_WEBHOST_URL",
                address_key=True,
            ),
            EndpointFieldSchema(
                key="region",
                parameter="region",
                label="Custom 区域",
                kind="text",
                required=False,
                default="us-east",
                max_length=64,
                placeholder="us-east",
                env="CUSTOM_WEBHOST_REGION",
            ),
            EndpointFieldSchema(
                key="api_token",
                parameter="api_token",
                label="Custom Token",
                kind="secret",
                required=False,
                clearable=True,
                full_width=True,
                env="CUSTOM_WEBHOST_TOKEN",
            ),
        ),
    )
    return CUSTOM_NAME


def _custom_payload(node_id="node-custom", *, token="custom-secret-token"):
    return {
        "node_id": node_id,
        "display_name": f"Node {node_id}",
        "description": "custom node",
        "storage_strategy": "worktree",
        "workspace_agent_url": f"http://{node_id}.test:7000",
        "workspace_agent_token": "agent-token-secret-1234567890",
        "workspace_agent_timeout_seconds": 45.0,
        "agent_endpoints": {
            CUSTOM_NAME: {
                "url": "http://custom-a.test:8080/",
                "region": "eu-west",
                "api_token": token,
            }
        },
        "max_workspaces": 10,
        "max_concurrent_sessions": 4,
    }


@pytest.fixture
def api(db, monkeypatch):
    admin = make_user(db, email="architecture-admin@example.com", is_admin=True, display_name="Architecture Admin")
    app = FastAPI()
    app.include_router(admin_execution_nodes.router, prefix="/api")
    app.dependency_overrides[get_db] = lambda: db

    async def fake_probe(node, *, timeout=4.0, previous=None):
        now = datetime.now(timezone.utc).isoformat()
        return node_health.NodeHealthSnapshot(
            node_id=node.node_id,
            health_status="healthy",
            workspace_agent_ok=True,
            agents={name: AgentProbeResult(ok=True) for name in node.configured_backends()},
            latency_ms=3,
            last_checked_at=now,
            last_healthy_at=now,
        )

    monkeypatch.setattr(node_health, "probe_node_endpoints", fake_probe)
    with TestClient(app) as client:
        yield client, db, admin


def test_workspace_node_has_no_concrete_agent_hardcoding():
    workspace_node = CONTROL_ROOT / "app" / "workspace_node"
    assert not (workspace_node / "agent_endpoints.py").exists()
    forbidden = ("opencode", "dsh", "OPENCODE_SERVER_", "DSH_")
    for path in sorted(workspace_node.glob("*.py")):
        source = path.read_text(encoding="utf-8")
        for token in forbidden:
            assert token not in source, f"{path.name} contains {token!r}"


def test_agent_core_does_not_import_workspace_node():
    agents = CONTROL_ROOT / "app" / "agents"
    for name in ("contract.py", "registration.py", "registry.py"):
        source = (agents / name).read_text(encoding="utf-8")
        assert "workspace_node" not in source, name


def test_no_static_node_backend_registries_remain():
    for path in sorted((CONTROL_ROOT / "app").rglob("*.py")):
        source = path.read_text(encoding="utf-8")
        assert "NODE_AGENT_SPECS" not in source, path
        assert "SERVER_AGENTS" not in source, path


def test_custom_node_hosted_adapter_is_pluggable_through_admin_storage(custom_backend, api):
    client, db, admin = api
    headers = auth_headers(admin)

    listed = client.get("/api/admin/execution-nodes", headers=headers)
    assert listed.status_code == 200, listed.text
    schemas = {item["name"]: item for item in listed.json()["agent_schemas"]}
    assert {CUSTOM_NAME, "opencode", "dsh"} <= set(schemas)
    schema = schemas[CUSTOM_NAME]
    assert schema["label"] == "Custom WebHost (Server)"
    assert schema["short_label"] == "Custom"
    assert schema["description"] == "测试用可插拔节点托管 Agent。"
    assert schema["status"] == "active"
    assert [field["key"] for field in schema["fields"]] == ["url", "region", "api_token"]
    assert schema["fields"][0]["address_key"] is True
    assert schema["fields"][1]["default"] == "us-east"
    assert schema["fields"][2]["kind"] == "secret" and schema["fields"][2]["clearable"] is True
    assert "parameter" not in schema["fields"][0]

    created = client.post("/api/admin/execution-nodes", json=_custom_payload(), headers=headers)
    assert created.status_code == 201, created.text
    body = created.json()
    assert body["agent_endpoints"][CUSTOM_NAME] == {
        "url": "http://custom-a.test:8080",
        "region": "eu-west",
        "has_api_token": True,
        "api_token_masked": "********",
        "address_generation": 1,
    }
    assert "custom-secret-token" not in created.text

    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-custom").one()
    assert "custom-secret-token" not in row.agent_endpoints_encrypted
    stored = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert stored[CUSTOM_NAME] == {
        "url": "http://custom-a.test:8080",
        "region": "eu-west",
        "api_token": "custom-secret-token",
    }
    assert row.agent_address_generations == {CUSTOM_NAME: 1}
    config = node_registry.require("node-custom")
    assert config.configured_backends() == (CUSTOM_NAME,)
    assert config.agent_adapter_kwargs(CUSTOM_NAME) == {
        "server_url": "http://custom-a.test:8080",
        "region": "eu-west",
        "api_token": "custom-secret-token",
    }

    preserved = client.put(
        "/api/admin/execution-nodes/node-custom",
        headers=headers,
        json={
            "revision": body["revision"],
            "agent_endpoints": {
                CUSTOM_NAME: {"url": "http://custom-a.test:8080", "region": "ap-east", "api_token": ""}
            },
        },
    )
    assert preserved.status_code == 200, preserved.text
    body = preserved.json()
    endpoint = body["agent_endpoints"][CUSTOM_NAME]
    assert endpoint["has_api_token"] is True and endpoint["api_token_masked"] == "********"
    assert endpoint["region"] == "ap-east"
    assert endpoint["address_generation"] == 1

    moved = client.put(
        "/api/admin/execution-nodes/node-custom",
        headers=headers,
        json={
            "revision": body["revision"],
            "agent_endpoints": {
                CUSTOM_NAME: {"url": "http://custom-b.test:8080", "region": "ap-east", "api_token": ""}
            },
        },
    )
    assert moved.status_code == 200, moved.text
    body = moved.json()
    assert body["agent_endpoints"][CUSTOM_NAME]["address_generation"] == 2
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-custom").one()
    assert decrypt_agent_endpoints(row.agent_endpoints_encrypted)[CUSTOM_NAME]["api_token"] == "custom-secret-token"

    cleared = client.put(
        "/api/admin/execution-nodes/node-custom",
        headers=headers,
        json={
            "revision": body["revision"],
            "agent_endpoints": {
                CUSTOM_NAME: {"url": "http://custom-b.test:8080", "region": "ap-east", "clear_api_token": True}
            },
        },
    )
    assert cleared.status_code == 200, cleared.text
    assert cleared.json()["agent_endpoints"][CUSTOM_NAME]["has_api_token"] is False
    assert cleared.json()["agent_endpoints"][CUSTOM_NAME]["api_token_masked"] == ""
    db.expire_all()
    row = db.query(ExecutionNode).filter_by(node_id="node-custom").one()
    stored = decrypt_agent_endpoints(row.agent_endpoints_encrypted)
    assert stored[CUSTOM_NAME]["api_token"] == ""
    assert row.agent_address_generations == {CUSTOM_NAME: 2}


def test_custom_node_hosted_adapter_probe_scheduler_routing_and_capability_probe(custom_backend, db, monkeypatch):
    admin = make_user(db, email="architecture-flow-admin@example.com", is_admin=True)
    service.create_node(db, _custom_payload(), admin.id)
    db.commit()
    node_registry.reload(db)
    config = node_registry.require("node-custom")

    async def fake_workspace_probe(*args, **kwargs):
        return {
            "ok": True,
            "latency_ms": 2,
            "error_code": None,
            "error": None,
            "identity": {
                "node_id": "node-custom",
                "strategy": "worktree",
                "data_root": "/srv/custom",
                "path_style": "posix",
            },
            "capacity": {"total": 100, "used": 10, "free": 90},
        }

    monkeypatch.setattr(node_health, "probe_workspace_agent", fake_workspace_probe)
    snapshot = asyncio.run(node_health.probe_node_endpoints(config, timeout=1.5))
    assert snapshot.health_status == "healthy"
    assert snapshot.workspace_agent_ok is True
    result = snapshot.agents[CUSTOM_NAME]
    assert result.ok is True
    assert result.details == {"region": "eu-west", "has_token": True}
    assert node_health.serialize_health_snapshot(snapshot)["agents"][CUSTOM_NAME]["details"] == {
        "region": "eu-west",
        "has_token": True,
    }
    assert CustomWebHostAdapter.probe_calls, "custom adapter probe_health must be invoked"
    called = CustomWebHostAdapter.probe_calls[-1]
    assert called.runtime_credentials is False
    assert called.server_url == "http://custom-a.test:8080"
    assert called.region == "eu-west"
    assert called.api_token == "custom-secret-token"
    assert CustomWebHostAdapter.closed_instances and CustomWebHostAdapter.closed_instances[-1].closed is True
    serialized = json.dumps(node_health.serialize_health_snapshot(snapshot))
    assert "custom-secret-token" not in serialized

    node_health.health_monitor.record_snapshot(snapshot)
    selected = scheduler.select_node_for_workspace(
        db,
        required_backend=CUSTOM_NAME,
        health_snapshots={"node-custom": snapshot},
    )
    assert selected.node_id == "node-custom"

    configured = configured_service(db, CUSTOM_NAME, node_id="node-custom")
    assert configured.name == CUSTOM_NAME
    assert configured.node_id == "node-custom"
    assert configured.generation == 1
    assert configured.kwargs == {
        "server_url": "http://custom-a.test:8080",
        "region": "eu-west",
        "api_token": "custom-secret-token",
    }
    configured_adapter = configured.adapter()
    assert isinstance(configured_adapter, CustomWebHostAdapter)
    assert (configured_adapter.server_url, configured_adapter.region, configured_adapter.api_token) == (
        "http://custom-a.test:8080",
        "eu-west",
        "custom-secret-token",
    )
    await_close = asyncio.run(configured_adapter.close())
    assert await_close is None

    routed = create_agent_backend_by_name(CUSTOM_NAME, node_id="node-custom")
    assert isinstance(routed, CustomWebHostAdapter)
    assert routed.server_url == "http://custom-a.test:8080"
    assert routed.region == "eu-west"
    assert routed.api_token == "custom-secret-token"
    assert routed.runtime_credentials is False
    asyncio.run(routed.close())

    monkeypatch.setattr(
        capability_probe,
        "make_agent",
        Mock(side_effect=AssertionError("managed node pool must not build a global adapter")),
    )
    status = asyncio.run(capability_probe.probe_agent({"backend": CUSTOM_NAME}, SimpleNamespace(), False))
    assert status["status"] == "READY"
    assert "Custom 执行节点集群在线健康（1/1 个启用节点健康，共 1 个节点配置该引擎）" in status["explanation"]
    assert status["facts"]["backend"] == CUSTOM_NAME
    assert status["facts"]["configured_node_count"] == 1
    assert status["facts"]["healthy_enabled_configured_count"] == 1

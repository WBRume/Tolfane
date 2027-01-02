"""Agent capability and configuration integration with the execution node pool."""

import asyncio
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from pydantic import SecretStr

from app.config import settings
from app.core.feature_settings import feature_settings
from app.dependencies import get_current_user
from app.domains.system_config.routers import features
from app.domains.system_config.services import capability_probe as probes
from app.domains.system_config.services import feature_config_service as configs
from app.domains.system_config.services import feature_runtime
from app.workspace_node.health import AgentHealthStatus, NodeHealthSnapshot, health_monitor
from app.workspace_node.registry import ExecutionNodeConfig
from app.workspace_node.registry import registry as execution_node_registry


@pytest.fixture(autouse=True)
def clean_feature_state(monkeypatch):
    feature_settings.replace({})
    monkeypatch.setattr(settings, "FEATURE_CONFIG_MASTER_KEY", SecretStr(""))
    yield
    feature_settings.replace({})


def register_node(node_id, *, status="enabled", backends=("opencode",)):
    endpoints = {}
    generations = {}
    for name in backends:
        if name == "opencode":
            endpoints["opencode"] = {
                "url": f"http://{node_id}.test:4097",
                "username": "opencode",
                "password": "opencode-secret-password",
            }
        elif name == "dsh":
            endpoints["dsh"] = {
                "url": f"http://{node_id}.test:3080",
                "browser_token": "dsh-token-secret",
                "browser_cookie": "",
            }
        generations[name] = 1
    config = ExecutionNodeConfig(
        id=f"id-{node_id}",
        node_id=node_id,
        display_name=f"Node {node_id}",
        description="",
        storage_strategy="worktree",
        status=status,
        workspace_agent_url=f"http://{node_id}.test:7000",
        workspace_agent_token="agent-secret-token-123456",
        workspace_agent_timeout_seconds=30.0,
        max_workspaces=10,
        max_concurrent_sessions=4,
        data_root=f"/data/{node_id}",
        path_style="posix",
        revision=1,
        agent_endpoints=endpoints,
        agent_address_generations=generations,
    )
    execution_node_registry.register(config)
    return config


def record_health(node_id, status="healthy", *, opencode_ok=None, backend="opencode"):
    healthy = status == "healthy"
    agent_ok = healthy if opencode_ok is None else opencode_ok
    snapshot = NodeHealthSnapshot(
        node_id=node_id,
        health_status=status,
        workspace_agent_ok=healthy,
        agents={backend: AgentHealthStatus(ok=agent_ok)},
        latency_ms=5,
        last_checked_at="2026-12-02T00:00:00+00:00",
        last_healthy_at="2026-12-02T00:00:00+00:00" if healthy else None,
    )
    health_monitor.record_snapshot(snapshot)
    return snapshot


def agent_values():
    return {"backend": "opencode"}


def test_managed_agent_probe_reports_ready_cluster_without_single_node_backend(monkeypatch):
    register_node("node-a")
    register_node("node-b")
    register_node("node-c", status="disabled")
    record_health("node-a")
    record_health("node-b")
    record_health("node-c", "unhealthy", opencode_ok=False)

    make_agent = Mock(side_effect=AssertionError("single-node OpenCode backend must not be created"))
    monkeypatch.setattr(probes, "make_agent", make_agent)
    probe_all = AsyncMock(side_effect=AssertionError("known healthy cluster must not be re-probed"))
    monkeypatch.setattr(health_monitor, "probe_all_nodes", probe_all)

    status = asyncio.run(probes.probe_agent(agent_values(), SimpleNamespace(), False))

    assert make_agent.call_count == 0
    assert probe_all.await_count == 0
    assert status["status"] == "READY"
    assert status["mode"] == "opencode"
    assert status["title"] == "Agent 与执行节点"
    assert status["explanation"] == "OpenCode 执行节点集群在线健康（2/2 个启用节点健康，共 3 个节点配置该引擎）"
    assert status["guidance"] == "可在下方执行节点池中动态维护节点、热切换排空或测试连通性"
    assert status["facts"] == {
        "managed_by_execution_nodes": True,
        "backend": "opencode",
        "node_count": 3,
        "enabled_count": 2,
        "configured_node_count": 3,
        "enabled_configured_count": 2,
        "healthy_configured_count": 2,
        "healthy_enabled_configured_count": 2,
        "configured_nodes": 3,
        "enabled_configured": 2,
        "healthy_enabled_configured": 2,
    }
    serialized = json.dumps(status, ensure_ascii=False)
    assert "http://" not in serialized
    assert "global-secret-password" not in serialized
    assert "agent-secret-token" not in serialized


def test_managed_agent_probe_reports_degraded_and_unavailable_clusters():
    register_node("node-a")
    register_node("node-b")
    register_node("node-c", status="draining")
    record_health("node-a")
    record_health("node-b", "unhealthy", opencode_ok=False)
    record_health("node-c")

    degraded = asyncio.run(probes.probe_agent(agent_values(), SimpleNamespace(), False))
    assert degraded["status"] == "DEGRADED"
    assert degraded["explanation"] == "OpenCode 执行节点集群部分异常（1/2 个启用节点健康，共 3 个节点配置该引擎）"
    assert degraded["guidance"] == "请检查下方执行节点列表中的降级或离线节点"
    assert degraded["facts"]["healthy_configured_count"] == 2
    assert degraded["facts"]["healthy_enabled_configured_count"] == 1
    assert degraded["facts"]["configured_node_count"] == 3

    record_health("node-a", "unhealthy", opencode_ok=False)
    unavailable = asyncio.run(probes.probe_agent(agent_values(), SimpleNamespace(), False))
    assert unavailable["status"] == "UNAVAILABLE"
    assert unavailable["explanation"] == "当前无健康可用的 OpenCode 执行节点（启用并配置 2 个 / 配置该引擎共 3 个节点）"
    assert unavailable["guidance"] == "请在下方执行节点池中新增、启用节点或排查连通性"
    assert unavailable["facts"] == {
        "managed_by_execution_nodes": True,
        "backend": "opencode",
        "node_count": 3,
        "enabled_count": 2,
        "configured_node_count": 3,
        "enabled_configured_count": 2,
        "healthy_configured_count": 1,
        "healthy_enabled_configured_count": 0,
        "configured_nodes": 3,
        "enabled_configured": 2,
        "healthy_enabled_configured": 0,
    }


def test_managed_agent_probe_runs_cluster_probe_for_unknown_nodes_or_draft(monkeypatch):
    register_node("node-a")
    register_node("node-b")
    calls = []

    async def fake_probe_all(*, timeout=4.0):
        calls.append(timeout)
        for node in execution_node_registry.list_all():
            record_health(node.node_id)
        return {node.node_id: health_monitor.get(node.node_id) for node in execution_node_registry.list_all()}

    monkeypatch.setattr(health_monitor, "probe_all_nodes", fake_probe_all)
    monkeypatch.setattr(probes, "make_agent", Mock(side_effect=AssertionError("must use node pool")))

    initial = asyncio.run(probes.probe_agent(agent_values(), SimpleNamespace(), False))
    assert initial["status"] == "READY"
    assert calls == [4.0]

    cached = asyncio.run(probes.probe_agent(agent_values(), SimpleNamespace(), False))
    assert cached["status"] == "READY"
    assert calls == [4.0]

    draft = asyncio.run(probes.probe_agent(agent_values(), SimpleNamespace(), True))
    assert draft["status"] == "READY"
    assert calls == [4.0, 4.0]


def test_public_agent_exposes_execution_node_pool_metadata(db):
    initial = configs.public(db, "agent")
    assert initial["managed_by_execution_nodes"] is False
    assert initial["execution_node_count"] == 0
    assert initial["node_hosted_backends"] == ["opencode", "dsh"]
    assert [schema["name"] for schema in initial["agent_schemas"]] == ["opencode", "dsh"]
    assert all(schema["fields"] for schema in initial["agent_schemas"])

    register_node("node-a")
    register_node("node-b", status="draining")
    managed = configs.public(db, "agent")
    assert managed["managed_by_execution_nodes"] is True
    assert managed["execution_node_count"] == 2

    speech = configs.public(db, "speech")
    assert "managed_by_execution_nodes" not in speech
    assert "execution_node_count" not in speech
    assert "node_hosted_backends" not in speech
    assert "agent_schemas" not in speech


def test_legacy_agent_row_with_removed_endpoint_fields_is_tolerated_but_new_writes_reject_them(db):
    from app.domains.system_config.models.feature_config import FeatureConfig
    from app.domains.system_config.services.system_config_service import SystemConfigError

    legacy = {
        "backend": "opencode",
        "opencode_url": "http://global-old:4097",
        "opencode_username": "opencode",
        "opencode_password": "global-secret-password",
        "dsh_url": "http://dsh-old:3080",
    }
    encrypted = configs.cipher().encrypt(json.dumps(legacy).encode()).decode()
    db.add(FeatureConfig(feature="agent", encrypted_values=encrypted, revision=3))
    db.commit()

    assert configs.decrypt(db.get(FeatureConfig, "agent")) == {"backend": "opencode"}
    values, overrides, revision = configs.read(db, "agent")
    assert values["backend"] == "opencode"
    assert overrides == {"backend": "opencode"} and revision == 3
    public = configs.public(db, "agent")
    assert "opencode_url" not in {field["key"] for field in public["fields"]}
    with pytest.raises(SystemConfigError) as exc:
        configs.save(db, "agent", {"opencode_url": "http://new:4097"}, 3, "admin")
    assert exc.value.status_code == 422


@pytest.fixture
def agent_api(db, monkeypatch):
    async def transaction(fn):
        try:
            response = fn(db)
            db.commit()
            return response
        except Exception:
            db.rollback()
            raise

    for module in (features, feature_runtime, probes):
        monkeypatch.setattr(module, "run_db_txn", transaction)
    app = FastAPI()
    app.include_router(features.router, prefix="/api")
    app.dependency_overrides[get_current_user] = lambda: SimpleNamespace(id="admin", is_admin=True)
    with TestClient(app) as client:
        yield client, app, db


def test_save_agent_with_nodes_skips_all_global_server_agent_probes(agent_api, monkeypatch):
    client, _, db = agent_api
    register_node("node-a")
    record_health("node-a")
    probe = AsyncMock(return_value={"status": "READY", "feature": "agent"})
    monkeypatch.setattr(probes, "probe", probe)

    response = client.put(
        "/api/system-configs/features/agent",
        json={"revision": 0, "values": {"backend": "opencode"}},
    )

    assert response.status_code == 200
    assert probe.await_count == 0
    assert configs.read(db, "agent")[0]["backend"] == "opencode"

    rejected = client.put(
        "/api/system-configs/features/agent",
        json={"revision": 1, "values": {"backend": "opencode", "opencode_url": "http://global-changed:4097"}},
    )
    assert rejected.status_code == 422
    assert "opencode_url" not in rejected.text


def test_unmanaged_server_agents_probe_single_node_but_managed_missing_backend_is_not_configured(monkeypatch):
    backend = SimpleNamespace(probe=AsyncMock(), close=AsyncMock())
    make_agent = Mock(return_value=backend)
    monkeypatch.setattr(probes, "make_agent", make_agent)

    unmanaged = asyncio.run(probes.probe_agent(agent_values(), SimpleNamespace(), False))
    assert unmanaged["status"] == "READY"
    assert make_agent.call_count == 1

    register_node("node-a")
    dsh_values = {"backend": "dsh"}
    managed_dsh = asyncio.run(probes.probe_agent(dsh_values, SimpleNamespace(), False))
    assert managed_dsh["status"] == "NOT_CONFIGURED"
    assert managed_dsh["mode"] == "dsh"
    assert make_agent.call_count == 1
    assert backend.probe.await_count == 1
    assert backend.close.await_count == 1

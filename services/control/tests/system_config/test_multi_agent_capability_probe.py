"""Capability probes and global address skip rules for every node-hosted Agent."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

from app.domains.system_config.services import capability_probe as probes
from app.workspace_node import health as node_health
from app.workspace_node.health import AgentHealthStatus, NodeHealthSnapshot
from app.workspace_node.registry import ExecutionNodeConfig, registry


def _register(node_id, backends, *, status="enabled"):
    endpoints = {}
    for name in backends:
        if name == "opencode":
            endpoints["opencode"] = {
                "url": f"http://{node_id}.test:4097",
                "username": "opencode",
                "password": "",
            }
        else:
            endpoints["dsh"] = {
                "url": f"http://{node_id}.test:3080",
                "browser_token": "",
                "browser_cookie": "",
            }
    registry.register(
        ExecutionNodeConfig(
            id=f"id-{node_id}",
            node_id=node_id,
            display_name=node_id,
            description="",
            storage_strategy="worktree",
            status=status,
            workspace_agent_url=f"http://{node_id}.test:7000",
            workspace_agent_token="token",
            workspace_agent_timeout_seconds=30.0,
            max_workspaces=10,
            max_concurrent_sessions=4,
            data_root=f"/data/{node_id}",
            path_style="posix",
            revision=1,
            agent_endpoints=endpoints,
            agent_address_generations=dict.fromkeys(endpoints, 1),
        )
    )


def _record(node_id, agent_ok):
    agents = {
        name: AgentHealthStatus(
            ok=ok,
            error_code=None if ok else f"{name.upper()}_UNREACHABLE",
        )
        for name, ok in agent_ok.items()
    }
    workspace_ok = any(agent_ok.values())
    if workspace_ok and all(agent_ok.values()):
        health_status = "healthy"
    elif workspace_ok:
        health_status = "degraded"
    else:
        health_status = "unhealthy"
    node_health.health_monitor.record_snapshot(
        NodeHealthSnapshot(
            node_id=node_id,
            health_status=health_status,
            workspace_agent_ok=workspace_ok,
            agents=agents,
            latency_ms=2,
            last_checked_at="2026-12-02T00:00:00+00:00",
            last_healthy_at="2026-12-02T00:00:00+00:00" if health_status == "healthy" else None,
        )
    )


def test_managed_probe_counts_configured_nodes_per_agent_backend():
    _register("node-oc", ("opencode",))
    _register("node-dsh", ("dsh",))
    _register("node-both", ("opencode", "dsh"))
    _record("node-oc", {"opencode": True})
    _record("node-dsh", {"dsh": True})
    _record("node-both", {"opencode": True, "dsh": True})

    dsh = asyncio.run(probes.probe_agent({"backend": "dsh"}, SimpleNamespace(), False))
    assert dsh["status"] == "READY"
    assert dsh["explanation"] == "DSH 执行节点集群在线健康（2/2 个启用节点健康，共 2 个节点配置该引擎）"
    assert dsh["facts"]["backend"] == "dsh"
    assert dsh["facts"]["configured_node_count"] == 2
    assert dsh["facts"]["enabled_configured_count"] == 2
    assert dsh["facts"]["healthy_enabled_configured_count"] == 2

    opencode = asyncio.run(probes.probe_agent({"backend": "opencode"}, SimpleNamespace(), False))
    assert opencode["status"] == "READY"
    assert opencode["facts"]["configured_node_count"] == 2
    assert opencode["facts"]["enabled_configured_count"] == 2


def test_managed_probe_returns_not_configured_when_no_node_supports_backend():
    _register("node-oc", ("opencode",))
    _record("node-oc", {"opencode": True})
    status = asyncio.run(probes.probe_agent({"backend": "dsh"}, SimpleNamespace(), False))
    assert status["status"] == "NOT_CONFIGURED"
    assert "尚未在执行节点中配置 DSH Agent 引擎" in status["explanation"]
    assert "编辑或新增" in status["explanation"]
    assert status["facts"]["configured_node_count"] == 0
    assert status["facts"]["healthy_enabled_configured_count"] == 0


def test_managed_probe_degrades_and_unavailable_for_dsh_cluster_without_falling_back(monkeypatch):
    _register("node-a", ("dsh",))
    _register("node-b", ("dsh",))
    _register("node-c", ("dsh",), status="draining")
    _record("node-a", {"dsh": True})
    _record("node-b", {"dsh": False})
    _record("node-c", {"dsh": True})
    make_agent = AsyncMock(side_effect=AssertionError("managed cluster probe must not use global single-node adapter"))
    monkeypatch.setattr(probes, "make_agent", make_agent)
    degraded = asyncio.run(probes.probe_agent({"backend": "dsh"}, SimpleNamespace(), False))
    assert degraded["status"] == "DEGRADED"
    assert degraded["facts"]["enabled_configured_count"] == 2
    assert degraded["facts"]["healthy_enabled_configured_count"] == 1
    assert degraded["explanation"] == "DSH 执行节点集群部分异常（1/2 个启用节点健康，共 3 个节点配置该引擎）"

    _record("node-a", {"dsh": False})
    unavailable = asyncio.run(probes.probe_agent({"backend": "dsh"}, SimpleNamespace(), False))
    assert unavailable["status"] == "UNAVAILABLE"
    assert unavailable["facts"]["healthy_enabled_configured_count"] == 0
    assert make_agent.await_count == 0

    re_probe = AsyncMock(return_value={})
    monkeypatch.setattr(node_health.health_monitor, "probe_all_nodes", re_probe)
    draft = asyncio.run(probes.probe_agent({"backend": "dsh"}, SimpleNamespace(), True))
    assert draft["status"] in {"READY", "DEGRADED", "UNAVAILABLE"}
    assert re_probe.await_count == 1

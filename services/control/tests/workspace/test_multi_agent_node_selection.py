"""Workspace placement and redacted node listing filtered by required Agent backend."""

import json
from datetime import datetime, timezone

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

from app.agents.selection import default_backend_name
from app.core.feature_settings import feature_settings
from app.dependencies import get_current_user, get_db
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.workspace.routers import workspace as workspace_router
from app.domains.workspace.services import workspace_creation
from app.workspace_node import client as workspace_host
from app.workspace_node import health as node_health
from app.workspace_node.health import AgentHealthStatus, NodeHealthSnapshot, health_monitor
from app.workspace_node.registry import ExecutionNodeConfig, registry
from tests.conftest import make_user


@pytest.fixture(autouse=True)
def reset_feature_settings():
    feature_settings.replace({})
    yield
    feature_settings.replace({})


def _endpoints(backends, node_id):
    endpoints = {}
    for name in backends:
        if name == "opencode":
            endpoints["opencode"] = {
                "url": f"http://{node_id}.test:4097",
                "username": "opencode",
                "password": "",
            }
        elif name == "dsh":
            endpoints["dsh"] = {
                "url": f"http://{node_id}.test:3080",
                "browser_token": "",
                "browser_cookie": "",
            }
    return endpoints


def register_node(
    node_id,
    *,
    backends=("opencode",),
    status="enabled",
    backend_ok=None,
    workspace_agent_ok=True,
):
    endpoints = _endpoints(backends, node_id)
    config = ExecutionNodeConfig(
        id=f"id-{node_id}",
        node_id=node_id,
        display_name=f"Node {node_id}",
        description="",
        storage_strategy="worktree",
        status=status,
        workspace_agent_url=f"http://{node_id}.test:7000",
        workspace_agent_token=f"agent-token-{node_id}",
        workspace_agent_timeout_seconds=30.0,
        max_workspaces=10,
        max_concurrent_sessions=4,
        data_root=f"/data/{node_id}",
        path_style="posix",
        revision=1,
        agent_endpoints=endpoints,
        agent_address_generations=dict.fromkeys(endpoints, 1),
    )
    registry.register(config)
    backend_ok = dict(backend_ok or {})
    agents = {
        name: AgentHealthStatus(
            ok=backend_ok.get(name, True),
            error_code=None if backend_ok.get(name, True) else f"{name.upper()}_UNREACHABLE",
        )
        for name in backends
    }
    if all(agent.ok for agent in agents.values()) and workspace_agent_ok:
        health_status = "healthy"
    elif workspace_agent_ok or any(agent.ok for agent in agents.values()):
        health_status = "degraded"
    else:
        health_status = "unhealthy"
    now = datetime.now(timezone.utc).isoformat()
    health_monitor.record_snapshot(
        NodeHealthSnapshot(
            node_id=node_id,
            health_status=health_status,
            workspace_agent_ok=workspace_agent_ok,
            agents=agents,
            latency_ms=2,
            identity={
                "node_id": node_id,
                "strategy": "worktree",
                "data_root": f"/data/{node_id}",
                "path_style": "posix",
            },
            last_checked_at=now,
            last_healthy_at=now if health_status == "healthy" else None,
            consecutive_failures=0 if health_status == "healthy" else 1,
        )
    )
    return config


def stub_existing_dirs(monkeypatch):
    def call(action, **kwargs):
        if action == "workspace.existing_dirs":
            return []
        raise AssertionError(f"unexpected node call: {action}")

    monkeypatch.setattr(workspace_host, "call", call)


def test_auto_placement_filters_nodes_by_current_default_agent_backend(db, monkeypatch):
    register_node("node-opencode", backends=("opencode",))
    register_node("node-dsh", backends=("dsh",))
    register_node("node-both", backends=("opencode", "dsh"))
    # Unique health check: make node-opencode unavailable for opencode so placement picks node-both?
    # Keep all healthy and give the dual node higher load so pure nodes win deterministically.
    stub_existing_dirs(monkeypatch)
    admin = make_user(db, email="selection-admin@example.com", is_admin=True)

    monkeypatch.setattr("app.config.settings.AGENT_BACKEND", "opencode")
    assert default_backend_name() == "opencode"
    opencode_plan = workspace_creation.plan_workspace_creation(db, admin, "Default OpenCode", preflight=True)
    assert opencode_plan["resolved_node_id"] == "node-both"
    assert opencode_plan["allocation_mode"] == "auto"

    # Remove the dual node so only one node supports each backend.
    registry.unregister("node-both")
    opencode_only = workspace_creation.plan_workspace_creation(db, admin, "OpenCode Only", preflight=True)
    assert opencode_only["resolved_node_id"] == "node-opencode"

    monkeypatch.setattr("app.config.settings.AGENT_BACKEND", "dsh")
    assert default_backend_name() == "dsh"
    dsh_only = workspace_creation.plan_workspace_creation(db, admin, "DSH Only", preflight=True)
    assert dsh_only["resolved_node_id"] == "node-dsh"

    from app.workspace_node.registry import ExecutionNodeError

    with pytest.raises(ExecutionNodeError) as exc:
        workspace_creation.plan_workspace_creation(
            db, admin, "Unconfigured Backend", target_node_id="node-opencode", preflight=True
        )
    assert exc.value.code == "NODE_AGENT_UNCONFIGURED"
    assert exc.value.status_code == 409

    monkeypatch.setattr("app.config.settings.AGENT_BACKEND", "opencode")
    with pytest.raises(ExecutionNodeError) as exc:
        workspace_creation.plan_workspace_creation(
            db, admin, "Unconfigured OpenCode", target_node_id="node-dsh", preflight=True
        )
    assert exc.value.code == "NODE_AGENT_UNCONFIGURED"


def test_auto_placement_skips_nodes_whose_required_agent_is_unhealthy_even_if_other_agent_ok(db, monkeypatch):
    register_node("node-oc-only", backends=("opencode",))
    register_node(
        "node-dsh-degraded",
        backends=("opencode", "dsh"),
        backend_ok={"opencode": True, "dsh": False},
    )
    stub_existing_dirs(monkeypatch)
    admin = make_user(db, email="selection-degraded-admin@example.com", is_admin=True)
    monkeypatch.setattr("app.config.settings.AGENT_BACKEND", "dsh")
    from app.workspace_node.registry import ExecutionNodeError

    with pytest.raises(ExecutionNodeError) as exc:
        workspace_creation.plan_workspace_creation(db, admin, "No Healthy DSH", preflight=True)
    assert exc.value.code == "NO_HEALTHY_EXECUTION_NODES"

    monkeypatch.setattr("app.config.settings.AGENT_BACKEND", "opencode")
    plan = workspace_creation.plan_workspace_creation(db, admin, "Healthy OpenCode", preflight=True)
    assert plan["resolved_node_id"] in {"node-oc-only", "node-dsh-degraded"}


def test_workspace_execution_nodes_listing_shows_supported_backends_agents_and_backend_filter(db):
    register_node("node-oc", backends=("opencode",))
    register_node("node-dsh", backends=("dsh",))
    register_node(
        "node-dsh-down",
        backends=("dsh",),
        backend_ok={"dsh": False},
    )
    user = make_user(db, email="list-nodes@example.com", is_admin=False)
    app = FastAPI()
    app.include_router(workspace_router.router, prefix="/api")

    def override_db():
        yield db

    app.dependency_overrides[get_db] = override_db
    app.dependency_overrides[get_current_user] = lambda: user
    with TestClient(app) as client:
        default_response = client.get("/api/workspaces/execution-nodes")
        assert default_response.status_code == 200, default_response.text
        body = default_response.json()
        by_id = {item["node_id"]: item for item in body["items"]}
        assert by_id["node-oc"]["supported_backends"] == ["opencode"]
        assert by_id["node-oc"]["selectable"] is True
        assert by_id["node-oc"]["disabled_reason_code"] is None
        assert by_id["node-oc"]["agents"] == {"opencode": {"ok": True, "error_code": None}}
        assert by_id["node-dsh"]["supported_backends"] == ["dsh"]
        assert by_id["node-dsh"]["selectable"] is False
        assert by_id["node-dsh"]["disabled_reason_code"] == "NODE_AGENT_UNCONFIGURED"
        assert by_id["node-dsh"]["agents"] == {"dsh": {"ok": True, "error_code": None}}
        assert body["selectable_count"] == 1
        for item in body["items"]:
            assert not {"workspace_agent_url", "agent_endpoints", "data_root"} & set(item)
        text = json.dumps(body)
        assert ".test" not in text and "agent-token" not in text

        dsh_response = client.get("/api/workspaces/execution-nodes", params={"backend": "dsh"})
        assert dsh_response.status_code == 200
        dsh_by_id = {item["node_id"]: item for item in dsh_response.json()["items"]}
        assert dsh_by_id["node-oc"]["disabled_reason_code"] == "NODE_AGENT_UNCONFIGURED"
        assert dsh_by_id["node-dsh"]["selectable"] is True
        assert dsh_by_id["node-dsh-down"]["selectable"] is False
        assert dsh_by_id["node-dsh-down"]["disabled_reason_code"] == "NODE_UNHEALTHY"
        assert dsh_by_id["node-dsh-down"]["agents"]["dsh"] == {
            "ok": False,
            "error_code": "DSH_UNREACHABLE",
        }
        assert dsh_response.json()["selectable_count"] == 1

        bad = client.get("/api/workspaces/execution-nodes", params={"backend": "claude-code"})
        assert bad.status_code == 400
        assert ExecutionNode is not None and node_health is not None

import time
from threading import Event
from types import SimpleNamespace

from fastapi import FastAPI
from fastapi.testclient import TestClient

from app.core.storage_stats import UsageCache
from app.dependencies import get_current_user
from app.domains.system_config.routers import admin_storage
from app.domains.system_config.services import admin_storage_service
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.workspace_node import client


def test_usage_cache_returns_without_waiting_and_reuses_single_scan():
    entered = Event()
    release = Event()
    attempts = []

    def scan(_deadline):
        attempts.append(1)
        entered.set()
        assert release.wait(3)
        return {"complete": True, "namespaces": {"assets": {"bytes": 1024}}}

    cached = UsageCache(scan)
    try:
        assert cached.get(refresh=True)[0]["status"] == "scanning"
        assert entered.wait(3)
        assert cached.get(refresh=True)[0]["status"] == "scanning"
        assert len(attempts) == 1
    finally:
        release.set()
    for _ in range(100):
        status, sample = cached.get(refresh=True)
        if status["status"] == "ready":
            break
        time.sleep(0.01)
    assert sample["namespaces"]["assets"]["bytes"] == 1024
    assert status["retry_after_seconds"] > 0
    assert len(attempts) == 1


def test_remote_stats_skips_identity_probe_and_overview_degrades(monkeypatch):
    from app.workspace_node.registry import ExecutionNodeConfig, registry

    registry.register(
        ExecutionNodeConfig(
            id="id-node",
            node_id="node",
            display_name="Node",
            description="",
            storage_strategy="worktree",
            status="enabled",
            workspace_agent_url="http://node.test:7000",
            workspace_agent_token="token",
            workspace_agent_timeout_seconds=30.0,
            agent_endpoints={"opencode": {"url": "http://node.test:4097", "username": "opencode", "password": ""}},
            max_workspaces=10,
            max_concurrent_sessions=4,
            data_root="/srv/node",
            path_style="posix",
            agent_address_generations={"opencode": 1},
            revision=1,
        )
    )

    def unexpected(_profile):
        raise AssertionError("the short stats route must not probe health separately")

    def unavailable(_method, _path, payload, *, timeout, recover_result, **kwargs):
        assert payload["command"]["op"] == "node.stats"
        assert timeout <= 5 and recover_result is False
        assert kwargs["config"].node_id == "node"
        raise GitWorktreeError("offline", status_code=503, code="WORKSPACE_AGENT_UNREACHABLE")

    monkeypatch.setattr(client, "require_profile", unexpected)
    monkeypatch.setattr(client, "_request", unavailable)
    result = admin_storage_service._node_stats(False)
    assert result["status"] == "unreachable" and result["node_id"] == "node"


def test_storage_routes_require_platform_admin_and_audit_mutations(monkeypatch):
    app = FastAPI()
    app.include_router(admin_storage.router)
    user = SimpleNamespace(id="test", is_admin=False)
    app.dependency_overrides[get_current_user] = lambda: user
    events = []

    async def collect(node_id=None):
        return {"status": "scheduled", **({"node_id": node_id} if node_id else {})}

    monkeypatch.setattr(admin_storage.storage, "collect", collect)
    monkeypatch.setattr(admin_storage, "audit_log", lambda *args, **kw: events.append((args, kw)))
    with TestClient(app) as http:
        for method, segment in [
            ("GET", "overview"),
            ("POST", "collect"),
            ("POST", "purge-expired"),
            ("POST", "tasks/id/hibernate"),
        ]:
            assert http.request(method, f"/admin/storage/{segment}").status_code == 403
        user.is_admin = True
        assert http.post("/admin/storage/collect").json() == {"status": "scheduled"}
    assert events[0][0] == ("storage_collect", "success")
    assert events[0][1]["user_id"] == user.id

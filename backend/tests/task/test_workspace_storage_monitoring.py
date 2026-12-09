import os
import time
from threading import Event
from types import SimpleNamespace
from uuid import uuid4

from fastapi import FastAPI
from fastapi.testclient import TestClient

from app.config import settings
from app.core.storage_stats import UsageCache
from app.dependencies import get_current_user
from app.domains.system_config.routers import admin_storage
from app.domains.system_config.services import admin_storage_service
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.workspace_host import client, preview, stats
from app.workspace_host.api import Operation, _execute
from app.workspace_host.host import WorkspaceHost
from app.workspace_host.layout import write_json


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


def test_node_stats_without_receipts_and_task_sizes_match_storage_owners(tmp_path):
    host = WorkspaceHost(str(tmp_path / "node"), "worktree", "test-node", 2)
    root = host.layout.root
    for relative in (
        "assets/task-a/asset/file",
        "snapshots/ws_sample/task-a_label/turn-1/index",
        "snapshots/collaboration/task-a/file",
    ):
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"payload" * 1000)
    (root / "tasks" / "hot-test").mkdir()
    (root / "tasks" / "hot-test" / "large.bin").write_bytes(b"ignored" * 1000)
    write_json(host.layout.task_state("task-a"), {"ready": True, "entries": [], "cold_phase": "COLD"})
    write_json(host.layout.task_state("hot-test"), {"ready": True, "entries": []})

    usage = stats._scan(host.layout, time.monotonic() + 5)
    assert "tasks" not in usage["namespaces"]
    [task] = usage["top_tasks"]
    assert task["task_id"] == "task-a"
    assert task["bytes"] == task["assets"] + task["snapshots_undo"] + task["snapshots_collaboration"]
    assert task["snapshots_undo"] > 0

    request = Operation(operation_id=uuid4(), node_id=host.node_id, name="node.stats", payload={})
    result = _execute(host, request)["result"]
    assert result["tasks"]["hot"] == result["tasks"]["cold"] == 1
    assert result["namespaces"]["tasks"] == {"item_count": 1, "shared_reflink": False}
    assert list((root / "receipts").iterdir()) == []


def test_expired_purge_preserves_fresh_and_leased_data(tmp_path, monkeypatch):
    monkeypatch.setattr(settings, "WORKSPACE_TRASH_TTL_HOURS", 1)
    host = WorkspaceHost(str(tmp_path / "node"), "worktree", "test-node", 2)
    root = host.layout.root
    old, fresh, locked = [root / "trash" / name for name in ("old", "fresh", "locked")]
    now = time.time()
    for path in (old, fresh, locked):
        path.mkdir()
    for path in (old, locked):
        os.utime(path, (now - 7200, now - 7200))
    for name, fields in {
        "overdue": {"expires": now - 5, "ready": False},
        "future": {"expires": now + 600, "ready": False},
        "native": {"expires": now - 5, "ready": True},
        "relay": {"expires": now - 5, "ready": True, "relay": True},
    }.items():
        record, directory = preview._record(host, name)
        directory.mkdir()
        write_json(record, {"entries": [], **fields})
    with host.layout.trash_lock(locked), host.layout.lock(preview.RELAY_LOCK, "relay"):
        result = host.purge_expired()
    assert result == {"trash": {"removed": 1, "retained": 1}, "previews": {"removed": 1, "retained": 2}}
    assert not old.exists()
    assert fresh.exists() and locked.exists()
    assert {path.name for path in (root / "previews").iterdir()} == {"future", "native", "relay"}


def test_remote_stats_skips_identity_probe_and_overview_degrades(monkeypatch):
    monkeypatch.setattr(settings, "WORKSPACE_HOST_MODE", "remote")

    def unexpected(_profile):
        raise AssertionError("the short stats route must not probe health separately")

    def unavailable(_method, _path, payload, *, timeout, recover_result):
        assert payload["name"] == "node.stats"
        assert timeout <= 5 and recover_result is False
        raise GitWorktreeError("offline", status_code=503, code="WORKSPACE_AGENT_UNREACHABLE")

    monkeypatch.setattr(client, "require_profile", unexpected)
    monkeypatch.setattr(client, "_request", unavailable)
    assert admin_storage_service._node_stats(False)["status"] == "unreachable"


def test_storage_routes_require_platform_admin_and_audit_mutations(monkeypatch):
    app = FastAPI()
    app.include_router(admin_storage.router)
    user = SimpleNamespace(id="test", is_admin=False)
    app.dependency_overrides[get_current_user] = lambda: user
    events = []

    async def collect():
        return {"status": "scheduled"}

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

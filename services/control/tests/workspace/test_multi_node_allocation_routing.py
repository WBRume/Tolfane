"""Multi-node workspace allocation, quota, redaction and strict routing tests."""

import json
from datetime import datetime, timezone
from uuid import uuid4

import httpx
import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy.orm import sessionmaker

from app.dependencies import get_db
from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.asset.services.document import storage
from app.domains.auth.models.user import Workspace
from app.domains.auth.services.auth_service import create_access_token
from app.domains.management.services import git_ref_service
from app.domains.management.services.git_ref_service import GitRefAccessError
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.workflow.models.provision_job import ProvisionJob, ProvisionJobType
from app.domains.workflow.services import provision_job_service
from app.domains.workspace.routers import workspace as workspace_router
from app.domains.workspace.services import workspace_creation
from app.workspace_node import client as workspace_host
from app.workspace_node import scheduler
from app.workspace_node.health import AgentHealthStatus, NodeHealthSnapshot, health_monitor
from app.workspace_node.registry import ExecutionNodeConfig, ExecutionNodeError, registry
from tests.conftest import make_user


def _timestamp():
    return datetime.now(timezone.utc).isoformat()


def register_node(
    node_id,
    *,
    strategy="worktree",
    status="enabled",
    data_root=None,
    path_style="posix",
    max_workspaces=10,
    health="healthy",
    disk_ratio=None,
    token=None,
    url=None,
    max_concurrent_sessions=4,
):
    data_root = data_root or f"/data/{node_id}"
    config = ExecutionNodeConfig(
        id=f"id-{node_id}",
        node_id=node_id,
        display_name=f"Node {node_id}",
        description=f"desc {node_id}",
        storage_strategy=strategy,
        status=status,
        workspace_agent_url=url or f"http://{node_id}.test:7000",
        workspace_agent_token=token or f"secret-token-{node_id}",
        workspace_agent_timeout_seconds=30.0,
        max_workspaces=max_workspaces,
        max_concurrent_sessions=max_concurrent_sessions,
        data_root=data_root,
        path_style=path_style,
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
    registry.register(config)
    if health != "unknown":
        agent_ok = health in {"healthy", "degraded"}
        opencode_ok = health == "healthy"
        capacity = None
        if disk_ratio is not None:
            total = 100
            used = int(round(disk_ratio * total))
            capacity = {"total": total, "used": used, "free": total - used}
        now = _timestamp()
        health_monitor.record_snapshot(
            NodeHealthSnapshot(
                node_id=node_id,
                health_status=health,
                workspace_agent_ok=agent_ok,
                workspace_agent_error_code=None if agent_ok else "WORKSPACE_AGENT_UNREACHABLE",
                agents={
                    "opencode": AgentHealthStatus(
                        ok=opencode_ok,
                        error_code=None if opencode_ok else "OPENCODE_UNREACHABLE",
                    )
                },
                latency_ms=2,
                identity={
                    "node_id": node_id,
                    "strategy": strategy,
                    "data_root": data_root,
                    "path_style": path_style,
                },
                capacity=capacity,
                last_checked_at=now,
                last_healthy_at=now if health == "healthy" else None,
                consecutive_failures=0 if health == "healthy" else 1,
            )
        )
    return config


def profile_for(config):
    return config.profile()


def add_workspace(db, owner, node_id, name=None, *, strategy="worktree", data_root=None, path=None):
    name = name or f"ws-{uuid4().hex[:8]}"
    workspace = Workspace(
        id=str(uuid4()),
        name=name,
        owner_id=owner.id,
        project_path=path or f"{data_root or f'/data/{node_id}'}/workspaces/{name}",
        workspace_host={
            "node_id": node_id,
            "strategy": strategy,
            "data_root": data_root or f"/data/{node_id}",
            "path_style": "posix",
        },
    )
    db.add(workspace)
    db.commit()
    return workspace


def add_active_session(db, owner, workspace_id):
    job = AiJob(
        id=str(uuid4()),
        channel=AiJobChannel.TASK_CHAT,
        queue_key=f"session-{workspace_id}",
        status=AiJobStatus.RUNNING,
        creator_id=owner.id,
        workspace_id=workspace_id,
        process_execution_kind="REMOTE_SESSION",
    )
    db.add(job)
    db.commit()
    return job


def add_pending_provision(db, owner, node_id, name=None):
    job_id = str(uuid4())
    ai_job = AiJob(
        id=job_id,
        channel=AiJobChannel.BACKGROUND,
        queue_key="provision",
        status=AiJobStatus.PENDING,
        creator_id=owner.id,
    )
    provision = ProvisionJob(
        id=job_id,
        job_type=ProvisionJobType.CREATE_WORKSPACE,
        context_json={"name": name or f"pending-{job_id[:8]}", "target_node_id": node_id},
        creator_id=owner.id,
        workspace_id=None,
    )
    db.add_all([ai_job, provision])
    db.commit()
    return ai_job, provision


def stub_existing_dirs(monkeypatch):
    calls = []

    def call(action, **kwargs):
        calls.append((action, kwargs))
        if action == "workspace.existing_dirs":
            return []
        raise AssertionError(f"unexpected node call: {action}")

    monkeypatch.setattr(workspace_host, "call", call)
    return calls


def make_api_client(factory, actor):
    app = FastAPI()
    app.include_router(workspace_router.router, prefix="/api")

    def database():
        with factory() as session:
            yield session

    app.dependency_overrides[get_db] = database
    return TestClient(app, headers={"Authorization": f"Bearer {create_access_token(actor.id)}"})


def test_auto_allocation_excludes_unavailable_nodes_and_ranks_by_headroom(db, monkeypatch):
    admin = make_user(db, email="alloc-admin@example.com", is_admin=True)
    register_node("node-draining", status="draining")
    register_node("node-disabled", status="disabled")
    register_node("node-unhealthy", health="unhealthy")
    register_node("node-unknown", health="unknown")
    register_node("node-full", max_workspaces=1)
    register_node("node-busy", disk_ratio=0.9)
    register_node("node-best", disk_ratio=0.1)
    add_workspace(db, admin, "node-full", "full-ws")
    for index in range(4):
        workspace = add_workspace(db, admin, "node-busy", f"busy-{index}")
        if index < 2:
            add_active_session(db, admin, workspace.id)
    stub_existing_dirs(monkeypatch)

    result = workspace_creation.plan_workspace_creation(db, admin, "Auto Alloc", preflight=True)

    assert result["target_node_id"] == "node-best"
    assert result["resolved_node_id"] == "node-best"
    assert result["resolved_node_name"] == "Node node-best"
    assert result["allocation_mode"] == "auto"
    assert result["resolved_workspace_host"] == {
        "node_id": "node-best",
        "strategy": "worktree",
        "data_root": "/data/node-best",
        "path_style": "posix",
    }
    assert result["resolved_project_path"] == "/data/node-best/workspaces/Auto Alloc"


def test_manual_node_selection_success_and_rejections(db, monkeypatch):
    admin = make_user(db, email="manual-admin@example.com", is_admin=True)
    register_node("node-draining", status="draining")
    register_node("node-disabled", status="disabled")
    register_node("node-unhealthy", health="unhealthy")
    register_node("node-full", max_workspaces=1)
    register_node("node-good")
    add_workspace(db, admin, "node-full", "full-ws")
    stub_existing_dirs(monkeypatch)

    expected = [
        ("node-draining", 409, "NODE_DRAINING"),
        ("node-disabled", 409, "NODE_DISABLED"),
        ("node-unhealthy", 503, "NODE_UNHEALTHY"),
        ("node-full", 409, "NODE_WORKSPACE_QUOTA_EXCEEDED"),
    ]
    for node_id, status_code, code in expected:
        with pytest.raises(ExecutionNodeError) as exc:
            workspace_creation.plan_workspace_creation(db, admin, "Manual", target_node_id=node_id, preflight=True)
        assert (exc.value.status_code, exc.value.code) == (status_code, code)

    with pytest.raises(ExecutionNodeError) as exc:
        workspace_creation.plan_workspace_creation(db, admin, "Manual", target_node_id="missing", preflight=True)
    assert (exc.value.status_code, exc.value.code) == (404, "EXECUTION_NODE_NOT_FOUND")

    result = workspace_creation.plan_workspace_creation(db, admin, "Manual", target_node_id="node-good", preflight=True)
    assert result["target_node_id"] == "node-good"
    assert result["resolved_node_id"] == "node-good"
    assert result["resolved_node_name"] == "Node node-good"
    assert result["allocation_mode"] == "manual"
    assert result["resolved_project_path"] == "/data/node-good/workspaces/Manual"


def test_manual_node_rejected_when_no_nodes_registered(db):
    admin = make_user(db, email="local-manual@example.com", is_admin=True)
    with pytest.raises(GitWorktreeError) as exc:
        workspace_creation.plan_workspace_creation(db, admin, "Manual", target_node_id="missing", preflight=True)
    assert (exc.value.status_code, exc.value.code) == (404, "EXECUTION_NODE_NOT_FOUND")


def test_quota_counts_pending_and_workspaces_without_double_counting(db, monkeypatch):
    admin = make_user(db, email="quota-admin@example.com", is_admin=True)
    register_node("node-a", max_workspaces=1, data_root="/data/a")
    stub_existing_dirs(monkeypatch)
    factory = sessionmaker(bind=db.bind, autoflush=False)
    monkeypatch.setattr(provision_job_service, "SessionLocal", factory)
    monkeypatch.setattr(provision_job_service, "schedule_job", lambda _: None)

    with make_api_client(factory, admin) as client:
        accepted = client.post(
            "/api/workspaces",
            json={
                "name": "Quota Workspace",
                "project_name": "Team",
                "product_name": "Product",
                "repositories": [],
            },
        )
        assert accepted.status_code == 202, accepted.text
        job_id = accepted.json()["job_id"]
        db.expire_all()
        job = db.get(ProvisionJob, job_id)
        context = job.context_json
        assert context["target_node_id"] == "node-a"
        assert context["workspace_host"] == {
            "node_id": "node-a",
            "strategy": "worktree",
            "data_root": "/data/a",
            "path_style": "posix",
        }
        assert context["workspace_operation_key"]
        assert context["allocation_mode"] == "auto"
        assert context["project_path"] == "/data/a/workspaces/Quota Workspace"

        usage = scheduler.node_usage_counts(db, ["node-a"])["node-a"]
        assert usage["workspace_count"] == 0 and usage["pending_workspace_count"] == 1

        blocked = client.post(
            "/api/workspaces",
            json={
                "name": "Second Workspace",
                "project_name": "Team",
                "product_name": "Product",
                "repositories": [],
                "target_node_id": "node-a",
            },
        )
        assert blocked.status_code == 409, blocked.text
        assert blocked.json()["code"] == "NODE_WORKSPACE_QUOTA_EXCEEDED"

    result = provision_job_service._create_workspace_sync(
        job_id=job_id,
        creator_id=admin.id,
        context=context,
    )
    db.expire_all()
    workspace = db.get(Workspace, result["workspace_id"])
    job = db.get(ProvisionJob, job_id)
    assert workspace.workspace_host == context["workspace_host"]
    assert workspace.project_path == "/data/a/workspaces/Quota Workspace"
    assert job.workspace_id == workspace.id
    usage = scheduler.node_usage_counts(db, ["node-a"])["node-a"]
    assert usage["workspace_count"] == 1 and usage["pending_workspace_count"] == 0

    with pytest.raises(ExecutionNodeError) as exc:
        workspace_creation.plan_workspace_creation(db, admin, "Third", target_node_id="node-a", preflight=True)
    assert exc.value.code == "NODE_WORKSPACE_QUOTA_EXCEEDED"
    with pytest.raises(ExecutionNodeError) as exc:
        workspace_creation.plan_workspace_creation(db, admin, "Third Auto", preflight=True)
    assert exc.value.code == "ALL_NODES_WORKSPACE_QUOTA_EXCEEDED"

    db.delete(workspace)
    db.commit()
    usage = scheduler.node_usage_counts(db, ["node-a"])["node-a"]
    assert usage["workspace_count"] == 0 and usage["pending_workspace_count"] == 0
    released = workspace_creation.plan_workspace_creation(db, admin, "After Delete", preflight=True)
    assert released["resolved_node_id"] == "node-a"

    ai_job, pending = add_pending_provision(db, admin, "node-a", "Pending Release")
    usage = scheduler.node_usage_counts(db, ["node-a"])["node-a"]
    assert usage["pending_workspace_count"] == 1
    ai_job.status = AiJobStatus.FAILED
    db.commit()
    usage = scheduler.node_usage_counts(db, ["node-a"])["node-a"]
    assert usage["pending_workspace_count"] == 0


def test_execution_nodes_endpoint_returns_redacted_summary(db):
    member = make_user(db, email="nodes-member@example.com", is_admin=False)
    register_node(
        "node-a",
        token="super-secret-token-a",
        url="http://node-a.internal:7100",
        data_root="/srv/secret/root-a",
    )
    register_node(
        "node-b",
        status="draining",
        token="super-secret-token-b",
        url="http://node-b.internal:7100",
        data_root="/srv/secret/root-b",
    )
    factory = sessionmaker(bind=db.bind)
    with make_api_client(factory, member) as client:
        response = client.get("/api/workspaces/execution-nodes")
    assert response.status_code == 200, response.text
    body = response.json()
    assert body["total"] == 2 and body["selectable_count"] == 1
    assert {item["node_id"] for item in body["items"]} == {"node-a", "node-b"}
    allowed = {
        "node_id",
        "display_name",
        "description",
        "storage_strategy",
        "status",
        "health_status",
        "workspace_agent_ok",
        "supported_backends",
        "agents",
        "workspace_count",
        "pending_workspace_count",
        "max_workspaces",
        "active_sessions",
        "max_concurrent_sessions",
        "heat_score",
        "heat_level",
        "disk_used_ratio",
        "selectable",
        "disabled_reason_code",
    }
    for item in body["items"]:
        assert set(item) <= allowed
        assert not {
            "workspace_agent_url",
            "opencode_url",
            "agent_endpoints",
            "data_root",
            "workspace_agent_token",
            "token",
        } & set(item)
    by_id = {item["node_id"]: item for item in body["items"]}
    assert by_id["node-a"]["selectable"] is True
    assert by_id["node-a"]["disabled_reason_code"] is None
    assert by_id["node-a"]["supported_backends"] == ["opencode"]
    assert by_id["node-a"]["agents"] == {"opencode": {"ok": True, "error_code": None}}
    assert by_id["node-b"]["selectable"] is False
    assert by_id["node-b"]["disabled_reason_code"] == "NODE_DRAINING"
    text = response.text
    for secret in (
        "node-a.internal",
        "node-b.internal",
        "super-secret-token-a",
        "super-secret-token-b",
        "/srv/secret/root-a",
        "/srv/secret/root-b",
    ):
        assert secret not in text


def test_profiles_route_strictly_to_their_own_node_client(monkeypatch):
    config_a = register_node("node-a", token="token-a", url="http://node-a.test:7000", data_root="/srv/a")
    config_b = register_node(
        "node-b",
        strategy="xfs_reflink",
        token="token-b",
        url="http://node-b.test:7000",
        data_root="/srv/b",
    )
    profile_a, profile_b = profile_for(config_a), profile_for(config_b)
    requests = []

    def handler_for(node_id):
        def respond(request):
            requests.append((node_id, request.method, request.url.host, request.headers.get("authorization")))
            assert request.url.host == f"{node_id}.test"
            assert request.headers.get("authorization") == f"Bearer token-{node_id[-1]}"
            if request.method == "GET" and request.url.path.startswith("/operations/"):
                return httpx.Response(200, json={"repository": [1, 1, "repo", "main"]})
            return httpx.Response(200, json={"status": "COMPLETED", "result": []})

        return respond

    clients = {
        "node-a": httpx.Client(
            base_url="http://node-a.test:7000/",
            headers={"Authorization": "Bearer token-a"},
            transport=httpx.MockTransport(handler_for("node-a")),
        ),
        "node-b": httpx.Client(
            base_url="http://node-b.test:7000/",
            headers={"Authorization": "Bearer token-b"},
            transport=httpx.MockTransport(handler_for("node-b")),
        ),
    }
    monkeypatch.setattr(registry, "http_client", lambda node_id: clients[node_id])
    try:
        assert workspace_host.agent_http(profile_a) is clients["node-a"]
        assert workspace_host.agent_http(profile_b) is clients["node-b"]
        assert workspace_host.call("workspace.existing_dirs", profile=profile_a, names=["one"]) == []
        assert workspace_host.call("workspace.existing_dirs", profile=profile_b, names=["two"]) == []
        task = type("Task", (), {"id": "task-1", "task_meta_json": {"workspace_host": profile_b}})()
        assert workspace_host.task_call(task, "workspace.baselines", workspace_path="/srv/b/w") == []
        output = workspace_host.preparation_output("op-1", profile=profile_b)
        assert output["lines"] == ["[1/1] repo main"]
        assert [entry[0] for entry in requests] == ["node-a", "node-b", "node-b", "node-b"]
        assert all(entry[2] in {"node-a.test", "node-b.test"} for entry in requests)

        with pytest.raises(GitWorktreeError) as missing:
            workspace_host.call("workspace.existing_dirs", names=["one"])
        assert (missing.value.status_code, missing.value.code) == (503, "WORKSPACE_NODE_REQUIRED")
        with pytest.raises(GitWorktreeError) as unknown:
            workspace_host.call("workspace.existing_dirs", profile={"node_id": "node-missing"})
        assert (unknown.value.status_code, unknown.value.code) == (503, "WORKSPACE_NODE_NOT_FOUND")
        stale = {**profile_a, "node_id": "node-b"}
        with pytest.raises(GitWorktreeError) as mismatch:
            workspace_host.call("workspace.existing_dirs", profile=stale)
        assert (mismatch.value.status_code, mismatch.value.code) == (503, "WORKSPACE_AGENT_MISMATCH")
        wrong_root = {**profile_a, "data_root": "/srv/wrong"}
        with pytest.raises(GitWorktreeError) as root_mismatch:
            workspace_host.call("workspace.existing_dirs", profile=wrong_root)
        assert (root_mismatch.value.status_code, root_mismatch.value.code) == (503, "WORKSPACE_AGENT_MISMATCH")
        assert len(requests) == 4
    finally:
        for http in clients.values():
            http.close()


def test_workspace_refs_explicit_node_and_automatic_fallback(monkeypatch):
    register_node("node-a")
    register_node("node-b")
    register_node("node-disabled", status="disabled")

    calls = []

    def only_a(action, **kwargs):
        calls.append((action, kwargs))
        return [["BRANCH", "main", "abc"]]

    monkeypatch.setattr(workspace_host, "call", only_a)
    assert git_ref_service.fetch_remote_refs("https://git.example/repo.git", node_id="node-a") == [
        ("BRANCH", "main", "abc")
    ]
    assert calls[-1][0] == "workspace.refs" and calls[-1][1]["node_id"] == "node-a"
    assert calls[-1][1]["url"] == "https://git.example/repo.git"

    before = len(calls)
    with pytest.raises(GitRefAccessError) as exc:
        git_ref_service.fetch_remote_refs("https://git.example/repo.git", node_id="node-disabled")
    assert exc.value.status_code == 409 and len(calls) == before
    with pytest.raises(GitRefAccessError) as exc:
        git_ref_service.fetch_remote_refs("https://git.example/repo.git", node_id="node-missing")
    assert exc.value.status_code == 404
    health_monitor.record_snapshot(
        NodeHealthSnapshot(
            node_id="node-a",
            health_status="unhealthy",
            workspace_agent_ok=False,
            workspace_agent_error_code="WORKSPACE_AGENT_UNREACHABLE",
            agents=registry.require("node-a").configured_backends()
            and {
                name: AgentHealthStatus(ok=False, error_code="OPENCODE_UNREACHABLE")
                for name in registry.require("node-a").configured_backends()
            }
            or {},
        )
    )
    with pytest.raises(GitRefAccessError) as exc:
        git_ref_service.fetch_remote_refs("https://git.example/repo.git", node_id="node-a")
    assert exc.value.status_code == 503 and len(calls) == before

    register_node("node-c")  # healthy node restores explicit node-a? node-a still unhealthy.
    attempts = []

    def fallback(action, **kwargs):
        attempts.append(kwargs["node_id"])
        if kwargs["node_id"] == "node-a":
            raise GitWorktreeError("down", status_code=503, code="WORKSPACE_AGENT_UNREACHABLE")
        return [["BRANCH", "main", "def"]]

    register_node("node-a")
    monkeypatch.setattr(workspace_host, "call", fallback)
    assert git_ref_service.fetch_remote_refs("https://git.example/repo.git") == [("BRANCH", "main", "def")]
    assert attempts[0] == "node-a" and "node-b" in attempts
    assert attempts.index("node-a") < attempts.index("node-b")

    business_calls = []

    def business_error(action, **kwargs):
        business_calls.append(kwargs["node_id"])
        raise GitWorktreeError("Authentication failed", status_code=400, code="GIT_AUTH_FAILED")

    monkeypatch.setattr(workspace_host, "call", business_error)
    with pytest.raises(GitRefAccessError) as exc:
        git_ref_service.fetch_remote_refs("https://git.example/repo.git")
    assert exc.value.status_code == 400
    assert business_calls == ["node-a"]

    all_down_calls = []

    def all_down(action, **kwargs):
        all_down_calls.append(kwargs["node_id"])
        raise GitWorktreeError("down", status_code=503, code="WORKSPACE_AGENT_UNREACHABLE")

    monkeypatch.setattr(workspace_host, "call", all_down)
    with pytest.raises(GitRefAccessError) as exc:
        git_ref_service.fetch_remote_refs("https://git.example/repo.git")
    assert exc.value.status_code == 503
    assert len(all_down_calls) >= 2


def test_managed_asset_reference_routes_to_its_node(monkeypatch):
    config_a = register_node("node-a", token="token-a")
    config_b = register_node("node-b", token="token-b", data_root="/srv/b")
    assert profile_for(config_a) and profile_for(config_b)
    requests = []

    def handler_for(node_id):
        def respond(request):
            requests.append((node_id, request.method, request.url.host, request.headers.get("authorization")))
            assert request.url.host == f"{node_id}.test"
            assert request.headers.get("authorization") == f"Bearer token-{node_id[-1]}"
            if request.method == "GET":
                return httpx.Response(200, content=b"asset-bytes")
            return httpx.Response(200, json={"status": "COMPLETED", "result": "/srv/b/materialized"})

        return respond

    clients = {
        "node-a": httpx.Client(
            base_url="http://node-a.test:7000/",
            headers={"Authorization": "Bearer token-a"},
            transport=httpx.MockTransport(handler_for("node-a")),
        ),
        "node-b": httpx.Client(
            base_url="http://node-b.test:7000/",
            headers={"Authorization": "Bearer token-b"},
            transport=httpx.MockTransport(handler_for("node-b")),
        ),
    }
    monkeypatch.setattr(registry, "http_client", lambda node_id: clients[node_id])
    path = "workspace-asset://node-b/task-1/asset-1/version-1/spec.md"
    try:
        profile, keys = storage._managed_reference(path)
        assert profile["node_id"] == "node-b" and keys == ("task-1", "asset-1", "version-1", "spec.md")
        with storage.open_original(path) as original:
            assert original.read() == b"asset-bytes"
        assert storage.materialize_spec(path) == "/srv/b/materialized"
        assert [entry[0] for entry in requests] == ["node-b", "node-b"]
    finally:
        for http in clients.values():
            http.close()


@pytest.mark.parametrize(
    ("name", "node_id", "strategy", "data_root"),
    [
        ("workspace.create", "node-a", "worktree", "/srv/a"),
        ("workspace.prepare_batch", "node-b", "xfs_reflink", "/srv/b"),
    ],
)
def test_retry_reuses_deterministic_operation_id_on_node(monkeypatch, name, node_id, strategy, data_root):
    config = register_node(node_id, strategy=strategy, data_root=data_root)
    profile = profile_for(config)
    payloads = []
    calls = {"count": 0}

    def respond(request):
        payload = json.loads(request.content)
        payloads.append(payload)
        calls["count"] += 1
        assert request.url.host == f"{node_id}.test"
        if calls["count"] == 1:
            return httpx.Response(
                200,
                json={
                    "status": "FAILED",
                    "failure": {
                        "code": "WORKSPACE_AGENT_REPLY_TIMEOUT",
                        "message": "reply timeout",
                        "operation_id": payload["id"],
                        "status_code": 504,
                    },
                },
            )
        return httpx.Response(200, json={"status": "COMPLETED", "result": {"ok": True}})

    http = httpx.Client(base_url=f"http://{node_id}.test:7000/", transport=httpx.MockTransport(respond))
    monkeypatch.setattr(registry, "http_client", lambda target: http)
    try:
        with pytest.raises(GitWorktreeError) as exc:
            workspace_host.call(name, profile=profile, operation_key="job-123", workspace_id="ws-1")
        assert exc.value.code == "WORKSPACE_AGENT_REPLY_TIMEOUT"
        expected_id = workspace_host.operation_identifier(name, "job-123")
        assert exc.value.operation_id == expected_id
        result = workspace_host.call(name, profile=profile, operation_key="job-123", workspace_id="ws-1")
        assert result == {"ok": True}
        assert [payload["id"] for payload in payloads] == [expected_id, expected_id]
        assert [payload["node"] for payload in payloads] == [node_id, node_id]
        assert [payload["command"]["op"] for payload in payloads] == [name, name]
    finally:
        http.close()

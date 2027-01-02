"""Multi-node DSH WebHost strict routing, quota isolation and disabled gating."""

import json
import threading
import uuid
from dataclasses import replace
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from types import SimpleNamespace
from unittest.mock import AsyncMock
from urllib.parse import parse_qs, urlsplit

import pytest
from sqlalchemy.orm import sessionmaker

from app.agents.adapters.dsh.dsh_server_adapter import DshServerAdapter
from app.agents.errors import AgentConfigurationError
from app.agents.selection import create_agent_backend_by_name
from app.agents.service_binding import (
    EXECUTION_NODE_DISABLED,
    EXECUTION_NODE_DISABLED_MESSAGE,
    agent_address_generation,
    agent_node_disabled,
    configured_service,
    node_disabled_for_agent,
)
from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.ai.services.jobs import store as ai_store
from app.domains.auth.models.user import User, Workspace, WorkspaceMember, WorkspaceRole
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.task.models.task import Task, TaskStatus
from app.domains.task.services import agent_session_switch, chat_submission_service
from app.workspace_node.endpoint_store import encrypt_agent_endpoints
from app.workspace_node.registry import ExecutionNodeConfig, decrypt_secret, encrypt_secret, registry
from tests.ai.jobs.ai_job_test_utils import patch_ai_job_db


def _profile(node_id):
    return {
        "node_id": node_id,
        "strategy": "worktree",
        "data_root": f"/data/{node_id}",
        "path_style": "posix",
    }


def add_dsh_node(
    db,
    node_id,
    *,
    dsh_url=None,
    token=None,
    cookie=None,
    generation=1,
    status="enabled",
    max_sessions=4,
):
    dsh_url = dsh_url or f"http://{node_id}.test:3080"
    token = token if token is not None else f"dsh-token-{node_id}"
    cookie = cookie if cookie is not None else f"dsh_session={node_id}"
    endpoints = {"dsh": {"url": dsh_url, "browser_token": token, "browser_cookie": cookie}}
    generations = {"dsh": generation}
    row = ExecutionNode(
        id=str(uuid.uuid4()),
        node_id=node_id,
        display_name=f"Node {node_id}",
        description="",
        storage_strategy="worktree",
        status=status,
        workspace_agent_url=f"http://{node_id}.test:7000",
        workspace_agent_token_encrypted=encrypt_secret(f"agent-token-{node_id}"),
        workspace_agent_timeout_seconds=30.0,
        agent_endpoints_encrypted=encrypt_agent_endpoints(endpoints),
        agent_address_generations=generations,
        max_workspaces=10,
        max_concurrent_sessions=max_sessions,
        data_root=f"/data/{node_id}",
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
        status=status,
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


def set_node_status(db, node_id, status):
    row = db.query(ExecutionNode).filter_by(node_id=node_id).one()
    row.status = status
    db.commit()
    config = registry.get(node_id)
    if config is not None:
        registry.register(replace(config, status=status))


def add_workspace(db, node_id, *, backend="dsh"):
    suffix = uuid.uuid4().hex[:8]
    user = User(
        id=str(uuid.uuid4()),
        email=f"dsh-user-{suffix}@test.local",
        hashed_password="x",
        display_name="DSH User",
    )
    db.add(user)
    workspace = Workspace(
        id=str(uuid.uuid4()),
        name=f"ws-{suffix}",
        owner_id=user.id,
        workspace_host=_profile(node_id) if node_id else None,
        project_path=f"/data/{node_id}/workspaces/{suffix}" if node_id else f"/tmp/{suffix}",
        agent_backend=backend,
    )
    db.add(workspace)
    db.flush()
    db.add(WorkspaceMember(workspace_id=workspace.id, user_id=user.id, role=WorkspaceRole.OWNER))
    db.commit()
    return user, workspace


def add_task(db, user, workspace, *, task_id=None, backend="dsh", status=TaskStatus.ROUND_COMPLETED, meta=None):
    task_id = task_id or str(uuid.uuid4())
    task_meta = dict(meta or {})
    if workspace.workspace_host:
        task_meta.setdefault("workspace_host", workspace.workspace_host)
    task = Task(
        id=task_id,
        workspace_id=workspace.id,
        creator_id=user.id,
        name=f"Task {task_id[:8]}",
        project_path=f"{workspace.project_path}/tasks/{task_id}",
        status=status,
        agent_backend=backend,
        session_generation=1,
        session_revision=0,
        task_meta_json=task_meta,
    )
    db.add(task)
    db.commit()
    return task


def add_pending_job(db, user, workspace, task, *, status=AiJobStatus.PENDING):
    job = AiJob(
        id=str(uuid.uuid4()),
        workspace_id=workspace.id,
        task_id=task.id,
        channel=AiJobChannel.TASK_CHAT,
        queue_key=f"TASK_CHAT:{task.id}",
        status=status,
        creator_id=user.id,
        execution_backend="durable",
    )
    db.add(job)
    db.commit()
    return job


@pytest.fixture
def patched_db(db, monkeypatch):
    factory = sessionmaker(bind=db.get_bind(), expire_on_commit=False, autoflush=False)
    patch_ai_job_db(monkeypatch, factory)
    return factory


def test_dsh_configured_service_and_adapter_route_strictly_per_node(db, patched_db):
    config_a, _ = add_dsh_node(
        db,
        "node-a",
        dsh_url="http://dsh-a.test:3080",
        token="token-a",
        cookie="cookie-a",
        generation=2,
    )
    config_b, _ = add_dsh_node(
        db,
        "node-b",
        dsh_url="http://dsh-b.test:3081",
        token="token-b",
        cookie="cookie-b",
        generation=5,
    )
    user, ws_a = add_workspace(db, "node-a")
    _, ws_b = add_workspace(db, "node-b")
    task_a = add_task(db, user, ws_a, task_id="dsh-task-a")
    task_b = add_task(db, user, ws_b, task_id="dsh-task-b")

    service_a = configured_service(db, "dsh", task_id=task_a.id)
    service_b = configured_service(db, "dsh", task_id=task_b.id)
    assert service_a.node_id == "node-a" and service_a.generation == 2
    assert service_b.node_id == "node-b" and service_b.generation == 5
    assert service_a.kwargs == {
        "server_url": "http://dsh-a.test:3080",
        "browser_token": "token-a",
        "browser_cookie": "cookie-a",
    }
    assert service_b.kwargs["server_url"] == "http://dsh-b.test:3081"
    assert agent_address_generation(db, "dsh", node_id="node-a") == 2
    assert agent_address_generation(db, "dsh", node_id="node-b") == 5

    adapter_a = create_agent_backend_by_name("dsh", task_id=task_a.id)
    adapter_b = create_agent_backend_by_name("dsh", task_id=task_b.id)
    assert isinstance(adapter_a, DshServerAdapter) and adapter_a.server_url == "http://dsh-a.test:3080"
    assert adapter_a._browser_token == "token-a" and adapter_a._browser_cookie == "cookie-a"
    assert adapter_a._runtime_credentials is False
    assert isinstance(adapter_b, DshServerAdapter) and adapter_b.server_url == "http://dsh-b.test:3081"
    assert adapter_b._browser_token == "token-b" and adapter_b._browser_cookie == "cookie-b"
    assert adapter_a.name == "dsh" and config_a.agent_generation("dsh") == 2 and config_b.agent_generation("dsh") == 5

    # A node that is missing the DSH backend never silently falls back to global config.
    add_opencode_only = {"opencode": {"url": "http://only-oc.test:4097", "username": "opencode", "password": ""}}
    from app.workspace_node.endpoint_store import encrypt_agent_endpoints as encrypt

    row = ExecutionNode(
        id=str(uuid.uuid4()),
        node_id="node-oc-only",
        display_name="OC Only",
        description="",
        storage_strategy="worktree",
        status="enabled",
        workspace_agent_url="http://node-oc-only.test:7000",
        workspace_agent_token_encrypted=encrypt_secret("agent-token"),
        workspace_agent_timeout_seconds=30.0,
        agent_endpoints_encrypted=encrypt(add_opencode_only),
        agent_address_generations={"opencode": 1},
        max_workspaces=10,
        max_concurrent_sessions=4,
        data_root="/data/node-oc-only",
        path_style="posix",
        revision=1,
    )
    db.add(row)
    db.commit()
    registry.register(
        ExecutionNodeConfig(
            id=row.id,
            node_id=row.node_id,
            display_name=row.display_name,
            description=row.description,
            storage_strategy=row.storage_strategy,
            status=row.status,
            workspace_agent_url=row.workspace_agent_url,
            workspace_agent_token="agent-token",
            workspace_agent_timeout_seconds=row.workspace_agent_timeout_seconds,
            max_workspaces=row.max_workspaces,
            max_concurrent_sessions=row.max_concurrent_sessions,
            data_root=row.data_root,
            path_style=row.path_style,
            revision=row.revision,
            agent_endpoints=add_opencode_only,
            agent_address_generations={"opencode": 1},
        )
    )
    _, ws_oc = add_workspace(db, "node-oc-only")
    task_oc = add_task(db, user, ws_oc, task_id="dsh-on-oc-node")
    with pytest.raises(AgentConfigurationError, match="未配置 dsh"):
        configured_service(db, "dsh", task_id=task_oc.id)
    with pytest.raises(AgentConfigurationError, match="未配置 dsh"):
        create_agent_backend_by_name("dsh", task_id=task_oc.id)
    with pytest.raises(AgentConfigurationError, match="不存在"):
        configured_service(db, "dsh", node_id="node-missing")


@pytest.mark.asyncio
async def test_dsh_agent_models_route_passes_owning_node(db, monkeypatch, patched_db):
    from app.domains.task.routers.task import models

    add_dsh_node(db, "node-a")
    add_dsh_node(db, "node-b")
    user, ws_b = add_workspace(db, "node-b")
    task_b = add_task(db, user, ws_b, task_id="dsh-model-task-b")

    async def txn(factory_db, _bind, body):
        return body(factory_db)

    captured = []

    def fake_backend(name, **kwargs):
        captured.append((name, kwargs))
        return SimpleNamespace(
            model_catalog=AsyncMock(return_value={"options": [{"value": "p/m", "label": "M"}], "default_model": "p/m"})
        )

    monkeypatch.setattr(models, "run_route_db_txn", txn)
    monkeypatch.setattr(models, "create_agent_backend_by_name", fake_backend)
    result = await models.get_agent_models(
        ws_b.id,
        task_id=task_b.id,
        current_user=SimpleNamespace(id=user.id),
        db=db,
    )
    assert result["backend"] == "dsh" and result["error"] is None
    assert captured == [("dsh", {"task_id": task_b.id, "workspace_id": ws_b.id, "node_id": "node-b"})]


@pytest.mark.asyncio
async def test_dsh_session_switch_tracks_node_generation_and_scope(db, monkeypatch, patched_db):
    add_dsh_node(db, "node-a", generation=1)
    add_dsh_node(db, "node-b", generation=1)
    user, ws_a = add_workspace(db, "node-a")
    _, ws_b = add_workspace(db, "node-b")
    task_a = add_task(db, user, ws_a, task_id="dsh-switch-a", meta={"session": "a"})
    task_b = add_task(db, user, ws_b, task_id="dsh-switch-b", meta={"session": "b"})
    task_a.session_id = "dsh-session-a"
    task_b.session_id = "dsh-session-b"
    db.commit()

    seen = []

    async def inspect(service, key):
        seen.append((service.node_id, key.get("node_id"), key["session_id"]))
        return "verified"

    monkeypatch.setattr(agent_session_switch, "resolve_task_cli_dir", lambda db, task: task.project_path)
    monkeypatch.setattr(agent_session_switch, "inspect_native_session", inspect)
    key_a, status_a = await agent_session_switch.check_task_session(task_a.id)
    key_b, status_b = await agent_session_switch.check_task_session(task_b.id)
    assert status_a == status_b == "verified"
    assert key_a["node_id"] == "node-a" and key_b["node_id"] == "node-b"
    assert seen == [("node-a", "node-a", "dsh-session-a"), ("node-b", "node-b", "dsh-session-b")]

    row_a = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    row_a.agent_address_generations = {"dsh": 2}
    db.commit()
    db.expire_all()
    refreshed_b = db.get(Task, task_b.id)
    refreshed_a = db.get(Task, task_a.id)
    service_b = configured_service(db, "dsh", task_id=task_b.id)
    service_a = configured_service(db, "dsh", task_id=task_a.id)
    assert service_a.generation == 2 and service_b.generation == 1
    assert agent_session_switch.verified_for_dispatch(refreshed_b, service_b, "dsh-session-b") is True
    assert agent_session_switch.verified_for_dispatch(refreshed_a, service_a, "dsh-session-a") is False


def test_dsh_disabled_node_blocks_new_sessions_and_pending_claims_but_draining_allows(db, patched_db):
    add_dsh_node(db, "node-a")
    add_dsh_node(db, "node-b")
    user, ws_a = add_workspace(db, "node-a")
    _, ws_b = add_workspace(db, "node-b")
    task_a = add_task(db, user, ws_a, task_id="dsh-gate-a")
    task_b = add_task(db, user, ws_b, task_id="dsh-gate-b")
    job_a = add_pending_job(db, user, ws_a, task_a)
    job_b = add_pending_job(db, user, ws_b, task_b)

    assert node_disabled_for_agent(db, task=task_a) == (False, "node-a")
    set_node_status(db, "node-a", "disabled")
    assert node_disabled_for_agent(db, task=task_a) == (True, "node-a")
    assert agent_node_disabled(db, task=task_a) is True
    assert agent_node_disabled(db, task=task_b) is False
    assert node_disabled_for_agent(db, task=task_b) == (False, "node-b")

    with pytest.raises(chat_submission_service.SubmissionError) as exc:
        chat_submission_service._accept_sync(db, task_a.id, user.id, "client-dsh-disabled", "hello", {})
    assert exc.value.code == EXECUTION_NODE_DISABLED and exc.value.status_code == 409
    assert str(exc.value) == EXECUTION_NODE_DISABLED_MESSAGE

    assert ai_store.take_next_pending_job_id_sync(job_a.queue_key) is None
    db.expire_all()
    failed = db.get(AiJob, job_a.id)
    assert failed.status == AiJobStatus.FAILED
    assert failed.failure_code == EXECUTION_NODE_DISABLED
    assert failed.error_message == EXECUTION_NODE_DISABLED_MESSAGE

    set_node_status(db, "node-b", "draining")
    assert agent_node_disabled(db, task=task_b) is False
    claimed = ai_store.take_next_pending_job_id_sync(job_b.queue_key)
    assert claimed == job_b.id
    db.expire_all()
    running = db.get(AiJob, job_b.id)
    assert running.status == AiJobStatus.RUNNING
    assert running.agent_service_binding["backend"] == "dsh"
    assert running.agent_service_binding["node_id"] == "node-b"
    assert running.agent_service_binding["generation"] == 1


def test_dsh_session_quota_is_isolated_per_node_and_dispatch_binding_uses_node_config(db, patched_db):
    add_dsh_node(db, "node-a", generation=2, max_sessions=1)
    add_dsh_node(db, "node-b", generation=5, max_sessions=1)
    user, ws_a = add_workspace(db, "node-a")
    _, ws_b = add_workspace(db, "node-b")
    task_a = add_task(db, user, ws_a, task_id="dsh-quota-a")
    task_b = add_task(db, user, ws_b, task_id="dsh-quota-b")
    task_a2 = add_task(db, user, ws_a, task_id="dsh-quota-a2")
    active_a = add_pending_job(db, user, ws_a, task_a, status=AiJobStatus.RUNNING)
    active_a.process_execution_kind = "REMOTE_SESSION"
    active_a.agent_backend = "dsh"
    db.commit()
    pending_a = add_pending_job(db, user, ws_a, task_a2)
    pending_b = add_pending_job(db, user, ws_b, task_b)

    assert ai_store.take_next_pending_job_id_sync(pending_a.queue_key) is None
    db.expire_all()
    assert db.get(AiJob, pending_a.id).status == AiJobStatus.PENDING

    claimed_b = ai_store.take_next_pending_job_id_sync(pending_b.queue_key)
    assert claimed_b == pending_b.id
    db.expire_all()
    job_b = db.get(AiJob, pending_b.id)
    assert job_b.status == AiJobStatus.RUNNING
    assert job_b.agent_service_binding["backend"] == "dsh"
    assert job_b.agent_service_binding["node_id"] == "node-b"
    assert job_b.agent_service_binding["generation"] == 5
    from app.agents.service_binding import AgentService

    restored = AgentService.restore(job_b.agent_service_binding)
    assert restored.node_id == "node-b"
    assert restored.kwargs == {
        "server_url": "http://node-b.test:3080",
        "browser_token": "dsh-token-node-b",
        "browser_cookie": "dsh_session=node-b",
    }

    active = db.get(AiJob, active_a.id)
    active.status = AiJobStatus.SUCCESS
    db.commit()
    assert ai_store.take_next_pending_job_id_sync(pending_a.queue_key) == pending_a.id
    db.expire_all()
    job_a = db.get(AiJob, pending_a.id)
    assert job_a.status == AiJobStatus.RUNNING
    assert job_a.agent_service_binding["backend"] == "dsh"
    assert job_a.agent_service_binding["node_id"] == "node-a"
    assert job_a.agent_service_binding["generation"] == 2
    assert active_a.id and task_a2.id and task_b.id


@pytest.mark.asyncio
async def test_dsh_empty_node_credentials_do_not_fallback_to_process_env(db, monkeypatch, patched_db):
    from app.agents.registry import backend_registration
    from app.workspace_node.endpoint_store import probe_agent_endpoint

    requests: list[dict] = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format, *args):
            return

        def _record(self) -> str:
            parsed = urlsplit(self.path)
            requests.append(
                {
                    "method": self.command,
                    "path": parsed.path,
                    "query": parse_qs(parsed.query),
                    "cookie": self.headers.get("Cookie", ""),
                }
            )
            return parsed.path

        def _json(self, status: int, payload) -> None:
            body = json.dumps(payload).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            self._record()
            self._json(200, {"ok": True})

        def do_POST(self):
            path = self._record()
            length = int(self.headers.get("Content-Length") or 0)
            if length:
                self.rfile.read(length)
            if path in {"/api/session/list", "/api/session.list"}:
                self._json(200, {"result": {"ok": True, "value": {"items": []}}})
            else:
                self._json(404, {"error": "not found"})

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    host, port = server.server_address[:2]
    url = f"http://{host}:{port}"
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        monkeypatch.setenv("DSH_BROWSER_TOKEN", "global-env-token-secret")
        monkeypatch.setenv("DSH_BROWSER_COOKIE", "dsh_session=global-env-cookie-secret")

        assert backend_registration("dsh").to_adapter_kwargs({"url": url}) == {
            "server_url": url,
            "browser_token": "",
            "browser_cookie": "",
        }

        add_dsh_node(db, "node-empty-creds", dsh_url=url, token="", cookie="")
        user, workspace = add_workspace(db, "node-empty-creds")
        task = add_task(db, user, workspace, task_id="dsh-empty-creds-task")

        service = configured_service(db, "dsh", task_id=task.id)
        assert service.kwargs == {"server_url": url, "browser_token": "", "browser_cookie": ""}

        adapter = create_agent_backend_by_name("dsh", task_id=task.id)
        assert isinstance(adapter, DshServerAdapter)
        assert adapter._browser_token == "" and adapter._browser_cookie == ""
        try:
            client = await adapter._ensure_client()
            assert client.follow_redirects is True
            assert "cookie" not in {key.lower() for key in client.headers}
            await adapter._rpc("session.list", {})
        finally:
            await adapter.close()

        for endpoint in (
            {"url": url},
            {"url": url, "browser_token": "", "browser_cookie": ""},
        ):
            result = await probe_agent_endpoint("dsh", endpoint, timeout=4.0)
            assert result.ok is True, result

        assert requests
        for request in requests:
            assert request["query"] == {}
            assert request["cookie"] == ""
        serialized = json.dumps(requests)
        assert "global-env-token-secret" not in serialized
        assert "global-env-cookie-secret" not in serialized
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)

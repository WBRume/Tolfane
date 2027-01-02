"""Multi-node OpenCode routing, domain-tool relay, disabled gates and quota isolation."""

import asyncio
import json
import time
import uuid
from contextlib import asynccontextmanager
from dataclasses import replace
from datetime import datetime, timedelta
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from sqlalchemy.orm import sessionmaker

from app.agents.adapters.opencode.opencode_adapter import OpenCodeAdapter
from app.agents.contract import (
    EXECUTION_KIND_REMOTE_SESSION,
    AgentAttemptContext,
    bind_agent_attempt,
    reset_agent_attempt,
)
from app.agents.domain_tools import binding as tool_binding
from app.agents.errors import AgentConfigurationError
from app.agents.selection import create_agent_backend_by_name
from app.agents.service_binding import (
    EXECUTION_NODE_DISABLED,
    EXECUTION_NODE_DISABLED_MESSAGE,
    AgentService,
    agent_address_generation,
    configured_service,
    resolve_execution_node_id,
)
from app.config import settings
from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.ai.services.jobs import publishing as ai_publishing
from app.domains.ai.services.jobs import queue_runner, reaper
from app.domains.ai.services.jobs import store as ai_store
from app.domains.ai.services.jobs.registry import runtime as ai_runtime
from app.domains.auth.models.user import User, Workspace, WorkspaceMember, WorkspaceRole
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.task.models.chat_submission import TaskChatSubmission
from app.domains.task.models.task import Task, TaskStatus
from app.domains.task.models.task_event_outbox import TaskEventOutbox
from app.domains.task.services import (
    agent_session_switch,
    chat_submission_service,
    task_session_control_service,
    task_session_service,
    task_session_turn_service,
)
from app.workspace_node import scheduler
from app.workspace_node.agent_endpoints import encrypt_agent_endpoints
from app.workspace_node.registry import (
    ExecutionNodeConfig,
    decrypt_secret,
    encrypt_secret,
    registry,
)
from tests.ai.jobs.ai_job_test_utils import patch_ai_job_db


def _profile(node_id, *, strategy="worktree", data_root=None, path_style="posix"):
    return {
        "node_id": node_id,
        "strategy": strategy,
        "data_root": data_root or f"/data/{node_id}",
        "path_style": path_style,
    }


def add_node(
    db,
    node_id,
    *,
    status="enabled",
    strategy="worktree",
    data_root=None,
    max_sessions=4,
    address_generation=1,
    opencode_url=None,
    username="opencode",
    password=None,
    dsh_url=None,
    dsh_token=None,
    dsh_cookie=None,
    dsh_generation=1,
    agent_url=None,
    token=None,
    timeout=30.0,
):
    data_root = data_root or f"/data/{node_id}"
    opencode_url = opencode_url or f"http://{node_id}.test:4097"
    agent_url = agent_url or f"http://{node_id}.test:7000"
    token = token or f"agent-token-{node_id}"
    password = password if password is not None else f"password-{node_id}"
    endpoints = {
        "opencode": {
            "url": opencode_url,
            "username": username,
            "password": password,
        }
    }
    generations = {"opencode": address_generation}
    if dsh_url is not None:
        endpoints["dsh"] = {
            "url": dsh_url,
            "browser_token": dsh_token or "",
            "browser_cookie": dsh_cookie or "",
        }
        generations["dsh"] = dsh_generation
    row = db.query(ExecutionNode).filter_by(node_id=node_id).first()
    if row is None:
        row = ExecutionNode(
            id=str(uuid.uuid4()),
            node_id=node_id,
            display_name=f"Node {node_id}",
            description="",
            storage_strategy=strategy,
            status=status,
            workspace_agent_url=agent_url,
            workspace_agent_token_encrypted=encrypt_secret(token),
            workspace_agent_timeout_seconds=timeout,
            agent_endpoints_encrypted=encrypt_agent_endpoints(endpoints),
            agent_address_generations=generations,
            max_workspaces=10,
            max_concurrent_sessions=max_sessions,
            data_root=data_root,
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
        status=row.status,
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


def add_user_workspace(db, node_id=None, *, backend=None, name=None, data_root=None):
    suffix = uuid.uuid4().hex[:8]
    user = User(
        id=str(uuid.uuid4()),
        email=f"user-{suffix}@test.local",
        hashed_password="x",
        display_name="User",
    )
    db.add(user)
    host = _profile(node_id, data_root=data_root) if node_id else None
    workspace = Workspace(
        id=str(uuid.uuid4()),
        name=name or f"workspace-{suffix}",
        owner_id=user.id,
        workspace_host=host,
        project_path=f"{host['data_root']}/workspaces/{suffix}" if host else f"/tmp/workspaces/{suffix}",
        agent_backend=backend,
    )
    db.add(workspace)
    db.add(WorkspaceMember(workspace_id=workspace.id, user_id=user.id, role=WorkspaceRole.OWNER))
    db.commit()
    return user, workspace


def add_task(
    db,
    user,
    workspace,
    *,
    task_id=None,
    backend="opencode",
    status=TaskStatus.ROUND_COMPLETED,
    execution_location="SERVER",
    session_id=None,
    meta=None,
    project_path=None,
):
    task_id = task_id or str(uuid.uuid4())
    task_meta = dict(meta or {})
    if execution_location != "LOCAL" and workspace.workspace_host:
        task_meta.setdefault("workspace_host", workspace.workspace_host)
        default_path = f"{workspace.workspace_host['data_root']}/tasks/{task_id}"
    else:
        default_path = f"/tmp/tasks/{task_id}"
    task = Task(
        id=task_id,
        workspace_id=workspace.id,
        creator_id=user.id,
        name=f"Task {task_id[:8]}",
        project_path=project_path or default_path,
        status=status,
        execution_location=execution_location,
        agent_backend=backend,
        session_id=session_id,
        session_generation=1,
        session_revision=0,
        task_meta_json=task_meta,
    )
    db.add(task)
    db.commit()
    return task


def add_pending_job(db, user, workspace, task, *, queue_key=None, status=AiJobStatus.PENDING):
    job = AiJob(
        id=str(uuid.uuid4()),
        workspace_id=workspace.id,
        task_id=task.id,
        channel=AiJobChannel.TASK_CHAT,
        queue_key=queue_key or f"TASK_CHAT:{task.id}",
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


def test_configured_service_and_selection_route_each_node_and_preserve_local_and_dsh(db, monkeypatch, patched_db):
    config_a, row_a = add_node(
        db,
        "node-a",
        address_generation=2,
        username="user-a",
        password="pass-a",
        opencode_url="http://node-a.test:4101",
    )
    config_b, row_b = add_node(
        db,
        "node-b",
        address_generation=5,
        username="user-b",
        password="pass-b",
        opencode_url="http://node-b.test:4102",
    )
    user, ws_a = add_user_workspace(db, "node-a", backend="opencode")
    _, ws_b = add_user_workspace(db, "node-b", backend="opencode")
    task_a = add_task(db, user, ws_a, task_id="task-a")
    task_b = add_task(db, user, ws_b, task_id="task-b")

    assert resolve_execution_node_id(db, task_id=task_a.id) == "node-a"
    assert resolve_execution_node_id(db, workspace_id=ws_b.id) == "node-b"
    assert resolve_execution_node_id(db, task_id=task_a.id, node_id="node-b") == "node-b"

    service_a = configured_service(db, "opencode", task_id=task_a.id)
    assert service_a.node_id == "node-a"
    assert service_a.generation == 2
    assert service_a.kwargs == {
        "server_url": "http://node-a.test:4101",
        "username": "user-a",
        "password": "pass-a",
    }
    binding = service_a.persist()
    assert binding["node_id"] == "node-a"
    restored = AgentService.restore(binding)
    assert restored.node_id == "node-a" and restored.kwargs == service_a.kwargs
    assert agent_address_generation(db, "opencode", node_id="node-a") == 2
    assert agent_address_generation(db, "opencode", node_id="node-b") == 5

    backend_a = create_agent_backend_by_name("opencode", task_id=task_a.id)
    backend_b = create_agent_backend_by_name("opencode", task_id=task_b.id)
    assert isinstance(backend_a, OpenCodeAdapter) and backend_a.server_url == "http://node-a.test:4101"
    assert backend_a._auth == ("user-a", "pass-a") and backend_a._runtime_credentials is False
    assert isinstance(backend_b, OpenCodeAdapter) and backend_b.server_url == "http://node-b.test:4102"
    assert backend_b._auth == ("user-b", "pass-b") and backend_b._runtime_credentials is False
    explicit = create_agent_backend_by_name("opencode", node_id="node-b")
    assert isinstance(explicit, OpenCodeAdapter) and explicit.server_url == "http://node-b.test:4102"

    local_user, local_ws = add_user_workspace(db, None, backend="opencode")
    local_task = add_task(db, local_user, local_ws, execution_location="LOCAL")
    sentinel = object()
    monkeypatch.setattr(
        "app.domains.local_resource.service.provider_for_task",
        lambda task_id: sentinel if task_id == local_task.id else None,
    )
    create_backend = create_agent_backend_by_name
    assert create_backend("opencode", task_id=local_task.id) is sentinel
    assert resolve_execution_node_id(db, task_id=local_task.id) is None
    local_service = configured_service(db, "opencode", task_id=local_task.id)
    assert local_service.node_id is None

    _, dsh_ws = add_user_workspace(db, "node-a", backend="dsh")
    dsh_task = add_task(db, user, dsh_ws, task_id="task-dsh", backend="dsh")
    with pytest.raises(AgentConfigurationError, match="dsh"):
        configured_service(db, "dsh", task_id=dsh_task.id, workspace_id=dsh_ws.id, node_id="node-a")
    add_node(
        db,
        "node-dsh",
        dsh_url="http://node-dsh.test:3080",
        dsh_token="node-dsh-token",
        dsh_cookie="node-dsh-cookie",
        dsh_generation=3,
    )
    _, dsh_ws2 = add_user_workspace(db, "node-dsh", backend="dsh")
    dsh_task2 = add_task(db, user, dsh_ws2, task_id="task-dsh-2", backend="dsh")
    dsh_service = configured_service(db, "dsh", task_id=dsh_task2.id, workspace_id=dsh_ws2.id, node_id="node-dsh")
    assert dsh_service.node_id == "node-dsh"
    assert dsh_service.generation == 3
    assert dsh_service.kwargs == {
        "server_url": "http://node-dsh.test:3080",
        "browser_token": "node-dsh-token",
        "browser_cookie": "node-dsh-cookie",
    }
    dsh_backend = create_backend("dsh", task_id=dsh_task2.id)
    assert not isinstance(dsh_backend, OpenCodeAdapter)
    assert dsh_backend.server_url == "http://node-dsh.test:3080"
    assert agent_address_generation(db, "dsh", node_id="node-dsh") == 3

    _, missing_ws = add_user_workspace(db, "node-missing", backend="opencode")
    with pytest.raises(AgentConfigurationError, match="node-missing"):
        configured_service(db, "opencode", workspace_id=missing_ws.id)
    with pytest.raises(AgentConfigurationError, match="node-missing"):
        create_backend("opencode", node_id="node-missing")
    _, no_host_ws = add_user_workspace(db, None, backend="opencode")
    with pytest.raises(AgentConfigurationError):
        configured_service(db, "opencode", workspace_id=no_host_ws.id)

    registry.clear()
    legacy = configured_service(db, "opencode")
    assert legacy.node_id is None and legacy.generation == 0
    assert isinstance(create_backend("opencode"), OpenCodeAdapter)
    assert row_a.node_id == "node-a" and row_b.node_id == "node-b"
    assert config_a.agent_endpoint("opencode")["url"] == "http://node-a.test:4101"
    assert config_b.agent_endpoint("opencode")["url"] == "http://node-b.test:4102"


@pytest.mark.asyncio
async def test_session_switch_tracks_node_generation_independently(db, monkeypatch, patched_db):
    add_node(db, "node-a", address_generation=1)
    add_node(db, "node-b", address_generation=1)
    user, ws_a = add_user_workspace(db, "node-a", backend="opencode")
    _, ws_b = add_user_workspace(db, "node-b", backend="opencode")
    task_a = add_task(db, user, ws_a, task_id="switch-a", session_id="session-a")
    task_b = add_task(db, user, ws_b, task_id="switch-b", session_id="session-b")
    task_b2 = add_task(db, user, ws_b, task_id="switch-b2", session_id="session-b2")
    task_a2 = add_task(db, user, ws_a, task_id="switch-a2", session_id="session-a2")

    seen = []
    unavailable = set()

    async def inspect(service, key):
        seen.append((service.node_id, key.get("node_id"), key["session_id"]))
        if key["session_id"] in unavailable:
            return "unavailable"
        return "verified"

    monkeypatch.setattr(agent_session_switch, "resolve_task_cli_dir", lambda db, task: task.project_path)
    monkeypatch.setattr(agent_session_switch, "inspect_native_session", inspect)
    key_a, status_a = await agent_session_switch.check_task_session(task_a.id)
    key_b, status_b = await agent_session_switch.check_task_session(task_b.id)
    assert status_a == status_b == "verified"
    assert key_a["node_id"] == "node-a" and key_b["node_id"] == "node-b"
    assert seen == [("node-a", "node-a", "session-a"), ("node-b", "node-b", "session-b")]

    row_a = db.query(ExecutionNode).filter_by(node_id="node-a").one()
    row_a.agent_address_generations = {"opencode": 2}
    db.commit()
    unavailable.add("session-a")
    seen.clear()

    again_b, status_again_b = await agent_session_switch.check_task_session(task_b.id)
    assert again_b == key_b and status_again_b == "verified" and seen == []

    with pytest.raises(agent_session_switch.SessionSwitchError) as exc:
        await agent_session_switch.check_task_session(task_a.id)
    assert exc.value.key["node_id"] == "node-a" and exc.value.key["generation"] == 2
    assert seen == [("node-a", "node-a", "session-a")]

    db.expire_all()
    refreshed_b = db.get(Task, task_b.id)
    service_b = configured_service(db, "opencode", task_id=task_b.id)
    assert agent_session_switch.verified_for_dispatch(refreshed_b, service_b, "session-b") is True
    refreshed_a = db.get(Task, task_a.id)
    service_a = configured_service(db, "opencode", task_id=task_a.id)
    assert agent_session_switch.verified_for_dispatch(refreshed_a, service_a, "session-a") is False

    seen.clear()
    monkeypatch.setattr(agent_session_switch, "_primed_versions", {})
    monkeypatch.setattr(agent_session_switch, "_priming_versions", set())
    await agent_session_switch.prime_session_version(key_b, task_b.id, agent_session_switch.run_db_txn)
    primed = {(node, session) for node, _key_node, session in seen}
    assert ("node-b", "session-b2") in primed
    assert ("node-a", "session-a2") not in primed and ("node-a", "session-a") not in primed
    assert task_b2.id and task_a2.id


@pytest.mark.asyncio
async def test_domain_tools_local_task_bypasses_nodes_and_node_relay_uses_registered_config(
    db, monkeypatch, patched_db
):
    config_a, _ = add_node(
        db,
        "node-a",
        data_root="/data/node-a",
        agent_url="http://node-a.test:7000",
        token="token-a",
        timeout=5.0,
    )
    config_b, _ = add_node(
        db,
        "node-b",
        data_root="/data/node-b",
        agent_url="http://node-b.test:7000",
        token="token-b",
        timeout=5.0,
    )
    profile_a, profile_b = config_a.profile(), config_b.profile()
    user, local_ws = add_user_workspace(db, None)
    local_task = add_task(db, user, local_ws, execution_location="LOCAL", task_id="local-tool-task")
    user2, hosted_ws = add_user_workspace(db, "node-a", backend="opencode")
    hosted_task = add_task(db, user2, hosted_ws, task_id="task-a")

    calls = []

    @asynccontextmanager
    async def fake_local(tools):
        calls.append("local")
        yield tool_binding.ToolEndpoint({"mode": "local"})

    @asynccontextmanager
    async def fake_node(tools):
        calls.append("node")
        yield tool_binding.ToolEndpoint({"mode": "node"})

    real_node_tools = tool_binding.node_tools
    monkeypatch.setattr(tool_binding, "local_tools", fake_local)
    monkeypatch.setattr(tool_binding, "node_tools", fake_node)

    def bind(task_id):
        return bind_agent_attempt(
            AgentAttemptContext(
                job_id=f"job-{task_id}",
                task_id=task_id,
                queue_key=f"TASK_CHAT:{task_id}",
                run_token="run",
                worker_id="worker",
                worker_boot_id="boot",
                attempt_count=1,
                execution_kind=EXECUTION_KIND_REMOTE_SESSION,
            )
        )

    token = bind(local_task.id)
    try:
        async with tool_binding.opencode_tools(
            "http://remote.test:4097", SimpleNamespace(run_id="r", repository_view=None)
        ) as endpoint:
            assert endpoint.binding == {"mode": "local"}
    finally:
        reset_agent_attempt(token)
    token = bind(hosted_task.id)
    try:
        async with tool_binding.opencode_tools(
            "http://node-a.test:4097", SimpleNamespace(run_id="r", repository_view=None)
        ) as endpoint:
            assert endpoint.binding == {"mode": "node"}
    finally:
        reset_agent_attempt(token)
    assert calls == ["local", "node"]

    monkeypatch.setattr(settings, "WORKSPACE_AGENT_URL", "http://global.test:7000")
    monkeypatch.setattr(settings, "WORKSPACE_AGENT_TOKEN", type(settings.WORKSPACE_AGENT_TOKEN)("global-token"))
    assert tool_binding._node_socket_url(config_a, "run-1") == "ws://node-a.test:7000/relays/run-1"
    assert tool_binding._node_socket_url(config_b, "run-2") == "ws://node-b.test:7000/relays/run-2"

    connect_calls = []

    class FakeSocket:
        def __init__(self):
            self.sent = []

        async def send(self, payload):
            self.sent.append(json.loads(payload))

        async def recv(self):
            return json.dumps(
                {
                    "binding": {"url": "http://node-a.test:7000/tools/abc"},
                    "directory": "/data/node-a/tasks/task-a",
                    "node_reader": False,
                }
            )

    socket = FakeSocket()

    @asynccontextmanager
    async def fake_connect(url, **kwargs):
        connect_calls.append((url, kwargs))
        yield socket

    async def idle(*_args, **_kwargs):
        await asyncio.Event().wait()

    monkeypatch.setattr(tool_binding.websockets, "connect", fake_connect)
    monkeypatch.setattr(tool_binding, "_answer_calls", idle)
    tools = SimpleNamespace(
        run_id=str(uuid.uuid4()),
        repository_view=None,
        project_path="/data/node-a/tasks/task-a",
        workspace_reader="old-reader",
    )
    token = bind("task-a")
    try:
        async with real_node_tools(tools) as endpoint:
            assert endpoint.binding["url"] == "http://node-a.test:7000/tools/abc"
            assert endpoint.directory == "/data/node-a/tasks/task-a"
            assert tools.workspace_reader == "old-reader"
    finally:
        reset_agent_attempt(token)
    assert len(connect_calls) == 1
    url, kwargs = connect_calls[0]
    assert url == f"ws://node-a.test:7000/relays/{uuid.UUID(tools.run_id)}"
    assert kwargs["additional_headers"] == {"Authorization": "Bearer token-a"}
    assert kwargs["open_timeout"] == 5.0
    assert socket.sent == [{"node_id": "node-a", "view": None, "task_id": "task-a"}]

    with pytest.raises(AgentConfigurationError):
        tool_binding._node_scope(None, "/data/node-b/tasks/task-b", profile_a, "task-a")
    with pytest.raises(AgentConfigurationError):
        tool_binding._node_scope(None, "/data/node-a/tasks/other", profile_a, "task-a")
    with pytest.raises(AgentConfigurationError):
        tool_binding._node_scope({"profile": profile_b}, "/data/node-a/tasks/task-a", profile_a, "task-a")
    assert tool_binding._node_scope(None, "/data/node-a/tasks/task-a", profile_a, "task-a") == (profile_a, "task-a")


@pytest.mark.asyncio
async def test_agent_models_route_queries_task_node_and_reports_missing_node(db, monkeypatch, patched_db):
    from app.domains.task.routers.task import models

    add_node(db, "node-a")
    add_node(db, "node-b")
    user, ws_a = add_user_workspace(db, "node-a", backend="opencode")
    user_b, ws_b = add_user_workspace(db, "node-b", backend="opencode")
    task_b = add_task(db, user_b, ws_b, task_id="model-task-b", project_path="/data/node-b/tasks/model-task-b")

    async def txn(factory_db, _bind, body):
        return body(factory_db)

    captured = []

    def fake_backend(name, **kwargs):
        captured.append((name, kwargs))
        return SimpleNamespace(
            model_catalog=AsyncMock(
                return_value={"options": [{"value": "m/one", "label": "One"}], "default_model": "m/one"}
            )
        )

    monkeypatch.setattr(models, "run_route_db_txn", txn)
    monkeypatch.setattr(models, "create_agent_backend_by_name", fake_backend)
    result = await models.get_agent_models(
        ws_b.id, task_id=task_b.id, current_user=SimpleNamespace(id=user_b.id), db=db
    )
    assert result["backend"] == "opencode" and result["error"] is None
    assert captured == [
        (
            "opencode",
            {"task_id": task_b.id, "workspace_id": ws_b.id, "node_id": "node-b"},
        )
    ]
    assert captured[0][1]["node_id"] == "node-b"

    fresh = patched_db()
    owner_missing, ws_missing = add_user_workspace(
        fresh, "node-missing", backend="opencode", data_root="/data/node-missing"
    )
    task_missing = add_task(fresh, owner_missing, ws_missing, task_id="model-task-missing")
    assert (
        models.catalogue_context(fresh, ws_missing.id, owner_missing.id, task_missing.id)["node_id"] == "node-missing"
    )
    monkeypatch.setattr(models, "create_agent_backend_by_name", create_agent_backend_by_name)
    missing_result = await models.get_agent_models(
        ws_missing.id,
        task_id=task_missing.id,
        current_user=SimpleNamespace(id=owner_missing.id),
        db=fresh,
    )
    assert missing_result["options"] == []
    assert missing_result["error"]


@pytest.mark.asyncio
async def test_session_undo_routes_hosted_opencode_to_task_node_adapter(db, monkeypatch, patched_db):
    add_node(db, "node-a", opencode_url="http://node-a.test:4101")
    add_node(db, "node-b", opencode_url="http://node-b.test:4102")
    monkeypatch.setattr(settings, "OPENCODE_SERVER_URL", "http://global.test:4099")
    user, ws_b = add_user_workspace(db, "node-b", backend="opencode")
    task = add_task(db, user, ws_b, task_id="undo-task-b", session_id="session-b")
    turn = SimpleNamespace(
        id="turn-b",
        provider="opencode",
        provider_session_id="session-b",
        provider_message_ids_json={
            "provider_user_message_id": "msg-b",
            "provider_message_ids": ["msg-b"],
        },
    )
    seen = []

    async def wait_until_idle(self, session_id, *_args, **_kwargs):
        seen.append(("idle", self.server_url, session_id))

    async def revert_message(self, session_id, message_id):
        seen.append(("revert", self.server_url, session_id, message_id))
        return True

    async def list_messages(self, session_id):
        seen.append(("list", self.server_url, session_id))
        return [{"id": "other", "type": "user"}]

    async def close(self):
        seen.append(("close", self.server_url))

    monkeypatch.setattr(OpenCodeAdapter, "wait_until_idle", wait_until_idle)
    monkeypatch.setattr(OpenCodeAdapter, "revert_message", revert_message)
    monkeypatch.setattr(OpenCodeAdapter, "list_messages", list_messages)
    monkeypatch.setattr(OpenCodeAdapter, "close", close)
    await task_session_service._restore_provider_for_suffix(task, turn, [turn])
    assert [item[1] for item in seen if item[0] in {"idle", "revert", "list"}] == [
        "http://node-b.test:4102",
        "http://node-b.test:4102",
        "http://node-b.test:4102",
    ]
    assert ("revert", "http://node-b.test:4102", "session-b", "msg-b") in seen


@pytest.mark.asyncio
async def test_disabled_node_rejects_new_sessions_but_draining_allows(db, monkeypatch, patched_db):
    add_node(db, "node-a")
    user, workspace = add_user_workspace(db, "node-a", backend="opencode")
    task = add_task(db, user, workspace, task_id="chat-task", status=TaskStatus.ROUND_COMPLETED)
    start_task = add_task(
        db,
        user,
        workspace,
        task_id="start-task",
        status=TaskStatus.INITIALIZED,
        meta={"early_session": True},
    )
    first_turn_task = add_task(
        db,
        user,
        workspace,
        task_id="first-turn-task",
        status=TaskStatus.PROVISIONING,
        meta={"early_session": True},
    )
    set_node_status(db, "node-a", "disabled")

    with pytest.raises(chat_submission_service.SubmissionError) as exc:
        chat_submission_service._accept_sync(db, task.id, user.id, "client-1", "hello", {})
    assert exc.value.code == EXECUTION_NODE_DISABLED and exc.value.status_code == 409
    assert str(exc.value) == EXECUTION_NODE_DISABLED_MESSAGE
    from app.domains.task.models.chat_submission import TaskChatSubmission

    assert db.query(TaskChatSubmission).count() == 0

    with pytest.raises(task_session_turn_service.TaskSessionUndoError) as exc:
        task_session_turn_service._prepare_chat_turn_sync(
            db,
            task_id=task.id,
            content="hello",
            prompt="hello",
            session_id=None,
            fresh_session=False,
        )
    assert exc.value.code == EXECUTION_NODE_DISABLED

    with pytest.raises(task_session_control_service.TaskSessionControlError) as exc:
        task_session_control_service.start_task_session_sync(
            db,
            ws_id=workspace.id,
            task_id=start_task.id,
            creator_id=user.id,
            prompt="hello",
            user_display="hello",
        )
    assert exc.value.code == EXECUTION_NODE_DISABLED

    from app.domains.task.services.provisioning import first_turn

    with pytest.raises(task_session_control_service.TaskSessionControlError) as exc:
        first_turn.accept(
            db,
            workspace=workspace.id,
            task_id=first_turn_task.id,
            actor=user.id,
            command="start",
            prompt="hello",
            auto=None,
        )
    assert exc.value.code == EXECUTION_NODE_DISABLED

    set_node_status(db, "node-a", "draining")
    receipt = chat_submission_service._accept_sync(db, task.id, user.id, "client-2", "hello", {})
    db.commit()
    assert receipt["status"] == "PREPARING"
    first_turn_receipt = first_turn.accept(
        db,
        workspace=workspace.id,
        task_id=first_turn_task.id,
        actor=user.id,
        command="start",
        prompt="hello",
        auto=None,
    )
    db.commit()
    assert first_turn_receipt and first_turn_receipt["start_queued"] is True


def test_claim_disabled_node_marks_job_failed_and_draining_claims(db, monkeypatch, patched_db):
    add_node(db, "node-a")
    add_node(db, "node-b")
    user, ws_a = add_user_workspace(db, "node-a", backend="opencode")
    _, ws_b = add_user_workspace(db, "node-b", backend="opencode")
    task_a = add_task(db, user, ws_a, task_id="claim-a")
    task_b = add_task(db, user, ws_b, task_id="claim-b")
    job_a = add_pending_job(db, user, ws_a, task_a)
    job_b = add_pending_job(db, user, ws_b, task_b, queue_key="TASK_CHAT:claim-b")
    set_node_status(db, "node-a", "disabled")
    set_node_status(db, "node-b", "draining")

    assert ai_store.take_next_pending_job_id_sync(job_a.queue_key) is None
    db.expire_all()
    failed = db.get(AiJob, job_a.id)
    assert failed.status == AiJobStatus.FAILED
    assert failed.failure_code == EXECUTION_NODE_DISABLED
    assert failed.error_message == EXECUTION_NODE_DISABLED_MESSAGE
    assert failed.finished_at is not None

    claimed_id = ai_store.take_next_pending_job_id_sync(job_b.queue_key)
    assert claimed_id == job_b.id
    db.expire_all()
    claimed = db.get(AiJob, job_b.id)
    assert claimed.status == AiJobStatus.RUNNING
    assert claimed.agent_service_binding["node_id"] == "node-b"


def test_single_node_session_quota_blocks_only_that_node_and_resumes_when_released(db, monkeypatch, patched_db):
    add_node(db, "node-a", max_sessions=1)
    add_node(db, "node-b", max_sessions=1)
    user, ws_a = add_user_workspace(db, "node-a", backend="opencode")
    _, ws_b = add_user_workspace(db, "node-b", backend="opencode")
    task_a = add_task(db, user, ws_a, task_id="quota-a")
    task_b = add_task(db, user, ws_b, task_id="quota-b")
    task_a2 = add_task(db, user, ws_a, task_id="quota-a2")
    active_a = add_pending_job(db, user, ws_a, task_a, status=AiJobStatus.RUNNING)
    active_a.process_execution_kind = EXECUTION_KIND_REMOTE_SESSION
    db.commit()
    pending_a = add_pending_job(db, user, ws_a, task_a2, queue_key="TASK_CHAT:quota-a2")
    pending_b = add_pending_job(db, user, ws_b, task_b, queue_key="TASK_CHAT:quota-b")

    started = time.monotonic()
    assert ai_store.take_next_pending_job_id_sync(pending_a.queue_key) is None
    assert time.monotonic() - started < 2
    db.expire_all()
    assert db.get(AiJob, pending_a.id).status == AiJobStatus.PENDING

    claimed_b = ai_store.take_next_pending_job_id_sync(pending_b.queue_key)
    assert claimed_b == pending_b.id
    db.expire_all()
    assert db.get(AiJob, pending_b.id).status == AiJobStatus.RUNNING

    active = db.get(AiJob, active_a.id)
    active.status = AiJobStatus.SUCCESS
    db.commit()
    claimed_a = ai_store.take_next_pending_job_id_sync(pending_a.queue_key)
    assert claimed_a == pending_a.id
    db.expire_all()
    assert db.get(AiJob, pending_a.id).status == AiJobStatus.RUNNING


def test_queue_runner_wake_schedules_only_pending_queues_on_released_node(db, monkeypatch, patched_db):
    add_node(db, "node-a")
    add_node(db, "node-b")
    user, ws_a = add_user_workspace(db, "node-a", backend="opencode")
    _, ws_b = add_user_workspace(db, "node-b", backend="opencode")
    task_a = add_task(db, user, ws_a, task_id="wake-a")
    task_b = add_task(db, user, ws_b, task_id="wake-b")
    job_a = add_pending_job(db, user, ws_a, task_a)
    job_b = add_pending_job(db, user, ws_b, task_b, queue_key="TASK_CHAT:wake-b")
    scheduled = []
    monkeypatch.setattr(ai_runtime, "schedule_queue", lambda key, **kwargs: scheduled.append(key))
    attempt = AgentAttemptContext(
        job_id="released-job",
        task_id="wake-b",
        queue_key=job_b.queue_key,
        run_token="run",
        worker_id="w",
        worker_boot_id="b",
        attempt_count=1,
        execution_kind=EXECUTION_KIND_REMOTE_SESSION,
        agent_service_binding={"backend": "opencode", "generation": 1, "node_id": "node-b", "connection": "x"},
    )

    asyncio.run(queue_runner._wake_waiting_node_queues(attempt, AiJobStatus.SUCCESS))
    assert scheduled == [job_b.queue_key]
    scheduled.clear()
    asyncio.run(queue_runner._wake_waiting_node_queues(attempt, AiJobStatus.RUNNING))
    assert scheduled == []
    assert job_a.id and job_a.queue_key


@pytest.mark.asyncio
async def test_reaper_groups_by_node_and_isolates_blocked_node_timeout(db, monkeypatch, patched_db):
    add_node(db, "node-a")
    add_node(db, "node-b")
    user, ws_a = add_user_workspace(db, "node-a", backend="mock")
    _, ws_b = add_user_workspace(db, "node-b", backend="mock")
    task_a = add_task(db, user, ws_a, task_id="reap-a", backend="mock")
    task_b = add_task(db, user, ws_b, task_id="reap-b", backend="mock")
    job_a = add_pending_job(db, user, ws_a, task_a, queue_key="TASK_CHAT:reap-a", status=AiJobStatus.RUNNING)
    job_b = add_pending_job(db, user, ws_b, task_b, queue_key="TASK_CHAT:reap-b", status=AiJobStatus.RUNNING)
    for job, node_id in ((job_a, "node-a"), (job_b, "node-b")):
        job.agent_service_binding = {"backend": "mock", "generation": 0, "node_id": node_id, "connection": "x"}
        job.lease_expires_at = datetime.utcnow() - timedelta(seconds=10)
        job.process_execution_kind = "LOCAL_PROCESS"
        job.worker_boot_id = "previous-worker"
    db.commit()

    stopped = []

    async def stop_attempt(row, token):
        stopped.append(row["task_id"])
        if row["task_id"] == "reap-a":
            await asyncio.sleep(5)
        return SimpleNamespace(confirmed_dead=True)

    monkeypatch.setattr(reaper, "stop_attempt_processes", stop_attempt)
    monkeypatch.setattr(reaper, "REAP_JOB_TIMEOUT_SECONDS", 0.1)
    monkeypatch.setattr(ai_publishing, "publish_converged_job", AsyncMock())
    started = time.monotonic()
    reclaimed = await asyncio.wait_for(reaper.reap_stale_jobs(), timeout=2.5)
    assert time.monotonic() - started < 2.0
    assert reclaimed == 1
    assert set(stopped) == {"reap-a", "reap-b"}
    db.expire_all()
    assert db.get(AiJob, job_b.id).status != AiJobStatus.RUNNING
    assert db.get(AiJob, job_a.id).status == AiJobStatus.TERMINATING


def test_local_task_jobs_do_not_consume_remote_node_quota_or_usage(db, monkeypatch, patched_db):
    add_node(db, "node-a", max_sessions=1)
    user, workspace = add_user_workspace(db, "node-a", backend="opencode")
    local_task = add_task(db, user, workspace, task_id="local-quota-task", execution_location="LOCAL")
    local_job = add_pending_job(db, user, workspace, local_task, status=AiJobStatus.RUNNING)
    local_job.process_execution_kind = EXECUTION_KIND_REMOTE_SESSION
    db.commit()

    assert ai_store._active_node_session_count(db, "node-a") == 0
    usage = scheduler.node_usage_counts(db, ["node-a"])["node-a"]
    assert usage["active_sessions"] == 0
    assert usage["active_jobs"] == 0

    remote_task = add_task(db, user, workspace, task_id="remote-quota-task")
    pending = add_pending_job(db, user, workspace, remote_task, queue_key="TASK_CHAT:remote-quota-task")
    claimed = ai_store.take_next_pending_job_id_sync(pending.queue_key)
    assert claimed == pending.id
    db.expire_all()
    assert db.get(AiJob, pending.id).status == AiJobStatus.RUNNING
    assert db.get(AiJob, local_job.id).status == AiJobStatus.RUNNING


@pytest.mark.parametrize("submission_status", ["EXECUTING", "PREPARING"])
def test_disabled_node_failed_pending_job_converges_chat_submission(db, monkeypatch, patched_db, submission_status):
    add_node(db, "node-a")
    user, workspace = add_user_workspace(db, "node-a", backend="opencode")
    task = add_task(db, user, workspace, task_id=f"converge-{submission_status.lower()}")
    job = add_pending_job(db, user, workspace, task, queue_key=f"TASK_CHAT:{task.id}")
    submission = TaskChatSubmission(
        id=str(uuid.uuid4()),
        task_id=task.id,
        workspace_id=workspace.id,
        creator_id=user.id,
        client_message_id="client-converge",
        content="hello",
        metadata_json={},
        payload_hash="a" * 64,
        status=submission_status,
        version=3,
        active_task_id=task.id,
        session_generation=task.session_generation,
        session_revision=task.session_revision,
        ai_job_id=job.id,
    )
    db.add(submission)
    db.commit()
    set_node_status(db, "node-a", "disabled")

    assert ai_store.take_next_pending_job_id_sync(job.queue_key) is None
    db.expire_all()
    failed = db.get(AiJob, job.id)
    assert failed.status == AiJobStatus.FAILED
    assert failed.failure_code == EXECUTION_NODE_DISABLED
    converged = db.get(TaskChatSubmission, submission.id)
    assert converged.status == "FAILED"
    assert converged.active_task_id is None
    assert converged.error_message == EXECUTION_NODE_DISABLED_MESSAGE
    assert converged.version == 4
    assert converged.updated_at is not None
    events = db.query(TaskEventOutbox).filter_by(receipt_id=submission.id).all()
    assert len(events) == 1
    event = events[0]
    assert event.task_id == task.id and event.receipt_version == 4
    payload = event.payload_json
    assert payload["receipt"]["status"] == "FAILED"
    assert payload["receipt"]["error_message"] == EXECUTION_NODE_DISABLED_MESSAGE
    assert payload["receipt"]["version"] == 4
    assert payload["receipt"]["ai_job_id"] == job.id
    assert payload["task_id"] == task.id
    assert db.query(TaskChatSubmission).filter_by(active_task_id=task.id).count() == 0

"""Select the tool endpoint and preserve the invocation's workspace read boundary."""

import asyncio
import json
from contextlib import AsyncExitStack, asynccontextmanager
from dataclasses import dataclass
from functools import partial
from urllib.parse import urlsplit, urlunsplit
from uuid import UUID

import websockets
from pydantic import ValidationError
from websockets.exceptions import WebSocketException

from app.agents import current_agent_attempt
from app.agents.errors import AgentConfigurationError, AgentError
from app.agents.tool_transports.mcp import dispatch, error_response, respond, serve_tools
from app.agents.tool_transports.protocol import ProtocolError, RpcRequest, validate_request
from app.core.offload import run_db, run_file_job
from app.workspace_node import client as workspace_host
from app.workspace_node import preview_client
from app.workspace_node.registry import registry as execution_node_registry

from .runtime import DomainToolError
from .workspace import ReadWorkspace


@dataclass(frozen=True)
class ToolEndpoint:
    binding: dict
    directory: str | None = None


def is_loopback(url: str) -> bool:
    return urlsplit(url).hostname in {"localhost", "127.0.0.1", "::1"}


@asynccontextmanager
async def local_tools(tools):
    async with AsyncExitStack() as stack:
        if view := getattr(tools, "repository_view", None):
            previous = tools.project_path
            tools.project_path = await stack.enter_async_context(preview_client.checkout(view, tools.run_id))
            stack.callback(setattr, tools, "project_path", previous)
        binding = await stack.enter_async_context(serve_tools(tools))
        yield ToolEndpoint(binding)


def _task_is_local_sync(task_id: str) -> bool:
    from app.database import SessionLocal
    from app.domains.local_resource.service import is_local
    from app.domains.task.models.task import Task

    with SessionLocal() as db:
        return is_local(db.get(Task, task_id))


async def _task_is_local(task_id: str | None) -> bool:
    if not task_id:
        return False
    return await run_db(_task_is_local_sync, task_id)


@asynccontextmanager
async def _managed_opencode_tools(tools):
    attempt = current_agent_attempt()
    local = await _task_is_local(attempt.task_id if attempt else None)
    if local and not getattr(tools, "repository_view", None):
        async with local_tools(tools) as endpoint:
            yield endpoint
        return
    async with node_tools(tools) as endpoint:
        yield endpoint


def opencode_tools(server_url: str, tools):
    if workspace_host.enabled():
        return _managed_opencode_tools(tools)
    if not is_loopback(server_url):
        raise AgentConfigurationError("远程 OpenCode 的业务工具需要通过 workspace-agent 接入。")
    return local_tools(tools)


def _node_read(profile, run_id, arguments):
    request = ReadWorkspace.model_validate(arguments, strict=True)
    client = workspace_host.agent_http(profile)
    response = client.post(f"relays/{run_id}/read", json=request.model_dump())
    if response.status_code == 422:
        raise DomainToolError(response.json()["detail"]["code"])
    response.raise_for_status()
    return response.json()


async def _read_node_workspace(profile, run_id, arguments):
    return await run_file_job(_node_read, profile, run_id, arguments)


def _task_profile(task_id):
    from app.database import SessionLocal
    from app.domains.task.models.task import Task

    with SessionLocal() as db:
        return workspace_host.task_profile(db.get(Task, task_id))


def _profile_for_path(path: str | None) -> dict | None:
    if not path:
        return None
    matched: list[tuple[int, dict]] = []
    for config in execution_node_registry.list_all():
        profile = config.profile()
        if profile is None:
            continue
        pure = workspace_host.path_type(profile)
        try:
            candidate = pure(path)
            root = pure(profile["data_root"])
        except (TypeError, ValueError):
            continue
        if ".." in candidate.parts or not candidate.is_relative_to(root):
            continue
        matched.append((len(str(root)), profile))
    if not matched:
        return None
    return max(matched, key=lambda item: item[0])[1]


def _node_scope(view, project_path, expected_profile, expected_task):
    requested = view.get("profile") if isinstance(view, dict) else None
    if expected_profile and isinstance(requested, dict) and requested.get("node_id") != expected_profile.get("node_id"):
        raise AgentConfigurationError("工具读取目录与当前作业不匹配。")
    profile = workspace_host.require_profile(requested or expected_profile or _profile_for_path(project_path))
    resolved = workspace_host.resolve_profile_for_path(project_path, "tasks", profile=profile)
    if resolved is None:
        if expected_profile or expected_task:
            raise AgentConfigurationError("工具读取目录与当前作业不匹配。")
        return profile, None
    task_id = resolved[1]
    if expected_task and task_id != expected_task:
        raise AgentConfigurationError("工具读取目录与当前作业不匹配。")
    return profile, task_id


def _node_socket_url(config, run_id: str) -> str:
    parsed = urlsplit(config.workspace_agent_url.rstrip("/"))
    scheme = {"http": "ws", "https": "wss"}.get(parsed.scheme)
    if not scheme or not parsed.hostname or "@" in parsed.netloc or parsed.query or parsed.fragment:
        raise AgentConfigurationError("请配置 workspace-agent 的 HTTP(S) 基址。")
    return urlunsplit((scheme, parsed.netloc, parsed.path + f"/relays/{run_id}", "", ""))


async def _answer_calls(socket, tools) -> None:
    async for frame in socket:
        call = json.loads(frame)
        payload = call["request"]
        try:
            rpc = RpcRequest.model_validate(payload)
            validate_request(rpc, call["headers"])
        except ValidationError:
            reply = error_response(ProtocolError(-32600, "Invalid request"), None)
        except ProtocolError as exc:
            reply = error_response(exc, rpc.id)
        else:
            reply = await respond(rpc, partial(dispatch, tools))
        await socket.send(json.dumps({"id": call["id"], "status": reply.status_code, "body": json.loads(reply.body)}))


@asynccontextmanager
async def node_tools(tools):
    attempt = current_agent_attempt()
    expected_task = attempt.task_id if attempt else None
    expected_profile = await run_db(_task_profile, expected_task) if expected_task else None
    profile, task_id = await run_file_job(
        _node_scope, tools.repository_view, tools.project_path, expected_profile, expected_task
    )
    node_config = execution_node_registry.require(profile["node_id"])
    run_id = str(UUID(tools.run_id))
    async with AsyncExitStack() as stack:
        try:
            socket = await stack.enter_async_context(
                websockets.connect(
                    _node_socket_url(node_config, run_id),
                    additional_headers={"Authorization": "Bearer " + node_config.workspace_agent_token},
                    open_timeout=min(5, node_config.workspace_agent_timeout_seconds),
                    max_size=4 * 1024**2,
                )
            )
            await socket.send(
                json.dumps({"node_id": profile["node_id"], "view": tools.repository_view, "task_id": task_id})
            )
            async with asyncio.timeout(node_config.workspace_agent_timeout_seconds):
                ready = json.loads(await socket.recv())
        except (OSError, TimeoutError, WebSocketException) as exc:
            raise AgentError("托管节点工具连接失败，请检查 workspace-agent 和工具基址。") from exc

        previous_reader = tools.workspace_reader
        if ready["node_reader"]:
            tools.workspace_reader = partial(_read_node_workspace, profile, run_id)
        replies = asyncio.create_task(_answer_calls(socket, tools))
        try:
            yield ToolEndpoint(ready["binding"], ready["directory"])
            if replies.done():
                await replies
                raise AgentError("托管节点工具连接已断开。")
        finally:
            tools.workspace_reader = previous_reader
            replies.cancel()
            await asyncio.gather(replies, return_exceptions=True)

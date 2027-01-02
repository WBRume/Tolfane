"""Route workspace operations to registered execution nodes without local path I/O."""

import json
import re
import time
from os.path import join
from pathlib import PurePosixPath, PureWindowsPath
from uuid import NAMESPACE_URL, uuid4, uuid5

import httpx

from app.core import git_progress, workspace_output
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.workspace_collaboration import metrics

from .contract import Operation
from .registry import ExecutionNodeConfig, registry

PREPARATIONS = frozenset(
    {
        "workspace.create",
        "workspace.prepare_batch",
        "task.register",
        "task.materialize",
        "task.activate",
        "task.hibernate",
    }
)
READ_ONLY = frozenset({"workspace.existing_dirs", "workspace.baselines", "node.stats"})
NODE_OPERATIONS = frozenset({"node.stats", "node.collect", "node.purge_expired"})


def enabled() -> bool:
    return registry.has_nodes()


def _required_node_error() -> GitWorktreeError:
    return GitWorktreeError("缺少工作区执行节点归属信息。", status_code=503, code="WORKSPACE_NODE_REQUIRED")


def _missing_node_error() -> GitWorktreeError:
    return GitWorktreeError("工作区归属的执行节点未注册或已移除。", status_code=503, code="WORKSPACE_NODE_NOT_FOUND")


def _mismatch_error() -> GitWorktreeError:
    return GitWorktreeError(
        "工作区所在执行节点或存储策略与当前配置不匹配。",
        status_code=503,
        code="WORKSPACE_AGENT_MISMATCH",
    )


def _resolve_transport(http, timeout, config, profile, node_id):
    if config is None and http is None:
        resolved = require_profile(profile, node_id=node_id)
        config = registry.require(resolved["node_id"])
    if http is None:
        http = registry.http_client(config.node_id)
    return http, timeout or config.workspace_agent_timeout_seconds


def _request(
    method,
    path,
    payload=None,
    *,
    timeout=None,
    recover_result=True,
    http=None,
    config: ExecutionNodeConfig | None = None,
    profile: dict | None = None,
    node_id: str | None = None,
):
    http, timeout = _resolve_transport(http, timeout, config, profile, node_id)
    deadline = time.monotonic() + timeout
    operation_id = payload.get("id") if recover_result and payload is not None else None
    headers = metrics.trace_headers()
    for attempt in range(2):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        budget = remaining * 0.95 if operation_id else remaining
        try:
            response = http.request(
                method, path, json=payload, headers=headers, timeout=httpx.Timeout(budget, connect=min(budget, 5))
            )
            return _response(response)
        except (httpx.ConnectTimeout, httpx.ConnectError, httpx.PoolTimeout) as exc:
            if attempt == 0:
                continue
            if isinstance(exc, httpx.ConnectTimeout):
                raise GitWorktreeError(
                    "连接工作区执行节点超时。", status_code=504, code="WORKSPACE_AGENT_CONNECT_TIMEOUT"
                ) from exc
            break
        except GitWorktreeError:
            raise
        except (httpx.TransportError, ValueError) as exc:
            if operation_id:
                result = _operation_status(http, operation_id, deadline - time.monotonic())
                if result is not None:
                    return result
                raise _unconfirmed(operation_id, exc, budget) from exc
            if isinstance(exc, httpx.ReadTimeout):
                raise GitWorktreeError(
                    "等待工作区执行节点回复超时。",
                    status_code=504,
                    code="WORKSPACE_AGENT_READ_TIMEOUT",
                    timeout_seconds=budget,
                ) from exc
            raise GitWorktreeError(
                "工作区执行节点未返回有效回复。", status_code=503, code="WORKSPACE_AGENT_INVALID_RESPONSE"
            ) from exc
    raise GitWorktreeError("无法连接工作区执行节点。", status_code=503, code="WORKSPACE_AGENT_UNREACHABLE")


def _unconfirmed(operation_id: str, exc: Exception, budget: float) -> GitWorktreeError:
    if isinstance(exc, httpx.ReadTimeout):
        return GitWorktreeError(
            "等待工作区执行节点回执超时，操作结果待确认。",
            status_code=504,
            code="WORKSPACE_AGENT_REPLY_TIMEOUT",
            operation_id=operation_id,
            timeout_seconds=round(budget, 1),
        )
    return GitWorktreeError(
        "工作区执行节点的回复中断或无效，操作结果待确认。",
        status_code=503,
        code="WORKSPACE_OPERATION_UNCONFIRMED",
        operation_id=operation_id,
    )


def _response(response: httpx.Response) -> dict:
    data = response.json()
    if not isinstance(data, dict):
        raise ValueError("Invalid workspace-agent response")
    if response.is_error:
        status = response.status_code if response.status_code != 401 else 503
        if response.status_code == 401:
            raise GitWorktreeError("工作区代理凭证无效。", status_code=status, code="WORKSPACE_AGENT_AUTH_FAILED")
        raise _remote_failure(data.get("detail"), status)
    return data


def _remote_failure(detail, status: int) -> GitWorktreeError:
    if not isinstance(detail, dict):
        return GitWorktreeError(str(detail or "工作区节点请求失败。"), status_code=status)
    return GitWorktreeError(
        str(detail.get("message") or "工作区节点请求失败。"),
        status_code=status,
        code=detail.get("code"),
        operation_id=detail.get("operation_id"),
        timeout_seconds=detail.get("timeout_seconds"),
        repository=detail.get("repository"),
    )


def _operation_status(http, operation_id, remaining):
    if remaining <= 0:
        return None
    try:
        response = http.get(f"operations/{operation_id}", headers=metrics.trace_headers(), timeout=min(2, remaining))
        data = response.json()
    except (httpx.TransportError, ValueError):
        return None
    if response.status_code != 200 or not isinstance(data, dict):
        return None
    if data.get("status") == "COMPLETED" and "result" in data:
        return data
    if data.get("status") == "FAILED" and isinstance(data.get("failure"), dict):
        failure = data["failure"]
        raise _remote_failure(failure, failure.get("status_code", 409))
    return None


def node_identity(node_id: str, *, timeout: float | None = None) -> dict:
    config = registry.require(node_id)
    request_timeout = min(5.0, config.workspace_agent_timeout_seconds) if timeout is None else timeout
    remote = _request("GET", "health", config=config, timeout=request_timeout, recover_result=False)
    if (remote.get("node_id"), remote.get("strategy")) != (config.node_id, config.storage_strategy):
        raise GitWorktreeError(
            "工作区节点或存储策略与 API 配置不匹配。", status_code=503, code="WORKSPACE_AGENT_MISMATCH"
        )
    data_root = remote.get("data_root")
    path_style = remote.get("path_style")
    if not isinstance(data_root, str) or not data_root or not isinstance(path_style, str) or not path_style:
        raise GitWorktreeError(
            "工作区执行节点未返回有效身份信息。", status_code=503, code="WORKSPACE_AGENT_INVALID_RESPONSE"
        )
    registry.update_identity_cache(config.node_id, data_root, path_style)
    return remote


def verify_startup() -> None:
    if not enabled():
        raise RuntimeError(
            "托管工作区需要 Rust 执行节点，请配置 WORKSPACE_AGENT_URL 和 WORKSPACE_AGENT_TOKEN，或在管理后台注册执行节点。"
        )
    for config in registry.list_all():
        if config.status == "enabled":
            node_identity(config.node_id)


def node_profile(node_id: str, *, refresh: bool = False) -> dict:
    config = registry.require(node_id)
    if not refresh and config.data_root and config.path_style:
        return config.profile()
    remote = node_identity(config.node_id)
    return {
        "node_id": config.node_id,
        "strategy": config.storage_strategy,
        "data_root": remote["data_root"],
        "path_style": remote["path_style"],
    }


def task_profile(task) -> dict | None:
    if getattr(task, "execution_location", "SERVER") == "LOCAL":
        return None
    metadata = getattr(task, "task_meta_json", None)
    profile = metadata.get("workspace_host") if isinstance(metadata, dict) else None
    return profile if isinstance(profile, dict) else None


def path_type(info: dict):
    return PureWindowsPath if info["path_style"] == "windows" else PurePosixPath


def new_path(info: dict, *parts: str) -> str:
    return path_type(info)(info["data_root"], *parts).as_posix()


def checkpoint_child(profile: dict | None, checkpoint: str, child: str) -> str:
    if not profile:
        return join(checkpoint, child)
    return path_type(profile)(checkpoint.replace("\\", "/"), child).as_posix()


def workspace_path(info: dict, value: str | None, slug: str) -> str:
    base = path_type(info)(info["data_root"], "workspaces")
    path = path_type(info)(value) if value else base / slug[:150]
    if path.parent != base or len(str(path)) > 500 or ".." in path.parts:
        raise GitWorktreeError(f"工作区目录必须是 {base.as_posix()} 的直接子目录。", status_code=400)
    return path.as_posix()


def _owner_for_profile(profile: dict | None, path: str | None, namespace: str) -> str | None:
    if not path or not isinstance(profile, dict):
        return None
    data_root = profile.get("data_root")
    path_style = profile.get("path_style")
    if not isinstance(data_root, str) or not data_root or path_style not in {"posix", "windows"}:
        return None
    pure = path_type(profile)
    raw = path.replace("\\", "/") if namespace == "snapshots" else path
    try:
        pure_path = pure(raw)
        root = pure(data_root, namespace)
    except (TypeError, ValueError):
        return None
    if ".." in pure_path.parts or not pure_path.is_relative_to(root):
        return None
    parts = pure_path.relative_to(root).parts
    if namespace == "tasks" and len(parts) == 1:
        return parts[0]
    if (
        namespace == "snapshots"
        and len(parts) in {3, 4}
        and parts[0].endswith("_store")
        and parts[1].endswith("_store")
        and parts[2].startswith("turn-")
        and (len(parts) == 3 or compensation_name(parts[3]))
    ):
        return parts[1].removesuffix("_store")
    return None


def _specificity(profile: dict) -> tuple[int, int]:
    pure = path_type(profile)(profile["data_root"])
    return len(pure.parts), len(str(profile["data_root"]))


def resolve_profile_for_path(
    path: str | None, namespace: str, *, profile: dict | None = None
) -> tuple[dict, str] | None:
    if profile is not None:
        owner = _owner_for_profile(profile, path, namespace)
        return (profile, owner) if owner is not None else None
    matched: list[tuple[tuple[int, int], dict, str]] = []
    for config in registry.list_all():
        candidate = config.profile()
        if candidate is None:
            continue
        owner = _owner_for_profile(candidate, path, namespace)
        if owner is not None:
            matched.append((_specificity(candidate), candidate, owner))
    if not matched:
        return None
    _, selected_profile, owner = max(matched, key=lambda item: item[0])
    return selected_profile, owner


def owner_for_path(path: str | None, namespace: str, *, profile: dict | None = None) -> str | None:
    resolved = resolve_profile_for_path(path, namespace, profile=profile)
    return resolved[1] if resolved else None


def compensation_name(value: str) -> bool:
    return value in {"current-worktree", "current-recovery-worktree"} or bool(
        re.fullmatch(r"recovery-worktree-[0-9a-f]{32}", value)
    )


def require_profile(profile: dict | None, *, node_id: str | None = None) -> dict:
    target_node_id = (profile.get("node_id") if isinstance(profile, dict) else None) or node_id
    if not isinstance(target_node_id, str) or not target_node_id.strip():
        raise _required_node_error()
    target_node_id = target_node_id.strip()
    config = registry.get(target_node_id)
    if config is None:
        raise _missing_node_error()
    if profile is not None:
        if not isinstance(profile, dict):
            raise _mismatch_error()
        if profile.get("strategy") != config.storage_strategy:
            raise _mismatch_error()
        cached = config.profile()
        if cached is not None:
            if profile.get("data_root") != cached["data_root"] or profile.get("path_style") != cached["path_style"]:
                raise _mismatch_error()
            return cached
        data_root, path_style = profile.get("data_root"), profile.get("path_style")
        if isinstance(data_root, str) and data_root and path_style in {"posix", "windows"}:
            return {
                "node_id": config.node_id,
                "strategy": config.storage_strategy,
                "data_root": data_root,
                "path_style": path_style,
            }
    return node_profile(target_node_id)


def agent_http(profile: dict | None = None, *, node_id: str | None = None) -> httpx.Client:
    resolved = require_profile(profile, node_id=node_id)
    return registry.http_client(resolved["node_id"])


def operation_identifier(name: str, operation_key: str) -> str:
    return str(uuid5(NAMESPACE_URL, f"workspace:{name}:{operation_key}"))


def preparation_output(operation_id: str, *, profile: dict | None = None, node_id: str | None = None) -> dict | None:
    resolved = require_profile(profile, node_id=node_id)
    config = registry.require(resolved["node_id"])
    try:
        response = registry.http_client(config.node_id).get(
            f"operations/{operation_id}",
            headers=metrics.trace_headers(),
            timeout=config.workspace_agent_timeout_seconds,
        )
        if response.is_error:
            return None
        return _progress(response.json())
    except (httpx.TransportError, ValueError):
        return None


def _progress(reply):
    if not (position := reply.get("repository")):
        return None
    index, total, name, ref = position
    return {
        "repository": {"index": index, "total": total, "name": name, "ref": ref},
        "lines": [f"[{index}/{total}] {name} {ref}".rstrip()],
        "revision": str(time.time_ns()),
    }


def _result(reply, operation_id):
    status = reply["status"]
    if status == "CANCELLED":
        raise git_progress.GitProgressCancelled("Workspace preparation cancelled")
    if status == "FAILED":
        error = {**reply["failure"], "operation_id": operation_id}
        raise _remote_failure(error, error.get("status_code", 409))
    if status != "COMPLETED":
        raise _unconfirmed(operation_id, RuntimeError("Request pending"), 0)
    return reply["result"]


def _stream(
    payload,
    *,
    activity=None,
    stop=False,
    http=None,
    timeout=None,
    config: ExecutionNodeConfig | None = None,
    profile: dict | None = None,
    node_id: str | None = None,
):
    http, timeout = _resolve_transport(http, timeout, config, profile, node_id)
    deadline = time.monotonic() + (min(15, timeout) if stop else timeout)
    identifier = payload["id"]
    path = f"operations/{identifier}"
    acknowledged = False
    previous = None
    while time.monotonic() < deadline:
        if activity:
            activity.checkpoint(force=True)
        try:
            if not acknowledged:
                headers = metrics.trace_headers()
                reply = _response(
                    http.delete(path, headers=headers, timeout=5)
                    if stop
                    else http.post(
                        "operations",
                        json=payload,
                        headers={"Prefer": "respond-async", **headers},
                        timeout=5,
                    )
                )
                if reply["status"] != "ACTIVE":
                    return reply
                acknowledged = True
            with http.stream(
                "GET", path + "/events", headers=metrics.trace_headers(), timeout=min(10, timeout)
            ) as response:
                if response.is_error:
                    response.read()
                    _response(response)
                for line in response.iter_lines():
                    update = json.loads(line)
                    if not stop:
                        deadline = time.monotonic() + timeout
                    elif time.monotonic() >= deadline and update["status"] == "ACTIVE":
                        break
                    if activity:
                        activity.checkpoint(force=True)
                        if (position := update.get("repository")) and position != previous:
                            previous = position
                            if activity.on_repository:
                                activity.on_repository(*position)
                            workspace_output.store(activity.key, _progress(update))
                    if update["status"] != "ACTIVE":
                        return update
        except (httpx.TransportError, json.JSONDecodeError):
            pass
        time.sleep(0.25)
    raise _unconfirmed(identifier, RuntimeError("stream interrupted"), timeout)


def stop_preparation(*, profile: dict, operation: str, operation_key: str, output_key: str) -> None:
    resolved = require_profile(profile)
    config = registry.require(resolved["node_id"])
    reply = _stream(
        {"id": operation_identifier(operation, operation_key)},
        stop=True,
        config=config,
    )
    if output := _progress(reply):
        workspace_output.store(output_key, output)


def _node_operation_target(profile: dict | None, node_id: str | None) -> ExecutionNodeConfig:
    if profile is not None:
        resolved = require_profile(profile, node_id=node_id)
        return registry.require(resolved["node_id"])
    target = node_id.strip() if isinstance(node_id, str) else ""
    if not target:
        raise _required_node_error()
    return registry.require(target)


def call(
    name: Operation,
    /,
    *,
    profile: dict | None = None,
    node_id: str | None = None,
    operation_key: str | None = None,
    **payload,
):
    if name in NODE_OPERATIONS:
        config = _node_operation_target(profile, node_id)
    else:
        resolved = require_profile(profile, node_id=node_id)
        config = registry.require(resolved["node_id"])
    identity = config.node_id
    identifier = operation_identifier(name, operation_key) if operation_key else str(uuid4())
    request = {"id": identifier, "node": identity, "command": {"op": name, "params": payload}}
    if name in PREPARATIONS:
        reply = _stream(request, activity=git_progress.current(), config=config)
    else:
        reply = _request(
            "POST",
            "operations",
            request,
            config=config,
            timeout=min(5, config.workspace_agent_timeout_seconds) if name in READ_ONLY else None,
            recover_result=name not in READ_ONLY,
        )
    result = _result(reply, identifier)
    if name == "node.stats" and (
        not isinstance(result, dict)
        or result.get("node_id") != identity
        or result.get("strategy") != config.storage_strategy
    ):
        raise GitWorktreeError(
            "执行节点身份或存储策略与 API 配置不符。", status_code=503, code="WORKSPACE_AGENT_MISMATCH"
        )
    return result


def task_call(task, name: Operation, /, **payload):
    return call(name, profile=task_profile(task), task_id=task.id, **payload)

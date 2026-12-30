"""Route workspace operations to the configured node without local path I/O."""

import json
import re
import time
from functools import lru_cache
from os.path import join
from pathlib import PurePosixPath, PureWindowsPath
from uuid import NAMESPACE_URL, uuid4, uuid5

import httpx

from app.config import settings
from app.core import git_progress, workspace_output
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.workspace_collaboration import metrics

from .contract import Operation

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


def enabled() -> bool:
    return bool(settings.WORKSPACE_AGENT_URL)


@lru_cache(maxsize=4)
def _http(url: str, token: str, timeout: float) -> httpx.Client:
    address = httpx.URL(url)
    if address.scheme not in {"http", "https"} or not address.host or address.username or address.password or not token:
        raise ValueError("WORKSPACE_AGENT_URL and WORKSPACE_AGENT_TOKEN are required in remote mode")
    return httpx.Client(
        base_url=url.rstrip("/") + "/",
        headers={"Authorization": "Bearer " + token},
        timeout=httpx.Timeout(timeout, connect=min(timeout, 5)),
        trust_env=False,
    )


def _request(method, path, payload=None, *, timeout=None, recover_result=True):
    http = _configured_http()
    timeout = timeout or settings.WORKSPACE_AGENT_TIMEOUT_SECONDS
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


def _configured_http() -> httpx.Client:
    return _http(
        settings.WORKSPACE_AGENT_URL,
        settings.WORKSPACE_AGENT_TOKEN.get_secret_value(),
        settings.WORKSPACE_AGENT_TIMEOUT_SECONDS,
    )


@lru_cache(maxsize=4)
def _remote_identity(url: str, node_id: str, strategy: str) -> dict:
    remote = _request("GET", "health", timeout=min(5, settings.WORKSPACE_AGENT_TIMEOUT_SECONDS))
    if (remote["node_id"], remote["strategy"]) != (node_id, strategy):
        raise GitWorktreeError(
            "工作区节点或存储策略与 API 配置不匹配。", status_code=503, code="WORKSPACE_AGENT_MISMATCH"
        )
    return remote


def identity() -> dict | None:
    if not enabled():
        return None
    return _remote_identity(
        settings.WORKSPACE_AGENT_URL, settings.WORKSPACE_NODE_ID, settings.WORKSPACE_STORAGE_STRATEGY
    )


def verify_startup() -> None:
    if not enabled():
        raise RuntimeError("托管工作区需要 Rust 执行节点，请配置 WORKSPACE_AGENT_URL 和 WORKSPACE_AGENT_TOKEN。")
    identity()


def current_profile() -> dict | None:
    info = identity()
    return {key: info[key] for key in ("node_id", "strategy", "data_root", "path_style")} if info else None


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


def owner_for_path(path: str | None, namespace: str) -> str | None:
    if not path or not enabled():
        return None
    info = identity()
    pure = path_type(info)
    path = pure(path.replace("\\", "/") if namespace == "snapshots" else path)
    root = pure(info["data_root"], namespace)
    if ".." in path.parts or not path.is_relative_to(root):
        return None
    parts = path.relative_to(root).parts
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


def compensation_name(value: str) -> bool:
    return value in {"current-worktree", "current-recovery-worktree"} or bool(
        re.fullmatch(r"recovery-worktree-[0-9a-f]{32}", value)
    )


def require_profile(profile: dict | None) -> dict:
    current = current_profile()
    if current is None or (profile is not None and profile != current):
        raise GitWorktreeError(
            "工作区位于其他执行节点，请连接该工作区的节点后重试。",
            status_code=503,
            code="WORKSPACE_AGENT_MISMATCH",
        )
    return current


def agent_http(profile: dict) -> httpx.Client:
    require_profile(profile)
    return _configured_http()


def operation_identifier(name: str, operation_key: str) -> str:
    return str(uuid5(NAMESPACE_URL, f"workspace:{name}:{operation_key}"))


def preparation_output(operation_id: str) -> dict | None:
    try:
        response = _configured_http().get(f"operations/{operation_id}", headers=metrics.trace_headers(), timeout=5)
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


def _stream(payload, *, activity=None, stop=False):
    http = _configured_http()
    timeout = settings.WORKSPACE_AGENT_TIMEOUT_SECONDS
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
    require_profile(profile)
    reply = _stream({"id": operation_identifier(operation, operation_key)}, stop=True)
    if output := _progress(reply):
        workspace_output.store(output_key, output)


def call(name: Operation, /, *, profile: dict | None = None, operation_key: str | None = None, **payload):
    identity = (
        settings.WORKSPACE_NODE_ID if name == "node.stats" and profile is None else require_profile(profile)["node_id"]
    )
    identifier = operation_identifier(name, operation_key) if operation_key else str(uuid4())
    request = {"id": identifier, "node": identity, "command": {"op": name, "params": payload}}
    if name in PREPARATIONS:
        reply = _stream(request, activity=git_progress.current())
    else:
        reply = _request(
            "POST",
            "operations",
            request,
            timeout=min(5, settings.WORKSPACE_AGENT_TIMEOUT_SECONDS) if name in READ_ONLY else None,
            recover_result=name not in READ_ONLY,
        )
    result = _result(reply, identifier)
    if name == "node.stats" and (
        not isinstance(result, dict)
        or result.get("node_id") != identity
        or result.get("strategy") != settings.WORKSPACE_STORAGE_STRATEGY
    ):
        raise GitWorktreeError(
            "执行节点身份或存储策略与 API 配置不符。", status_code=503, code="WORKSPACE_AGENT_MISMATCH"
        )
    return result


def task_call(task, name: Operation, /, **payload):
    return call(name, profile=task_profile(task), task_id=task.id, **payload)

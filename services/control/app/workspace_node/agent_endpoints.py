"""Pluggable node-hosted Agent backend contracts.

Each server Agent hosted behind an execution node is described by one
``NodeAgentSpec``.  Adding a new server Agent only requires registering a spec
here; execution node storage is a generic encrypted JSON map keyed by backend
name so no database migration is needed.
"""

from __future__ import annotations

import asyncio
import json
import re
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Any

import httpx

SECRET_MASK = "********"
SUPPORTED_ORDER = ("opencode", "dsh")


@dataclass(frozen=True)
class NodeAgentSpec:
    name: str
    label: str
    to_adapter_kwargs: Callable[[dict[str, str]], dict[str, Any]]
    probe: Callable[[dict[str, str], float], Awaitable[dict[str, Any]]]
    validate_entry: Callable[[dict[str, Any], dict[str, str] | None], dict[str, str]]


def _config_error(message: str):
    from app.workspace_node.registry import ExecutionNodeConfigError

    return ExecutionNodeConfigError(message)


def supported_node_agent_names() -> tuple[str, ...]:
    return tuple(NODE_AGENT_SPECS)


def is_node_hosted_agent(name: str | None) -> bool:
    return bool(name) and name in NODE_AGENT_SPECS


# ────────────────────────── OpenCode ──────────────────────────


def _opencode_to_adapter_kwargs(endpoint: dict[str, str]) -> dict[str, Any]:
    return {
        "server_url": endpoint["url"],
        "username": endpoint.get("username") or "opencode",
        "password": endpoint.get("password") or "",
    }


def _opencode_validate_entry(raw: dict[str, Any], existing: dict[str, str] | None) -> dict[str, str]:
    from app.workspace_node.registry import validate_http_url, validate_secret_input, validate_text

    allowed = {"url", "username", "password", "clear_password", "enabled"}
    unknown = sorted(set(raw) - allowed)
    if unknown:
        raise _config_error("OpenCode 配置包含不支持的字段：" + "、".join(unknown))
    url = validate_http_url(raw.get("url"), "OpenCode 服务地址")
    username = validate_text(
        raw.get("username", "opencode") if "username" in raw else (existing or {}).get("username", "opencode"),
        label="OpenCode 用户名",
        max_length=120,
        required=True,
    )
    clear_password = raw.get("clear_password", False)
    if not isinstance(clear_password, bool):
        raise _config_error("clear_password 必须是布尔值。")
    password_value = raw.get("password")
    if password_value is not None and not isinstance(password_value, str):
        raise _config_error("OpenCode 密码必须是字符串。")
    if clear_password:
        if password_value not in (None, ""):
            raise _config_error("不能同时清空并设置 OpenCode 密码。")
        password = ""
    elif password_value in (None, ""):
        password = (existing or {}).get("password", "")
    else:
        password = validate_secret_input(password_value, required=False, label="OpenCode 密码")
    return {"url": url, "username": username, "password": password}


async def _probe_opencode(endpoint: dict[str, str], timeout: float = 4.0) -> dict[str, Any]:
    from app.workspace_node.registry import shared_ssl_context

    started = time.perf_counter()

    def failure(code: str, message: str) -> dict[str, Any]:
        return {
            "ok": False,
            "latency_ms": max(0, int(round((time.perf_counter() - started) * 1000))),
            "error_code": code,
            "error": message,
            "version": None,
        }

    url = str(endpoint.get("url") or "").rstrip("/")
    username = endpoint.get("username") or "opencode"
    password = endpoint.get("password") or ""
    auth = (username, password) if password else None
    request_timeout = httpx.Timeout(timeout, connect=min(timeout, 5.0))
    try:
        async with httpx.AsyncClient(
            base_url=url,
            auth=auth,
            timeout=request_timeout,
            trust_env=False,
            follow_redirects=False,
            verify=shared_ssl_context(),
        ) as client:
            response = await client.get(url + "/api/info")
    except httpx.TimeoutException:
        return failure("OPENCODE_TIMEOUT", "OpenCode 服务探测超时。")
    except httpx.TransportError:
        return failure("OPENCODE_UNREACHABLE", "无法连接 OpenCode 服务。")
    except Exception:
        return failure("OPENCODE_UNREACHABLE", "OpenCode 服务探测失败。")
    if response.status_code in {401, 403}:
        return failure("OPENCODE_AUTH_FAILED", "OpenCode 服务鉴权失败。")
    if response.status_code != 200:
        return failure("OPENCODE_HTTP_ERROR", f"OpenCode 服务返回异常状态（HTTP {response.status_code}）。")
    try:
        payload = response.json()
    except ValueError:
        payload = None
    if not isinstance(payload, dict):
        return failure("OPENCODE_INVALID_RESPONSE", "OpenCode 服务返回了无效响应。")
    version = str(payload.get("version") or "")
    if not version.startswith("2."):
        return failure("OPENCODE_VERSION_UNSUPPORTED", "OpenCode 服务版本不受支持，需要 2.x。")
    return {
        "ok": True,
        "latency_ms": max(0, int(round((time.perf_counter() - started) * 1000))),
        "error_code": None,
        "error": None,
        "version": version,
    }


# ────────────────────────── DSH WebHost ──────────────────────────


def _dsh_to_adapter_kwargs(endpoint: dict[str, str]) -> dict[str, Any]:
    return {
        "server_url": endpoint["url"],
        "browser_token": endpoint.get("browser_token") or "",
        "browser_cookie": endpoint.get("browser_cookie") or "",
    }


def _dsh_validate_entry(raw: dict[str, Any], existing: dict[str, str] | None) -> dict[str, str]:
    from app.workspace_node.registry import validate_http_url, validate_secret_input

    allowed = {
        "url",
        "browser_token",
        "browser_cookie",
        "clear_browser_token",
        "clear_browser_cookie",
        "enabled",
    }
    unknown = sorted(set(raw) - allowed)
    if unknown:
        raise _config_error("DSH 配置包含不支持的字段：" + "、".join(unknown))
    url = validate_http_url(raw.get("url"), "DSH 服务地址")
    merged = {"url": url}
    for field, clear_key, label in (
        ("browser_token", "clear_browser_token", "DSH 启动令牌"),
        ("browser_cookie", "clear_browser_cookie", "DSH 会话 Cookie"),
    ):
        clear = raw.get(clear_key, False)
        if not isinstance(clear, bool):
            raise _config_error(f"{clear_key} 必须是布尔值。")
        value = raw.get(field)
        if value is not None and not isinstance(value, str):
            raise _config_error(f"{label}必须是字符串。")
        if clear:
            if value not in (None, ""):
                raise _config_error(f"不能同时清空并设置 {label}。")
            secret = ""
        elif value in (None, ""):
            secret = (existing or {}).get(field, "")
        else:
            secret = validate_secret_input(value, required=False, label=label)
        merged[field] = secret
    return merged


_DSH_HTTP_STATUS = re.compile(r"HTTP\s+(\d{3})")


def _dsh_failure(started: float, code: str, message: str) -> dict[str, Any]:
    return {
        "ok": False,
        "latency_ms": max(0, int(round((time.perf_counter() - started) * 1000))),
        "error_code": code,
        "error": message,
        "version": None,
    }


def _classify_dsh_exception(exc: BaseException) -> str:
    if isinstance(exc, (TimeoutError, asyncio.TimeoutError, httpx.TimeoutException)):
        return "DSH_TIMEOUT"
    if isinstance(exc, httpx.TransportError):
        return "DSH_UNREACHABLE"
    if isinstance(exc, httpx.HTTPStatusError) and exc.response is not None:
        return "DSH_AUTH_FAILED" if exc.response.status_code in (401, 403) else "DSH_HTTP_ERROR"
    if isinstance(exc, (ValueError, json.JSONDecodeError)):
        return "DSH_INVALID_RESPONSE"
    message = str(exc)
    match = _DSH_HTTP_STATUS.search(message)
    if match:
        status = int(match.group(1))
        if status in (401, 403):
            return "DSH_AUTH_FAILED"
        return "DSH_HTTP_ERROR"
    lowered = message.lower()
    if any(token in lowered for token in ("unauthorized", "forbidden", "authentication", "auth failed")):
        return "DSH_AUTH_FAILED"
    if any(token in lowered for token in ("malformed", "invalid", "json", "envelope")):
        return "DSH_INVALID_RESPONSE"
    if isinstance(exc, OSError):
        return "DSH_UNREACHABLE"
    return "DSH_INVALID_RESPONSE"


_DSH_ERROR_MESSAGES = {
    "DSH_TIMEOUT": "DSH 服务探测超时。",
    "DSH_UNREACHABLE": "无法连接 DSH 服务。",
    "DSH_AUTH_FAILED": "DSH 服务鉴权失败。",
    "DSH_HTTP_ERROR": "DSH 服务返回异常状态。",
    "DSH_INVALID_RESPONSE": "DSH 服务返回了无效响应。",
}


async def _probe_dsh(endpoint: dict[str, str], timeout: float = 4.0) -> dict[str, Any]:
    from app.agents.adapters.dsh.dsh_server_adapter import DshServerAdapter

    started = time.perf_counter()
    adapter: DshServerAdapter | None = None
    try:
        async with asyncio.timeout(timeout):
            adapter = DshServerAdapter(
                server_url=endpoint["url"],
                browser_token=endpoint.get("browser_token") or "",
                browser_cookie=endpoint.get("browser_cookie") or "",
                runtime_credentials=False,
            )
            await adapter.probe()
        return {
            "ok": True,
            "latency_ms": max(0, int(round((time.perf_counter() - started) * 1000))),
            "error_code": None,
            "error": None,
            "version": None,
        }
    except asyncio.CancelledError:
        raise
    except Exception as exc:
        code = _classify_dsh_exception(exc)
        return _dsh_failure(started, code, _DSH_ERROR_MESSAGES[code])
    finally:
        if adapter is not None:
            try:
                await adapter.close()
            except Exception:
                pass


NODE_AGENT_SPECS: dict[str, NodeAgentSpec] = {
    "opencode": NodeAgentSpec(
        name="opencode",
        label="OpenCode",
        to_adapter_kwargs=_opencode_to_adapter_kwargs,
        probe=_probe_opencode,
        validate_entry=_opencode_validate_entry,
    ),
    "dsh": NodeAgentSpec(
        name="dsh",
        label="DSH",
        to_adapter_kwargs=_dsh_to_adapter_kwargs,
        probe=_probe_dsh,
        validate_entry=_dsh_validate_entry,
    ),
}


# ────────────────────────── Unified helpers ──────────────────────────


def validate_and_merge_agent_endpoints(
    raw_endpoints: Any,
    *,
    existing_endpoints: dict[str, dict[str, str]] | None = None,
) -> dict[str, dict[str, str]]:
    existing = existing_endpoints if isinstance(existing_endpoints, dict) else {}
    if raw_endpoints is None:
        raw_endpoints = existing
    if not isinstance(raw_endpoints, dict):
        raise _config_error("agent_endpoints 必须是按 Agent 后端组织的对象。")
    merged: dict[str, dict[str, str]] = {}
    for name, raw_entry in raw_endpoints.items():
        if not isinstance(name, str) or name not in NODE_AGENT_SPECS:
            raise _config_error(f"不支持的 Agent 后端：{name}。")
        if raw_entry is None or raw_entry is False:
            continue
        if not isinstance(raw_entry, dict):
            raise _config_error(f"{NODE_AGENT_SPECS[name].label} 配置必须是对象。")
        enabled = raw_entry.get("enabled", True)
        if not isinstance(enabled, bool):
            raise _config_error("Agent 配置的 enabled 字段必须是布尔值。")
        if not enabled:
            continue
        existing_entry = existing.get(name)
        merged[name] = NODE_AGENT_SPECS[name].validate_entry(raw_entry, existing_entry)
    result = {name: merged[name] for name in supported_node_agent_names() if name in merged}
    if not result:
        raise _config_error("每个执行节点至少需要启用一个 Agent 后端。")
    return result


def encrypt_agent_endpoints(endpoints: dict[str, dict[str, str]]) -> str:
    if not endpoints:
        return ""
    from app.domains.system_config.services.feature_config_service import cipher

    try:
        payload = json.dumps(endpoints, ensure_ascii=False, sort_keys=True)
        return cipher().encrypt(payload.encode("utf-8")).decode("ascii")
    except Exception:
        raise _config_error("执行节点凭据加密失败，请检查主密钥配置。") from None


def decrypt_agent_endpoints(ciphertext: str) -> dict[str, dict[str, str]]:
    if not ciphertext:
        return {}
    from app.domains.system_config.services.feature_config_service import cipher

    try:
        payload = cipher().decrypt(ciphertext.encode("ascii")).decode("utf-8")
        endpoints = json.loads(payload)
        if not isinstance(endpoints, dict) or any(
            not isinstance(name, str) or not isinstance(entry, dict) for name, entry in endpoints.items()
        ):
            raise ValueError
        return {str(name): dict(entry) for name, entry in endpoints.items()}
    except Exception:
        raise _config_error("执行节点凭据无法解密，请检查主密钥配置。") from None


def serialize_public_agent_endpoints(
    endpoints: dict[str, dict[str, str]] | None,
    generations: dict[str, int] | None,
) -> dict[str, dict[str, Any]]:
    endpoints = endpoints if isinstance(endpoints, dict) else {}
    generations = generations if isinstance(generations, dict) else {}
    result: dict[str, dict[str, Any]] = {}
    for name in supported_node_agent_names():
        endpoint = endpoints.get(name)
        if not isinstance(endpoint, dict):
            continue
        from app.workspace_node.registry import sanitize_url

        generation = int(generations.get(name) or 1)
        if name == "opencode":
            has_password = bool(endpoint.get("password"))
            result[name] = {
                "url": sanitize_url(endpoint.get("url")),
                "username": endpoint.get("username") or "opencode",
                "has_password": has_password,
                "password_masked": SECRET_MASK if has_password else "",
                "address_generation": generation,
            }
        elif name == "dsh":
            has_token = bool(endpoint.get("browser_token"))
            has_cookie = bool(endpoint.get("browser_cookie"))
            result[name] = {
                "url": sanitize_url(endpoint.get("url")),
                "has_browser_token": has_token,
                "browser_token_masked": SECRET_MASK if has_token else "",
                "has_browser_cookie": has_cookie,
                "browser_cookie_masked": SECRET_MASK if has_cookie else "",
                "address_generation": generation,
            }
    return result


def compute_next_generations(
    existing_endpoints: dict[str, dict[str, str]] | None,
    new_endpoints: dict[str, dict[str, str]] | None,
    existing_generations: dict[str, int] | None,
) -> dict[str, int]:
    existing_endpoints = existing_endpoints if isinstance(existing_endpoints, dict) else {}
    new_endpoints = new_endpoints if isinstance(new_endpoints, dict) else {}
    existing_generations = existing_generations if isinstance(existing_generations, dict) else {}
    result: dict[str, int] = {}
    for name in supported_node_agent_names():
        if name not in new_endpoints:
            continue
        old_endpoint = existing_endpoints.get(name)
        old_generation = int(existing_generations.get(name) or 0)
        if not isinstance(old_endpoint, dict) or old_generation <= 0:
            result[name] = 1
            continue
        old_url = str(old_endpoint.get("url") or "").strip().rstrip("/")
        new_url = str((new_endpoints.get(name) or {}).get("url") or "").strip().rstrip("/")
        result[name] = old_generation + 1 if new_url and old_url != new_url else old_generation
    return result

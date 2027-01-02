"""Validated, hot-reloadable execution node registry."""

from __future__ import annotations

import math
import re
import ssl
import threading
import uuid
from dataclasses import dataclass, field, replace
from datetime import datetime
from functools import lru_cache
from typing import Any
from urllib.parse import urlsplit, urlunsplit

import httpx

from app.config import settings
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.system_config.services.feature_config_service import cipher
from app.domains.task.services.git_worktree_service import GitWorktreeError

NODE_ID_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$")
STORAGE_STRATEGIES = frozenset({"worktree", "xfs_reflink"})
NODE_STATUSES = ("enabled", "draining", "disabled")
PATH_STYLES = frozenset({"posix", "windows"})
SECRET_MASK = "********"


class ExecutionNodeError(GitWorktreeError):
    """Client-visible execution node error with a stable machine code."""

    def __init__(
        self,
        message: str,
        *,
        status_code: int = 409,
        code: str | None = None,
        details: dict[str, Any] | None = None,
    ):
        super().__init__(message, status_code=status_code, code=code)
        self.details = details


class ExecutionNodeConfigError(RuntimeError):
    """Invalid persisted or environment execution node configuration."""


def validate_node_id(value: Any) -> str:
    if not isinstance(value, str):
        raise ExecutionNodeConfigError("节点标识必须是字符串。")
    normalized = value.strip()
    if not 1 <= len(normalized) <= 160:
        raise ExecutionNodeConfigError("节点标识长度必须在 1 到 160 个字符之间。")
    if not NODE_ID_PATTERN.fullmatch(normalized):
        raise ExecutionNodeConfigError("节点标识只能包含字母、数字、下划线、点和连字符，且必须以字母或数字开头。")
    if normalized.lower() == "auto":
        raise ExecutionNodeConfigError("节点标识不能使用保留值 auto。")
    return normalized


def validate_http_url(value: Any, label: str) -> str:
    if not isinstance(value, str):
        raise ExecutionNodeConfigError(f"{label} 必须是 HTTP(S) 地址。")
    text = value.strip()
    if not text or any(character.isspace() for character in text):
        raise ExecutionNodeConfigError(f"{label} 格式无效。")
    try:
        parts = urlsplit(text)
        hostname = parts.hostname
        _ = parts.port
    except ValueError:
        raise ExecutionNodeConfigError(f"{label} 格式无效。") from None
    if parts.scheme.lower() not in {"http", "https"}:
        raise ExecutionNodeConfigError(f"{label} 仅支持 http 或 https 协议。")
    if not parts.netloc or not hostname:
        raise ExecutionNodeConfigError(f"{label} 缺少主机名。")
    if parts.username is not None or parts.password is not None or "@" in parts.netloc:
        raise ExecutionNodeConfigError(f"{label} 不能包含用户名或密码。")
    if parts.query or parts.fragment or "?" in text or "#" in text:
        raise ExecutionNodeConfigError(f"{label} 不能包含查询参数或片段。")
    path = parts.path.rstrip("/")
    return urlunsplit((parts.scheme.lower(), parts.netloc, path, "", ""))


def validate_secret_input(value: Any, *, required: bool, label: str) -> str:
    if value is None:
        text = ""
    elif isinstance(value, str):
        text = value
    else:
        raise ExecutionNodeConfigError(f"{label} 必须是字符串。")
    if text:
        if not text.strip():
            raise ExecutionNodeConfigError(f"{label} 不能只包含空白字符。")
        if SECRET_MASK in text:
            raise ExecutionNodeConfigError(f"{label} 不能使用脱敏占位符，请重新输入完整凭据。")
    if required and not text.strip():
        raise ExecutionNodeConfigError(f"{label} 不能为空。")
    return text


def encrypt_secret(value: str) -> str:
    if not value:
        return ""
    try:
        return cipher().encrypt(value.encode("utf-8")).decode("ascii")
    except Exception:
        raise ExecutionNodeConfigError("执行节点凭据加密失败，请检查主密钥配置。") from None


def decrypt_secret(ciphertext: str) -> str:
    if not ciphertext:
        return ""
    try:
        return cipher().decrypt(ciphertext.encode("ascii")).decode("utf-8")
    except Exception:
        raise ExecutionNodeConfigError("执行节点凭据无法解密，请检查主密钥配置。") from None


def mask_secret(value: Any, *, show_edges: bool = False) -> str:
    text = str(value or "")
    if not text:
        return ""
    if show_edges and len(text) > 12:
        return f"{text[:4]}{SECRET_MASK}{text[-4:]}"
    return SECRET_MASK


def sanitize_url(value: Any) -> str:
    text = str(value or "").strip()
    if not text:
        return ""
    try:
        parts = urlsplit(text)
    except ValueError:
        return ""
    netloc = parts.netloc.rsplit("@", 1)[-1]
    if not parts.scheme or not netloc:
        return ""
    return urlunsplit((parts.scheme, netloc, parts.path, "", ""))


def validate_text(value: Any, *, label: str, max_length: int, required: bool) -> str:
    if value is None:
        value = ""
    if not isinstance(value, str):
        raise ExecutionNodeConfigError(f"{label}必须是字符串。")
    text = value.strip()
    if required and not text:
        raise ExecutionNodeConfigError(f"{label}不能为空。")
    if len(text) > max_length:
        raise ExecutionNodeConfigError(f"{label}长度不能超过 {max_length} 个字符。")
    return text


def validate_optional_text(value: Any, *, label: str, max_length: int) -> str | None:
    text = validate_text(value, label=label, max_length=max_length, required=False)
    return text or None


def validate_choice(value: Any, choices, *, label: str) -> str:
    if not isinstance(value, str) or value not in choices:
        allowed = "、".join(sorted(choices)) if not isinstance(choices, tuple) else "、".join(choices)
        raise ExecutionNodeConfigError(f"{label}必须是以下值之一：{allowed}。")
    return value


def validate_optional_choice(value: Any, choices, *, label: str) -> str | None:
    if value is None or value == "":
        return None
    return validate_choice(value, choices, label=label)


def validate_timeout(value: Any) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ExecutionNodeConfigError("代理请求超时时间必须是数字。")
    timeout = float(value)
    if not math.isfinite(timeout) or timeout <= 0:
        raise ExecutionNodeConfigError("代理请求超时时间必须大于 0。")
    return timeout


def validate_positive_int(value: Any, *, label: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < 1:
        raise ExecutionNodeConfigError(f"{label}必须是大于等于 1 的整数。")
    return value


@dataclass(frozen=True)
class ExecutionNodeConfig:
    id: str
    node_id: str
    display_name: str
    description: str
    storage_strategy: str
    status: str
    workspace_agent_url: str
    workspace_agent_token: str = field(repr=False)
    workspace_agent_timeout_seconds: float
    max_workspaces: int
    max_concurrent_sessions: int
    data_root: str | None
    path_style: str | None
    revision: int
    agent_endpoints: dict[str, dict[str, str]] = field(default_factory=dict, repr=False)
    agent_address_generations: dict[str, int] = field(default_factory=dict)
    updated_by: str | None = None
    created_at: datetime | None = None
    updated_at: datetime | None = None

    def profile(self) -> dict[str, str] | None:
        if not self.data_root or not self.path_style:
            return None
        return {
            "node_id": self.node_id,
            "strategy": self.storage_strategy,
            "data_root": self.data_root,
            "path_style": self.path_style,
        }

    def configured_backends(self) -> tuple[str, ...]:
        from app.workspace_node.agent_endpoints import supported_node_agent_names

        return tuple(name for name in supported_node_agent_names() if name in (self.agent_endpoints or {}))

    def has_agent(self, backend: str) -> bool:
        return backend in (self.agent_endpoints or {})

    def agent_endpoint(self, backend: str) -> dict[str, str] | None:
        endpoint = (self.agent_endpoints or {}).get(backend)
        return dict(endpoint) if isinstance(endpoint, dict) else None

    def agent_adapter_kwargs(self, backend: str) -> dict[str, Any] | None:
        from app.workspace_node.agent_endpoints import NODE_AGENT_SPECS

        endpoint = self.agent_endpoint(backend)
        spec = NODE_AGENT_SPECS.get(backend)
        if endpoint is None or spec is None:
            return None
        return spec.to_adapter_kwargs(endpoint)

    def agent_generation(self, backend: str) -> int:
        value = (self.agent_address_generations or {}).get(backend)
        if value is None:
            return 1 if self.has_agent(backend) else 0
        return int(value)


def _config_from_row(row: ExecutionNode) -> ExecutionNodeConfig:
    node_id = validate_node_id(row.node_id)
    identity = {
        "id": str(row.id),
        "node_id": node_id,
        "display_name": validate_text(row.display_name, label="节点显示名称", max_length=120, required=True),
        "description": validate_text(row.description or "", label="节点描述", max_length=500, required=False),
        "storage_strategy": validate_choice(row.storage_strategy, STORAGE_STRATEGIES, label="存储策略"),
        "status": validate_choice(row.status, NODE_STATUSES, label="节点状态"),
        "workspace_agent_url": validate_http_url(row.workspace_agent_url, "执行节点代理地址"),
        "workspace_agent_token": validate_secret_input(
            decrypt_secret(row.workspace_agent_token_encrypted or ""),
            required=True,
            label="执行节点代理令牌",
        ),
        "workspace_agent_timeout_seconds": validate_timeout(row.workspace_agent_timeout_seconds),
        "max_workspaces": validate_positive_int(row.max_workspaces, label="最大工作区数"),
        "max_concurrent_sessions": validate_positive_int(row.max_concurrent_sessions, label="最大并发会话数"),
        "data_root": validate_optional_text(row.data_root, label="数据根目录", max_length=500),
        "path_style": validate_optional_choice(row.path_style, PATH_STYLES, label="路径风格"),
        "revision": validate_positive_int(row.revision, label="配置版本"),
        "updated_by": row.updated_by,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
    }
    from app.workspace_node.agent_endpoints import (
        decrypt_agent_endpoints,
        validate_and_merge_agent_endpoints,
    )

    endpoints = validate_and_merge_agent_endpoints(
        decrypt_agent_endpoints(row.agent_endpoints_encrypted or ""),
    )
    raw_generations = row.agent_address_generations if isinstance(row.agent_address_generations, dict) else {}
    generations: dict[str, int] = {}
    for name in endpoints:
        generations[name] = validate_positive_int(raw_generations.get(name) or 1, label="地址代次")
    identity["agent_endpoints"] = endpoints
    identity["agent_address_generations"] = generations
    return ExecutionNodeConfig(**identity)


@lru_cache(maxsize=1)
def shared_ssl_context() -> ssl.SSLContext:
    """Share one verified default trust store across node HTTP clients."""
    return ssl.create_default_context()


def _client_key(config: ExecutionNodeConfig) -> tuple[str, str, str, float]:
    return (
        config.node_id,
        config.workspace_agent_url,
        config.workspace_agent_token,
        config.workspace_agent_timeout_seconds,
    )


def _build_client(config: ExecutionNodeConfig) -> httpx.Client:
    timeout = config.workspace_agent_timeout_seconds
    return httpx.Client(
        base_url=config.workspace_agent_url.rstrip("/") + "/",
        headers={"Authorization": "Bearer " + config.workspace_agent_token},
        timeout=httpx.Timeout(timeout, connect=min(timeout, 5.0)),
        trust_env=False,
        verify=shared_ssl_context(),
    )


class ExecutionNodeRegistry:
    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._nodes: dict[str, ExecutionNodeConfig] = {}
        self._clients: dict[tuple[str, str, str, float], httpx.Client] = {}

    def load_from_db(self, db) -> dict[str, ExecutionNodeConfig]:
        rows = db.query(ExecutionNode).order_by(ExecutionNode.node_id.asc()).all()
        configs: dict[str, ExecutionNodeConfig] = {}
        for row in rows:
            try:
                config = _config_from_row(row)
            except ExecutionNodeConfigError as exc:
                raise ExecutionNodeConfigError(f"执行节点配置无效：{exc}") from None
            if config.node_id in configs:
                raise ExecutionNodeConfigError(f"执行节点标识重复：{config.node_id}")
            configs[config.node_id] = config
        self._apply_snapshot(configs)
        return dict(configs)

    def reload(self, db) -> dict[str, ExecutionNodeConfig]:
        return self.load_from_db(db)

    def _apply_snapshot(self, configs: dict[str, ExecutionNodeConfig]) -> None:
        with self._lock:
            previous_clients = self._clients
            next_clients: dict[tuple[str, str, str, float], httpx.Client] = {}
            for config in configs.values():
                key = _client_key(config)
                client = previous_clients.get(key)
                if client is not None and not client.is_closed:
                    next_clients[key] = client
            self._nodes = dict(configs)
            self._clients = next_clients
        # Clients are built lazily by http_client(); retired or closed clients
        # are dropped here and may still finish in-flight streaming requests.
        # clear() closes the active set.

    def register(self, config: ExecutionNodeConfig) -> None:
        with self._lock:
            configs = dict(self._nodes)
            configs[config.node_id] = config
            self._apply_snapshot(configs)

    def unregister(self, node_id: str) -> None:
        with self._lock:
            configs = dict(self._nodes)
            configs.pop(str(node_id), None)
            self._apply_snapshot(configs)

    def bootstrap_from_env_if_empty(self, db) -> ExecutionNode | None:
        if db.query(ExecutionNode.id).first() is not None:
            return None
        url_raw = str(settings.WORKSPACE_AGENT_URL or "").strip()
        token_raw = settings.WORKSPACE_AGENT_TOKEN.get_secret_value() if settings.WORKSPACE_AGENT_TOKEN else ""
        if not url_raw:
            if token_raw.strip():
                raise ExecutionNodeConfigError(
                    "环境变量 WORKSPACE_AGENT_TOKEN 已配置但缺少 WORKSPACE_AGENT_URL，无法引导执行节点。"
                )
            return None
        node_id = validate_node_id(settings.WORKSPACE_NODE_ID)
        strategy = validate_choice(
            str(settings.WORKSPACE_STORAGE_STRATEGY or "").strip(),
            STORAGE_STRATEGIES,
            label="WORKSPACE_STORAGE_STRATEGY",
        )
        url = validate_http_url(url_raw, "WORKSPACE_AGENT_URL")
        token = validate_secret_input(token_raw, required=True, label="WORKSPACE_AGENT_TOKEN")
        endpoints: dict[str, dict[str, str]] = {}
        opencode_url_raw = str(settings.OPENCODE_SERVER_URL or "").strip()
        if opencode_url_raw:
            opencode_url = validate_http_url(opencode_url_raw, "OPENCODE_SERVER_URL")
            username = validate_text(
                settings.OPENCODE_SERVER_USERNAME or "opencode",
                label="OPENCODE_SERVER_USERNAME",
                max_length=120,
                required=True,
            )
            password = validate_secret_input(
                settings.OPENCODE_SERVER_PASSWORD or "",
                required=False,
                label="OPENCODE_SERVER_PASSWORD",
            )
            endpoints["opencode"] = {"url": opencode_url, "username": username, "password": password}
        dsh_url_raw = str(settings.DSH_SERVER_URL or "").strip()
        if dsh_url_raw:
            dsh_url = validate_http_url(dsh_url_raw, "DSH_SERVER_URL")
            browser_token = validate_secret_input(
                getattr(settings, "DSH_BROWSER_TOKEN", "") or "",
                required=False,
                label="DSH_BROWSER_TOKEN",
            )
            browser_cookie = validate_secret_input(
                getattr(settings, "DSH_BROWSER_COOKIE", "") or "",
                required=False,
                label="DSH_BROWSER_COOKIE",
            )
            endpoints["dsh"] = {
                "url": dsh_url,
                "browser_token": browser_token,
                "browser_cookie": browser_cookie,
            }
        from app.workspace_node.agent_endpoints import (
            encrypt_agent_endpoints,
            validate_and_merge_agent_endpoints,
        )

        endpoints = validate_and_merge_agent_endpoints(endpoints)
        timeout = validate_timeout(settings.WORKSPACE_AGENT_TIMEOUT_SECONDS)
        generations = dict.fromkeys(endpoints, 1)
        row = ExecutionNode(
            id=str(uuid.uuid4()),
            node_id=node_id,
            display_name=node_id,
            description="",
            storage_strategy=strategy,
            status="enabled",
            workspace_agent_url=url,
            workspace_agent_token_encrypted=encrypt_secret(token),
            workspace_agent_timeout_seconds=timeout,
            agent_endpoints_encrypted=encrypt_agent_endpoints(endpoints),
            agent_address_generations=generations,
            max_workspaces=50,
            max_concurrent_sessions=10,
            data_root=None,
            path_style=None,
            revision=1,
        )
        db.add(row)
        db.flush()
        return row

    def get(self, node_id: str) -> ExecutionNodeConfig | None:
        with self._lock:
            return self._nodes.get(str(node_id))

    def require(self, node_id: str) -> ExecutionNodeConfig:
        config = self.get(node_id)
        if config is None:
            raise ExecutionNodeError("执行节点不存在。", status_code=404, code="EXECUTION_NODE_NOT_FOUND")
        return config

    def list_all(self) -> list[ExecutionNodeConfig]:
        with self._lock:
            return [self._nodes[node_id] for node_id in sorted(self._nodes)]

    def has_nodes(self) -> bool:
        with self._lock:
            return bool(self._nodes)

    def http_client(self, node_id: str) -> httpx.Client:
        with self._lock:
            config = self._nodes.get(str(node_id))
            if config is None:
                raise ExecutionNodeError("执行节点不存在。", status_code=404, code="EXECUTION_NODE_NOT_FOUND")
            key = _client_key(config)
            client = self._clients.get(key)
            if client is None or client.is_closed:
                client = _build_client(config)
                self._clients[key] = client
            return client

    def update_identity_cache(self, node_id: str, data_root: str | None, path_style: str | None) -> None:
        with self._lock:
            config = self._nodes.get(str(node_id))
            if config is None:
                return
            if config.data_root == data_root and config.path_style == path_style:
                return
            self._nodes[config.node_id] = replace(config, data_root=data_root, path_style=path_style)

    def clear(self) -> None:
        with self._lock:
            clients = list(self._clients.values())
            self._nodes = {}
            self._clients = {}
        for client in clients:
            try:
                client.close()
            except Exception:
                pass


registry = ExecutionNodeRegistry()

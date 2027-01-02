"""Concurrent, isolated health probes and composite node heat calculation."""

from __future__ import annotations

import asyncio
import threading
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import Any, Literal

import httpx

from app.core.logging import get_logger
from app.core.offload import run_db_txn
from app.domains.system_config.models.execution_node import ExecutionNode
from app.workspace_node.registry import ExecutionNodeConfig, registry, shared_ssl_context

logger = get_logger(__name__, category="workspace_node")


@dataclass(frozen=True)
class AgentHealthStatus:
    ok: bool
    latency_ms: int | None = None
    error_code: str | None = None
    error: str | None = None
    version: str | None = None

    def as_public_dict(self) -> dict[str, Any]:
        return {
            "ok": self.ok,
            "latency_ms": self.latency_ms,
            "error_code": self.error_code,
            "error": self.error,
            "version": self.version,
        }


@dataclass(frozen=True)
class NodeHealthSnapshot:
    node_id: str
    health_status: Literal["healthy", "degraded", "unhealthy", "unknown"]
    workspace_agent_ok: bool
    workspace_agent_error_code: str | None = None
    workspace_agent_error: str | None = None
    agents: dict[str, AgentHealthStatus] = field(default_factory=dict)
    latency_ms: int | None = None
    identity: dict | None = None
    capacity: dict | None = None
    last_checked_at: str | None = None
    last_healthy_at: str | None = None
    consecutive_failures: int = 0

    def agent_ok(self, backend: str) -> bool:
        status = self.agents.get(backend)
        return bool(status and status.ok)

    def all_agents_ok(self) -> bool:
        return bool(self.agents) and all(status.ok for status in self.agents.values())

    def any_agent_ok(self) -> bool:
        return any(status.ok for status in self.agents.values())

    def is_healthy_for(self, backend: str | None = None) -> bool:
        if backend is None:
            return self.health_status == "healthy"
        return bool(self.workspace_agent_ok and self.agent_ok(backend))


def serialize_health_snapshot(snapshot: NodeHealthSnapshot) -> dict[str, Any]:
    return {
        "health_status": snapshot.health_status,
        "workspace_agent_ok": snapshot.workspace_agent_ok,
        "workspace_agent_error_code": snapshot.workspace_agent_error_code,
        "workspace_agent_error": snapshot.workspace_agent_error,
        "agents": {name: status.as_public_dict() for name, status in snapshot.agents.items()},
        "latency_ms": snapshot.latency_ms,
        "last_checked_at": snapshot.last_checked_at,
        "last_healthy_at": snapshot.last_healthy_at,
        "consecutive_failures": snapshot.consecutive_failures,
    }


def unknown_snapshot(node_id: str) -> NodeHealthSnapshot:
    return NodeHealthSnapshot(
        node_id=node_id,
        health_status="unknown",
        workspace_agent_ok=False,
        agents={},
    )


def _now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


def _elapsed_ms(started: float) -> int:
    return max(0, int(round((time.perf_counter() - started) * 1000)))


def _agent_failure(started: float, code: str, message: str) -> dict[str, Any]:
    return {
        "ok": False,
        "latency_ms": _elapsed_ms(started),
        "error_code": code,
        "error": message,
        "identity": None,
        "capacity": None,
    }


async def probe_workspace_agent(
    url: str,
    token: str,
    *,
    expected_node_id: str,
    expected_strategy: str,
    timeout: float = 4.0,
) -> dict[str, Any]:
    started = time.perf_counter()
    headers = {"Authorization": f"Bearer {token}"}
    request_timeout = httpx.Timeout(timeout, connect=min(timeout, 5.0))
    try:
        async with httpx.AsyncClient(
            timeout=request_timeout,
            trust_env=False,
            follow_redirects=False,
            verify=shared_ssl_context(),
        ) as client:
            response = await client.get(url.rstrip("/") + "/health", headers=headers)
    except httpx.TimeoutException:
        return _agent_failure(started, "WORKSPACE_AGENT_TIMEOUT", "工作区执行节点探测超时。")
    except httpx.TransportError:
        return _agent_failure(started, "WORKSPACE_AGENT_UNREACHABLE", "无法连接工作区执行节点。")
    except Exception:
        return _agent_failure(started, "WORKSPACE_AGENT_UNREACHABLE", "工作区执行节点探测失败。")
    if response.status_code == 401:
        return _agent_failure(started, "WORKSPACE_AGENT_AUTH_FAILED", "工作区执行节点鉴权失败。")
    if response.status_code != 200:
        return _agent_failure(
            started,
            "WORKSPACE_AGENT_HTTP_ERROR",
            f"工作区执行节点返回异常状态（HTTP {response.status_code}）。",
        )
    try:
        payload = response.json()
    except ValueError:
        payload = None
    if not isinstance(payload, dict):
        return _agent_failure(started, "WORKSPACE_AGENT_INVALID_RESPONSE", "工作区执行节点返回了无效响应。")
    if payload.get("node_id") != expected_node_id or payload.get("strategy") != expected_strategy:
        return _agent_failure(
            started,
            "WORKSPACE_AGENT_MISMATCH",
            "工作区执行节点标识或存储策略与配置不匹配。",
        )
    identity = {key: payload.get(key) for key in ("node_id", "strategy", "data_root", "path_style")}
    capacity = payload.get("capacity") if isinstance(payload.get("capacity"), dict) else None
    return {
        "ok": True,
        "latency_ms": _elapsed_ms(started),
        "error_code": None,
        "error": None,
        "identity": identity,
        "capacity": capacity,
    }


async def probe_opencode(
    url: str,
    username: str,
    password: str,
    *,
    timeout: float = 4.0,
) -> dict[str, Any]:
    from app.workspace_node.agent_endpoints import NODE_AGENT_SPECS

    return await NODE_AGENT_SPECS["opencode"].probe(
        {"url": url, "username": username, "password": password},
        timeout,
    )


def _failed_exception_result(result: BaseException, prefix: str) -> dict[str, Any]:
    return {
        "ok": False,
        "latency_ms": 0,
        "error_code": f"{prefix}_PROBE_FAILED",
        "error": "执行节点接口探测异常。",
        "identity": None,
        "capacity": None,
        "version": None,
    }


def _agent_status_from_result(result: Any) -> AgentHealthStatus:
    if not isinstance(result, dict):
        return AgentHealthStatus(ok=False, error_code="PROBE_FAILED", error="执行节点接口探测异常。")
    return AgentHealthStatus(
        ok=bool(result.get("ok")),
        latency_ms=result.get("latency_ms"),
        error_code=None if result.get("ok") else result.get("error_code"),
        error=None if result.get("ok") else result.get("error"),
        version=result.get("version"),
    )


async def probe_node_endpoints(
    node: ExecutionNodeConfig,
    *,
    timeout: float = 4.0,
    previous: NodeHealthSnapshot | None = None,
) -> NodeHealthSnapshot:
    from app.workspace_node.agent_endpoints import NODE_AGENT_SPECS

    started = time.perf_counter()
    configured = node.configured_backends()
    agent_probe = probe_workspace_agent(
        node.workspace_agent_url,
        node.workspace_agent_token,
        expected_node_id=node.node_id,
        expected_strategy=node.storage_strategy,
        timeout=timeout,
    )
    backend_probes = []
    for name in configured:
        endpoint = node.agent_endpoint(name) or {}
        spec = NODE_AGENT_SPECS.get(name)
        if spec is None:
            backend_probes.append(asyncio.sleep(0, result=_failed_exception_result(ValueError(name), name.upper())))
        else:
            backend_probes.append(spec.probe(endpoint, timeout))
    results = await asyncio.gather(agent_probe, *backend_probes, return_exceptions=True)
    for result in results:
        if isinstance(result, asyncio.CancelledError):
            raise result
    agent_result = results[0]
    if isinstance(agent_result, BaseException):
        agent_result = _failed_exception_result(agent_result, "WORKSPACE_AGENT")
    agents: dict[str, AgentHealthStatus] = {}
    for index, name in enumerate(configured):
        result = results[index + 1]
        if isinstance(result, BaseException):
            result = _failed_exception_result(result, name.upper())
        agents[name] = _agent_status_from_result(result)
    agent_ok = bool(agent_result.get("ok"))
    all_agents_ok = bool(agents) and all(item.ok for item in agents.values())
    any_agent_ok = any(item.ok for item in agents.values())
    if agent_ok and all_agents_ok:
        status: Literal["healthy", "degraded", "unhealthy"] = "healthy"
    elif agent_ok or any_agent_ok:
        status = "degraded"
    else:
        status = "unhealthy"
    now = _now_iso()
    if status == "healthy":
        last_healthy_at = now
        consecutive_failures = 0
    else:
        last_healthy_at = previous.last_healthy_at if previous else None
        consecutive_failures = (previous.consecutive_failures if previous else 0) + 1
    return NodeHealthSnapshot(
        node_id=node.node_id,
        health_status=status,
        workspace_agent_ok=agent_ok,
        workspace_agent_error_code=None if agent_ok else agent_result.get("error_code"),
        workspace_agent_error=None if agent_ok else agent_result.get("error"),
        agents=agents,
        latency_ms=_elapsed_ms(started),
        identity=agent_result.get("identity") if agent_ok else None,
        capacity=agent_result.get("capacity") if agent_ok else None,
        last_checked_at=now,
        last_healthy_at=last_healthy_at,
        consecutive_failures=consecutive_failures,
    )


def capacity_disk_used_ratio(capacity: dict | None) -> float | None:
    if not isinstance(capacity, dict):
        return None
    total = capacity.get("total")
    used = capacity.get("used")
    free = capacity.get("free")
    if isinstance(total, bool) or not isinstance(total, (int, float)) or total <= 0:
        return None
    if isinstance(used, bool) or not isinstance(used, (int, float)):
        if isinstance(free, bool) or not isinstance(free, (int, float)):
            return None
        used = total - free
    return max(0.0, min(1.0, float(used) / float(total)))


def _safe_ratio(value: int | float, capacity: int | float) -> float:
    if not capacity or capacity <= 0:
        return 0.0
    return max(0.0, float(value) / float(capacity))


def compute_node_heat(
    workspace_count: int,
    pending_workspace_count: int,
    max_workspaces: int,
    active_sessions: int,
    max_concurrent_sessions: int,
    disk_used_ratio: float | None = None,
    hot_task_count: int = 0,
) -> dict[str, Any]:
    workspace_usage_ratio = _safe_ratio(workspace_count + pending_workspace_count, max_workspaces)
    session_usage_ratio = _safe_ratio(active_sessions, max_concurrent_sessions)
    hot_ratio = _safe_ratio(hot_task_count, max_concurrent_sessions)
    effective_sessions = min(1.0, session_usage_ratio + 0.5 * hot_ratio)
    disk_ratio = None if disk_used_ratio is None else max(0.0, min(1.0, float(disk_used_ratio)))
    disk_component = 0.5 if disk_ratio is None else disk_ratio
    raw_score = 45.0 * min(1.0, workspace_usage_ratio) + 35.0 * effective_sessions + 20.0 * disk_component
    heat_score = max(0, min(100, int(round(raw_score))))
    peak = max(workspace_usage_ratio, session_usage_ratio, disk_ratio if disk_ratio is not None else 0.0)
    if peak >= 0.90:
        heat_score = max(heat_score, 85)
    elif peak >= 0.75:
        heat_score = max(heat_score, 70)
    if heat_score >= 85:
        heat_level = "critical"
    elif heat_score >= 70:
        heat_level = "high"
    elif heat_score >= 40:
        heat_level = "medium"
    else:
        heat_level = "low"
    return {
        "heat_score": heat_score,
        "heat_level": heat_level,
        "workspace_usage_ratio": round(workspace_usage_ratio, 4),
        "session_usage_ratio": round(session_usage_ratio, 4),
        "disk_used_ratio": None if disk_ratio is None else round(disk_ratio, 4),
        "hot_task_count": int(hot_task_count),
    }


class NodeHealthMonitor:
    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._snapshots: dict[str, NodeHealthSnapshot] = {}

    def get(self, node_id: str) -> NodeHealthSnapshot:
        with self._lock:
            snapshot = self._snapshots.get(str(node_id))
        return snapshot if snapshot is not None else unknown_snapshot(str(node_id))

    def all_snapshots(self) -> dict[str, NodeHealthSnapshot]:
        with self._lock:
            return dict(self._snapshots)

    def record_snapshot(self, snapshot: NodeHealthSnapshot) -> None:
        with self._lock:
            self._snapshots[snapshot.node_id] = snapshot

    async def _persist_identity(self, node_id: str, data_root: str, path_style: str) -> None:
        def update(db) -> bool:
            row = db.query(ExecutionNode).filter(ExecutionNode.node_id == node_id).first()
            if row is None:
                return False
            if row.data_root == data_root and row.path_style == path_style:
                return True
            row.data_root = data_root
            row.path_style = path_style
            db.flush()
            return True

        try:
            updated = await run_db_txn(update)
        except Exception as exc:
            logger.warning("Execution node {} identity persistence failed: {}", node_id, type(exc).__name__)
            return
        if updated:
            registry.update_identity_cache(node_id, data_root, path_style)

    async def probe_node(
        self,
        node_cfg: ExecutionNodeConfig,
        *,
        persist_identity: bool = True,
        timeout: float = 4.0,
    ) -> NodeHealthSnapshot:
        previous = self.get(node_cfg.node_id)
        snapshot = await probe_node_endpoints(node_cfg, timeout=timeout, previous=previous)
        self.record_snapshot(snapshot)
        if snapshot.health_status != "healthy":
            logger.warning(
                "Execution node {} is {}: workspace_agent={} agents={}",
                node_cfg.node_id,
                snapshot.health_status,
                snapshot.workspace_agent_error_code or "ok",
                {name: status.error_code or "ok" for name, status in snapshot.agents.items()},
            )
        if persist_identity and snapshot.workspace_agent_ok and isinstance(snapshot.identity, dict):
            data_root = snapshot.identity.get("data_root")
            path_style = snapshot.identity.get("path_style")
            current = registry.get(node_cfg.node_id)
            if (
                current is not None
                and isinstance(data_root, str)
                and data_root
                and isinstance(path_style, str)
                and path_style
                and (current.data_root != data_root or current.path_style != path_style)
            ):
                await self._persist_identity(node_cfg.node_id, data_root, path_style)
        return snapshot

    def _record_exception(self, node_id: str, error: BaseException) -> NodeHealthSnapshot:
        previous = self.get(node_id)
        now = _now_iso()
        config = registry.get(node_id)
        agents = {
            name: AgentHealthStatus(ok=False, error_code="PROBE_FAILED", error="执行节点健康探测异常。")
            for name in (config.configured_backends() if config is not None else ())
        }
        snapshot = NodeHealthSnapshot(
            node_id=node_id,
            health_status="unhealthy",
            workspace_agent_ok=False,
            workspace_agent_error_code="PROBE_FAILED",
            workspace_agent_error="执行节点健康探测异常。",
            agents=agents,
            latency_ms=None,
            identity=None,
            capacity=None,
            last_checked_at=now,
            last_healthy_at=previous.last_healthy_at,
            consecutive_failures=previous.consecutive_failures + 1,
        )
        self.record_snapshot(snapshot)
        logger.warning("Execution node {} health probe failed: {}", node_id, type(error).__name__)
        return snapshot

    async def probe_all_nodes(self, *, timeout: float = 4.0) -> dict[str, NodeHealthSnapshot]:
        nodes = registry.list_all()
        results = await asyncio.gather(
            *(self.probe_node(node, timeout=timeout) for node in nodes),
            return_exceptions=True,
        )
        snapshots: dict[str, NodeHealthSnapshot] = {}
        for node, result in zip(nodes, results, strict=True):
            if isinstance(result, asyncio.CancelledError):
                raise result
            if isinstance(result, BaseException):
                snapshots[node.node_id] = self._record_exception(node.node_id, result)
            else:
                snapshots[node.node_id] = result
        return snapshots

    async def ensure_checked(self, nodes, *, timeout: float = 2.5) -> dict[str, NodeHealthSnapshot]:
        pending: list[ExecutionNodeConfig] = []
        for node in nodes:
            config = registry.require(node) if isinstance(node, str) else node
            if self.get(config.node_id).health_status == "unknown":
                pending.append(config)
        if not pending:
            return {}
        results = await asyncio.gather(
            *(self.probe_node(config, timeout=timeout) for config in pending),
            return_exceptions=True,
        )
        snapshots: dict[str, NodeHealthSnapshot] = {}
        for config, result in zip(pending, results, strict=True):
            if isinstance(result, asyncio.CancelledError):
                raise result
            if isinstance(result, BaseException):
                snapshots[config.node_id] = self._record_exception(config.node_id, result)
            else:
                snapshots[config.node_id] = result
        return snapshots

    def remove(self, node_id: str) -> None:
        with self._lock:
            self._snapshots.pop(str(node_id), None)

    def clear(self) -> None:
        with self._lock:
            self._snapshots = {}

    async def run_worker(self, interval_seconds: float = 20.0) -> None:
        while True:
            try:
                await self.probe_all_nodes(timeout=4.0)
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                logger.warning("Execution node health worker iteration failed: {}", type(exc).__name__)
            await asyncio.sleep(interval_seconds)


health_monitor = NodeHealthMonitor()

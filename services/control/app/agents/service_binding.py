"""Routing for server Agent attempts and their native sessions."""

import json
import ntpath
import posixpath
from dataclasses import dataclass, field

from app.agents.errors import AgentConfigurationError
from app.agents.registry import backend_config_kwargs, create_agent_backend, is_node_hosted_backend
from app.domains.system_config.models.feature_config import FeatureConfig
from app.domains.system_config.services import feature_config_service as configs

OLD_SERVICE_UNKNOWN = "OLD_AGENT_SERVICE_UNKNOWN"
OLD_SERVICE_MESSAGE = "旧服务不可达，执行结果未知"
EXECUTION_NODE_DISABLED = "EXECUTION_NODE_DISABLED"
EXECUTION_NODE_DISABLED_MESSAGE = "工作区所属执行节点已禁用，无法发起新的 Agent 会话"


@dataclass(frozen=True)
class AgentService:
    name: str
    generation: int
    kwargs: dict = field(repr=False)
    node_id: str | None = None

    def adapter(self):
        return create_agent_backend(self.name, **self.kwargs)

    def persist(self) -> dict:
        return {
            "backend": self.name,
            "generation": self.generation,
            "node_id": self.node_id,
            "connection": configs.cipher().encrypt(json.dumps(self.kwargs).encode()).decode(),
        }

    @classmethod
    def restore(cls, binding):
        kwargs = json.loads(configs.cipher().decrypt(binding["connection"].encode()))
        return cls(binding["backend"], binding["generation"], kwargs, binding.get("node_id"))


def _clean_node_id(value) -> str | None:
    if isinstance(value, str):
        cleaned = value.strip()
        return cleaned or None
    return None


def _host_node_id(host) -> str | None:
    if isinstance(host, dict):
        return _clean_node_id(host.get("node_id"))
    return None


def resolve_execution_node_id(db, *, task_id=None, workspace_id=None, node_id=None) -> str | None:
    """Resolve one task/workspace ownership node without falling back to global config."""
    if explicit := _clean_node_id(node_id):
        return explicit
    from app.domains.auth.models.user import Workspace
    from app.domains.task.models.task import Task

    task = db.get(Task, task_id) if task_id else None
    if task is not None:
        if getattr(task, "execution_location", "SERVER") == "LOCAL":
            return None
        metadata = task.task_meta_json if isinstance(task.task_meta_json, dict) else {}
        if resolved := _host_node_id(metadata.get("workspace_host")):
            return resolved
        workspace_id = workspace_id or getattr(task, "workspace_id", None)
    if workspace_id:
        workspace = db.get(Workspace, workspace_id)
        if workspace is not None:
            return _host_node_id(workspace.workspace_host)
    return None


def managed_target_without_node(db, *, task_id=None, workspace_id=None) -> bool:
    """Whether a non-local task/workspace target exists but lacks node ownership."""
    from app.domains.auth.models.user import Workspace
    from app.domains.task.models.task import Task

    task = db.get(Task, task_id) if task_id else None
    if task is not None:
        if getattr(task, "execution_location", "SERVER") == "LOCAL":
            return False
        workspace_id = workspace_id or getattr(task, "workspace_id", None)
    if not workspace_id:
        return False
    workspace = db.get(Workspace, workspace_id)
    return workspace is not None and _host_node_id(workspace.workspace_host) is None


def _execution_node_row(db, node_id: str, *, lock: bool = False):
    from app.domains.system_config.models.execution_node import ExecutionNode

    query = db.query(ExecutionNode).filter(ExecutionNode.node_id == node_id).order_by(ExecutionNode.node_id.asc())
    if lock:
        query = query.populate_existing().with_for_update(read=True)
    return query.first()


def _node_agent_service(row, name: str) -> AgentService:
    from app.agents.registry import node_hosted_backends
    from app.workspace_node.endpoint_store import decrypt_agent_endpoints

    endpoints = decrypt_agent_endpoints(row.agent_endpoints_encrypted or "")
    endpoint = endpoints.get(name)
    registration = node_hosted_backends().get(name)
    if not isinstance(endpoint, dict) or registration is None:
        raise AgentConfigurationError(f"执行节点 {row.node_id} 未配置 {name} Agent 后端。")
    generations = row.agent_address_generations if isinstance(row.agent_address_generations, dict) else {}
    generation = int(generations.get(name) or 1)
    return AgentService(name, generation, registration.to_adapter_kwargs(endpoint), node_id=row.node_id)


def configured_service(
    db,
    name: str,
    *,
    workspace_id=None,
    task_id=None,
    node_id=None,
    lock=False,
) -> AgentService:
    if is_node_hosted_backend(name):
        from app.workspace_node.registry import registry as node_registry

        resolved = resolve_execution_node_id(db, task_id=task_id, workspace_id=workspace_id, node_id=node_id)
        if resolved:
            row = _execution_node_row(db, resolved, lock=lock)
            if row is None:
                raise AgentConfigurationError(f"执行节点 {resolved} 不存在或已移除。")
            return _node_agent_service(row, name)
        if node_registry.has_nodes() and managed_target_without_node(db, task_id=task_id, workspace_id=workspace_id):
            raise AgentConfigurationError("工作区缺少执行节点归属信息，无法路由 Agent 会话。")
    # Read the committed configuration even if this worker's hot-reload is lagging.
    row = (
        db.query(FeatureConfig).filter_by(feature="agent").populate_existing().with_for_update(read=True).first()
        if lock
        else db.get(FeatureConfig, "agent")
    )
    values = configs.effective("agent", configs.decrypt(row))
    generation = _address_generation(row, name)
    return AgentService(name, generation, backend_config_kwargs(name, values))


def _address_generation(row, name):
    return (row.agent_address_generations or {}).get(name, 0) if row else 0


def agent_address_generation(db, name: str, *, node_id: str | None = None) -> int:
    if is_node_hosted_backend(name) and node_id:
        from app.domains.system_config.models.execution_node import ExecutionNode

        row = (
            db.query(ExecutionNode.agent_address_generations)
            .filter(ExecutionNode.node_id == node_id)
            .order_by(ExecutionNode.node_id.asc())
            .first()
        )
        generations = row[0] if row and isinstance(row[0], dict) else {}
        return int(generations.get(name) or 0)
    return _address_generation(db.get(FeatureConfig, "agent"), name)


def _task_backend_name(db, task, *, workspace_id=None, backend=None) -> str:
    from app.agents.selection import default_backend_name, normalize_backend_name, resolve_workspace_backend

    if backend is not None:
        return normalize_backend_name(backend) or str(backend).strip()
    if task is not None:
        own = normalize_backend_name(getattr(task, "agent_backend", None))
        if own:
            return own
        workspace_id = workspace_id or getattr(task, "workspace_id", None)
    if workspace_id:
        return resolve_workspace_backend(db, workspace_id)
    return default_backend_name()


def _node_status(db, node_id: str) -> str | None:
    from app.domains.system_config.models.execution_node import ExecutionNode

    row = (
        db.query(ExecutionNode.status)
        .filter(ExecutionNode.node_id == node_id)
        .order_by(ExecutionNode.node_id.asc())
        .first()
    )
    if row is not None:
        return str(getattr(row[0], "value", row[0]))
    from app.workspace_node.registry import registry as node_registry

    config = node_registry.get(node_id)
    return config.status if config is not None else None


def node_disabled_for_agent(
    db,
    *,
    task=None,
    task_id=None,
    workspace_id=None,
    backend=None,
) -> tuple[bool, str | None]:
    """Whether a new server Agent session for this non-local target is blocked."""
    from app.domains.task.models.task import Task

    if task is None and task_id:
        task = db.get(Task, task_id)
    if task is not None:
        if getattr(task, "execution_location", "SERVER") == "LOCAL":
            return False, None
        workspace_id = workspace_id or getattr(task, "workspace_id", None)
    name = _task_backend_name(db, task, workspace_id=workspace_id, backend=backend)
    if not is_node_hosted_backend(name):
        return False, None
    resolved = resolve_execution_node_id(
        db,
        task_id=getattr(task, "id", None) if task is not None else task_id,
        workspace_id=workspace_id,
    )
    if not resolved:
        return False, None
    return _node_status(db, resolved) == "disabled", resolved


def node_disabled_for_opencode(
    db,
    *,
    task=None,
    task_id=None,
    workspace_id=None,
    backend=None,
) -> tuple[bool, str | None]:
    return node_disabled_for_agent(
        db,
        task=task,
        task_id=task_id,
        workspace_id=workspace_id,
        backend=backend,
    )


def opencode_node_disabled(db, *, task=None, task_id=None, workspace_id=None, backend=None) -> bool:
    return node_disabled_for_agent(
        db,
        task=task,
        task_id=task_id,
        workspace_id=workspace_id,
        backend=backend,
    )[0]


def agent_node_disabled(db, *, task=None, task_id=None, workspace_id=None, backend=None) -> bool:
    return opencode_node_disabled(
        db,
        task=task,
        task_id=task_id,
        workspace_id=workspace_id,
        backend=backend,
    )


def same_directory(actual: str, expected: str) -> bool:
    if not actual or not expected:
        return False
    if ntpath.splitdrive(expected)[0]:
        return ntpath.normcase(ntpath.normpath(actual)) == ntpath.normcase(ntpath.normpath(expected))
    return posixpath.normpath(actual) == posixpath.normpath(expected)


async def matches_native_session(backend, identity, session_id):
    native = await backend.native_session(session_id)
    return bool(
        native
        and native.get("readable", True)
        and identity.get("id") == session_id
        and same_directory(native.get("directory"), identity.get("directory"))
        and (identity.get("created") is None or native.get("created") == identity["created"])
    )

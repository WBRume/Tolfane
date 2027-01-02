"""One Agent registration drives execution, discovery and configuration."""

from __future__ import annotations

import os
from collections.abc import Callable
from typing import Any, Literal

from pydantic import SecretStr

from app.agents.contract import EXECUTION_KIND_REMOTE_SESSION, AgentBackend
from app.agents.errors import AgentConfigurationError
from app.agents.registration import AgentSetting, BackendRegistration, EndpointFieldSchema

AGENT_BACKENDS: dict[str, BackendRegistration] = {}
_builtins_loaded = False


def _validate_node_hosted_entry(name: str, backend_cls: type[AgentBackend], settings, endpoint_fields) -> None:
    if backend_cls.capabilities.execution_kind != EXECUTION_KIND_REMOTE_SESSION:
        raise AgentConfigurationError(f"{name} node_hosted backend must declare REMOTE_SESSION execution kind")
    if settings:
        raise AgentConfigurationError(f"{name} node_hosted backend must not declare global settings")
    if not endpoint_fields:
        raise AgentConfigurationError(f"{name} node_hosted backend must declare endpoint fields")
    keys = [schema.key for schema in endpoint_fields]
    if len(set(keys)) != len(keys) or any(not key for key in keys):
        raise AgentConfigurationError(f"{name} endpoint field keys must be unique and non-empty")
    parameters = [schema.parameter for schema in endpoint_fields]
    if len(set(parameters)) != len(parameters) or any(not parameter for parameter in parameters):
        raise AgentConfigurationError(f"{name} endpoint parameter bindings must be unique and non-empty")
    for schema in endpoint_fields:
        if schema.kind not in {"url", "text", "secret"}:
            raise AgentConfigurationError(f"{name} endpoint field kind is unsupported: {schema.kind!r}")
        if schema.kind != "secret" and schema.clearable:
            raise AgentConfigurationError(f"{name} endpoint field clearable requires secret kind")
    if not any(schema.kind == "url" and schema.address_key for schema in endpoint_fields):
        raise AgentConfigurationError(f"{name} node_hosted backend requires a url endpoint field marked address_key")
    envs = [schema.env for schema in endpoint_fields if schema.env]
    if len(set(envs)) != len(envs):
        raise AgentConfigurationError(f"{name} endpoint environment keys must be unique")


def register_backend(
    name: str,
    backend_cls: type[AgentBackend],
    *,
    label: str | None = None,
    short_label: str = "",
    description: str = "",
    selectable: bool = True,
    node_hosted: bool = False,
    settings: tuple[AgentSetting, ...] = (),
    endpoint_fields: tuple[EndpointFieldSchema, ...] = (),
    runtime_kwargs: dict[str, Any] | None = None,
    runtime_factory: Callable[[], Any] | None = None,
    probe_scope: Literal["connection", "binary", "simulation"] = "connection",
    model_format: Literal["opaque", "provider/model"] = "opaque",
    status: Literal["active", "pending", "deprecated"] | None = None,
) -> None:
    """Register an adapter and its configuration once, before serving requests."""
    if not name or name != name.strip() or backend_cls.name != name:
        raise AgentConfigurationError("Agent registration name must match the adapter name")
    if backend_cls.capabilities.supports_tool_binding and backend_cls.bind_tools is AgentBackend.bind_tools:
        raise AgentConfigurationError(f"{name} must implement bind_tools()")
    endpoint_fields = tuple(endpoint_fields)
    if node_hosted:
        _validate_node_hosted_entry(name, backend_cls, settings, endpoint_fields)
    entry = BackendRegistration(
        backend_cls=backend_cls,
        label=label or name,
        short_label=short_label,
        description=description,
        selectable=selectable,
        node_hosted=node_hosted,
        settings=settings,
        endpoint_fields=endpoint_fields,
        runtime_kwargs=dict(runtime_kwargs or {}),
        runtime_factory=runtime_factory,
        probe_scope=probe_scope,
        model_format=model_format,
        status=status,
    )
    if name in AGENT_BACKENDS:
        if AGENT_BACKENDS[name] == entry:
            return
        raise AgentConfigurationError(f"Agent backend already registered: {name}")
    fields = [
        setting.field for item in (*AGENT_BACKENDS.values(), entry) if not item.node_hosted for setting in item.settings
    ]
    if len({field.key for field in fields}) != len(fields) or any(field.key == "backend" for field in fields):
        raise AgentConfigurationError("Agent configuration field keys must be unique")
    if len({field.env for field in fields}) != len(fields) or any(field.env == "AGENT_BACKEND" for field in fields):
        raise AgentConfigurationError("Agent configuration environment keys must be unique")
    if len({setting.parameter for setting in entry.settings}) != len(entry.settings):
        raise AgentConfigurationError("Agent constructor parameter bindings must be unique")
    endpoint_envs = [
        schema.env
        for item in (*AGENT_BACKENDS.values(), entry)
        if item.node_hosted
        for schema in item.endpoint_fields
        if schema.env
    ]
    if len(set(endpoint_envs)) != len(endpoint_envs):
        raise AgentConfigurationError("Node-hosted Agent endpoint environment keys must be unique")
    AGENT_BACKENDS[name] = entry


def registered_backends() -> dict[str, BackendRegistration]:
    global _builtins_loaded
    if not _builtins_loaded:
        from app.agents.adapters import register_all

        register_all()
        _builtins_loaded = True
    return dict(AGENT_BACKENDS)


def node_hosted_backends() -> dict[str, BackendRegistration]:
    return {name: entry for name, entry in registered_backends().items() if entry.node_hosted}


def node_hosted_backend_names() -> tuple[str, ...]:
    return tuple(node_hosted_backends())


def is_node_hosted_backend(name: str | None) -> bool:
    return bool(name) and name in node_hosted_backends()


def node_hosted_agent_schemas() -> list[dict[str, Any]]:
    return [entry.as_node_agent_schema() for entry in node_hosted_backends().values()]


def backend_registration(name: str) -> BackendRegistration:
    entry = registered_backends().get(name)
    if entry is None:
        raise AgentConfigurationError(f"Unknown agent backend: {name!r}")
    return entry


def _string_value(value: Any) -> str:
    if isinstance(value, SecretStr):
        value = value.get_secret_value()
    if value is None:
        return ""
    return value if isinstance(value, str) else str(value)


def _endpoint_environment_value(field: EndpointFieldSchema) -> str:
    if not field.env:
        return field.default
    from app.config import settings
    from app.core.feature_settings import feature_settings

    if feature_settings.has_override(field.env):
        return _string_value(getattr(feature_settings, field.env))
    try:
        value = getattr(settings, field.env)
    except AttributeError:
        value = None
    if value is not None:
        text = _string_value(value)
        if text:
            return text
    text = os.environ.get(field.env, "")
    return text or field.default


def backend_config_kwargs(name: str, values: dict | None = None) -> dict[str, Any]:
    """Resolve saved runtime values, or an isolated configuration draft for probes."""
    from app.core.feature_settings import feature_settings

    entry = backend_registration(name)
    if entry.node_hosted:
        kwargs: dict[str, Any] = {}
        for schema in entry.endpoint_fields:
            value = values.get(schema.key) if isinstance(values, dict) and schema.key in values else None
            if value is None:
                kwargs[schema.parameter] = _endpoint_environment_value(schema)
            else:
                kwargs[schema.parameter] = _string_value(value)
        return kwargs
    kwargs = {}
    for setting in entry.settings:
        field = setting.field
        if values is not None:
            value = values[field.key] if field.key in values else field.default()
        elif feature_settings.has_override(field.env):
            value = getattr(feature_settings, field.env)
        else:
            value = field.default()
        kwargs[setting.parameter] = value
    return kwargs


def create_agent_backend(name: str, **kwargs: Any) -> AgentBackend:
    return backend_registration(name).backend_cls(**kwargs)


def get_agent_backend(name: str | None = None, **kwargs: Any) -> AgentBackend:
    from app.core.feature_settings import feature_settings

    name = name or feature_settings.AGENT_BACKEND or "opencode"
    return create_agent_backend(name, **(backend_config_kwargs(name) | kwargs))


def create_runtime_backend(name: str):
    entry = backend_registration(name)
    if entry.runtime_factory:
        return entry.runtime_factory()
    return get_agent_backend(name, **entry.runtime_kwargs)


def selectable_backend_names() -> tuple[str, ...]:
    return tuple(name for name, entry in registered_backends().items() if entry.selectable)

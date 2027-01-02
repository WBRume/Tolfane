"""Metadata shared by construction, settings, model selection and discovery."""

from collections.abc import Callable
from dataclasses import dataclass, field, replace
from typing import Any, Literal

from pydantic import SecretStr

from app.agents.contract import AgentBackend
from app.domains.system_config.services.config_fields import ConfigField


@dataclass(frozen=True)
class AgentSetting:
    parameter: str
    field: ConfigField


@dataclass(frozen=True)
class EndpointFieldSchema:
    key: str
    parameter: str
    label: str
    kind: Literal["url", "text", "secret"] = "text"
    required: bool = False
    default: str = ""
    max_length: int = 4096
    placeholder: str = ""
    hint: str = ""
    env: str = ""
    clearable: bool = False
    address_key: bool = False
    full_width: bool = False

    def as_public_dict(self) -> dict[str, Any]:
        return {
            "key": self.key,
            "label": self.label,
            "kind": self.kind,
            "required": self.required,
            "default": self.default,
            "max_length": self.max_length,
            "placeholder": self.placeholder,
            "hint": self.hint,
            "clearable": self.clearable,
            "address_key": self.address_key,
            "full_width": self.full_width,
        }


@dataclass(frozen=True)
class BackendRegistration:
    backend_cls: type[AgentBackend]
    label: str
    short_label: str = ""
    description: str = ""
    selectable: bool = True
    node_hosted: bool = False
    settings: tuple[AgentSetting, ...] = ()
    endpoint_fields: tuple[EndpointFieldSchema, ...] = ()
    runtime_kwargs: dict[str, Any] = field(default_factory=dict)
    runtime_factory: Callable[[], Any] | None = None
    probe_scope: Literal["connection", "binary", "simulation"] = "connection"
    model_format: Literal["opaque", "provider/model"] = "opaque"
    status: Literal["active", "pending", "deprecated"] | None = None

    @property
    def display_short_label(self) -> str:
        return self.short_label or self.label

    def to_adapter_kwargs(self, endpoint: dict[str, str]) -> dict[str, Any]:
        endpoint = endpoint if isinstance(endpoint, dict) else {}
        kwargs: dict[str, Any] = {}
        for schema in self.endpoint_fields:
            value = endpoint.get(schema.key, schema.default)
            if value is None:
                value = schema.default
            if isinstance(value, SecretStr):
                value = value.get_secret_value()
            kwargs[schema.parameter] = value if isinstance(value, str) else str(value)
        return kwargs

    def as_node_agent_schema(self) -> dict[str, Any]:
        return {
            "name": self.backend_cls.name,
            "label": self.label,
            "short_label": self.display_short_label,
            "description": self.description,
            "status": self.status,
            "fields": [schema.as_public_dict() for schema in self.endpoint_fields],
        }


def agent_config_fields() -> tuple[ConfigField, ...]:
    from .registry import registered_backends

    registrations = registered_backends()
    return (
        ConfigField(
            "backend",
            "默认 Agent 后端",
            "AGENT_BACKEND",
            "select",
            tuple(registrations),
            option_labels=tuple((name, entry.label) for name, entry in registrations.items()),
            hint=(
                "作用：新会话默认使用的 Agent 引擎（默认推荐 OpenCode v2.x，DSH 支持多节点 Web Host 接入）。"
                "前提：已在下方执行节点池中启用对应引擎且节点健康；工作区可按需覆盖。Claude Code CLI 已废弃。"
            ),
        ),
        *(
            setting.field
            if any(key == "backend" for key, _ in setting.field.visible_when)
            else replace(setting.field, visible_when=(("backend", (name,)), *setting.field.visible_when))
            for name, entry in registrations.items()
            if not entry.node_hosted
            for setting in entry.settings
        ),
    )

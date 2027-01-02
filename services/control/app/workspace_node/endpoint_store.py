"""Schema-driven storage and validation for node-hosted Agent endpoints.

The registry of node-hosted backends owns every field contract.  This module
only interprets that metadata, so execution node storage, masking and probing
never branch on concrete Agent names.
"""

from __future__ import annotations

import asyncio
import json
import os
import time
from typing import Any

from app.agents.contract import AgentProbeResult

SECRET_MASK = "********"


def _config_error(message: str):
    from app.workspace_node.registry import ExecutionNodeConfigError

    return ExecutionNodeConfigError(message)


def _node_hosted_backends():
    from app.agents.registry import node_hosted_backends

    return node_hosted_backends()


def _validate_url_field(schema, raw_entry: dict[str, Any], existing: dict[str, str], validate_http_url) -> str:
    raw_value = raw_entry.get(schema.key)
    if not schema.required and raw_value in (None, ""):
        preserved = existing.get(schema.key, schema.default)
        return validate_http_url(preserved, schema.label) if preserved else ""
    return validate_http_url(raw_value, schema.label)


def _validate_text_field(schema, raw_entry: dict[str, Any], existing: dict[str, str], validate_text) -> str:
    if schema.key in raw_entry:
        raw_value = raw_entry.get(schema.key)
    elif schema.key in existing:
        raw_value = existing.get(schema.key)
    else:
        raw_value = schema.default
    return validate_text(
        raw_value,
        label=schema.label,
        max_length=schema.max_length,
        required=schema.required,
    )


def _validate_secret_field(schema, raw_entry: dict[str, Any], existing: dict[str, str], validate_secret_input) -> str:
    clear_key = f"clear_{schema.key}"
    clear = raw_entry.get(clear_key, False) if schema.clearable else False
    if schema.clearable and not isinstance(clear, bool):
        raise _config_error(f"{clear_key} 必须是布尔值。")
    value = raw_entry.get(schema.key)
    if value is not None and not isinstance(value, str):
        raise _config_error(f"{schema.label}必须是字符串。")
    if clear:
        if value not in (None, ""):
            raise _config_error(f"不能同时清空并设置 {schema.label}。")
        return validate_secret_input("", required=schema.required, label=schema.label)
    if value not in (None, ""):
        return validate_secret_input(value, required=schema.required, label=schema.label)
    if schema.key in existing:
        secret = existing.get(schema.key) or ""
    else:
        secret = schema.default
    if schema.required:
        secret = validate_secret_input(secret, required=True, label=schema.label)
    return secret


def _validate_entry(registration, raw_entry: dict[str, Any], existing: dict[str, str] | None) -> dict[str, str]:
    from app.workspace_node.registry import validate_http_url, validate_secret_input, validate_text

    allowed = set()
    for schema in registration.endpoint_fields:
        allowed.add(schema.key)
        if schema.kind == "secret" and schema.clearable:
            allowed.add(f"clear_{schema.key}")
    allowed.add("enabled")
    unknown = sorted(set(raw_entry) - allowed)
    if unknown:
        raise _config_error(registration.label + " 配置包含不支持的字段：" + "、".join(unknown))
    existing = existing if isinstance(existing, dict) else {}
    merged: dict[str, str] = {}
    for schema in registration.endpoint_fields:
        if schema.kind == "url":
            merged[schema.key] = _validate_url_field(schema, raw_entry, existing, validate_http_url)
        elif schema.kind == "text":
            merged[schema.key] = _validate_text_field(schema, raw_entry, existing, validate_text)
        else:
            merged[schema.key] = _validate_secret_field(schema, raw_entry, existing, validate_secret_input)
    return merged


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
    registrations = _node_hosted_backends()
    merged: dict[str, dict[str, str]] = {}
    for name, raw_entry in raw_endpoints.items():
        if not isinstance(name, str) or name not in registrations:
            raise _config_error(f"不支持的 Agent 后端：{name}。")
        if raw_entry is None or raw_entry is False:
            continue
        if not isinstance(raw_entry, dict):
            raise _config_error(f"{registrations[name].label} 配置必须是对象。")
        enabled = raw_entry.get("enabled", True)
        if not isinstance(enabled, bool):
            raise _config_error("Agent 配置的 enabled 字段必须是布尔值。")
        if not enabled:
            continue
        existing_entry = existing.get(name)
        merged[name] = _validate_entry(
            registrations[name],
            raw_entry,
            existing_entry if isinstance(existing_entry, dict) else None,
        )
    result = {name: merged[name] for name in registrations if name in merged}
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
    for name, registration in _node_hosted_backends().items():
        endpoint = endpoints.get(name)
        if not isinstance(endpoint, dict):
            continue
        from app.workspace_node.registry import sanitize_url

        generation = int(generations.get(name) or 1)
        public: dict[str, Any] = {}
        for schema in registration.endpoint_fields:
            value = endpoint.get(schema.key, schema.default)
            if value is None:
                value = schema.default
            if schema.kind == "secret":
                has_value = bool(value)
                public[f"has_{schema.key}"] = has_value
                public[f"{schema.key}_masked"] = SECRET_MASK if has_value else ""
            elif schema.kind == "url":
                public[schema.key] = sanitize_url(value)
            else:
                public[schema.key] = value if isinstance(value, str) else str(value)
        public["address_generation"] = generation
        result[name] = public
    return result


def _address_value(schema, value: Any) -> str:
    text = str(value or "").strip()
    if schema.kind == "url":
        return text.rstrip("/")
    return text


def compute_next_generations(
    existing_endpoints: dict[str, dict[str, str]] | None,
    new_endpoints: dict[str, dict[str, str]] | None,
    existing_generations: dict[str, int] | None,
) -> dict[str, int]:
    existing_endpoints = existing_endpoints if isinstance(existing_endpoints, dict) else {}
    new_endpoints = new_endpoints if isinstance(new_endpoints, dict) else {}
    existing_generations = existing_generations if isinstance(existing_generations, dict) else {}
    result: dict[str, int] = {}
    for name, registration in _node_hosted_backends().items():
        if name not in new_endpoints:
            continue
        old_endpoint = existing_endpoints.get(name)
        old_generation = int(existing_generations.get(name) or 0)
        if not isinstance(old_endpoint, dict) or old_generation <= 0:
            result[name] = 1
            continue
        new_endpoint = new_endpoints.get(name) if isinstance(new_endpoints.get(name), dict) else {}
        changed = False
        for schema in registration.endpoint_fields:
            if not schema.address_key:
                continue
            old_value = _address_value(schema, old_endpoint.get(schema.key))
            new_value = _address_value(schema, new_endpoint.get(schema.key))
            if new_value and old_value != new_value:
                changed = True
                break
        result[name] = old_generation + 1 if changed else old_generation
    return result


def _string_value(value: Any) -> str:
    if hasattr(value, "get_secret_value"):
        value = value.get_secret_value()
    if value is None:
        return ""
    return value if isinstance(value, str) else str(value)


def _environment_value(schema) -> str:
    if not schema.env:
        return schema.default
    from app.config import settings
    from app.core.feature_settings import feature_settings

    if feature_settings.has_override(schema.env):
        return _string_value(getattr(feature_settings, schema.env))
    try:
        value = getattr(settings, schema.env)
    except AttributeError:
        value = None
    if value is not None:
        text = _string_value(value)
        if text:
            return text
    return os.environ.get(schema.env, "") or schema.default


def bootstrap_endpoints_from_env() -> dict[str, dict[str, str]]:
    raw: dict[str, dict[str, str]] = {}
    for name, registration in _node_hosted_backends().items():
        address_values = {
            schema.key: _environment_value(schema) for schema in registration.endpoint_fields if schema.address_key
        }
        if not any(address_values.values()):
            continue
        raw[name] = {schema.key: _environment_value(schema) for schema in registration.endpoint_fields}
    return validate_and_merge_agent_endpoints(raw)


def _failure_prefix(name: str) -> str:
    prefix = "".join(character if character.isalnum() else "_" for character in str(name or "")).strip("_")
    return (prefix or "AGENT").upper()


async def probe_agent_endpoint(
    backend_name: str,
    endpoint: dict[str, str],
    *,
    timeout: float = 4.0,
) -> AgentProbeResult:
    registration = _node_hosted_backends().get(backend_name)
    if registration is None:
        return AgentProbeResult(
            ok=False,
            latency_ms=0,
            error_code=f"{_failure_prefix(backend_name)}_PROBE_FAILED",
            error="Agent 服务探测失败。",
        )
    started = time.perf_counter()
    adapter = None
    try:
        adapter = registration.backend_cls(
            **registration.to_adapter_kwargs(endpoint or {}),
            runtime_credentials=False,
        )
        return await adapter.probe_health(timeout=timeout)
    except asyncio.CancelledError:
        raise
    except Exception:
        return AgentProbeResult(
            ok=False,
            latency_ms=max(0, int(round((time.perf_counter() - started) * 1000))),
            error_code=f"{_failure_prefix(backend_name)}_PROBE_FAILED",
            error="Agent 服务探测失败。",
        )
    finally:
        if adapter is not None:
            try:
                await adapter.close()
            except Exception:
                pass

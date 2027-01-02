"""Claims use the execution capabilities behind the Agent registration."""

import pytest

from app.agents.selection import DEFAULT_AGENT_BACKEND, list_agent_backends
from app.config import Settings
from app.domains.ai.services.jobs.store import resolve_execution_kind_for_backend


@pytest.mark.parametrize(
    ("backend", "expected"),
    [
        ("claude-code", "LOCAL_PROCESS"),
        ("mock", "LOCAL_PROCESS"),
        ("opencode", "REMOTE_SESSION"),
        ("dsh", "REMOTE_SESSION"),
    ],
)
def test_registered_backend_execution_kind(backend, expected):
    assert resolve_execution_kind_for_backend(backend) == expected


def test_default_backend_is_opencode_with_status_metadata(monkeypatch):
    from app.config import settings
    from app.core.feature_settings import feature_settings

    monkeypatch.delenv("AGENT_BACKEND", raising=False)
    monkeypatch.setattr(settings, "AGENT_BACKEND", "opencode")
    feature_settings.replace({})
    fresh = Settings(_env_file=None, DB_PASSWORD="test-password", JWT_SECRET_KEY="x" * 32)
    assert fresh.AGENT_BACKEND == "opencode"
    assert DEFAULT_AGENT_BACKEND == "opencode"
    options = {item["value"]: item for item in list_agent_backends()}
    assert list(options)[:3] == ["opencode", "dsh", "claude-code"]
    assert options["opencode"]["status"] == "active"
    assert options["dsh"]["status"] == "active"
    assert options["dsh"]["label"] == "DSH (Web Host)"
    assert options["claude-code"]["status"] == "deprecated"
    assert "已废弃" in options["claude-code"]["label"]
    assert resolve_execution_kind_for_backend(None) == "REMOTE_SESSION"

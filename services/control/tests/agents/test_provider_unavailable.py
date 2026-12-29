import httpx
import pytest

from app.agents.adapters.opencode.opencode_adapter import OpenCodeAdapter
from app.agents.errors import AgentProviderUnavailableError
from app.agents.outcome import classify_turn_outcome


def test_provider_free_limit_is_a_recoverable_interruption():
    assert (
        classify_turn_outcome("provider.free-limit (429)", is_error=True, finish_reason="error")
        == "provider_unavailable"
    )


def test_opencode_http_429_is_structured_as_provider_unavailable():
    response = httpx.Response(
        429,
        headers={"retry-after": "17"},
        text='{"code":"provider.free-limit"}',
        request=httpx.Request("POST", "https://agent.example/api/session/s/prompt"),
    )
    with pytest.raises(AgentProviderUnavailableError) as caught:
        OpenCodeAdapter._check_response(response, "prompt")
    assert caught.value.failure_code == "PROVIDER_UNAVAILABLE"
    assert caught.value.status_code == 429
    assert caught.value.retry_after_seconds == 17

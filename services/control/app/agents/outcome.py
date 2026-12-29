"""Provider-neutral result classification with no service or database imports."""

from __future__ import annotations

_TIMEOUT_TEXT_MARKERS = (
    "request timed out",
    "timed out",
    "timeout",
    "etimedout",
    "请求超时",
    "连接超时",
)

_PROVIDER_UNAVAILABLE_TEXT_MARKERS = (
    "provider.free-limit",
    "provider free limit",
    "free-limit",
    "free limit",
    "rate limit",
    "rate-limit",
    "too many requests",
    "quota exceeded",
    "insufficient credits",
    "insufficient balance",
)


def looks_like_provider_unavailable_text(value: str) -> bool:
    normalized = str(value or "").lower()
    return any(marker in normalized for marker in _PROVIDER_UNAVAILABLE_TEXT_MARKERS)


def classify_turn_outcome(result_text: str, *, is_error: bool, finish_reason: str) -> str:
    """Classify a provider turn as success, failed, timeout, or unavailable."""

    normalized = str(result_text or "").lower()
    timeout_like = any(marker in normalized for marker in _TIMEOUT_TEXT_MARKERS)
    provider_unavailable = looks_like_provider_unavailable_text(normalized)
    failed = is_error or finish_reason in ("error", "aborted", "interrupted")
    if provider_unavailable and failed:
        return "provider_unavailable"
    if finish_reason == "timeout" or (failed and timeout_like):
        return "timeout"
    if failed:
        return "failed"
    return "success"

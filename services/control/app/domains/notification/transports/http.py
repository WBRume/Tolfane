"""HTTP implementation shared by server delivery and draft test requests."""

import asyncio
from ipaddress import ip_address
from urllib.parse import urlsplit

import httpx

from .base import OutboundEndpoint

WEBHOOK_CHANNEL = "webhook"


def validate_url(url: str) -> str:
    parts = urlsplit(url)
    if (
        len(url) > 2048
        or parts.scheme not in {"http", "https"}
        or not parts.hostname
        or parts.username
        or parts.password
        or parts.fragment
    ):
        raise ValueError("请输入有效的 HTTP(S) Webhook URL，不支持账号密码或片段")
    try:
        address = ip_address(parts.hostname)
    except ValueError:
        address = None
    if address and (address.is_link_local or address.is_unspecified or address.is_multicast):
        raise ValueError("该 Webhook 地址不可用")
    try:
        _ = parts.port  # Access validates the parsed port and may raise ValueError.
    except ValueError as exc:
        raise ValueError("Webhook 端口无效") from exc
    return url


async def post_webhook(url: str, body: dict, event_id: str) -> tuple[bool, str | None]:
    try:
        return await asyncio.wait_for(_post_webhook(url, body, event_id), timeout=3)
    except TimeoutError:
        return False, "TimeoutError"


async def _post_webhook(url: str, body: dict, event_id: str) -> tuple[bool, str | None]:
    # HTTP status is the only acknowledgement; discard endpoint-specific bodies.
    try:
        async with httpx.AsyncClient(timeout=httpx.Timeout(3.0), follow_redirects=False, trust_env=False) as client:
            async with client.stream(
                "POST", validate_url(url), json=body, headers={"X-Webhook-Event-Id": event_id}
            ) as response:
                if not 200 <= response.status_code < 300:
                    return False, f"HTTP {response.status_code}"
        return True, None
    except (httpx.HTTPError, ValueError) as exc:
        return False, type(exc).__name__


class HttpWebhookTransport:
    channel_type = WEBHOOK_CHANNEL

    def validate_config(self, endpoint: OutboundEndpoint) -> None:
        validate_url(endpoint.url)

    async def send(self, endpoint: OutboundEndpoint, *, event_id: str, body: dict) -> tuple[bool, str | None]:
        return await post_webhook(endpoint.url, body, event_id)

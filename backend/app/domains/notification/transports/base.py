"""Transport contract for sending outbox events outside their database transaction."""

from dataclasses import dataclass
from typing import Protocol


@dataclass(frozen=True, slots=True)
class OutboundEndpoint:
    url: str
    config: dict | None = None


class OutboundTransport(Protocol):
    channel_type: str

    def validate_config(self, endpoint: OutboundEndpoint) -> None:
        """Validate local configuration without network I/O."""
        ...

    async def send(self, endpoint: OutboundEndpoint, *, event_id: str, body: dict) -> tuple[bool, str | None]:
        """Return the acknowledgement and a safe error category. Use event_id for deduplication."""
        ...


class TransportRegistry:
    def __init__(self) -> None:
        self._transports: dict[str, OutboundTransport] = {}

    def register_transport(self, transport: OutboundTransport) -> None:
        name = transport.channel_type
        if not name or len(name) > 32 or name in self._transports:
            raise ValueError("Invalid or duplicate outbound channel")
        self._transports[name] = transport

    def get_transport(self, channel_type: str) -> OutboundTransport | None:
        return self._transports.get(channel_type)

    def list_transports(self) -> tuple[str, ...]:
        return tuple(self._transports)

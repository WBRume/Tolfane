"""Register installed transports at startup before starting the outbox worker.

A deployment can call registry.register_transport(KafkaTransport()) and
provision a server-only endpoint with scope_key="system:<name>", the adapter's
channel_type and a config_json containing connection references and routing
settings. The transport resolves secrets within its own configuration and
acknowledges the event only after the broker accepts it.
"""

from .base import TransportRegistry
from .http import HttpWebhookTransport

registry = TransportRegistry()
http_webhook = HttpWebhookTransport()
registry.register_transport(http_webhook)

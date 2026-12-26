"""Shared signing and validation for user-scoped pagination cursors."""

import base64
import hashlib
import hmac
import json
import time

from app.config import settings


class InvalidCursor(ValueError):
    """A cursor is invalid, expired, or scoped to another query."""


def signing_key():
    return (
        settings.SEARCH_CURSOR_SECRET.encode()
        if settings.SEARCH_CURSOR_SECRET
        else hmac.new(settings.JWT_SECRET_KEY.encode(), b"workspace-search-cursor-v1", hashlib.sha256).digest()
    )


def sign(payload):
    raw = base64.urlsafe_b64encode(json.dumps(payload, separators=(",", ":")).encode()).decode().rstrip("=")
    mac = hmac.new(signing_key(), raw.encode(), hashlib.sha256).hexdigest()
    return raw + "." + mac


def unsign(token, purpose, user_id):
    try:
        if len(token) > 4096:
            raise ValueError
        raw, mac = token.split(".")
        expected = hmac.new(signing_key(), raw.encode(), hashlib.sha256).hexdigest()
        if not hmac.compare_digest(mac, expected):
            raise ValueError
        data = json.loads(base64.urlsafe_b64decode(raw + "=" * (-len(raw) % 4)))
        if data["purpose"] != purpose or data["user"] != user_id or data["expires"] < time.time():
            raise ValueError
        return data
    except (ValueError, KeyError, TypeError):
        raise InvalidCursor from None

"""Serialize short writes and their validation reads across API and worker processes."""

import hashlib

from sqlalchemy import text
from sqlalchemy.orm import Session


def lock_write_transaction(db: Session, resource: str) -> None:
    dialect = db.get_bind().dialect.name
    if dialect == "postgresql":
        key = int.from_bytes(hashlib.sha256(resource.encode()).digest()[:8], "big", signed=True)
        db.execute(text("SELECT pg_advisory_xact_lock(:key)"), {"key": key})
    elif dialect == "sqlite":
        # Enter SQLite's single-writer transaction before reading validation state.
        db.execute(text("UPDATE users SET id = id WHERE 0"))

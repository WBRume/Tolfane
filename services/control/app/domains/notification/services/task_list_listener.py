"""Forward committed PostgreSQL task-list invalidations to live notification sockets."""

import asyncio
import json
from collections.abc import Callable
from threading import Event

import psycopg
from psycopg import sql
from sqlalchemy.engine import make_url

from app.config import settings
from app.core.logging import get_logger
from app.domains.notification.ws.notification_manager import notification_ws_manager
from app.domains.task.services.task_records.activity_list import TASK_LIST_CHANNEL

logger = get_logger(__name__)


def _listen(stop: Event, publish: Callable[[set[tuple[str, str | None]] | None], None]) -> None:
    dsn = make_url(settings.DATABASE_URL).set(drivername="postgresql").render_as_string(hide_password=False)
    retry_delay = 1
    while not stop.is_set():
        try:
            with psycopg.connect(dsn, autocommit=True, connect_timeout=3) as connection:
                connection.execute(sql.SQL("LISTEN {}").format(sql.Identifier(TASK_LIST_CHANNEL))).close()
                retry_delay = 1
                publish(None)  # Fill in any changes committed before the listener was ready.
                while not stop.is_set():
                    changes: set[tuple[str, str | None]] = set()
                    for notice in connection.notifies(timeout=1, stop_after=1):
                        try:
                            workspace_id, user_id = json.loads(notice.payload)
                            if isinstance(workspace_id, str) and (user_id is None or isinstance(user_id, str)):
                                changes.add((workspace_id, user_id))
                        except (TypeError, ValueError):
                            continue
                    if changes:
                        publish(changes)
        except psycopg.OperationalError as exc:
            if exc.sqlstate in {"28000", "28P01", "3D000"}:
                raise
            logger.warning("Task list notification listener disconnected: {}", type(exc).__name__)
            stop.wait(retry_delay)
            retry_delay = min(retry_delay * 2, 30)


async def run_listener() -> None:
    stop = Event()
    loop = asyncio.get_running_loop()

    def publish(changes: set[tuple[str, str | None]] | None) -> None:
        loop.call_soon_threadsafe(notification_ws_manager.notify_task_lists, changes)

    worker = asyncio.create_task(asyncio.to_thread(_listen, stop, publish))
    try:
        await asyncio.shield(worker)
    finally:
        stop.set()
        await worker

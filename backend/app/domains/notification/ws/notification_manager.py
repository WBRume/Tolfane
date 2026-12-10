"""
按用户维度的通知 WebSocket 连接管理器

区别于任务房间（task_id 维度）的 ConnectionManager，这里维护
user_id → 活跃连接 的映射，用于站内信实时推送。
出站发送统一委托 ConnectionRegistry（每连接有界队列 + sender task）。
"""

import asyncio
import json

from fastapi import WebSocket

from app.core.background_tasks import retain_background_task
from app.core.logging import get_logger
from app.domains.websocket.ws.connection import ConnectionRegistry, OutboundConnection

logger = get_logger(__name__, category="task_execution")


class NotificationConnectionManager:
    def __init__(self):
        self.registry = ConnectionRegistry()
        self._loop: asyncio.AbstractEventLoop | None = None
        self._task_list_subscriptions: dict[WebSocket, tuple[str, str, OutboundConnection]] = {}

    @staticmethod
    def _room_key(user_id: str) -> str:
        return f"notification:{user_id}"

    # 兼容视图：user_id -> 活跃 WebSocket 集合（只读用途）
    @property
    def active_connections(self) -> dict[str, set[WebSocket]]:
        return {user_id: set(sockets) for user_id, sockets in self.registry.rooms.items()}

    async def connect(
        self,
        websocket: WebSocket,
        user_id: str,
        *,
        client_id: str | None = None,
        epoch: str | None = None,
        last_sequence: int | None = None,
    ) -> OutboundConnection:
        await websocket.accept()
        room_key = self._room_key(user_id)
        connection = await self.registry.connect(
            room_key,
            websocket,
            user_id=user_id,
            client_id=client_id,
            epoch=epoch,
            last_sequence=last_sequence,
            message_kind="text",
        )
        self._loop = asyncio.get_running_loop()
        logger.info(
            f"Notification websocket connected for user {user_id} (active={len(self.registry.rooms.get(room_key, {}))})"
        )
        return connection

    def disconnect(self, websocket: WebSocket, user_id: str):
        self._task_list_subscriptions.pop(websocket, None)
        self.registry.disconnect(self._room_key(user_id), websocket)

    def watch_task_list(
        self,
        connection: OutboundConnection,
        user_id: str,
        workspace_id: str | None,
    ) -> None:
        if workspace_id is None:
            self._task_list_subscriptions.pop(connection.websocket, None)
            return
        self._task_list_subscriptions[connection.websocket] = (workspace_id, user_id, connection)
        self._send_task_list_change(workspace_id, connection)

    def notify_task_lists(self, changes: set[tuple[str, str | None]] | None) -> None:
        for workspace_id, user_id, connection in tuple(self._task_list_subscriptions.values()):
            if changes is None or (workspace_id, None) in changes or (workspace_id, user_id) in changes:
                self._send_task_list_change(workspace_id, connection)

    @staticmethod
    def _send_task_list_change(workspace_id: str, connection: OutboundConnection) -> None:
        # A hint to refresh authoritative list data. It does not enter the inbox or replay journal.
        connection.submit_text(json.dumps({"type": "task_list_changed", "workspace_id": workspace_id}))

    async def complete_resync(
        self,
        websocket: WebSocket,
        user_id: str,
        *,
        epoch: str,
        barrier_sequence: int,
    ) -> bool:
        return await self.registry.complete_resync(
            self._room_key(user_id),
            websocket,
            epoch=epoch,
            barrier_sequence=barrier_sequence,
        )

    async def send_message_to_user(self, user_id: str, payload: dict, *, sequenced: bool | None = None) -> bool:
        """向指定用户的所有在线连接推送一条通知；返回是否至少送达一个连接。

        注意：仅入队（非阻塞）。若所有连接因背压被判定为慢客户端，
        返回 False，由调用方走轮询/REST 兜底。
        """
        text = json.dumps({"type": "notification", "payload": payload}, ensure_ascii=False)
        return self.registry.broadcast_text(self._room_key(user_id), text, sequenced=sequenced) > 0

    def publish_committed_inbox(self, items: list[dict]) -> None:
        loop = self._loop
        if loop is None:
            return
        try:
            loop.call_soon_threadsafe(self._start_inbox_push, items)
        except RuntimeError:
            # Clients recover the committed rows through their REST resync.
            logger.debug("Notification WebSocket loop closed before inbox push")

    def _start_inbox_push(self, items: list[dict]) -> None:
        retain_background_task(asyncio.create_task(self._push_inbox(items), name="inbox-notification-push"))

    async def _push_inbox(self, items: list[dict]) -> None:
        for item in items:
            try:
                await self.send_message_to_user(item["recipient_user_id"], item)
            except Exception as exc:
                logger.warning("Inbox WebSocket push failed: {}", type(exc).__name__)

    async def shutdown(self) -> None:
        self._loop = None
        self._task_list_subscriptions.clear()
        await self.registry.shutdown()


notification_ws_manager = NotificationConnectionManager()

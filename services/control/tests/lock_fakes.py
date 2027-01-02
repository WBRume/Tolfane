"""Test-only in-process lock provider.

Production code strictly requires Redis and has no local lock backend. Offline
unit tests inject :class:`TestLockProvider` through ``tests/conftest.py`` (or
explicitly in a test) so the default suite never touches an external Redis.
"""

from __future__ import annotations

import asyncio
import contextlib
import time
from collections.abc import AsyncIterator, Callable

from app.core import distributed_lock as dl


class TestLockProvider(dl.DistributedLockProvider):
    """Hermetic in-memory provider used only by tests.

    Lock/queue entries are reference-counted so they are reclaimed when the last
    holder or waiter leaves, matching the lifecycle guarantees expected from a
    lock registry. Tests that need to emulate the production Redis identity can
    pass ``backend_name="redis"``.
    """

    __test__ = False
    backend_name = "test"

    def __init__(self, *, backend_name: str | None = None) -> None:
        if backend_name is not None:
            self.backend_name = backend_name
        self._locks: dict[str, asyncio.Lock] = {}
        # 每个 lock_key 的活跃持有/等待计数：等待者计入以保证"仍有人等待"时
        # 条目不被回收（否则新建锁对象会破坏互斥）；计数归零且锁未被持有时
        # 同步回收条目，避免锁表只增不减。单事件循环内判定点无 await 夹缝。
        self._lock_refs: dict[str, int] = {}
        self._queue_slots: dict[str, tuple[asyncio.Semaphore, int]] = {}
        # 每个 queue key 的活跃引用计数：归零后回收信号量条目，避免按 key 缓存的
        # 信号量表只增不减（key 含 workspace/task id，会随业务无限增长）。
        self._queue_slot_refs: dict[str, int] = {}
        self._queue_slots_lock = asyncio.Lock()

    @contextlib.asynccontextmanager
    async def lock(
        self,
        *,
        resource_type: str,
        resource_id: str,
        ttl: int | None = None,
        blocking_timeout: float | None = None,
        sleep: float | None = None,
    ) -> AsyncIterator[dl.LockContext]:
        context = dl._build_context(
            resource_type=resource_type,
            resource_id=resource_id,
            ttl=ttl,
            blocking_timeout=blocking_timeout,
            sleep=sleep,
        )
        local_lock = self._locks.get(context.lock_key)
        if local_lock is None:
            local_lock = asyncio.Lock()
            self._locks[context.lock_key] = local_lock
        self._lock_refs[context.lock_key] = self._lock_refs.get(context.lock_key, 0) + 1
        acquired = False
        try:
            try:
                await asyncio.wait_for(local_lock.acquire(), timeout=context.blocking_timeout)
                acquired = True
            except asyncio.TimeoutError as exc:
                raise dl.LockAcquireTimeout(
                    lock_key=context.lock_key,
                    resource_type=context.resource_type,
                    resource_id=context.resource_id,
                    backend=self.backend_name,
                ) from exc

            try:
                yield context
            finally:
                if acquired and local_lock.locked():
                    local_lock.release()
        finally:
            refs = self._lock_refs.get(context.lock_key, 1) - 1
            if refs > 0:
                self._lock_refs[context.lock_key] = refs
            else:
                self._lock_refs.pop(context.lock_key, None)
                if not local_lock.locked():
                    self._locks.pop(context.lock_key, None)

    async def _get_queue_semaphore(self, queue_key: str, limit: int) -> asyncio.Semaphore:
        async with self._queue_slots_lock:
            current = self._queue_slots.get(queue_key)
            if current and int(current[1]) == int(limit):
                semaphore = current[0]
            else:
                semaphore = asyncio.Semaphore(max(1, int(limit)))
                self._queue_slots[queue_key] = (semaphore, int(limit))
            self._queue_slot_refs[queue_key] = self._queue_slot_refs.get(queue_key, 0) + 1
            return semaphore

    async def _release_queue_semaphore(self, queue_key: str) -> None:
        async with self._queue_slots_lock:
            refs = self._queue_slot_refs.get(queue_key, 0) - 1
            if refs > 0:
                self._queue_slot_refs[queue_key] = refs
                return
            self._queue_slot_refs.pop(queue_key, None)
            self._queue_slots.pop(queue_key, None)

    @contextlib.asynccontextmanager
    async def background_queue(
        self,
        *,
        queue_key: str,
        queue_name: str,
        limit: int,
        timeout_sec: float,
        sleep_sec: float,
        resource_type: str,
        resource_id: str,
        cancel_check: Callable[[], None],
    ) -> AsyncIterator[None]:
        semaphore = await self._get_queue_semaphore(queue_key, limit)
        acquired = False
        deadline = time.monotonic() + timeout_sec
        try:
            while True:
                cancel_check()
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise dl.LockAcquireTimeout(
                        lock_key=queue_key,
                        resource_type=resource_type,
                        resource_id=resource_id,
                        backend=self.backend_name,
                        message=f"Timed out waiting in queue '{queue_name}'",
                    )
                try:
                    await asyncio.wait_for(
                        semaphore.acquire(),
                        timeout=min(max(sleep_sec, 0.01), remaining),
                    )
                    acquired = True
                    break
                except asyncio.TimeoutError:
                    continue
            yield
        finally:
            if acquired:
                semaphore.release()
            await self._release_queue_semaphore(queue_key)

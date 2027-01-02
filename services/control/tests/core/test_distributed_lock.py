import asyncio
import inspect
import os
import sys
import unittest
from types import SimpleNamespace
from typing import get_args
from unittest import mock

from pydantic import ValidationError
from redis.exceptions import AuthenticationError, LockNotOwnedError
from redis.exceptions import TimeoutError as RedisTimeoutError

BACKEND_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
if BACKEND_ROOT not in sys.path:
    sys.path.insert(0, BACKEND_ROOT)

from app.config import Settings, settings  # noqa: E402
from app.core import distributed_lock as dl  # noqa: E402
from tests.lock_fakes import TestLockProvider  # noqa: E402


def _register_storage_node(node_id="storage-node"):
    from app.workspace_node.registry import ExecutionNodeConfig, registry

    registry.register(
        ExecutionNodeConfig(
            id=f"id-{node_id}",
            node_id=node_id,
            display_name=node_id,
            description="",
            storage_strategy="worktree",
            status="enabled",
            workspace_agent_url=f"http://{node_id}.test:7000",
            workspace_agent_token="token",
            workspace_agent_timeout_seconds=30.0,
            agent_endpoints={
                "opencode": {"url": f"http://{node_id}.test:4097", "username": "opencode", "password": ""}
            },
            max_workspaces=10,
            max_concurrent_sessions=4,
            data_root=f"/srv/{node_id}",
            path_style="posix",
            agent_address_generations={"opencode": 1},
            revision=1,
        )
    )
    return node_id


class _FakeRedisLock:
    def __init__(self, *, acquire_result: bool = True, release_error: Exception | None = None):
        self.acquire_result = acquire_result
        self.release_error = release_error
        self.acquire_calls = []
        self.release_calls = 0
        self.local = SimpleNamespace(token=None)

    async def acquire(self, **kwargs):
        self.acquire_calls.append(kwargs)
        return self.acquire_result

    async def release(self):
        self.release_calls += 1
        if self.release_error:
            raise self.release_error


class DistributedLockTest(unittest.IsolatedAsyncioTestCase):
    async def test_redis_renews_while_owner_is_working(self):
        fake_lock = _FakeRedisLock()
        renewed = asyncio.Event()

        async def extend(*args, **kwargs):
            renewed.set()
            return True

        fake_lock.extend = mock.AsyncMock(side_effect=extend)
        client = mock.Mock()
        client.lock.return_value = fake_lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            async with dl.RedisLockProvider().lock(resource_type="task", resource_id="slow", ttl=1):
                await asyncio.wait_for(renewed.wait(), 2)
                self.assertEqual(fake_lock.release_calls, 0)
        fake_lock.extend.assert_awaited_with(1, replace_ttl=True)
        self.assertEqual(fake_lock.release_calls, 1)

    async def test_redis_ownership_loss_interrupts_owner_before_publication(self):
        fake_lock = _FakeRedisLock()
        fake_lock.extend = mock.AsyncMock(side_effect=RuntimeError("token lost"))
        client = mock.Mock()
        client.lock.return_value = fake_lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            with self.assertRaises(dl.LockAcquireTimeout):
                async with dl.RedisLockProvider().lock(resource_type="task", resource_id="lost", ttl=1):
                    await asyncio.sleep(2)
                    self.fail("owner must stop on lease loss")
        self.assertEqual(fake_lock.release_calls, 1)

    async def test_external_cancellation_remains_cancellation(self):
        fake_lock = _FakeRedisLock()
        client = mock.Mock()
        client.lock.return_value = fake_lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            with self.assertRaises(asyncio.CancelledError):
                async with dl.RedisLockProvider().lock(resource_type="task", resource_id="cancel"):
                    raise asyncio.CancelledError
        self.assertEqual(fake_lock.release_calls, 1)

    def setUp(self) -> None:
        self._orig = {
            "DISTRIBUTED_LOCK_BACKEND": settings.DISTRIBUTED_LOCK_BACKEND,
            "DISTRIBUTED_LOCK_BLOCKING_TIMEOUT_SECONDS": settings.DISTRIBUTED_LOCK_BLOCKING_TIMEOUT_SECONDS,
            "DISTRIBUTED_LOCK_SLEEP_SECONDS": settings.DISTRIBUTED_LOCK_SLEEP_SECONDS,
            "DISTRIBUTED_LOCK_DEFAULT_TTL_SECONDS": settings.DISTRIBUTED_LOCK_DEFAULT_TTL_SECONDS,
        }
        dl._PROVIDER = None
        dl._PROVIDER_LOCK = asyncio.Lock()

    def tearDown(self) -> None:
        settings.DISTRIBUTED_LOCK_BACKEND = self._orig["DISTRIBUTED_LOCK_BACKEND"]
        settings.DISTRIBUTED_LOCK_BLOCKING_TIMEOUT_SECONDS = self._orig["DISTRIBUTED_LOCK_BLOCKING_TIMEOUT_SECONDS"]
        settings.DISTRIBUTED_LOCK_SLEEP_SECONDS = self._orig["DISTRIBUTED_LOCK_SLEEP_SECONDS"]
        settings.DISTRIBUTED_LOCK_DEFAULT_TTL_SECONDS = self._orig["DISTRIBUTED_LOCK_DEFAULT_TTL_SECONDS"]
        dl._PROVIDER = None

    async def test_test_provider_respects_blocking_timeout(self):
        provider = TestLockProvider()
        async with provider.lock(resource_type="task", resource_id="task-1", blocking_timeout=0.5):
            with self.assertRaises(dl.LockAcquireTimeout):
                async with provider.lock(resource_type="task", resource_id="task-1", blocking_timeout=0.05):
                    self.fail("second lock acquire should timeout")

    async def test_get_provider_raises_when_redis_unavailable_without_caching_failure(self):
        settings.DISTRIBUTED_LOCK_BACKEND = "redis"
        dl._PROVIDER = None
        ping = mock.AsyncMock(
            side_effect=[
                RuntimeError("redis down"),
                RuntimeError("still down"),
                True,
            ]
        )

        with mock.patch("app.core.distributed_lock.ping_redis_client", new=ping):
            for _ in range(2):
                with self.assertRaises(dl.RedisLockUnavailableError) as ctx:
                    await dl.get_lock_provider()
                self.assertIsInstance(ctx.exception, RuntimeError)
                self.assertEqual(str(ctx.exception), "Redis distributed lock backend is unavailable")
                self.assertIsNone(dl._PROVIDER)
            provider = await dl.get_lock_provider()

        self.assertIsInstance(provider, dl.RedisLockProvider)
        self.assertIs(dl._PROVIDER, provider)
        self.assertEqual(ping.await_count, 3)

    async def test_get_provider_rejects_non_redis_backend(self):
        settings.DISTRIBUTED_LOCK_BACKEND = "local"
        dl._PROVIDER = None
        ping = mock.AsyncMock()

        with mock.patch("app.core.distributed_lock.ping_redis_client", new=ping):
            with self.assertRaises(RuntimeError) as ctx:
                await dl.get_lock_provider()

        self.assertNotIsInstance(ctx.exception, dl.RedisLockUnavailableError)
        self.assertIn("only 'redis' is supported", str(ctx.exception))
        self.assertEqual(ping.await_count, 0)
        self.assertIsNone(dl._PROVIDER)

    async def test_lock_task_fails_explicitly_when_redis_unavailable(self):
        settings.DISTRIBUTED_LOCK_BACKEND = "redis"
        dl._PROVIDER = None
        entered = False

        with mock.patch(
            "app.core.distributed_lock.ping_redis_client", new=mock.AsyncMock(side_effect=RuntimeError("redis down"))
        ):
            with self.assertRaises(dl.RedisLockUnavailableError):
                async with dl.lock_task("task-no-redis"):
                    entered = True

        self.assertFalse(entered)
        self.assertIsNone(dl._PROVIDER)

    async def test_queue_background_job_fails_explicitly_when_redis_unavailable(self):
        settings.DISTRIBUTED_LOCK_BACKEND = "redis"
        dl._PROVIDER = None
        entered = False

        with mock.patch(
            "app.core.distributed_lock.ping_redis_client", new=mock.AsyncMock(side_effect=RuntimeError("redis down"))
        ):
            with self.assertRaises(dl.RedisLockUnavailableError):
                async with dl.queue_background_job(queue_name="unit:no-redis", wait_timeout=0.5):
                    entered = True

        self.assertFalse(entered)
        self.assertIsNone(dl._PROVIDER)

    async def test_admin_storage_maintenance_returns_503_when_redis_unavailable(self):
        from app.domains.system_config.services import admin_storage_service
        from app.domains.task.services.git_worktree_service import GitWorktreeError

        settings.DISTRIBUTED_LOCK_BACKEND = "redis"
        _register_storage_node()
        for operation in (admin_storage_service.collect, admin_storage_service.purge_expired):
            dl._PROVIDER = None
            with (
                mock.patch.object(admin_storage_service.client, "enabled", return_value=True),
                mock.patch(
                    "app.core.distributed_lock.ping_redis_client",
                    new=mock.AsyncMock(side_effect=RuntimeError("redis down")),
                ),
            ):
                with self.assertRaises(GitWorktreeError) as ctx:
                    await operation()
            self.assertEqual(ctx.exception.status_code, 503)
            self.assertEqual(ctx.exception.code, "STORAGE_LOCK_UNAVAILABLE")
            self.assertIsNone(dl._PROVIDER)

    async def test_admin_storage_hibernate_returns_503_when_redis_unavailable(self):
        from app.domains.system_config.services import admin_storage_service
        from app.domains.task.services.git_worktree_service import GitWorktreeError

        settings.DISTRIBUTED_LOCK_BACKEND = "redis"
        dl._PROVIDER = None
        with (
            mock.patch.object(admin_storage_service.client, "enabled", return_value=True),
            mock.patch(
                "app.core.distributed_lock.ping_redis_client",
                new=mock.AsyncMock(side_effect=RuntimeError("redis down")),
            ),
        ):
            with self.assertRaises(GitWorktreeError) as ctx:
                await admin_storage_service.hibernate("task-no-redis")

        self.assertEqual(ctx.exception.status_code, 503)
        self.assertEqual(ctx.exception.code, "STORAGE_LOCK_UNAVAILABLE")
        self.assertIsNone(dl._PROVIDER)

    async def test_admin_storage_rejects_non_redis_lock_provider(self):
        from app.domains.system_config.services import admin_storage_service
        from app.domains.task.services.git_worktree_service import GitWorktreeError

        dl._PROVIDER = TestLockProvider()
        _register_storage_node()
        with mock.patch.object(admin_storage_service.client, "enabled", return_value=True):
            with self.assertRaises(GitWorktreeError) as ctx:
                await admin_storage_service.collect()

        self.assertEqual(ctx.exception.status_code, 503)
        self.assertEqual(ctx.exception.code, "STORAGE_LOCK_UNAVAILABLE")

    async def test_admin_storage_cooldown_uses_redis_only(self):
        from app.domains.system_config.services import admin_storage_service
        from app.domains.task.services.git_worktree_service import GitWorktreeError

        redis = mock.Mock()
        redis.set = mock.AsyncMock(side_effect=[True, False])
        dl._PROVIDER = TestLockProvider(backend_name="redis")
        node_id = _register_storage_node()
        with (
            mock.patch.object(admin_storage_service.client, "enabled", return_value=True),
            mock.patch.object(
                admin_storage_service,
                "get_redis_client",
                new=mock.AsyncMock(return_value=redis),
            ),
        ):
            async with admin_storage_service._node_action("collect"):
                pass
            with self.assertRaises(GitWorktreeError) as ctx:
                async with admin_storage_service._node_action("collect"):
                    self.fail("second action must be rate-limited by Redis cooldown")

        self.assertEqual(ctx.exception.status_code, 429)
        self.assertEqual(ctx.exception.code, "STORAGE_ACTION_COOLDOWN")
        expected_key = f"storage-admin:{node_id}:collect"
        for call in redis.set.await_args_list:
            self.assertEqual(call.args[:2], (expected_key, "1"))
            self.assertEqual(call.kwargs, {"nx": True, "ex": admin_storage_service.SCAN_INTERVAL_SECONDS})

    def test_production_code_has_no_local_lock_fallback(self):
        from app import config as config_module
        from app.domains.system_config.services import admin_storage_service

        for name in (
            "LocalLockProvider",
            "_local_background_queue",
            "_LOCAL_QUEUE_SLOTS",
            "_LOCAL_QUEUE_SLOT_REFS",
            "_LOCAL_QUEUE_SLOTS_LOCK",
            "_get_local_queue_semaphore",
            "_release_local_queue_semaphore",
        ):
            self.assertFalse(hasattr(dl, name), name)
        lock_source = inspect.getsource(dl)
        for marker in ("LocalLockProvider", "_local_background_queue", "DISTRIBUTED_LOCK_ALLOW_LOCAL_FALLBACK"):
            self.assertNotIn(marker, lock_source)

        self.assertNotIn("DISTRIBUTED_LOCK_ALLOW_LOCAL_FALLBACK", Settings.model_fields)
        self.assertNotIn("DISTRIBUTED_LOCK_ALLOW_LOCAL_FALLBACK", inspect.getsource(config_module))
        lock_backend_field = Settings.model_fields["DISTRIBUTED_LOCK_BACKEND"]
        self.assertEqual(lock_backend_field.default, "redis")
        self.assertEqual(get_args(lock_backend_field.annotation), ("redis",))

        self.assertFalse(hasattr(admin_storage_service, "_local_cooldown"))
        self.assertNotIn("_local_cooldown", inspect.getsource(admin_storage_service))
        self.assertNotIn("DISTRIBUTED_LOCK_ALLOW_LOCAL_FALLBACK", inspect.getsource(admin_storage_service))

    def test_settings_rejects_non_redis_lock_backend(self):
        required = {
            "_env_file": None,
            "DB_PASSWORD": "test-password",
            "JWT_SECRET_KEY": "test-secret-that-is-long-enough",
        }
        valid = Settings(**required)
        self.assertEqual(valid.DISTRIBUTED_LOCK_BACKEND, "redis")
        self.assertFalse(hasattr(valid, "DISTRIBUTED_LOCK_ALLOW_LOCAL_FALLBACK"))
        for value in ("local", "memory", "in-process", "LOCAL"):
            with self.subTest(value=value):
                with self.assertRaises(ValidationError):
                    Settings(**required, DISTRIBUTED_LOCK_BACKEND=value)

    async def test_redis_provider_uses_official_lock_and_raises_on_acquire_timeout(self):
        provider = dl.RedisLockProvider()
        fake_lock = _FakeRedisLock(acquire_result=False)
        fake_client = mock.Mock()
        fake_client.lock.return_value = fake_lock

        with mock.patch("app.core.distributed_lock.get_redis_client", new=mock.AsyncMock(return_value=fake_client)):
            with self.assertRaises(dl.LockAcquireTimeout):
                async with provider.lock(
                    resource_type="task",
                    resource_id="task-2",
                    ttl=11,
                    blocking_timeout=0.12,
                    sleep=0.09,
                ):
                    self.fail("acquire should timeout")

        fake_client.lock.assert_called_once_with(
            name=mock.ANY,
            timeout=11,
            sleep=0.09,
            thread_local=False,
        )
        self.assertEqual(len(fake_lock.acquire_calls), 1)
        self.assertEqual(fake_lock.acquire_calls[0]["blocking"], True)
        self.assertAlmostEqual(float(fake_lock.acquire_calls[0]["blocking_timeout"]), 0.12)
        self.assertNotIn("sleep", fake_lock.acquire_calls[0])

    async def test_redis_provider_release_error_does_not_escape(self):
        provider = dl.RedisLockProvider()
        fake_lock = _FakeRedisLock(acquire_result=True, release_error=RuntimeError("release failed"))
        fake_client = mock.Mock()
        fake_client.lock.return_value = fake_lock

        with mock.patch("app.core.distributed_lock.get_redis_client", new=mock.AsyncMock(return_value=fake_client)):
            async with provider.lock(resource_type="task", resource_id="task-3", blocking_timeout=0.1):
                pass

        self.assertEqual(fake_lock.release_calls, 1)

    async def test_timeout_before_set_retries_with_same_token(self):
        lock = _FakeRedisLock()
        lock.acquire = mock.AsyncMock(side_effect=[RedisTimeoutError("read timeout"), True])
        lock.reacquire = mock.AsyncMock(side_effect=LockNotOwnedError("absent"))
        client = mock.Mock()
        client.lock.return_value = lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            async with dl.RedisLockProvider().lock(resource_type="task", resource_id="retry"):
                pass
        self.assertEqual(lock.acquire.await_count, 2)
        self.assertEqual(lock.acquire.call_args_list[0].kwargs["token"], lock.acquire.call_args_list[1].kwargs["token"])
        self.assertEqual(lock.release_calls, 1)

    async def test_lost_set_response_recovers_lease_without_second_set(self):
        lock = _FakeRedisLock()
        lock.acquire = mock.AsyncMock(side_effect=RedisTimeoutError("response lost"))
        lock.reacquire = mock.AsyncMock(return_value=True)
        client = mock.Mock()
        client.lock.return_value = lock
        executions = 0
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            async with dl.RedisLockProvider().lock(resource_type="task", resource_id="committed"):
                executions += 1
                self.assertEqual(lock.local.token, lock.acquire.call_args.kwargs["token"])
        self.assertEqual(executions, 1)
        lock.acquire.assert_awaited_once()
        lock.reacquire.assert_awaited_once()
        self.assertEqual(lock.release_calls, 1)

    async def test_other_owner_does_not_allow_entry_after_timeout(self):
        lock = _FakeRedisLock()
        lock.acquire = mock.AsyncMock(side_effect=[RedisTimeoutError("lost"), False])
        lock.reacquire = mock.AsyncMock(side_effect=LockNotOwnedError("other owner"))
        client = mock.Mock()
        client.lock.return_value = lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            with self.assertRaises(dl.LockAcquireTimeout):
                async with dl.RedisLockProvider().lock(resource_type="task", resource_id="busy"):
                    self.fail("must not enter another owner's critical section")
        self.assertEqual(lock.release_calls, 0)

    async def test_persistent_timeout_has_bounded_retries(self):
        lock = _FakeRedisLock()
        lock.acquire = mock.AsyncMock(side_effect=RedisTimeoutError("unavailable"))
        lock.reacquire = mock.AsyncMock(side_effect=RedisTimeoutError("unavailable"))
        client = mock.Mock()
        client.lock.return_value = lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            with self.assertRaises(dl.LockAcquireTimeout):
                async with dl.RedisLockProvider().lock(resource_type="task", resource_id="down"):
                    self.fail("must fail closed")
        lock.acquire.assert_awaited_once()
        self.assertEqual(lock.reacquire.await_count, 2)
        self.assertEqual(lock.release_calls, 1)

    async def test_authentication_failure_is_not_retried(self):
        lock = _FakeRedisLock()
        lock.acquire = mock.AsyncMock(side_effect=AuthenticationError("invalid credentials"))
        client = mock.Mock()
        client.lock.return_value = lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            with self.assertRaises(dl.LockAcquireTimeout):
                async with dl.RedisLockProvider().lock(resource_type="task", resource_id="auth"):
                    self.fail("must not enter")
        lock.acquire.assert_awaited_once()

    async def test_hanging_acquire_respects_overall_deadline(self):
        lock = _FakeRedisLock()

        async def hang(**kwargs):
            await asyncio.Event().wait()

        lock.acquire = mock.AsyncMock(side_effect=hang)
        client = mock.Mock()
        client.lock.return_value = lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            with self.assertRaises(dl.LockAcquireTimeout):
                async with asyncio.timeout(0.5):
                    async with dl.RedisLockProvider().lock(
                        resource_type="task",
                        resource_id="hang",
                        blocking_timeout=0.03,
                    ):
                        self.fail("deadline must prevent entry")
        self.assertEqual(lock.release_calls, 1)

    async def test_cancel_during_acquire_cleans_uncertain_lock(self):
        lock = _FakeRedisLock()
        lock.acquire = mock.AsyncMock(side_effect=asyncio.CancelledError())
        client = mock.Mock()
        client.lock.return_value = lock
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            with self.assertRaises(asyncio.CancelledError):
                async with dl.RedisLockProvider().lock(resource_type="task", resource_id="cancel-acquire"):
                    self.fail("must preserve cancellation")
        self.assertEqual(lock.release_calls, 1)

    async def test_body_timeout_does_not_reexecute_critical_section(self):
        lock = _FakeRedisLock()
        client = mock.Mock()
        client.lock.return_value = lock
        executions = 0
        with mock.patch.object(dl, "get_redis_client", new=mock.AsyncMock(return_value=client)):
            with self.assertRaises(RedisTimeoutError):
                async with dl.RedisLockProvider().lock(resource_type="task", resource_id="body"):
                    executions += 1
                    raise RedisTimeoutError("business operation timed out")
        self.assertEqual(executions, 1)
        self.assertEqual(len(lock.acquire_calls), 1)
        self.assertEqual(lock.release_calls, 1)


if __name__ == "__main__":
    unittest.main()

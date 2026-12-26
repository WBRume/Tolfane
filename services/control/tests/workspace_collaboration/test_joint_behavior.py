"""Only collaboration integrity belongs in the automatic checks."""

import asyncio
import threading

import pytest


@pytest.mark.asyncio
async def test_checkout_does_not_starve_heartbeat_workers(monkeypatch):
    from app.core import offload
    from app.domains.ai.services.jobs.executors import task_chat

    started, release = threading.Event(), threading.Event()
    pools = []

    def prepare(db, job_id, token):
        pools.append(threading.current_thread().name)
        started.set()
        assert release.wait(5)

    monkeypatch.setattr(task_chat, "_load_task_chat_turn_state_sync", prepare)
    turn = asyncio.create_task(task_chat._run_task_chat_turn("job", "prompt", collaboration=True))
    try:
        assert await asyncio.to_thread(started.wait, 2)
        heartbeat_pool = await asyncio.wait_for(offload.run_db(lambda: threading.current_thread().name), 2)
        assert heartbeat_pool.startswith("db-offload")
        assert pools[0].startswith("git-offload")
    finally:
        release.set()
        await turn

"""Cross-task failures must not be turned into delivery permissions."""

import asyncio
import os
import threading
from types import SimpleNamespace

import pytest

from app.workspace_host.joint import behavior, compose, live, trees, verify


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


def test_preview_skips_unchanged_author_but_rechecks_a_later_edit(monkeypatch):
    from app.domains.workspace_collaboration import joint, service

    task = SimpleNamespace(id="owner", task_meta_json={"joint": {"inventory": "previous"}})
    locks = []
    changes = iter(("previous", "changed"))

    def lock(db, identifier, *, nowait):
        locks.append(nowait)
        return SimpleNamespace(
            enabled=True, session_generation=1, session_revision=2, workspace_revision=3, repository_set_digest="test"
        )

    monkeypatch.setattr(service, "_state", lock)
    monkeypatch.setattr(service, "validate_execution", lambda *a, **kw: {})
    monkeypatch.setattr(joint, "checkpoint", lambda *args: {"inventory": next(changes)})
    assert service.capture_progress(None, task, "job") is None
    task.project_path = "/project"
    monkeypatch.setattr(service, "_check_repositories", lambda *a: [])
    monkeypatch.setattr(service.content, "ObjectStore", lambda t: SimpleNamespace(root="/objects", host=None))
    assert service.stage_progress(None, task, "job")["joint"]["inventory"] == "changed"
    assert locks == [True, True]


def test_local_loop_variable_does_not_own_a_property_in_another_module(tmp_path):
    peer = b"import test from 'node:test'; for(let attempt=0;attempt<3;attempt++){}"
    layers = {"start.test.ts": SimpleNamespace(value=(peer, False))}
    key = "growth.test.ts"
    live._dependencies(layers, tmp_path, {key: (b"console.log(state.attempt)", False)}, [key])
    layers["policy.ts"] = SimpleNamespace(value=(b"export const limit = 10", False))
    with pytest.raises(compose.Conflict, match="peer definition"):
        live._dependencies(layers, tmp_path, {key: (b"import {limit} from './policy.ts'", False)}, [key])


def test_git_replay_checks_bytes_modes_and_removals(tmp_path):
    base, own, tmp = [tmp_path / k for k in ("base", "own", "replay")]
    for directory in base, own, tmp:
        directory.mkdir()
    before = {"a": (b"hello", False), "del": (b"remove", False)}
    after = {"a": (b"hello", True), "中文 dir/add": (b"add\0", False)}
    for folder, values in [(base, before), (own, after)]:
        for name, value in values.items():
            trees.replace(folder, name, value)
    assert behavior.replay(base, own, set(before) | set(after), tmp)


def project(root, name, edits):
    store = root / name
    for path in ("records", "versions", "input"):
        (store / path).mkdir(parents=True)
    for key, value in [("start", "1"), ("factor", "2")]:
        trees.replace(store / "input", f"repo/{key}.ts", (f"export const {key} = {value}\n".encode(), False))
    base = trees.seal(store, store / "input", None, name, "git")
    delta = {f"repo/{k}.ts": (value.encode(), False) for k, value in edits.items()}
    head = trees.derive(store, base, name, "edit", delta)
    repo = {
        "rel_path": "repo",
        "repository_id": "id",
        "repo_url": "repo",
        "branch_name": "master",
        "base_commit_sha": "sha",
    }
    return {"id": name, "head": head, "base": base, "private": [], "positions": {}, "repositories": [repo]}


def test_superseded_verification_never_executes(tmp_path):
    member = project(tmp_path, "A", {"start": "export const start=2\n"})
    with pytest.raises(behavior.Superseded):
        verify.evaluate(tmp_path, member, [member], fresh=lambda: False)


@pytest.mark.parametrize("replacement", [None, "assert.ok(true)"])
def test_task_cannot_drop_or_relax_its_previously_sealed_node_assertion(tmp_path, replacement):
    prefix = "import test from 'node:test';import assert from 'node:assert/strict';"
    member = project(tmp_path, "A", {"window.test": prefix + "assert.ok(count >= 3)"})
    edit = ((prefix + replacement).encode(), False) if replacement else None
    member["head"] = trees.derive(tmp_path / "A", member["head"], "A", "retry", {"repo/window.test.ts": edit})
    assert verify.evaluate(tmp_path, member, [member])["status"] == "weakened"


def test_failed_replay_blocks_even_when_syntax_passes(tmp_path, monkeypatch):
    member = project(tmp_path, "A", {"start": "export const start=2\n"})
    monkeypatch.setattr(behavior, "replay", lambda *_: False)
    result = verify.evaluate(tmp_path, member, [member])
    assert result["status"] == "independent_failed"
    assert result["runs"][0]["status"] == "failed"


@pytest.mark.skipif(
    os.environ.get("RUN_JOINT_XFS") != "1" or not os.environ.get("WORKSPACE_JOINT_TOOLCHAIN"),
    reason="requires an isolated XFS node with a Node toolchain",
)
def test_real_typescript_cross_module_failure_then_recovery(tmp_path):
    contract = (
        "import test from 'node:test'\nimport assert from 'node:assert/strict'\n"
        "import {start} from './start.ts'\nimport {factor} from './factor.ts'\n"
        "test('total budget', () => assert.ok(start*factor <= 4))\n"
    )
    a = project(tmp_path, "A", {"start": "export const start=2\n"})
    b = project(tmp_path, "B", {"factor": "export const factor=3\n"})
    c = project(tmp_path, "C", {"budget.test": contract})
    result = verify.evaluate(tmp_path, c, [c, a, b])
    statuses = {r["label"]: r["status"] for r in result["runs"]}
    assert result["status"] == "semantic_conflict", result
    assert result["independent"] == "passed"
    assert statuses["joint_tests"] == "failed"
    assert statuses["without-1_tests"] == statuses["without-2_tests"] == "passed"
    cached = verify.evaluate(tmp_path, c, [c, a, b])
    assert all(r.get("cached") for r in cached["runs"] if r["status"] in {"passed", "failed"})
    for owner in (a, b):
        assert verify.evaluate(tmp_path, owner, [a, b, c])["status"] == "semantic_conflict"
    assert verify.evaluate(tmp_path, c, [a, c])["status"] == "review"

"""Observe the target once per branch batch. Only an idle, fenced task can adopt it."""

import asyncio
from collections import defaultdict
from functools import partial
from time import monotonic

from app.core.distributed_lock import LockAcquireTimeout, lock_task
from app.core.logging import get_logger
from app.core.offload import run_db_txn
from app.domains.task.models.task import Task
from app.domains.task.models.task_repository import TaskRepository
from app.domains.task.services.repository_updates import adaptation, storage
from app.domains.task.services.repository_updates import service as updates

from . import content, expert, followup, joint, metrics, service
from .models import CollaborationState

log = get_logger(__name__, category="task_execution")
_pending = None
_next = 0.0
_stopping = False


def start():
    global _stopping, _next
    _stopping = False
    _next = 0.0


async def shutdown():
    global _stopping
    _stopping = True
    # Keep the task lease and the DB executor alive through a pending publish.
    if _pending and not _pending.done():
        await asyncio.shield(_pending)


def _eligible(task):
    ctx = joint.context(task) or {}
    pointer = (task.task_meta_json or {}).get("repository_update") or {}
    return (
        task.baselined_at is None
        and task.status == "ROUND_COMPLETED"
        and ctx.get("revision")
        and ctx.get("matches")
        and not any(ctx.get(k) for k in ("running", "document", "cancelled"))
        and pointer.get("state") in (None, "APPLIED", "FAILED")
    )


def _recoverable(db):
    # Only automatic, read-only previews can be discarded after a crash.
    # An APPLYING or RECOVERY_REQUIRED journal is never overwritten.
    for ident, meta in db.query(Task.id, Task.task_meta_json).filter(
        Task.status == "ROUND_COMPLETED", Task.execution_location == "SERVER", Task.baselined_at.is_(None)
    ):
        pointer = (meta or {}).get("repository_update") or {}
        if pointer.get("automatic") and pointer["state"] in {"PREPARING", "READY", "CONFLICTS"}:
            yield ident, pointer["id"], pointer["version"]


def _resume_preview(db, ident, operation, version):
    task = db.get(Task, ident)
    if not task or task.baselined_at or task.status != "ROUND_COMPLETED":
        return
    pointer = (task.task_meta_json or {}).get("repository_update") or {}
    if (pointer.get("id"), pointer.get("version")) != (operation, version) or not pointer.get("automatic"):
        return
    if pointer["state"] in {"PREPARING", "READY", "CONFLICTS"}:
        updates.idle(db, task)
        updates.discard(db, task, task.creator_id, operation, version)


def _groups(db):
    rows = (
        db.query(Task, TaskRepository)
        .join(TaskRepository, TaskRepository.task_id == Task.id)
        .join(CollaborationState, CollaborationState.task_id == Task.id)
        .filter(
            Task.status == "ROUND_COMPLETED",
            Task.execution_location == "SERVER",
            Task.baselined_at.is_(None),
            CollaborationState.snapshot_id.isnot(None),
        )
        # A target may change while a turn is running. Give recently sealed
        # work priority over older, inactive checkouts on the next observation.
        .order_by(Task.last_activity_at.desc(), Task.id, TaskRepository.repository_id)
    )
    tasks = defaultdict(list)
    for task, repo in rows:
        if _eligible(task):
            tasks[task.id].append(
                (
                    repo.repository_id,
                    repo.branch_name,
                    repo.repo_url,
                    storage.baseline(task, repo),
                    repo.id,
                    repo.ref_type,
                )
            )
    batches = defaultdict(list)
    for task_id, items in tasks.items():
        if all((r[5] or "BRANCH") == "BRANCH" for r in items):
            batches[tuple(r[:3] for r in items)].append((task_id, items))
    return list(batches.values())


def _probe(db, task_id):
    task = db.get(Task, task_id)
    if task and _eligible(task):
        return joint.call(task, "targets")
    return {}


def republish(db, task, state, plan):
    """Invalidate earlier permits and atomically expose only the verified new cut."""
    ctx = joint.context(task)
    repos = service.repository_metadata(db, task)
    state.reset_for_input(task, content.digest(repos))
    manifest = service._capture(db, task, state, "RESTORE", stable=True)
    inventory = joint.identity(manifest["repositories"])
    cut = joint.call(
        task,
        "reanchor",
        repositories=repos,
        inventory=inventory,
        revision=ctx["revision"],
        job=ctx["job"],
        epoch=ctx["epoch"],
        operation=plan["id"],
    )
    if cut["inventory"] != inventory:
        raise updates.UpdateError("基线同步后交付目录与快照不一致。")
    service._publish(state, manifest)
    state.input_snapshot_id = manifest["snapshot_id"]
    if cut["merged"]:
        joint.save(task, None)
    else:
        joint.save(
            task,
            {
                "job": ctx["job"],
                "epoch": ctx["epoch"],
                "directory": ctx["directory"],
                "revision": cut["revision"],
                "inventory": inventory,
                "running": False,
                "snapshot": manifest["snapshot_id"],
                "matches": True,
                "cancelled": False,
            },
        )
        expert.notify(db, task, cut)


def _adopt(db, task_id, expected):
    task = db.get(Task, task_id)
    if not task or not _eligible(task):
        return None
    state = db.get(CollaborationState, task.id)
    if not state or followup.hold(db, task, state) or state.sync_phase not in {"READY", "DELIVERY_PENDING"}:
        return None
    rows = service.repository_metadata(db, task)
    before = {r["task_repository_id"]: r["base_commit_sha"] for r in rows}
    if before == expected or before.keys() != expected.keys():
        return None
    facts = joint.call(task, "evidence")
    if facts["status"] == "pending":
        return "computing"
    if facts["status"] not in {"verified", "review", "covered"} or facts.get("disputes"):
        return None
    updates.idle(db, task)
    started = metrics.now()
    preview = updates.prepare(db, task, task.creator_id, automatic=True)
    if {r["id"]: r["target"] for r in preview["repositories"]} != expected:
        updates.discard(db, task, task.creator_id, preview["id"], preview["version"])
        return None
    args = (db, task, task.creator_id, preview["id"], preview["version"])
    if preview["state"] == "CONFLICTS":
        adaptation.create(
            *args, "基线同步。仅适配本任务与目标分支的冲突，保留新主干与本任务各自的业务改动。", auto_apply=True
        )
    else:
        updates.apply(*args)
    metrics.record(
        db,
        task.id,
        task.id,
        "baseline_sync",
        started,
        metadata={"before": before, "after": expected, "preview": preview["state"]},
    )
    return None


async def _advance_one(attempted):
    started = monotonic()
    for batch in await run_db_txn(_groups):
        if _stopping:
            return None
        task_id, entries = batch[0]
        try:
            heads = await run_db_txn(partial(_probe, task_id=task_id))
            if not heads:
                continue
            targets = [heads[r[4]] for r in entries]
        except Exception as exc:
            log.warning("Branch observation deferred task={} cause={}", task_id, type(exc).__name__)
            continue
        for ident, repos in batch:
            if _stopping:
                return None
            if ident in attempted or targets == [r[3] for r in repos]:
                continue
            attempted.add(ident)
            expected = dict(zip((r[4] for r in repos), targets, strict=True))
            try:
                async with lock_task(ident, blocking_timeout=0.1):
                    result = await run_db_txn(partial(_adopt, task_id=ident, expected=expected))
                    if result == "computing":
                        # Evidence completes independently while another task
                        # advances. Reconsider it after the next slow checkout.
                        attempted.discard(ident)
                        continue
            except LockAcquireTimeout:
                continue
            except updates.UpdateError as exc:
                if exc.code not in {"WRITER_ACTIVE", "DISCONNECT_REQUIRED"}:
                    log.warning("Baseline adoption deferred task={} code={} reason={}", ident, exc.code, str(exc)[:160])
            except Exception:
                log.exception("Cannot rebase sealed workspace {}", ident)
            if monotonic() - started >= 10:
                return True
    return False


async def _observe():
    try:
        for ident, operation, version in await run_db_txn(lambda db: list(_recoverable(db))):
            if _stopping:
                return
            try:
                async with lock_task(ident, blocking_timeout=0.1):
                    await run_db_txn(partial(_resume_preview, ident=ident, operation=operation, version=version))
            except (updates.UpdateError, LockAcquireTimeout):
                continue
        # A checkout can outlive a whole short turn. Re-read the active set
        # between expensive updates, without probing every unchanged task.
        attempted = set()
        while not _stopping and await _advance_one(attempted):
            pass
    except Exception:
        log.exception("Cannot observe target branches")


def kick():
    global _pending, _next
    if _stopping or monotonic() < _next or (_pending and not _pending.done()):
        return
    _next = monotonic() + 15
    _pending = asyncio.create_task(_observe(), name="collaboration-target-branches")

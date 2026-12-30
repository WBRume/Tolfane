"""Observe target branches and adopt them only between fenced idle turns."""

import asyncio
import hashlib
import os
import re
import threading
from collections import defaultdict
from functools import partial
from time import monotonic
from urllib.parse import urlsplit, urlunsplit

from sqlalchemy import case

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
KICK_INTERVAL_SECONDS = 15.0
WAKE_THROTTLE_SECONDS = 1.0
PROBE_TTL_SECONDS = 2.0
MAX_CONCURRENT_ADOPTIONS = 1

DISCOVERED = "discovered"
PREVIEWING = "previewing"
WAITING_TURN = "waiting_turn"
NEEDS_ACTION = "needs_action"
INSTALLED = "installed"
RECEIVABLE = "receivable"
ADVANCE_STATES = (DISCOVERED, PREVIEWING, WAITING_TURN, NEEDS_ACTION, INSTALLED, RECEIVABLE)

_pending = None
_next = 0.0
_wake_next = 0.0
_stopping = False
_wake_reason = None
_wake_again = False
_statuses: dict[str, dict] = {}
_probe_cache: dict[tuple, tuple[float, str]] = {}
_probe_locks: dict[tuple, threading.Lock] = {}
_probe_locks_guard = threading.Lock()
_inflight: set[tuple[str, str]] = set()
_adoption_semaphores: dict[tuple[int, int], asyncio.Semaphore] = {}


def start():
    global _stopping, _next, _wake_next, _wake_reason, _wake_again
    _stopping = False
    _next = 0.0
    _wake_next = 0.0
    _wake_reason = None
    _wake_again = False
    _statuses.clear()
    _probe_cache.clear()
    _probe_locks.clear()
    _adoption_semaphores.clear()


async def shutdown():
    global _stopping
    _stopping = True
    # Keep the task lease and the DB executor alive through a pending publish.
    if _pending and not _pending.done():
        await asyncio.shield(_pending)


def status(task_id: str | None = None):
    if task_id is not None:
        return dict(_statuses.get(task_id) or {})
    return {key: dict(value) for key, value in _statuses.items()}


def _set_status(task_id: str, state: str, **data):
    entry = {"state": state, "updated_at": monotonic(), **data}
    _statuses[str(task_id)] = entry
    return entry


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


def _canonical_repo(url: str) -> str:
    value = str(url or "").strip()
    if not value:
        return ""
    if "://" in value:
        parts = urlsplit(value)
        return urlunsplit((parts.scheme.lower(), parts.netloc.lower(), parts.path.rstrip("/"), parts.query, ""))
    if re.match(r"^[A-Za-z]:[\\/]", value) or value.startswith(("/", "\\")):
        return os.path.normcase(os.path.normpath(value))
    return value.rstrip("/")


def _target_ref(ref_type, branch) -> str:
    branch = str(branch or "")
    if branch.startswith(("refs/heads/", "refs/tags/")):
        return branch
    namespace = "refs/tags/" if (ref_type or "BRANCH") == "TAG" else "refs/heads/"
    return namespace + branch


def _auth_domain(task) -> tuple:
    meta = getattr(task, "task_meta_json", None)
    profile = meta.get("workspace_host") if isinstance(meta, dict) else None
    if isinstance(profile, dict):
        node = (profile.get("node_id"), profile.get("strategy"))
    else:
        node = (None, None)
    return (str(getattr(task, "workspace_id", "")), node[0], node[1])


def _probe_key(task, repo) -> tuple:
    return (
        *_auth_domain(task),
        _canonical_repo(repo.repo_url),
        _target_ref(getattr(repo, "ref_type", None) or "BRANCH", repo.branch_name),
    )


def _probe_lock(keys: tuple) -> threading.Lock:
    with _probe_locks_guard:
        lock = _probe_locks.get(keys)
        if lock is None:
            lock = threading.Lock()
            _probe_locks[keys] = lock
        return lock


def _cached_heads(store, task, rows):
    now = monotonic()
    result = {}
    for row in rows:
        entry = store.get(_probe_key(task, row))
        if not entry or entry[0] <= now:
            return None
        result[row.id] = entry[1]
    return result


def _probe(db, task_id, *, cache=None):
    task = db.get(Task, task_id)
    if not task or not _eligible(task):
        return {}
    rows = db.query(TaskRepository).filter_by(task_id=task.id).all()
    if not rows:
        return joint.call(task, "targets")
    store = _probe_cache if cache is None else cache
    cached = _cached_heads(store, task, rows)
    if cached is not None:
        return cached
    keys = tuple(sorted({_probe_key(task, row) for row in rows}))
    with _probe_lock(keys):
        cached = _cached_heads(store, task, rows)
        if cached is not None:
            return cached
        heads = joint.call(task, "targets")
        if isinstance(heads, dict):
            now = monotonic()
            for row in rows:
                target = heads.get(row.id)
                if target:
                    store[_probe_key(task, row)] = (now + PROBE_TTL_SECONDS, str(target))
        return heads


def _expected_version(task_id: str, expected: dict) -> str:
    parts = [str(task_id)]
    for repo_id, target in sorted(expected.items()):
        parts.append(f"{repo_id}:{target}")
    return hashlib.sha256("|".join(parts).encode()).hexdigest()[:16]


def _groups(db):
    rows = (
        db.query(Task, TaskRepository, CollaborationState)
        .join(TaskRepository, TaskRepository.task_id == Task.id)
        .join(CollaborationState, CollaborationState.task_id == Task.id)
        .filter(
            Task.status == "ROUND_COMPLETED",
            Task.execution_location == "SERVER",
            Task.baselined_at.is_(None),
            CollaborationState.snapshot_id.isnot(None),
        )
        # A target may change while a turn is running. Give waiting receivers
        # and recently sealed work priority over older inactive checkouts.
        .order_by(
            case((CollaborationState.sync_phase == "DELIVERY_PENDING", 0), else_=1),
            Task.last_activity_at.desc(),
            Task.id,
            TaskRepository.repository_id,
        )
    )
    tasks = defaultdict(list)
    owners = {}
    for task, repo, _state in rows:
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
            owners[task.id] = task
    batches = defaultdict(list)
    for task_id, items in tasks.items():
        if all((r[5] or "BRANCH") == "BRANCH" for r in items):
            task = owners[task_id]
            repo_key = tuple((r[0], _canonical_repo(r[2]), _target_ref(r[5] or "BRANCH", r[1])) for r in items)
            batches[(_auth_domain(task), repo_key)].append((task_id, items))
    return list(batches.values())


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


def _adopt(db, task_id, expected, *, discover_ms: float = 0.0, queue_ms: float = 0.0):
    discover_ms = round(float(discover_ms), 3)
    queue_ms = round(float(queue_ms), 3)
    task = db.get(Task, task_id)
    if not task or not _eligible(task):
        _set_status(task_id, WAITING_TURN, reason="ineligible", discover_ms=discover_ms, queue_ms=queue_ms)
        return None
    state = db.get(CollaborationState, task.id)
    if not state or followup.hold(db, task, state) or state.sync_phase not in {"READY", "DELIVERY_PENDING"}:
        _set_status(task_id, WAITING_TURN, reason="collaboration", discover_ms=discover_ms, queue_ms=queue_ms)
        return None
    rows = service.repository_metadata(db, task)
    before = {r["task_repository_id"]: r["base_commit_sha"] for r in rows}
    if before == expected or before.keys() != expected.keys():
        return None
    facts = joint.call(task, "evidence")
    if facts["status"] == "pending":
        _set_status(task_id, WAITING_TURN, reason="evidence_pending", discover_ms=discover_ms, queue_ms=queue_ms)
        return "computing"
    if facts["status"] not in {"verified", "review", "covered"} or facts.get("disputes"):
        _set_status(task_id, WAITING_TURN, reason="evidence", discover_ms=discover_ms, queue_ms=queue_ms)
        return None
    updates.idle(db, task)
    version = _expected_version(task.id, expected)
    _set_status(
        task_id,
        PREVIEWING,
        input_version=version,
        before=before,
        after=expected,
        discover_ms=discover_ms,
        queue_ms=queue_ms,
        installed=False,
    )
    adopt_started = monotonic()
    started = metrics.now()
    preview = updates.prepare(db, task, task.creator_id, automatic=True)
    if {r["id"]: r["target"] for r in preview["repositories"]} != expected:
        updates.discard(db, task, task.creator_id, preview["id"], preview["version"])
        _set_status(
            task_id,
            WAITING_TURN,
            reason="target_changed",
            input_version=version,
            preview=preview["state"],
            discover_ms=discover_ms,
            queue_ms=queue_ms,
            installed=False,
        )
        return None
    args = (db, task, task.creator_id, preview["id"], preview["version"])
    preview_state = preview["state"]
    applied_state = None
    if preview_state == "CONFLICTS":
        adaptation.create(
            *args, "基线同步。仅适配本任务与目标分支的冲突，保留新主干与本任务各自的业务改动。", auto_apply=True
        )
        final_state = NEEDS_ACTION
    else:
        # A finished preview is receivable, not installed, until apply succeeds.
        _set_status(
            task_id,
            RECEIVABLE,
            input_version=version,
            preview=preview_state,
            discover_ms=discover_ms,
            queue_ms=queue_ms,
            installed=False,
        )
        applied = updates.apply(*args)
        applied_state = applied.get("state") if isinstance(applied, dict) else None
        final_state = INSTALLED if applied_state == "APPLIED" else RECEIVABLE
    adopt_ms = round((monotonic() - adopt_started) * 1000, 3)
    absorbed = bool(preview.get("absorbed"))
    _set_status(
        task_id,
        final_state,
        input_version=version,
        preview=preview_state,
        applied_state=applied_state,
        discover_ms=discover_ms,
        queue_ms=queue_ms,
        adopt_ms=adopt_ms,
        installed=final_state == INSTALLED,
        absorbed=absorbed,
    )
    metrics.record(
        db,
        task.id,
        task.id,
        "baseline_sync",
        started,
        metadata={
            "before": before,
            "after": expected,
            "preview": preview_state,
            "state": final_state,
            "installed": final_state == INSTALLED,
            "absorbed": absorbed,
            "discover_ms": discover_ms,
            "queue_ms": queue_ms,
            "adopt_ms": adopt_ms,
        },
    )
    return None


def _adoption_semaphore() -> asyncio.Semaphore:
    limit = max(1, int(MAX_CONCURRENT_ADOPTIONS))
    loop = asyncio.get_running_loop()
    key = (id(loop), limit)
    semaphore = _adoption_semaphores.get(key)
    if semaphore is None:
        semaphore = asyncio.Semaphore(limit)
        _adoption_semaphores[key] = semaphore
    return semaphore


async def _collect_queue(batches, attempted):
    queue: list[dict] = []
    queued: set[tuple[str, str]] = set()
    for batch in batches:
        if _stopping:
            return None
        if not batch:
            continue
        tasks = await _probe_batch(batch, attempted)
        for ident, expected, version, discover_ms in tasks:
            key = (ident, version)
            if key in queued or key in _inflight:
                continue
            queued.add(key)
            _inflight.add(key)
            queue.append(
                {
                    "task_id": ident,
                    "expected": expected,
                    "version": version,
                    "discover_ms": discover_ms,
                    "queued_at": monotonic(),
                    "key": key,
                }
            )
            _set_status(
                ident,
                DISCOVERED,
                input_version=version,
                expected=expected,
                discover_ms=discover_ms,
            )
    return queue


async def _probe_batch(batch, attempted):
    task_id = batch[0][0]
    discover_started = monotonic()
    try:
        heads = await run_db_txn(partial(_probe, task_id=task_id))
    except Exception as exc:
        log.warning("Branch observation deferred task={} cause={}", task_id, type(exc).__name__)
        return []
    if not heads:
        return []
    discover_ms = round((monotonic() - discover_started) * 1000, 3)
    found = []
    for ident, repos in batch:
        try:
            targets = [heads[r[4]] for r in repos]
        except KeyError:
            continue
        if ident in attempted or targets == [r[3] for r in repos]:
            continue
        expected = dict(zip((r[4] for r in repos), targets, strict=True))
        found.append((ident, expected, _expected_version(ident, expected), discover_ms))
    return found


async def _try_adopt(ident, item, queue_ms, attempted):
    try:
        async with lock_task(ident, blocking_timeout=0.1):
            result = await run_db_txn(
                partial(
                    _adopt,
                    task_id=ident,
                    expected=item["expected"],
                    discover_ms=item["discover_ms"],
                    queue_ms=queue_ms,
                )
            )
            if result == "computing":
                # Evidence completes independently while another task advances.
                attempted.discard(ident)
    except LockAcquireTimeout:
        _set_status(
            ident,
            WAITING_TURN,
            reason="task_locked",
            input_version=item["version"],
            discover_ms=item["discover_ms"],
            queue_ms=queue_ms,
            installed=False,
        )
    except updates.UpdateError as exc:
        waiting = exc.code in {"WRITER_ACTIVE", "DISCONNECT_REQUIRED"}
        _set_status(
            ident,
            WAITING_TURN if waiting else NEEDS_ACTION,
            reason=exc.code,
            error=None if waiting else str(exc)[:160],
            input_version=item["version"],
            discover_ms=item["discover_ms"],
            queue_ms=queue_ms,
            installed=False,
        )
        if not waiting:
            log.warning("Baseline adoption deferred task={} code={} reason={}", ident, exc.code, str(exc)[:160])
    except Exception:
        log.exception("Cannot rebase sealed workspace {}", ident)
        _set_status(
            ident,
            NEEDS_ACTION,
            reason="error",
            input_version=item["version"],
            discover_ms=item["discover_ms"],
            queue_ms=queue_ms,
            installed=False,
        )


async def _advance_one(attempted):
    started = monotonic()
    batches = await run_db_txn(_groups)
    if _stopping:
        return None
    queue = await _collect_queue(batches, attempted)
    if queue is None:
        return None
    try:
        for item in queue:
            if _stopping:
                return None
            ident = item["task_id"]
            if ident in attempted:
                _inflight.discard(item["key"])
                continue
            attempted.add(ident)
            try:
                async with _adoption_semaphore():
                    queue_ms = round(max(0.0, monotonic() - item["queued_at"]) * 1000, 3)
                    await _try_adopt(ident, item, queue_ms, attempted)
            finally:
                _inflight.discard(item["key"])
            if monotonic() - started >= 10:
                return True
        return False
    finally:
        for item in queue:
            _inflight.discard(item["key"])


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


def _schedule(delay: float):
    global _pending, _next
    _next = monotonic() + delay
    _pending = asyncio.create_task(_observe(), name="collaboration-target-branches")
    _pending.add_done_callback(_observe_done)


def _observe_done(task):
    global _wake_again, _wake_next
    if _wake_again and not _stopping:
        _wake_again = False
        _wake_next = 0.0
        wake("coalesced")


def kick():
    """Compatibility entry: low-frequency periodic observation with de-dupe."""
    if _stopping or monotonic() < _next or (_pending and not _pending.done()):
        return
    _schedule(KICK_INTERVAL_SECONDS)


def wake(reason: str = "event"):
    """Short-throttle wake-up for new targets, turn seals, receives or idle events."""
    global _wake_next, _wake_reason, _wake_again
    if _stopping:
        return
    if _pending and not _pending.done():
        _wake_again = True
        _wake_reason = reason
        return
    now = monotonic()
    if now < _wake_next:
        return
    _wake_next = now + WAKE_THROTTLE_SECONDS
    _wake_reason = reason
    _schedule(KICK_INTERVAL_SECONDS)

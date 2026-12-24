"""Read-only, pairwise comparison of published task snapshots. Never publish previews."""

from pathlib import Path
from tempfile import TemporaryDirectory

from pydantic import BaseModel, Field

from app.core.subprocess_runner import ProcessTimeoutError, run_git
from app.domains.task.models.task import SddTask, TaskType
from app.domains.task.models.task_repository import SddTaskRepository

from . import content, identity, manifest_store, review, service
from .models import CollaborationState

MAX_PEERS = 8
MAX_FILES = 300
MAX_BYTES = 256 * 1024


class Selection(BaseModel):
    task_repository_id: str = Field(max_length=36)
    path: str = Field(max_length=4096)
    peer_id: str = Field(max_length=36)
    peer_snapshot_id: str = Field(max_length=36)


class ParallelReview(BaseModel):
    snapshot_id: str = Field(max_length=36)
    selection: Selection | None = None
    revision: str | None = Field(default=None, max_length=64)


def _cut(db, task, state):
    if not service.managed(state) or task.business_state != "TASK_IN_PROGRESS" or task.baselined_at:
        return None, []
    service._check_session(state, task)
    repositories = service._check_repositories(db, state, task)
    current = state.snapshot_id
    if state.sync_phase in service.ACTIVE_PHASES:
        current = state.progress_snapshot_id or current
    return current, repositories


def _baseline(db, task, repositories):
    saved = review.saved_baseline(db, task.id, review.baseline_key(repositories))
    return manifest_store.read_manifest(db, saved) if saved else None


def _peers(db, task, ids, peer_id):
    query = (
        db.query(SddTask, CollaborationState)
        .join(CollaborationState, CollaborationState.task_id == SddTask.id)
        .filter(
            SddTask.workspace_id == task.workspace_id,
            SddTask.id != task.id,
            SddTask.execution_location == "SERVER",
            SddTask.task_type == TaskType.DEVELOPMENT,
            SddTask.business_state == "TASK_IN_PROGRESS",
            SddTask.baselined_at.is_(None),
            CollaborationState.snapshot_id.isnot(None),
            CollaborationState.sync_phase != "OFF",
            SddTask.id.in_(db.query(SddTaskRepository.task_id).filter(SddTaskRepository.repository_id.in_(ids))),
        )
    )
    if peer_id:
        query = query.filter(SddTask.id == peer_id)
    return query.order_by(CollaborationState.updated_at.desc(), SddTask.id).limit(MAX_PEERS + 1).all()


def _text(task, file):
    if not file:
        return None
    raw = content.ObjectStore(task).read(file["sha256"])
    if len(raw) > MAX_BYTES or b"\0" in raw:
        raise ValueError("Not a small text file")
    return identity.lf_text(raw).decode("utf-8")


def _preview(task, peer, base, mine, other, same_base):
    if any(f and (f["size"] > MAX_BYTES or f["mode"] == "120000") for f in (base, mine, other)):
        return {"status": "unsupported"}
    try:
        left, right = _text(task, mine), _text(peer, other)
        pair = {"mine": left, "other": right}
        if not same_base:
            return {**pair, "status": "different_base"}
        if not base or not mine or not other or len({f["mode"] for f in (base, mine, other)}) != 1:
            return {**pair, "status": "structural"}
        # Fixed filenames in a private directory. No checkout, index or collaboration store receives the output.
        with TemporaryDirectory(prefix="parallel-review-") as root:
            for name, text in (("mine", left), ("base", _text(task, base)), ("other", right)):
                (Path(root) / name).write_bytes(text.encode("utf-8"))
            result = run_git(
                ["merge-file", "-p", "mine", "base", "other"], cwd=root, decode_text=False, timeout_seconds=3
            )
        if result.returncode == 0:
            return {**pair, "status": "combined", "combined": result.stdout.decode("utf-8")}
        if 0 < result.returncode <= 127:
            return {**pair, "status": "conflict"}
    except (OSError, ValueError, ProcessTimeoutError):
        pass
    return {"status": "unsupported"}


def _changed(old, new, selection):
    paths = {}
    keys = [(selection.task_repository_id, selection.path)] if selection else sorted(old.keys() | new.keys())
    for rid, path in keys:
        key = (rid, path)
        if not identity.same_file(old.get(key), new.get(key)):
            paths.setdefault(rid, []).append(path)
    return paths


def _overlaps(db, peer, published, repos, old, new, changed):
    original = None
    for repo in published["repositories"]:
        ours = repos.get(repo.get("repository_id"))
        if not ours or (ours["repo_url"], ours["branch_name"]) != (repo["repo_url"], repo["branch_name"]):
            continue
        rid = ours["task_repository_id"]
        if rid not in changed:
            continue
        same_base = ours["base_commit_sha"] == repo["base_commit_sha"]
        if not same_base and original is None:
            baseline = _baseline(db, peer, service.repository_metadata(db, peer))
            if not baseline:
                raise ValueError("Peer baseline is not available")
            original = review._entries(baseline)
        files = {f["path"]: f for f in repo["files"]}
        for path in changed[rid]:
            key = (rid, path)
            other = files.get(path)
            prior = old.get(key) if same_base else original.get((repo["task_repository_id"], path))
            if not identity.same_file(prior, other) and not identity.same_file(new.get(key), other):
                yield key, other, same_base


def _versions(db, task, repos, selection):
    rows = _peers(db, task, list(repos), selection.peer_id if selection else None) if repos else []
    partial = len(rows) > MAX_PEERS
    versions = []
    for peer, state in rows[:MAX_PEERS]:
        try:
            snapshot_id, _ = _cut(db, peer, state)
        except service.CollaborationError:
            partial = True
            continue
        if snapshot_id and (not selection or snapshot_id == selection.peer_snapshot_id):
            versions.append((peer, snapshot_id))
    return versions, partial


def compare(db, task, request: ParallelReview):
    """Poll snapshot identities first. Unchanged peers need no inventory decompression."""
    selection = request.selection
    current, repositories = _cut(db, task, service._state(db, task.id, lock=False))
    if not current or current != request.snapshot_id:
        service._fail("REVIEW_CHANGED", "Task snapshot changed")
    repos = {r["repository_id"]: r for r in repositories if r.get("repository_id")}
    versions, partial = _versions(db, task, repos, selection)
    revision = content.digest([current, [(p.id, p.name, sid) for p, sid in versions]])
    if not selection and not partial and revision == request.revision:
        return {"unchanged": True}
    if not versions and not selection:
        return {"items": [], "partial": partial, "revision": revision}
    baseline = _baseline(db, task, repositories)
    if not baseline:
        service._fail("REVIEW_CHANGED", "Review baseline changed")
    old = review._entries(baseline)
    new = review._entries(service.get_snapshot(db, task.id, current))
    changed = _changed(old, new, selection)
    items = []
    for peer, snapshot_id in versions:
        try:
            published = service.get_snapshot(db, peer.id, snapshot_id)
            for key, other, same_base in _overlaps(db, peer, published, repos, old, new, changed):
                if selection:
                    return _preview(task, peer, old.get(key), new.get(key), other, same_base)
                if len(items) >= MAX_FILES:
                    return {"items": items, "partial": True}
                items.append(
                    {
                        "task_repository_id": key[0],
                        "path": key[1],
                        "peer_id": peer.id,
                        "name": peer.name,
                        "peer_snapshot_id": snapshot_id,
                        "same_base": same_base,
                    }
                )
        except ValueError:
            partial = True
    if selection:
        service._fail("REVIEW_CHANGED", "Parallel version changed")
    return {"items": items, "partial": partial, "revision": None if partial else revision}

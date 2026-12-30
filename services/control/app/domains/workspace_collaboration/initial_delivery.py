"""Publish the initial cloud cut relative to the canonical Git checkout."""

import hashlib
from base64 import b64encode
from operator import itemgetter
from time import perf_counter

from loguru import logger
from pydantic_core import to_json


def response(snapshot_header: dict, delivery: dict) -> dict:
    return {
        "checkout": delivery["checkout"],
        "target": {**snapshot_header, "repositories": delivery["changes"]},
    }


def read(db, task_id: str, snapshot_id: str) -> dict:
    from . import service

    snapshot = service.snapshot_record(db, task_id, snapshot_id)
    delivery = snapshot.manifest_json.get("checkout_delivery")
    if not delivery:
        raise service.CollaborationError("CHECKOUT_DELIVERY_NOT_FOUND", "Initial checkout delivery not found", 404)
    header = {key: value for key, value in snapshot.manifest_json.items() if key != "checkout_delivery"}
    return response(header, delivery)


def checkout_delta(db, task_id: str, anchor: str, target: dict) -> dict:
    """An anonymous checkout is a transport reference, never a receipt."""
    from . import manifest_store
    from .models import CollaborationSnapshot

    row = (
        db.query(CollaborationSnapshot)
        .filter_by(task_id=task_id, source="INITIAL")
        .order_by(CollaborationSnapshot.created_at.desc(), CollaborationSnapshot.id.desc())
        .first()
    )
    if row is None:
        return target
    if row.manifest_json["repository_set_digest"] != target["repository_set_digest"]:
        # A checkout first received after the branch moved has no INITIAL
        # record for that tip. Only accept an exact canonical tree witness.
        from app.domains.task.models.task import Task

        from . import content, review, service

        task = db.get(Task, task_id)
        repositories = service.repository_metadata(db, task)
        if content.digest(repositories) != target["repository_set_digest"]:
            return target
        canonical = review.build_baseline(task, service._ensure_store(db, task), repositories, canonical=True)
        proofs, changes = between(canonical, target["repositories"])
        if checkout_anchor(target, proofs) != anchor:
            return target
        return {**target, "delta": {"base_snapshot_id": anchor}, "repositories": changes}
    delivery = row.manifest_json.get("checkout_delivery")
    if not delivery:
        return target
    base = manifest_store.read_manifest(db, row)
    return from_checkout(base, delivery, target, anchor)


def checkout_anchor(manifest: dict, proofs: list[dict]) -> str:
    rows = sorted((r["task_repository_id"], r["base_commit_sha"], r["files_digest"]) for r in proofs)
    identity = [manifest["task_id"], manifest["repository_set_digest"], rows]
    return "checkout:" + hashlib.sha256(to_json(identity)).hexdigest()


def from_checkout(initial: dict, delivery: dict, target: dict, anchor: str) -> dict:
    if (initial["task_id"], initial["repository_set_digest"]) != (target["task_id"], target["repository_set_digest"]):
        return target
    # A checkout and the initial working copy can differ, e.g. .gitattributes.
    # Compose both cuts, preserving raw hashes needed for permit verification.
    changes = {r["task_repository_id"]: r for r in delivery["changes"]}
    if checkout_anchor(initial, delivery["checkout"]) != anchor:
        proofs = [{**repo, "files_digest": files_digest(repo["files"])} for repo in initial["repositories"]]
        if checkout_anchor(initial, proofs) != anchor:
            return target
        changes = {}
    bases = {r["task_repository_id"]: r for r in initial["repositories"]}
    repositories = []
    for repo in target["repositories"]:
        key = repo["task_repository_id"]
        original = bases[key]
        if original["base_commit_sha"] != repo["base_commit_sha"]:
            return target
        before = {f["path"]: f for f in original["files"]}
        now = {f["path"]: f for f in repo["files"]}
        delta = changes.get(key, {})
        forced = {f["path"] for f in delta.get("files", [])}
        # An initial addition subsequently removed might never have existed
        # in the checkout. Never infer a delete from an ambiguous path.
        if not forced <= now.keys():
            return target
        removed = (before.keys() | set(delta.get("deleted", []))) - now.keys()
        repositories.append(
            {
                **repo,
                "files": [f for name, f in now.items() if name in forced or before.get(name) != f],
                "deleted": sorted(removed),
            }
        )
    return {**target, "delta": {"base_snapshot_id": anchor}, "repositories": repositories}


def files_digest(files: list[dict]) -> str:
    # Same canonical JSON arrays as the desktop. A tuple projection and direct
    # UTF-8 encoding avoid a second manifest-sized Python string.
    fields = itemgetter("path", "sha256", "content_sha256", "size", "mode")
    rows = list(map(fields, sorted(files, key=itemgetter("path"))))
    return hashlib.sha256(to_json(rows)).hexdigest()


def between(base: list[dict], target: list[dict]) -> tuple[list[dict], list[dict]]:
    previous = {repo["task_repository_id"]: repo for repo in base}
    proofs, changes = [], []
    for repo in target:
        identifier = repo["task_repository_id"]
        committed = previous[identifier]["files"]
        proofs.append(
            {
                "task_repository_id": identifier,
                "base_commit_sha": repo["base_commit_sha"],
                "files_digest": files_digest(committed),
            }
        )
        if committed is repo["files"]:
            changes.append({**repo, "files": [], "deleted": []})
        else:
            remaining = {row["path"]: row for row in committed}
            changed = [row for row in repo["files"] if remaining.pop(row["path"], None) != row]
            changes.append({**repo, "files": changed, "deleted": list(remaining)})
    return proofs, changes


def _is_committed_cut(task_root, current, payload, trees) -> bool:
    from . import content

    parts = {part["relative"]: part["tree"] for part in payload["partitions"]}
    for repo, tree in zip(current, trees, strict=True):
        root = task_root / repo["rel_path"]
        revision = repo["base_commit_sha"]
        if tree != parts.get(repo["rel_path"]):
            return False
        # The same immutable tree proves object bytes and modes. Check scope
        # separately because snapshot export also uses the live index/ignore rules.
        prefix = repo["rel_path"] + "/"
        nested = [item["rel_path"][len(prefix) :] for item in current if item["rel_path"].startswith(prefix)]
        entries = dict.fromkeys(
            content.git(root, ["ls-tree", "-r", "-z", "--name-only", revision]).decode().split("\0")[:-1]
        )
        public = {name for name in entries if not content._excluded_export(name, entries, nested)}
        if public != {file["path"] for file in repo["files"]}:
            return False
    return True


def capture(task_root, store, repositories: list[dict], snapshot_id: str) -> dict:
    from . import content, manifest_store

    started = perf_counter()
    current, payload = content.capture_cut(task_root, store, repositories, stable=True)
    captured = perf_counter()
    trees = [
        content.git(task_root / repo["rel_path"], ["rev-parse", repo["base_commit_sha"] + "^{tree}"]).decode().strip()
        for repo in repositories
    ]
    canonical = (
        current
        if _is_committed_cut(task_root, current, payload, trees)
        else store.canonical_checkout(task_root, repositories, trees)
    )
    committed = perf_counter()
    proofs, changes = between(canonical, current)
    digest, packed = manifest_store.pack_repositories(current)
    content.attach_capture(store.root, digest, snapshot_id)
    logger.info(
        "Collaboration checkout delivery: task={} files={} changed={} captured_ms={:.1f} committed_ms={:.1f} delta_ms={:.1f}",
        store.task_id,
        sum(len(repo["files"]) for repo in current),
        sum(len(repo["files"]) + len(repo["deleted"]) for repo in changes),
        (captured - started) * 1000,
        (committed - captured) * 1000,
        (perf_counter() - committed) * 1000,
    )
    from .joint import identity

    return {
        "digest": digest,
        "packed": b64encode(packed).decode("ascii"),
        "checkout": proofs,
        "changes": changes,
        "development_digest": identity(current),
    }

"""Short-lived grants for exactly one full independent manifest and native binding."""

import base64
import hashlib
import json
import time
from datetime import datetime
from functools import lru_cache
from threading import Lock

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from pydantic_core import from_json

from app.config import settings

from . import initial_delivery, joint, manifest_store, permit_timing


@lru_cache
def _key():
    seed = hashlib.sha256(b"workspace-delivery-v1\0" + settings.JWT_SECRET_KEY.encode()).digest()
    return Ed25519PrivateKey.from_private_bytes(seed)


def public_key():
    raw = _key().public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
    return base64.b64encode(raw).decode()


def _repositories(repositories):
    return sorted(
        [
            r["task_repository_id"],
            r["repository_id"],
            r["branch_name"],
            r["rel_path"],
            r["base_commit_sha"],
            initial_delivery.files_digest(r["files"]),
        ]
        for r in repositories
    )


# Only immutable repository tuples may be shared across requests. Each
# issuance reads and verifies the bytes again before looking up their digest.
_proofs = {}
_proof_lock = Lock()


def _verified_repositories(db, snapshot):
    key = (snapshot.task_id, snapshot.content_digest)
    if db is not None:
        root = manifest_store.read_tree_root(db, snapshot)
        permit_timing.mark("inventory")
        rows = manifest_store.repository_proofs(root)
        permit_timing.mark("parse")
        with _proof_lock:
            found = _proofs.get(key)
            if found is not None and found == rows:
                return found
            if len(_proofs) >= 128:
                _proofs.pop(next(iter(_proofs)))
            _proofs[key] = rows
        return rows
    permit_timing.mark("inventory")
    raw = manifest_store.verified_inventory(db, snapshot)
    with _proof_lock:
        found = _proofs.get(key)
    if found is not None:
        return found
    # Intern only repeated field names. Paths and hashes are high-cardinality.
    repositories = from_json(raw, cache_strings="keys", allow_inf_nan=False)
    permit_timing.mark("parse")
    rows = tuple(tuple(r) for r in _repositories(repositories))
    with _proof_lock:
        if len(_proofs) >= 128:
            _proofs.pop(next(iter(_proofs)))
        _proofs[key] = rows
    return rows


def message(target, grant, repositories=None):
    repos = _repositories(target["repositories"]) if repositories is None else repositories
    body = [
        "delivery",
        grant["purpose"],
        grant["binding_id"],
        grant["expires"],
        grant["version"],
        target["task_id"],
        target["snapshot_id"],
        target["source"],
        target["session_generation"],
        target["session_revision"],
        target["workspace_revision"],
        target["repository_set_digest"],
        repos,
        grant["projections"],
    ]
    return json.dumps(body, separators=(",", ":"), ensure_ascii=False).encode()


def finalize(db, task, user_id, request):
    return issue(db, task, user_id, request, prepared=request.version)


def _input_receipt(task, state, target, user_id, request, repositories):
    from . import service

    # Only a receipt may refer to the cut immediately preceding execution.
    # The signed purpose cannot be replayed as a checkout or file write.
    if not service.managed(state) or not state.enabled:
        service._fail("INPUT_REQUIRED", "No active local handoff")
    if (
        request.snapshot_id != state.input_snapshot_id
        or target["source"] != "HUMAN_HANDOFF"
        or state.input_cut_seq is None
        or target["repository_set_digest"] != state.repository_set_digest
    ):
        service._fail("SNAPSHOT_CHANGED", "Input is no longer current")
    if (
        user_id != state.driver_user_id
        or request.binding_id != state.binding_id
        or state.lease_expires_at <= datetime.utcnow()
    ):
        service._fail("DRIVER_REQUIRED", "Input receipt belongs to the active driver")
    current = (task.session_generation, task.session_revision)
    capture = (target["session_generation"], target["session_revision"])
    if capture != current and not (
        state.input_submission_id
        and capture[1] + 1 == current[1]
        and (capture[0] == current[0] or (capture[0], current[0]) == (0, 1))
    ):
        service._fail("SESSION_CHANGED", "Input belongs to a different turn")
    return _sign(target, request.binding_id, "input", "", [], repositories)


_TRANSIENT_REVIEW = frozenset({"pending", "delivery_checking"})
_REVIEW_WAIT_SECONDS = 2.0
_REVIEW_POLL_SECONDS = 0.05


def _current_review(db, task, state, handoff, prepared, accepted_review):
    # Only accept() supplies its just-completed locked assessment. Finalizing
    # an apply permit always fetches the current remote target again.
    if accepted_review is not None and prepared is None and not handoff:
        return accepted_review
    return joint.assessment(db, task, state, issue=not handoff)


def _settle_review(db, task, state, handoff, prepared, accepted_review, review, snapshot_id):
    """Wait briefly while the node is still computing proof or merge trials."""
    from . import service

    if (
        handoff
        or accepted_review is not None
        or not review
        or review["status"] not in _TRANSIENT_REVIEW
        or review["snapshot_id"] != snapshot_id
    ):
        return review
    deadline = time.monotonic() + _REVIEW_WAIT_SECONDS
    while review and review["status"] in _TRANSIENT_REVIEW and time.monotonic() < deadline:
        time.sleep(_REVIEW_POLL_SECONDS)
        review = _current_review(db, task, state, handoff, prepared, accepted_review)
    if not review:
        service._fail("DELIVERY_HELD", "Delivery requires review")
    if review["status"] in _TRANSIENT_REVIEW and review["snapshot_id"] == snapshot_id:
        service._fail("TASK_BUSY", "Delivery verification is still running; retry shortly")
    return review


def issue(db, task, user_id, request, *, prepared=None, accepted_review=None):
    from . import service

    # Sealing a large output can hold the task row longer than the request.
    # Use the same retryable lock refusal as the capture path. Never sign a
    # permit against an unlocked or stale row.
    state = service._state(db, task.id, nowait=True)
    snapshot = service.snapshot_record(db, task.id, request.snapshot_id)
    target = snapshot.manifest_json
    permit_timing.mark("snapshot")
    repositories = _verified_repositories(db, snapshot)
    permit_timing.mark("proof")
    version = ""
    projections = []
    managed = service.managed(state)
    if managed:
        service._check_session(state, task)
        service._check_repositories(db, state, task)
    if getattr(request, "input_receipt", False):
        if prepared is not None:
            service._fail("INPUT_REQUIRED", "Cannot stage an input receipt")
        return _input_receipt(task, state, target, user_id, request, repositories)
    if (target["session_generation"], target["session_revision"]) != (task.session_generation, task.session_revision):
        service._fail("SESSION_CHANGED", "Session changed")
    if managed:
        latest = (
            state.progress_snapshot_id if state.sync_phase in service.ACTIVE_PHASES else None
        ) or state.snapshot_id
        handoff = request.snapshot_id == state.input_snapshot_id and target["source"] == "HUMAN_HANDOFF"
        if request.snapshot_id != latest and not handoff:
            service._fail("SNAPSHOT_CHANGED", "Snapshot changed")
        review = _settle_review(
            db,
            task,
            state,
            handoff,
            prepared,
            accepted_review,
            _current_review(db, task, state, handoff, prepared, accepted_review),
            request.snapshot_id,
        )
        if joint.context(task) and joint.context(task)["running"] and not review and not handoff:
            service._fail("DELIVERY_HELD", "Awaiting the first sealed revision")
        if review and not handoff:
            if not review["allow"] or review["snapshot_id"] != request.snapshot_id:
                service._fail("DELIVERY_HELD", "Delivery requires review")
            if review["accepted"] and (
                user_id != state.driver_user_id
                or request.binding_id != state.binding_id
                or state.lease_expires_at <= datetime.utcnow()
            ):
                service._fail("DRIVER_REQUIRED", "Manual receipt belongs to the active driver")
            version = review["version"]
            if review.get("delivery"):
                projections = [
                    [r["repository"], r["target"], r["tree"], r["patch"]] for r in review["delivery"]["repositories"]
                ]
    elif target["source"] != "DOWNLOAD" or target["repository_set_digest"] != service.content.digest(
        service.repository_metadata(db, task)
    ):
        service._fail("DELIVERY_HELD", "Not a current download")
    # Initial checkout and local input already have a captured inventory. A
    # cold download needs the same preflight even without a PR projection.
    stage = bool(projections) or target["source"] in {"AGENT_OUTPUT", "PROGRESS", "RESTORE", "DOWNLOAD"}
    if stage and not version:
        version = service.content.digest([task.id, request.snapshot_id, request.binding_id])
    if prepared is not None and (not stage or prepared != version):
        service._fail("JOINT_CHANGED", "Prepared delivery no longer matches the branch or review")
    purpose = "stage" if stage and prepared is None else "apply"
    permit_timing.mark("review")
    grant = _sign(target, request.binding_id, purpose, version, projections, repositories)
    permit_timing.mark("sign")
    return grant


def _sign(target, binding_id, purpose, version, projections, repositories):
    grant = {"binding_id": binding_id, "expires": int(time.time() * 1000) + 30000, "version": version}
    grant["purpose"] = purpose
    grant["projections"] = projections
    grant["signature"] = base64.b64encode(_key().sign(message(target, grant, repositories))).decode()
    return grant

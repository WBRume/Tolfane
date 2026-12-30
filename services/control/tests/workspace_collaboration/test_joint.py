"""Review acceptance is scoped to the running author and driver."""

from types import SimpleNamespace

import pytest
from workspace_collaboration import test_service as shared

from app.domains.workspace_collaboration import joint, permit, service
from app.domains.workspace_collaboration.models import CollaborationState

environment = shared.environment
pytestmark = pytest.mark.usefixtures("storage_root")


def test_review_acceptance_is_scoped_to_revision_driver_and_lease(environment, monkeypatch):
    db, task, _ = environment
    state = shared.enabled(environment)
    snapshot = state["snapshot_id"]
    task.task_meta_json = {
        **task.task_meta_json,
        "joint": {
            "job": "job",
            "epoch": 1,
            "running": False,
            "snapshot": snapshot,
            "revision": "revision",
            "matches": True,
            "cancelled": False,
        },
    }
    facts = {
        "key": "a" * 64,
        "revision": "revision",
        "status": "review",
        "members": {"a": "revision"},
        "runs": [],
        "paths": [],
        "path_count": 0,
    }
    monkeypatch.setattr(joint, "call", lambda *a, **k: facts)
    request = SimpleNamespace(snapshot_id=snapshot, binding_id=state["binding_id"])
    decision = SimpleNamespace(snapshot_id=snapshot, version=facts["key"], **shared.fence(state))
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    assert joint.accept(db, task, "u", decision)["joint"]["accepted"]
    assert permit.issue(db, task, "u", request)["version"] == facts["key"]
    with pytest.raises(service.CollaborationError, match="driver"):
        permit.issue(db, task, "guest", request)
    facts["key"] = "b" * 64
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    facts["key"] = decision.version
    db.get(CollaborationState, task.id).lease_epoch += 1
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)


def test_clean_delivery_requires_no_business_verdict_and_approval_expires_on_new_tip(environment, monkeypatch):
    db, task, _ = environment
    state = shared.enabled(environment)
    snapshot = state["snapshot_id"]
    joint.save(
        task,
        {
            "job": "job",
            "epoch": 1,
            "running": False,
            "snapshot": snapshot,
            "revision": "revision",
            "matches": True,
            "cancelled": False,
        },
    )
    facts = {
        "key": "a" * 64,
        "revision": "revision",
        "status": "verified",
        "members": {task.id: "revision"},
        "runs": [{"label": "replay", "status": "passed", "count": 1}],
        "paths": ["repo/x.ts"],
        "path_count": 1,
    }
    repo = {
        "repository": "r",
        "base": "base",
        "target": "base",
        "tree": "tree",
        "patch": "patch",
        "limited": False,
        "order": [task.id],
    }
    plan = {"status": "ready", "version": "1" * 64, "repositories": [repo]}

    def call(task, action, **kwargs):
        assert action in {"evidence", "delivery"}
        return facts if action == "evidence" else plan

    monkeypatch.setattr(joint, "call", call)
    request = SimpleNamespace(snapshot_id=snapshot, binding_id=state["binding_id"])
    stage = permit.issue(db, task, "u", request)
    assert stage["purpose"] == "stage"
    assert stage["projections"] == [["r", "base", "tree", "patch"]]
    prepared = SimpleNamespace(**vars(request), version=stage["version"])
    applied = permit.finalize(db, task, "u", prepared)
    assert applied["purpose"] == "apply" and applied["signature"] != stage["signature"]
    # The owner may review the patch for editing, but the order still
    # says waiting. A new target must invalidate this approval.
    plan.update(status="waiting", version="4" * 64)
    repo.update(status="waiting", waiting=["peer"])
    review = joint.assessment(db, task, db.get(CollaborationState, task.id))
    assert review["status"] == "review" and not review["allow"]
    assert review["delivery"]["status"] == "waiting"
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    decision = SimpleNamespace(snapshot_id=snapshot, version=review["version"], **shared.fence(state))
    state = joint.accept(db, task, "u", decision)
    assert state["joint"]["accepted"]
    assert state["stage_grant"]["purpose"] == "stage"
    assert state["stage_grant"]["projections"] == stage["projections"]
    assert "patch" not in state["joint"]["delivery"]["repositories"][0]
    assert permit.issue(db, task, "u", request)["projections"] == stage["projections"]
    plan.update(status="ready")
    repo.update(target="next", tree="rebased", status="ready", waiting=[])
    plan.update(version="2" * 64)
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    review = joint.assessment(db, task, db.get(CollaborationState, task.id))
    decision = SimpleNamespace(snapshot_id=snapshot, version=review["version"], **shared.fence(state))
    assert joint.accept(db, task, "u", decision)["joint"]["accepted"]
    with pytest.raises(service.CollaborationError, match="Prepared delivery"):
        permit.finalize(db, task, "u", prepared)
    assert permit.issue(db, task, "u", request)["projections"] == [["r", "next", "rebased", "patch"]]
    repo.update(target="later")
    plan.update(version="3" * 64)
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    facts.update(status="independent_failed")
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)

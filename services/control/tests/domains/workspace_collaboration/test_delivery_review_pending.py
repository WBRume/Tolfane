"""Transient joint proof and merge checks must stay retryable, not become review gates."""

from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import joint, permit, service
from tests.workspace_collaboration import test_service as shared

environment = shared.environment
pytestmark = pytest.mark.usefixtures("storage_root")


def _closed_joint(environment, status="pending"):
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
        "status": status,
        "members": {task.id: "revision"},
        "runs": [],
        "paths": ["repo/x.py"] if status == "verified" else [],
        "path_count": 1 if status == "verified" else 0,
    }
    request = SimpleNamespace(snapshot_id=snapshot, binding_id=state["binding_id"])
    return db, task, state, facts, request


def _plan(plan_status="ready", **repo_overrides):
    repo = {
        "repository": "r",
        "base": "base",
        "target": "base",
        "tree": "tree",
        "patch": "patch",
        "limited": False,
        "order": ["task"],
        **repo_overrides,
    }
    return {"status": plan_status, "version": "1" * 64, "repositories": [repo]}


def test_pending_proof_is_retryable_busy_instead_of_delivery_held(environment, monkeypatch):
    db, task, _, facts, request = _closed_joint(environment, "pending")
    monkeypatch.setattr(joint, "call", lambda *a, **k: facts)
    monkeypatch.setattr(permit, "_REVIEW_WAIT_SECONDS", 0.0)
    with pytest.raises(service.CollaborationError) as error:
        permit.issue(db, task, "u", request)
    assert error.value.code == "TASK_BUSY"
    assert "review" not in str(error.value).lower()


def test_pending_reassessment_waits_then_issues_verified_stage_grant(environment, monkeypatch):
    db, task, _, facts, request = _closed_joint(environment, "pending")
    verified = {
        **facts,
        "status": "verified",
        "paths": ["repo/x.py"],
        "path_count": 1,
    }
    plan = _plan()
    evidence_calls = 0

    def call(task, action, **kwargs):
        nonlocal evidence_calls
        if action == "evidence":
            evidence_calls += 1
            return facts if evidence_calls == 1 else verified
        assert action == "delivery"
        return plan

    monkeypatch.setattr(joint, "call", call)
    monkeypatch.setattr(permit, "_REVIEW_WAIT_SECONDS", 1.0)
    monkeypatch.setattr(permit, "_REVIEW_POLL_SECONDS", 0.0)
    grant = permit.issue(db, task, "u", request)
    assert evidence_calls == 2
    assert grant["purpose"] == "stage"
    assert grant["projections"] == [["r", "base", "tree", "patch"]]


def test_delivery_checking_is_busy_while_real_review_gates_stay_held(environment, monkeypatch):
    db, task, _, facts, request = _closed_joint(environment, "verified")
    plan = _plan("checking")
    monkeypatch.setattr(
        joint,
        "call",
        lambda task, action, **kwargs: facts if action == "evidence" else plan,
    )
    monkeypatch.setattr(permit, "_REVIEW_WAIT_SECONDS", 0.0)
    with pytest.raises(service.CollaborationError) as error:
        permit.issue(db, task, "u", request)
    assert error.value.code == "TASK_BUSY"

    waiting = _plan("waiting", status="waiting", waiting=["peer"])
    monkeypatch.setattr(
        joint,
        "call",
        lambda task, action, **kwargs: facts if action == "evidence" else waiting,
    )
    with pytest.raises(service.CollaborationError) as error:
        permit.issue(db, task, "u", request)
    assert error.value.code == "DELIVERY_HELD"

    moved = _plan("ready", target="next")
    monkeypatch.setattr(
        joint,
        "call",
        lambda task, action, **kwargs: facts if action == "evidence" else moved,
    )
    with pytest.raises(service.CollaborationError) as error:
        permit.issue(db, task, "u", request)
    assert error.value.code == "DELIVERY_HELD"

    facts["status"] = "overlap"
    with pytest.raises(service.CollaborationError) as error:
        permit.issue(db, task, "u", request)
    assert error.value.code == "DELIVERY_HELD"

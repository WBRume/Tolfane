"""Narrow same-snapshot stage plan on the real collaboration route."""

import base64
import time
from types import SimpleNamespace

import pytest
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.serialization import load_der_public_key
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy.orm import Session

from app.dependencies import get_current_user, get_db
from app.domains.auth.models.user import User
from app.domains.workspace_collaboration import content, joint, permit, router, service
from app.domains.workspace_collaboration.models import CollaborationState
from app.workspace_node.identity import digest
from tests.workspace_collaboration import test_service as shared

environment = shared.environment
PATH = "/api/workspaces/w/tasks/t/collaboration"
pytestmark = pytest.mark.usefixtures("storage_root")


@pytest.fixture
def api(environment):
    db, task, root = environment
    bind = db.get_bind()
    app = FastAPI()
    app.include_router(router.router, prefix="/api")

    def database():
        with Session(bind=bind) as session:
            yield session

    app.dependency_overrides[get_db] = database
    app.dependency_overrides[get_current_user] = lambda: db.get(User, "u")
    with TestClient(app) as client:
        yield SimpleNamespace(app=app, client=client, db=db, task=task, root=root, bind=bind)


def _fresh(api):
    return Session(bind=api.bind)


def _assert_signed(api, snapshot_id, grant):
    with _fresh(api) as db:
        manifest = service.get_snapshot(db, api.task.id, snapshot_id)
    key = load_der_public_key(base64.b64decode(permit.public_key()))
    key.verify(base64.b64decode(grant["signature"]), permit.message(manifest, grant))


def _first_snapshot(api):
    response = api.client.post(PATH + "/latest-snapshot", json={})
    assert response.status_code == 200, response.text
    return response.json()


def test_hot_same_snapshot_plan_keeps_read_manifest_and_signs_only_stage_permit(api):
    first = _first_snapshot(api)
    snapshot_id = first["snapshot_id"]
    assert "manifest" not in first and "stage_permit" not in first

    standard = api.client.post(PATH + "/latest-snapshot", json={"base_snapshot_id": snapshot_id})
    assert standard.status_code == 200, standard.text
    raw = standard.json()
    assert "manifest" not in raw and "stage_permit" not in raw
    assert raw["snapshot_id"] == snapshot_id and raw["delta"] == {"base_snapshot_id": snapshot_id}
    assert all(repo["files"] == [] and repo["deleted"] == [] for repo in raw["repositories"])

    before = int(time.time() * 1000)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": snapshot_id, "stage_binding_id": "binding-1"},
    )
    assert response.status_code == 200, response.text
    plan = response.json()
    assert set(plan) == {"manifest", "stage_permit"}
    wire = plan["manifest"]
    assert wire["task_id"] == api.task.id and wire["snapshot_id"] == snapshot_id
    assert wire["source"] == "DOWNLOAD"
    assert wire["delta"] == {"base_snapshot_id": snapshot_id}
    assert all(repo["files"] == [] and repo["deleted"] == [] for repo in wire["repositories"])

    grant = plan["stage_permit"]
    after = int(time.time() * 1000)
    assert grant["purpose"] == "stage" and grant["binding_id"] == "binding-1"
    assert grant["projections"] == []
    assert grant["version"] == content.digest([api.task.id, snapshot_id, "binding-1"])
    assert before < grant["expires"] <= after + 30000
    _assert_signed(api, snapshot_id, grant)
    with _fresh(api) as db:
        manifest = service.get_snapshot(db, api.task.id, snapshot_id)
    key = load_der_public_key(base64.b64decode(permit.public_key()))
    with pytest.raises(InvalidSignature):
        key.verify(base64.b64decode(grant["signature"]), permit.message(manifest, {**grant, "binding_id": "binding-2"}))

    with _fresh(api) as db:
        assert db.query(CollaborationState).count() == 0


def test_managed_hot_receive_state_keeps_stage_plan_read_only(api):
    db, task = api.db, api.task
    shared.enabled((db, task, api.root))
    row = db.get(CollaborationState, task.id)
    captured = service._capture(db, task, row, "AGENT_OUTPUT", stable=True)
    row.snapshot_id = captured["snapshot_id"]
    row.workspace_revision = captured["workspace_revision"]
    row.sync_phase = "READY"
    row.enabled = False
    row.driver_user_id = None
    row.client_id = None
    row.instance_id = None
    row.binding_id = None
    row.lease_expires_at = None
    db.commit()

    response = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": row.snapshot_id, "stage_binding_id": "receive-once"},
    )
    assert response.status_code == 200, response.text
    plan = response.json()
    assert plan["manifest"]["source"] == "AGENT_OUTPUT"
    grant = plan["stage_permit"]
    assert grant["purpose"] == "stage" and grant["binding_id"] == "receive-once"
    assert grant["projections"] == []
    _assert_signed(api, row.snapshot_id, grant)
    db.expire_all()
    after = db.get(CollaborationState, task.id)
    assert after.enabled is False and after.sync_phase == "READY"
    assert after.snapshot_id == row.snapshot_id and after.lease_expires_at is None


def test_cross_snapshot_delta_never_preissues_and_normal_permit_flow_still_works(api, monkeypatch):
    first = _first_snapshot(api)
    base_id = first["snapshot_id"]
    (api.root / "api" / "same.txt").write_bytes(b"changed cloud bytes\r\n")
    calls = []
    real_issue = permit.issue

    def spy_issue(*args, **kwargs):
        calls.append(kwargs.get("prepared"))
        return real_issue(*args, **kwargs)

    monkeypatch.setattr(router.permit, "issue", spy_issue)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": base_id, "stage_binding_id": "binding-1"},
    )
    assert response.status_code == 200, response.text
    plan = response.json()
    assert plan["stage_permit"] is None
    wire = plan["manifest"]
    assert wire["snapshot_id"] != base_id
    assert wire["delta"]["base_snapshot_id"] == base_id
    assert any(repo["files"] or repo["deleted"] for repo in wire["repositories"])
    assert calls == []

    target = wire["snapshot_id"]
    stage = api.client.post(
        PATH + "/permit",
        json={
            "snapshot_id": target,
            "binding_id": "binding-1",
            "input_receipt": False,
        },
    )
    assert stage.status_code == 200, stage.text
    stage_grant = stage.json()
    assert stage_grant["purpose"] == "stage" and calls == [None]
    _assert_signed(api, target, stage_grant)
    applied = api.client.post(
        PATH + "/permit/apply",
        json={
            "snapshot_id": target,
            "binding_id": "binding-1",
            "input_receipt": False,
            "version": stage_grant["version"],
        },
    )
    assert applied.status_code == 200, applied.text
    assert applied.json()["purpose"] == "apply" and calls == [None, stage_grant["version"]]
    _assert_signed(api, target, applied.json())


@pytest.mark.parametrize("anchor", ["checkout:" + "0" * 64])
def test_checkout_anchor_and_missing_base_never_preissue(api, monkeypatch, anchor):
    calls = []
    monkeypatch.setattr(router.permit, "issue", lambda *a, **k: calls.append(1))
    cold = api.client.post(PATH + "/latest-snapshot", json={"stage_binding_id": "binding-1"})
    assert cold.status_code == 200 and cold.json()["stage_permit"] is None and calls == []
    checkout = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": anchor, "stage_binding_id": "binding-1"},
    )
    assert checkout.status_code == 200 and checkout.json()["stage_permit"] is None and calls == []


@pytest.mark.parametrize("source", ["HUMAN_HANDOFF", "INITIAL", "JOINT_REWORK"])
def test_non_stage_sources_and_nonempty_or_missing_delta_never_preissue(api, monkeypatch, source):
    first = _first_snapshot(api)
    base_id = first["snapshot_id"]
    calls = []
    monkeypatch.setattr(router.permit, "issue", lambda *a, **k: calls.append(1))

    def fake_download(db, task, user_id, base_snapshot_id):
        return {
            "protocol_version": 2,
            "task_id": task.id,
            "snapshot_id": base_id,
            "source": source,
            "workspace_revision": first["workspace_revision"],
            "session_generation": 1,
            "session_revision": 0,
            "repository_set_digest": first["repository_set_digest"],
            "delta": {"base_snapshot_id": base_id},
            "repositories": [{**repo, "files": [], "deleted": []} for repo in first["repositories"]],
        }

    monkeypatch.setattr(router.session, "download", fake_download)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": base_id, "stage_binding_id": "binding-1"},
    )
    assert response.status_code == 200 and response.json()["stage_permit"] is None and calls == []

    def changed_download(db, task, user_id, base_snapshot_id):
        value = fake_download(db, task, user_id, base_snapshot_id)
        value["source"] = "DOWNLOAD"
        value["repositories"][0]["files"] = [{"path": "changed.txt"}]
        return value

    monkeypatch.setattr(router.session, "download", changed_download)
    changed = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": base_id, "stage_binding_id": "binding-1"},
    )
    assert changed.status_code == 200 and changed.json()["stage_permit"] is None and calls == []
    monkeypatch.setattr(
        router.session, "download", lambda *a: {**fake_download(*a), "source": "DOWNLOAD", "delta": None}
    )
    missing = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": base_id, "stage_binding_id": "binding-1"},
    )
    assert missing.status_code == 200 and missing.json()["stage_permit"] is None and calls == []


@pytest.mark.parametrize(
    "grant_override",
    [
        {"purpose": "apply"},
        {"projections": [["r", "base", "tree", "patch"]]},
        {"version": "f" * 64},
        {"binding_id": "other-binding"},
    ],
)
def test_non_stage_or_mismatched_grant_is_never_returned(api, monkeypatch, grant_override):
    snapshot_id = _first_snapshot(api)["snapshot_id"]
    real_issue = permit.issue

    def fake_issue(*args, **kwargs):
        grant = real_issue(*args, **kwargs)
        return {**grant, **grant_override}

    monkeypatch.setattr(router.permit, "issue", fake_issue)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": snapshot_id, "stage_binding_id": "binding-1"},
    )
    assert response.status_code == 200, response.text
    plan = response.json()
    assert plan["stage_permit"] is None and plan["manifest"]["snapshot_id"] == snapshot_id


def test_authorization_denial_and_permit_busy_are_not_swallowed(api, monkeypatch):
    snapshot_id = _first_snapshot(api)["snapshot_id"]

    def held(*args, **kwargs):
        raise service.CollaborationError("DELIVERY_HELD", "Delivery requires review")

    monkeypatch.setattr(router.permit, "issue", held)
    denied = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": snapshot_id, "stage_binding_id": "binding-1"},
    )
    assert denied.status_code == 409
    assert denied.json()["detail"] == {"code": "DELIVERY_HELD", "message": "Delivery requires review"}

    def busy(*args, **kwargs):
        raise service.CollaborationError("TASK_BUSY", "Delivery verification is still running; retry shortly")

    monkeypatch.setattr(router.permit, "issue", busy)
    retry = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": snapshot_id, "stage_binding_id": "binding-1"},
    )
    assert retry.status_code == 409
    assert retry.json()["detail"]["code"] == "TASK_BUSY"
    assert retry.json()["detail"]["retryable"] is False


def _managed_joint_ready(api, monkeypatch, *, review_status="verified", accepted=None, plan_overrides=None):
    db, task = api.db, api.task
    shared.enabled((db, task, api.root))
    row = db.get(CollaborationState, task.id)
    captured = service._capture(db, task, row, "AGENT_OUTPUT", stable=True)
    row.snapshot_id = captured["snapshot_id"]
    row.workspace_revision = captured["workspace_revision"]
    row.sync_phase = "READY"
    row.enabled = False
    row.driver_user_id = None
    row.client_id = None
    row.instance_id = None
    row.binding_id = None
    row.lease_expires_at = None
    context = {
        "job": "job",
        "epoch": 1,
        "directory": str(api.root),
        "running": False,
        "snapshot": row.snapshot_id,
        "revision": "revision",
        "inventory": "inventory",
        "matches": True,
        "cancelled": False,
    }
    if accepted is not None:
        context["accepted"] = accepted
    joint.save(task, context)
    db.commit()
    manifest = service.get_snapshot(db, task.id, row.snapshot_id)
    patch = base64.b64encode(b"diff --git a/same.txt b/same.txt\n").decode()
    plan = {
        "status": "ready",
        "version": "1" * 64,
        "repositories": [
            {
                "repository": repo["task_repository_id"],
                "branch": repo["branch_name"],
                "base": repo["base_commit_sha"],
                "target": repo["base_commit_sha"],
                "tree": ("2" * 39 + format(index, "x")),
                "patch": patch,
                "status": "ready",
                "limited": False,
                "order": [task.id],
                "waiting": [],
                "merged": [],
                "files": [],
                "weights": {},
                "edges": [],
                "trials": [],
            }
            for index, repo in enumerate(manifest["repositories"])
        ],
    }
    if plan_overrides:
        plan_overrides(plan)
    facts = {
        "key": "a" * 64,
        "revision": "revision",
        "status": review_status,
        "members": {task.id: "revision"},
        "runs": [],
        "paths": ["api/same.txt"],
        "path_count": 1,
        "verification": [],
    }
    calls = []

    def call(task_arg, action, **kwargs):
        calls.append((action, kwargs.get("issue")))
        if action == "evidence":
            return facts
        assert action == "delivery"
        return plan

    monkeypatch.setattr(joint, "call", call)
    version = digest([facts["key"], plan["version"]])
    return SimpleNamespace(
        row=row, manifest=manifest, plan=plan, facts=facts, calls=calls, version=version, patch=patch
    )


def _spy_sign(monkeypatch):
    signs = []
    real_sign = permit._sign

    def spy(*args, **kwargs):
        signs.append(args)
        return real_sign(*args, **kwargs)

    monkeypatch.setattr(permit, "_sign", spy)
    return signs


def test_managed_joint_ready_combines_real_signed_stage_permit_with_projections_and_applies_independently(
    api, monkeypatch
):
    fixture = _managed_joint_ready(api, monkeypatch)
    snapshot_id = fixture.row.snapshot_id
    signs = _spy_sign(monkeypatch)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": fixture.version,
        },
    )
    assert response.status_code == 200, response.text
    plan = response.json()
    assert set(plan) == {"manifest", "stage_permit"}
    wire = plan["manifest"]
    assert wire["snapshot_id"] == snapshot_id and wire["source"] == "AGENT_OUTPUT"
    assert wire["delta"] == {"base_snapshot_id": snapshot_id}
    assert all(repo["files"] == [] and repo["deleted"] == [] for repo in wire["repositories"])
    grant = plan["stage_permit"]
    assert grant is not None
    assert grant["purpose"] == "stage" and grant["binding_id"] == "receive-once"
    assert grant["version"] == fixture.version
    assert grant["projections"] == [
        [row["repository"], row["target"], row["tree"], row["patch"]] for row in fixture.plan["repositories"]
    ]
    assert len(signs) == 1
    assert fixture.calls == [("evidence", None), ("delivery", True)]
    _assert_signed(api, snapshot_id, grant)
    manifest = service.get_snapshot(api.db, api.task.id, snapshot_id)
    key = load_der_public_key(base64.b64decode(permit.public_key()))
    tampered = {**grant, "projections": [[*grant["projections"][0][:3], base64.b64encode(b"other").decode()]]}
    with pytest.raises(InvalidSignature):
        key.verify(base64.b64decode(tampered["signature"]), permit.message(manifest, tampered))

    fixture.calls.clear()
    signs.clear()
    applied = api.client.post(
        PATH + "/permit/apply",
        json={
            "snapshot_id": snapshot_id,
            "binding_id": "receive-once",
            "input_receipt": False,
            "version": grant["version"],
        },
    )
    assert applied.status_code == 200, applied.text
    apply_grant = applied.json()
    assert apply_grant["purpose"] == "apply" and apply_grant["version"] == grant["version"]
    assert apply_grant["projections"] == grant["projections"]
    assert len(signs) == 1
    assert fixture.calls == [("evidence", None), ("delivery", True)]
    _assert_signed(api, snapshot_id, apply_grant)


def test_managed_joint_without_explicit_review_version_keeps_independent_flow_without_assessment(api, monkeypatch):
    fixture = _managed_joint_ready(api, monkeypatch)
    snapshot_id = fixture.row.snapshot_id
    signs = _spy_sign(monkeypatch)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": snapshot_id, "stage_binding_id": "receive-once"},
    )
    assert response.status_code == 200, response.text
    assert response.json()["stage_permit"] is None
    assert signs == [] and fixture.calls == []

    stage = api.client.post(
        PATH + "/permit",
        json={"snapshot_id": snapshot_id, "binding_id": "receive-once", "input_receipt": False},
    )
    assert stage.status_code == 200, stage.text
    grant = stage.json()
    assert grant["purpose"] == "stage" and grant["version"] == fixture.version
    assert len(grant["projections"]) == len(fixture.manifest["repositories"])
    assert len(signs) == 1
    assert fixture.calls == [("evidence", None), ("delivery", True)]


def test_managed_joint_stale_review_version_never_signs_in_latest_snapshot(api, monkeypatch):
    fixture = _managed_joint_ready(api, monkeypatch)
    snapshot_id = fixture.row.snapshot_id
    assert fixture.version != "e" * 64
    signs = _spy_sign(monkeypatch)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": "e" * 64,
        },
    )
    assert response.status_code == 200, response.text
    assert response.json()["stage_permit"] is None
    assert signs == []
    assert fixture.calls == [("evidence", None), ("delivery", True)]

    stage = api.client.post(
        PATH + "/permit",
        json={"snapshot_id": snapshot_id, "binding_id": "receive-once", "input_receipt": False},
    )
    assert stage.status_code == 200, stage.text
    assert stage.json()["version"] == fixture.version and len(signs) == 1


@pytest.mark.parametrize(
    "mutate",
    [
        lambda plan: plan["repositories"][0].update(repository="other-repo"),
        lambda plan: plan["repositories"][0].update(base="f" * 40, target="f" * 40),
        lambda plan: plan["repositories"][0].update(tree="not-an-oid"),
        lambda plan: plan["repositories"][0].update(patch=""),
        lambda plan: plan["repositories"][0].update(patch="not base64"),
        lambda plan: plan["repositories"][0].update(branch="other-branch"),
        lambda plan: plan["repositories"][0].pop("patch"),
    ],
)
def test_managed_joint_invalid_projection_is_never_signed(api, monkeypatch, mutate):
    fixture = _managed_joint_ready(api, monkeypatch, plan_overrides=mutate)
    snapshot_id = fixture.row.snapshot_id
    signs = _spy_sign(monkeypatch)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": fixture.version,
        },
    )
    assert response.status_code == 200, response.text
    assert response.json()["stage_permit"] is None
    assert signs == []


def test_managed_joint_review_not_allowed_is_denied_without_signing(api, monkeypatch):
    fixture = _managed_joint_ready(api, monkeypatch, review_status="review")
    signs = _spy_sign(monkeypatch)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": fixture.row.snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": fixture.version,
        },
    )
    assert response.status_code == 409
    assert response.json()["detail"] == {"code": "DELIVERY_HELD", "message": "Delivery requires review"}
    assert signs == []


def test_managed_joint_accepted_or_pending_context_skips_latest_snapshot_assessment(api, monkeypatch):
    fixture = _managed_joint_ready(api, monkeypatch, accepted=["a" * 64])
    signs = _spy_sign(monkeypatch)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": fixture.row.snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": "a" * 64,
        },
    )
    assert response.status_code == 200, response.text
    assert response.json()["stage_permit"] is None
    assert signs == [] and fixture.calls == []

    real_context = joint.context
    monkeypatch.setattr(router.joint, "context", lambda task: {**(real_context(task) or {}), "running": True})
    pending = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": fixture.row.snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": "a" * 64,
        },
    )
    assert pending.status_code == 200, pending.text
    assert pending.json()["stage_permit"] is None
    assert signs == [] and fixture.calls == []


def test_managed_joint_subset_delivery_falls_back_without_signing_in_latest_snapshot(api, monkeypatch):
    fixture = _managed_joint_ready(
        api, monkeypatch, plan_overrides=lambda plan: plan["repositories"].__delitem__(slice(1, None))
    )
    snapshot_id = fixture.row.snapshot_id
    assert len(fixture.manifest["repositories"]) == 2
    signs = _spy_sign(monkeypatch)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": fixture.version,
        },
    )
    assert response.status_code == 200, response.text
    assert response.json()["stage_permit"] is None
    assert signs == []

    stage = api.client.post(
        PATH + "/permit",
        json={"snapshot_id": snapshot_id, "binding_id": "receive-once", "input_receipt": False},
    )
    assert stage.status_code == 200, stage.text
    grant = stage.json()
    assert grant["purpose"] == "stage" and len(grant["projections"]) == 1 and len(signs) == 1


@pytest.mark.parametrize(
    "grant_override",
    [
        {"purpose": "apply"},
        {"version": "f" * 64},
        {"binding_id": "other-binding"},
        {"projections": []},
        {"projections": [["incomplete"]]},
        {"signature": ""},
    ],
)
def test_managed_joint_router_rejects_incomplete_combined_grant(api, monkeypatch, grant_override):
    fixture = _managed_joint_ready(api, monkeypatch)
    real_issue = permit.issue

    def fake_issue(*args, **kwargs):
        grant = real_issue(*args, **kwargs)
        return {**grant, **grant_override}

    monkeypatch.setattr(router.permit, "issue", fake_issue)
    response = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": fixture.row.snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": fixture.version,
        },
    )
    assert response.status_code == 200, response.text
    assert response.json()["stage_permit"] is None


def test_managed_joint_apply_reassesses_and_rejects_changed_review(api, monkeypatch):
    fixture = _managed_joint_ready(api, monkeypatch)
    snapshot_id = fixture.row.snapshot_id
    stage = api.client.post(
        PATH + "/latest-snapshot",
        json={
            "base_snapshot_id": snapshot_id,
            "stage_binding_id": "receive-once",
            "stage_review_version": fixture.version,
        },
    )
    assert stage.status_code == 200 and stage.json()["stage_permit"] is not None
    fixture.calls.clear()
    signs = _spy_sign(monkeypatch)
    fixture.plan["version"] = "9" * 64
    applied = api.client.post(
        PATH + "/permit/apply",
        json={
            "snapshot_id": snapshot_id,
            "binding_id": "receive-once",
            "input_receipt": False,
            "version": fixture.version,
        },
    )
    assert applied.status_code == 409
    assert applied.json()["detail"]["code"] == "JOINT_CHANGED"
    assert signs == []
    assert fixture.calls == [("evidence", None), ("delivery", True)]


def test_non_member_rejected_and_standard_read_does_not_call_permit(api, monkeypatch):
    snapshot_id = _first_snapshot(api)["snapshot_id"]
    calls = []
    monkeypatch.setattr(router.permit, "issue", lambda *a, **k: calls.append(1))
    api.app.dependency_overrides[get_current_user] = lambda: SimpleNamespace(id="outsider")
    denied = api.client.post(
        PATH + "/latest-snapshot",
        json={"base_snapshot_id": snapshot_id, "stage_binding_id": "binding-1"},
    )
    assert denied.status_code == 403 and calls == []

    api.app.dependency_overrides[get_current_user] = lambda: api.db.get(User, "u")
    standard = api.client.post(PATH + "/latest-snapshot", json={"base_snapshot_id": snapshot_id})
    assert standard.status_code == 200 and "stage_permit" not in standard.json() and calls == []

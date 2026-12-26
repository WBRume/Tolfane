from datetime import datetime, timedelta
from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import joint, permit, service


@pytest.mark.parametrize("mode", ["live", "expired", "takeover", "disabled"])
def test_author_preparation_reserves_only_live_driver_epoch(mode, monkeypatch):
    expired = datetime.utcnow() - timedelta(seconds=10)
    state = SimpleNamespace(
        driver_user_id="u",
        client_id="client",
        instance_id="desktop",
        enabled=mode != "disabled",
        lease_epoch=3,
        lease_expires_at=expired if mode == "expired" else datetime.utcnow() + timedelta(seconds=30),
        execution_epoch=2,
        session_generation=1,
        input_snapshot_id="in",
    )
    task = SimpleNamespace(task_meta_json={}, id="task", workspace_id="ws")
    job = SimpleNamespace(id="job", session_id=None, context_json={"collaboration": {"snapshot_id": "in"}})
    monkeypatch.setattr(joint.client, "task_profile", lambda task: {"strategy": "xfs_reflink"})
    monkeypatch.setattr(service, "validate_execution", lambda *args, **kwargs: {"repositories": []})
    monkeypatch.setattr(service, "_state", lambda *args: state)
    monkeypatch.setattr(service, "repository_metadata", lambda *args: [])

    def prepare(*args, **kwargs):
        state.lease_expires_at = expired
        if mode == "takeover":
            state.lease_epoch += 1
        return "author"

    monkeypatch.setattr(joint, "call", prepare)
    joint.prepare(None, task, job, "opencode", "token")
    assert (state.lease_expires_at > datetime.utcnow()) is (mode == "live")


def test_only_the_current_driver_can_acknowledge_the_previous_frozen_input(monkeypatch):
    task = SimpleNamespace(id="task", session_generation=1, session_revision=3)
    state = SimpleNamespace(
        enabled=True,
        driver_user_id="driver",
        binding_id="binding",
        lease_expires_at=datetime.utcnow() + timedelta(seconds=20),
        input_snapshot_id="input",
        input_submission_id="this-turn",
        input_cut_seq=0,
        repository_set_digest="digest",
    )
    snapshot = {
        "session_generation": 1,
        "session_revision": 2,
        "task_id": "task",
        "source": "HUMAN_HANDOFF",
        "snapshot_id": "input",
        "workspace_revision": 7,
        "repository_set_digest": "digest",
        "repositories": [],
    }

    def current_state(db, task_id, *, nowait):
        assert nowait
        return state

    monkeypatch.setattr(service, "_state", current_state)
    monkeypatch.setattr(service, "managed", lambda s: True)

    def record(fields):
        return SimpleNamespace(task_id=task.id, content_digest="empty", manifest_json={**snapshot, **fields})

    monkeypatch.setattr(service, "snapshot_record", lambda *args: record({}))
    monkeypatch.setattr(permit.manifest_store, "verified_inventory", lambda *args: b"[]")
    monkeypatch.setattr(service, "_check_session", lambda *args: None)
    monkeypatch.setattr(service, "_check_repositories", lambda *args: None)
    request = SimpleNamespace(snapshot_id="input", binding_id="binding", input_receipt=True)
    grant = permit.issue(None, task, "driver", request)
    assert grant["purpose"] == "input"
    for user, fields in (
        ("other", {}),
        ("driver", {"snapshot_id": "old"}),
        ("driver", {"binding_id": "stale"}),
        ("driver", {"input_receipt": False}),
    ):
        with pytest.raises(service.CollaborationError):
            permit.issue(None, task, user, SimpleNamespace(**{**vars(request), **fields}))
    for changes in ({"session_revision": 1}, {"source": "RESTORE"}, {"repository_set_digest": "other"}):
        with monkeypatch.context() as m:
            m.setattr(service, "snapshot_record", lambda *args, fields=changes: record(fields))
            with pytest.raises(service.CollaborationError):
                permit.issue(None, task, "driver", request)
    state.lease_expires_at = datetime.utcnow() - timedelta(seconds=5)
    with pytest.raises(service.CollaborationError):
        permit.issue(None, task, "driver", request)

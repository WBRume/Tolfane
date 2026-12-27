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
    monkeypatch.setattr(service, "execution_snapshot", lambda *a, **kw: SimpleNamespace(manifest_json={}))
    monkeypatch.setattr(service.manifest_store, "read_manifest", lambda *_: {"repositories": []})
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


def test_frozen_input_is_committed_before_a_cold_projection(monkeypatch):
    from contextlib import contextmanager

    from app import database
    from app.domains.workspace_collaboration import hooks

    events = []

    @contextmanager
    def transaction():
        events.append("lock")
        yield
        events.append("commit")

    @contextmanager
    def session():
        yield SimpleNamespace(begin=transaction)
        events.append("close")

    task = SimpleNamespace(
        id="one", workspace_id="space", task_meta_json={"workspace_host": {"strategy": "xfs_reflink"}}
    )
    job = SimpleNamespace(agent_service_binding={"backend": "opencode"}, context_json={"collaboration": {"id": 1}})

    def prime(operation, *, task_id, profile, action, data):
        assert events == ["lock", "commit", "close"]
        assert (operation, task_id, profile["strategy"], action) == ("task.joint", "one", "xfs_reflink", "prime")
        assert data == {"workspace": "space", "repositories": [{"base_commit_sha": "git"}]}
        events.append("prime")

    monkeypatch.setattr(database, "SessionLocal", session)
    monkeypatch.setattr(service, "repository_metadata", lambda *_: [{"base_commit_sha": "git"}])
    monkeypatch.setattr(joint.client, "call", prime)
    monkeypatch.setattr(
        hooks, "_validate_job", lambda db, *_: ({"snapshot_id": "original"}, joint.baseline_request(db, task, job))
    )
    assert hooks._prepare_input("job", "attempt") == {"snapshot_id": "original"}
    assert events[-1] == "prime"
    job.context_json = {}
    assert joint.baseline_request(None, task, job) is None


def test_enable_does_not_queue_behind_task_capture(monkeypatch):
    def locked(db, task_id, *, nowait):
        assert nowait and task_id == "one"
        raise service.CollaborationError("TASK_BUSY", "retry", 409)

    monkeypatch.setattr(service, "_check_task", lambda _: None)
    monkeypatch.setattr(service, "_state", locked)
    with pytest.raises(service.CollaborationError) as error:
        service.enable(None, SimpleNamespace(id="one"), "driver", None)
    assert error.value.code == "TASK_BUSY"

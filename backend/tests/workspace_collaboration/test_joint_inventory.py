import hashlib
import shutil
from datetime import datetime, timedelta
from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import joint, permit, service
from app.workspace_host.joint import trees
from app.workspace_host.joint.coordinator import Coordinator
from tests.workspace_collaboration.test_service import git


def test_checkout_inventory_uses_pinned_bytes_for_dirty_and_missing_files(tmp_path, monkeypatch):
    root = tmp_path / "task"
    repo, base = root / "code", tmp_path / "base"
    repo.mkdir(parents=True)
    base.mkdir()
    git(repo, "init")
    git(repo, "config", "core.autocrlf", "false")
    expected = {"clean": b"raw", "dirty": b"pinned", "absent": b"binary\0"}
    for name, data in expected.items():
        (repo / name).write_bytes(data)
    git(repo, "add", ".")
    git(repo, "-c", "user.name=local", "-c", "user.email=local@example.org", "commit", "-m", "base")
    metadata = {"rel_path": "code", "base_commit_sha": git(repo, "rev-parse", "HEAD")}
    (repo / "dirty").write_bytes(b"later")
    (repo / "absent").unlink()

    def copy(source, target, key):
        if (source / key).exists():
            (target / key).parent.mkdir(exist_ok=True)
            shutil.copyfile(source / key, target / key)

    monkeypatch.setattr(trees, "_copy_input", copy)
    inventory = {}
    assert not trees.checkout(root, metadata, base, inventory)
    assert inventory == {"code/" + name: [hashlib.sha256(data).hexdigest(), False] for name, data in expected.items()}
    assert inventory == trees.files(base)
    assert (repo / "dirty").read_bytes() == b"later"
    with pytest.raises(ValueError, match="Overlapping"):
        trees.checkout(root, metadata, base, inventory)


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
    monkeypatch.setattr(service, "_state", lambda *args: state)
    monkeypatch.setattr(service, "managed", lambda s: True)
    monkeypatch.setattr(service, "get_snapshot", lambda *args: snapshot)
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
            m.setattr(service, "get_snapshot", lambda *args, fields=changes: {**snapshot, **fields})
            with pytest.raises(service.CollaborationError):
                permit.issue(None, task, "driver", request)
    state.lease_expires_at = datetime.utcnow() - timedelta(seconds=5)
    with pytest.raises(service.CollaborationError):
        permit.issue(None, task, "driver", request)


def test_next_turn_reuses_sealed_base_but_verifies_worktree_and_refuses_corruption(tmp_path, monkeypatch):
    task = tmp_path / "task"
    task.mkdir()
    store = tmp_path / "store"
    (store / "records").mkdir(parents=True)
    (store / "versions").mkdir()
    coordinator = SimpleNamespace(
        layout=SimpleNamespace(task=lambda _: task),
        _repository_anchor=Coordinator._repository_anchor,
    )
    repo = {"rel_path": "code", "base_commit_sha": "pinned"}
    calls = []

    def checkout(task, metadata, base, inventory):
        calls.append(metadata["base_commit_sha"])
        (base / "file").write_text(metadata["base_commit_sha"])
        inventory.update(trees.files(base))
        return set()

    monkeypatch.setattr(trees, "checkout", checkout)
    monkeypatch.setattr(trees, "installed", lambda task, repos, links: trees.files(task))
    (task / "file").write_text("pinned")

    def turn(old, inventory=None):
        return Coordinator._input(
            coordinator, store, "task", old, "ws", 1, [repo], [], inventory or trees.digest(trees.files(task)), "cut"
        )

    anchor, _, head, _, _ = turn(None)
    previous = {
        "workspace": "ws",
        "generation": 1,
        "base": anchor,
        "head": head,
        "repositories": [repo.copy()],
        "links": [],
    }
    (task / "file").write_text("editor change")
    base, parent, edited, _, actual = turn(previous)
    assert base == anchor and parent == head and edited != head
    assert actual == trees.files(task)
    with pytest.raises(ValueError, match="authorized"):
        turn(previous, "stale")
    (store / "versions" / anchor / "file").write_text("broken")
    with pytest.raises(ValueError, match="contents changed"):
        turn(previous)
    assert calls == ["pinned"]
    repo["base_commit_sha"] = "advanced"
    assert turn(previous)[0] != anchor
    assert calls == ["pinned", "advanced"]

"""Exercise incremental publication against the real collaboration store."""

import copy
import hashlib
from contextlib import contextmanager
from pathlib import Path

import pytest

from app.domains.workspace_collaboration import content, service
from app.domains.workspace_collaboration.schemas import HandoffRequest
from tests.workspace_collaboration.test_service import enabled, input_request, preparing
from tests.workspace_collaboration.test_service import environment as environment_fixture

environment = environment_fixture


def test_delta_rejects_wrong_base_and_repo_branch_before_writing(environment):
    from app.domains.workspace_collaboration.delta import between

    db, task, root = environment
    state = preparing(environment)
    base = service.get_snapshot(db, task.id, state["snapshot_id"])
    full = input_request(environment, state, {"api": {"same.txt": b"delta"}})
    wire = between(base, full.manifest.model_dump())
    bad = copy.deepcopy(wire)
    bad["delta"]["base_snapshot_id"] = "wrong"
    with pytest.raises(ValueError, match="DELTA_BASE_MISMATCH"):
        service.handoff(db, task, "u", HandoffRequest(**{**full.model_dump(), "manifest": bad}))
    wire["repositories"][0]["branch_name"] = "wrong"
    with pytest.raises(ValueError, match="DELTA_REPOSITORY_MISMATCH"):
        service.handoff(db, task, "u", HandoffRequest(**{**full.model_dump(), "manifest": wire}))
    assert (root / "api/same.txt").read_bytes() == b"api baseline\r\n"


def test_runtime_skill_directory_replacement_stays_scoped_and_preserves_git_stat_cache(environment, monkeypatch):
    from app.domains.task.services import task_git_snapshot_store as git_store
    from app.domains.workspace_collaboration import change_journal

    db, task, root = environment
    state = enabled(environment)
    repositories = service.repository_metadata(db, task)
    store = content.ObjectStore(task.id)
    original_scan = git_store.scan
    scanned = []

    def scoped_scan(directory, policy):
        assert Path(directory) != root, "directory changes must not walk the entire task"
        scanned.append(Path(directory))
        return original_scan(directory, policy)

    monkeypatch.setattr(git_store, "scan", scoped_scan)
    skills = root / ".agents" / "skills"
    skills.mkdir(parents=True)
    (skills / "runtime.json").write_bytes(b"first")
    first = content.capture_task(root, store, repositories, stable=False)
    skills.rename(root / ".agents" / "old-skills")
    skills.mkdir()
    (skills / "runtime.json").write_bytes(b"second")
    second = content.capture_task(root, store, repositories, stable=True)
    assert first == second == service.get_snapshot(db, task.id, state["snapshot_id"])["repositories"]
    assert scanned and all(path.is_relative_to(root / ".agents") for path in scanned)
    # A recovery inventory may stat every path, but must not import all unchanged contents.
    monkeypatch.setattr(git_store, "scan", original_scan)
    original_import = git_store.Shadow.import_blobs
    imported = []

    def importing(shadow, names):
        imported.extend((shadow.relative, name) for name in names)
        return original_import(shadow, names)

    monkeypatch.setattr(git_store.Shadow, "import_blobs", importing)
    change_journal.close_all()
    content.capture_task(root, store, repositories, stable=True)
    assert not any(part in {"api", "web"} for part, _ in imported)


def test_hot_publication_keeps_refs_and_reads_only_requested_object_mappings(environment, monkeypatch):
    from app.domains.task.services import task_git_snapshot_store as git_store
    from app.domains.workspace_collaboration.git_objects import GitObjects

    db, task, root = environment
    state = preparing(environment)
    request = input_request(environment, state, {"api": {"same.txt": b"only api changed"}})
    queries = []
    connect = GitObjects.connect

    @contextmanager
    def traced_connect(self):
        with connect(self) as connection:
            connection.set_trace_callback(queries.append)
            yield connection

    monkeypatch.setattr(GitObjects, "connect", traced_connect)
    accepted = service.handoff(db, task, "u", request)
    lookups = [q for q in queries if q.startswith("SELECT ") and " FROM objects" in q]
    assert any(" WHERE oid IN (" in q for q in lookups)
    assert all(" WHERE oid IN (" in q or " WHERE sha256 IN (" in q for q in lookups)
    store = content.ObjectStore(task.id)
    import json

    checkpoint = json.loads((store.root / "snapshots" / (accepted["snapshot_id"] + ".json")).read_text())
    for part in checkpoint["worktree"]["partitions"]:
        assert git_store.shadow_git(part["git_dir"], ["rev-parse", part["ref"]]).decode().strip() == part["tree"]
    assert (root / "web/same.txt").read_bytes() == b"web baseline\r\n"


def test_handoff_validates_small_object_batch_once_and_reuses_bytes_for_both_repos(environment, monkeypatch):
    from app.domains.task.services import task_git_snapshot_store as git_store

    db, task, root = environment
    state = preparing(environment)
    request = input_request(
        environment, state, {"api": {"same.txt": b"api changed"}, "web": {"same.txt": b"web changed"}}
    )
    calls = []
    original = git_store.read_blobs

    def read(directory, objects):
        calls.append(len(objects))
        yield from original(directory, objects)

    monkeypatch.setattr(git_store, "read_blobs", read)
    service.handoff(db, task, "u", request)
    assert calls == [2]
    assert (root / "api/same.txt").read_bytes() == b"api changed"
    assert (root / "web/same.txt").read_bytes() == b"web changed"


def test_verified_input_batch_rejects_wrong_mapping_before_any_install(environment):
    db, task, root = environment
    state = preparing(environment)
    request = input_request(environment, state, {"api": {"same.txt": b"good input!"}})
    store = content.ObjectStore(task.id)
    expected = hashlib.sha256(b"good input!").hexdigest()
    wrong = store.put(b"wrong input")
    with store.git_objects.connect() as connection:
        connection.execute("DELETE FROM objects WHERE sha256=?", (expected,))
        connection.execute("UPDATE objects SET sha256=? WHERE sha256=?", (expected, wrong))
    with pytest.raises(service.CollaborationError, match="checksum"):
        service.handoff(db, task, "u", request)
    assert (root / "api/same.txt").read_bytes() == b"api baseline\r\n"

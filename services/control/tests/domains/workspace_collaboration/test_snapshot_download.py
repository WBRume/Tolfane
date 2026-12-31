"""Snapshot pagination and snapshot-anchor download invariants."""

from __future__ import annotations

import hashlib
import json
from contextlib import contextmanager
from types import SimpleNamespace

import pytest
from fastapi import FastAPI, HTTPException
from fastapi.testclient import TestClient

from app.dependencies import get_current_user, get_db
from app.domains.auth.models.user import WorkspaceMember
from app.domains.task.models.task import Task
from app.domains.task.models.task_repository import TaskRepository, TaskRepositoryState
from app.domains.workspace_collaboration import (
    content,
    delta,
    initial_delivery,
    manifest_store,
    router,
    service,
    session,
)
from app.domains.workspace_collaboration import (
    version_tree as vt,
)
from app.domains.workspace_collaboration.models import (
    CollaborationSnapshot,
    CollaborationState,
    CollaborationTreePage,
    CollaborationTreeRoot,
)
from tests.task.test_task_chat_history_ordering import _seed_task
from tests.workspace_collaboration.test_service import environment as repository_environment

environment = repository_environment


def _sha(value: str) -> str:
    return hashlib.sha256(value.encode()).hexdigest()


def _files(count: int, *, prefix: str = "bulk", seed: str = "base") -> list[dict]:
    return [
        {
            "path": f"{prefix}/{index:06}.txt",
            "sha256": _sha(f"{seed}-{index}"),
            "content_sha256": _sha(f"{seed}-{index}"),
            "size": 1,
            "mode": "100644",
        }
        for index in range(count)
    ]


def _repository(files: list[dict], repo_id: str = "repo-1", *, base_commit_sha: str = "b" * 40) -> dict:
    return {
        "task_repository_id": repo_id,
        "repository_id": f"rid-{repo_id}",
        "repo_url": f"https://example.test/{repo_id}.git",
        "repo_slug": repo_id,
        "rel_path": f"repos/{repo_id}",
        "branch_name": "main",
        "base_commit_sha": base_commit_sha,
        "files": files,
    }


def _seed(db):
    task = _seed_task(db)
    db.add(WorkspaceMember(id="member-1", workspace_id="ws-1", user_id="user-1"))
    db.commit()
    return task


def _snapshot(db, task, snapshot_id: str, repositories: list[dict], header: dict | None = None):
    digest = manifest_store.store_repositories(db, task.id, repositories)
    manifest_header = {
        "protocol_version": 2,
        "snapshot_id": snapshot_id,
        "task_id": task.id,
        "workspace_revision": 1,
        "session_generation": 0,
        "session_revision": 0,
        "repository_set_digest": content.digest(
            [{key: value for key, value in repo.items() if key != "files"} for repo in repositories]
        ),
        "source": "AGENT_OUTPUT",
    }
    if header:
        manifest_header.update(header)
    row = CollaborationSnapshot(
        id=snapshot_id,
        task_id=task.id,
        content_digest=digest,
        manifest_json=manifest_header,
        source=manifest_header.get("source", "AGENT_OUTPUT"),
    )
    db.add(row)
    db.commit()
    return row, digest


def _user() -> SimpleNamespace:
    return SimpleNamespace(id="user-1")


def test_snapshot_tree_and_pages_real_api_shape_with_empty_repository(db):
    task = _seed(db)
    repository = _repository(_files(2600), "repo-a")
    empty = _repository([], "repo-b")
    header = {
        "snapshot_id": "forged-snapshot",
        "task_id": "forged-task",
        "workspace_revision": 7,
        "session_generation": 3,
        "session_revision": 9,
        "parent_snapshot_id": "parent-1",
        "run_id": "run-1",
        "execution_epoch": 4,
        "progress_seq": 12,
        "session_turn_id": "turn-1",
        "turn_index": 5,
        "turn_title": "Round title",
        "turn_created_at": "2026-12-31T00:00:00",
        "checkout_delivery": {"checkout": [], "changes": []},
    }
    _snapshot(db, task, "snap-cold", [repository, empty], header)

    tree = router.snapshot_tree("ws-1", "task-1", "snap-cold", user=_user(), db=db)
    assert tree["snapshot_id"] == "snap-cold"
    assert tree["task_id"] == "task-1"
    assert tree["protocol_version"] == 2
    for key in (
        "workspace_revision",
        "session_generation",
        "session_revision",
        "parent_snapshot_id",
        "run_id",
        "execution_epoch",
        "progress_seq",
        "session_turn_id",
        "turn_index",
        "turn_title",
        "turn_created_at",
        "repository_set_digest",
        "source",
    ):
        assert tree[key] == header.get(key, tree[key])
    assert "checkout_delivery" not in tree
    repos = {repo["task_repository_id"]: repo for repo in tree["repositories"]}
    assert set(repos) == {"repo-a", "repo-b"}
    meta = repos["repo-a"]
    assert len(meta["page_summaries"]) > 1
    assert meta["total_entries"] == 2600
    assert meta["tree_root"] == vt.compute_tree_root(meta["page_summaries"])
    empty_meta = repos["repo-b"]
    assert empty_meta["total_entries"] == 0
    assert empty_meta["total_bytes"] == 0
    assert empty_meta["page_summaries"] == []
    assert empty_meta["tree_root"] == vt.compute_tree_root([])

    first = router.snapshot_page(
        "ws-1", "task-1", "snap-cold", task_repository_id="repo-a", page_index=0, cursor=None, user=_user(), db=db
    )
    assert set(first) == {"version", "root", "page_index", "range", "page_hash", "entries", "next_cursor", "is_last"}
    assert first["version"] == "snap-cold"
    assert first["root"] == meta["tree_root"]
    assert first["page_index"] == 0
    assert first["range"] == {
        "first_path": meta["page_summaries"][0]["first_path"],
        "last_path": meta["page_summaries"][0]["last_path"],
    }
    assert first["page_hash"] == meta["page_summaries"][0]["page_hash"]
    assert first["is_last"] is False and first["next_cursor"]
    pages = [first]
    while not pages[-1]["is_last"]:
        pages.append(
            router.snapshot_page(
                "ws-1",
                "task-1",
                "snap-cold",
                task_repository_id="repo-a",
                page_index=pages[-1]["page_index"] + 1,
                cursor=pages[-1]["next_cursor"],
                user=_user(),
                db=db,
            )
        )
    assert [page["page_index"] for page in pages] == list(range(len(meta["page_summaries"])))
    assert sum(len(page["entries"]) for page in pages) == 2600
    with pytest.raises(HTTPException) as missing:
        router.snapshot_page(
            "ws-1", "task-1", "snap-cold", task_repository_id="repo-b", page_index=0, cursor=None, user=_user(), db=db
        )
    assert missing.value.status_code == 404
    assert missing.value.detail["code"] == "PAGE_NOT_FOUND"


def test_hot_same_set_download_uses_page_diff_without_read_manifest(db, monkeypatch):
    task = _seed(db)
    base_files = _files(2600)
    base_row, _ = _snapshot(db, task, "snap-base", [_repository(base_files)])
    target_files = [dict(item) for item in base_files]
    for index in (3, 127):
        target_files[index] = {
            **target_files[index],
            "sha256": _sha(f"changed-{index}"),
            "content_sha256": _sha(f"changed-{index}"),
            "size": 4,
        }
    target_files.pop(380)
    target_row, _ = _snapshot(db, task, "snap-target", [_repository(target_files)])
    base_full = manifest_store.read_manifest(db, base_row)
    target_full = manifest_store.read_manifest(db, target_row)

    def fail_full(*_args, **_kwargs):
        raise AssertionError("full inventory read during hot same-set download")

    monkeypatch.setattr(manifest_store, "read_manifest", fail_full)
    monkeypatch.setattr(manifest_store, "verified_inventory", fail_full)
    monkeypatch.setattr(service, "get_snapshot", fail_full)

    wire = router.snapshot("ws-1", "task-1", "snap-target", base_snapshot_id="snap-base", user=_user(), db=db)
    assert wire["delta"] == {"base_snapshot_id": "snap-base"}
    assert wire["snapshot_id"] == "snap-target" and wire["protocol_version"] == 2
    repo = wire["repositories"][0]
    for key in ("tree_root", "total_entries", "total_bytes", "files_digest", "page_summaries"):
        assert key not in repo
    assert [item["path"] for item in repo["files"]] == ["bulk/000003.txt", "bulk/000127.txt"]
    assert repo["deleted"] == ["bulk/000380.txt"]
    assert delta.expand(base_full, wire) == target_full


def test_hot_same_set_corruption_rejects_without_full_fallback(db, monkeypatch):
    task = _seed(db)
    base_files = _files(2600)
    _snapshot(db, task, "snap-base", [_repository(base_files)])
    target_files = [dict(item) for item in base_files]
    target_files[3] = {
        **target_files[3],
        "sha256": _sha("changed-3"),
        "content_sha256": _sha("changed-3"),
        "size": 4,
    }
    _, target_digest = _snapshot(db, task, "snap-target", [_repository(target_files)])
    full_reads = []

    def fail_full(*args, **kwargs):
        full_reads.append((args, kwargs))
        raise AssertionError("full fallback attempted")

    monkeypatch.setattr(manifest_store, "read_manifest", fail_full)
    monkeypatch.setattr(manifest_store, "verified_inventory", fail_full)
    monkeypatch.setattr(service, "get_snapshot", fail_full)

    tree_row = db.get(CollaborationTreeRoot, (task.id, target_digest))
    original_meta = json.loads(json.dumps(tree_row.repositories_meta_json))
    tampered = json.loads(json.dumps(original_meta))
    tampered["repositories"][0]["tree_root"] = "0" * 64
    tree_row.repositories_meta_json = tampered
    db.commit()
    with pytest.raises(HTTPException) as corrupted_tree:
        router.snapshot("ws-1", "task-1", "snap-target", base_snapshot_id="snap-base", user=_user(), db=db)
    assert corrupted_tree.value.status_code == 409
    assert corrupted_tree.value.detail["code"] == "COLLABORATION_CONTENT_ERROR"
    assert "TREE_ROOT_MISMATCH" in corrupted_tree.value.detail["message"]
    assert not full_reads

    tree_row.repositories_meta_json = original_meta
    db.commit()
    tree_root = original_meta["repositories"][0]["tree_root"]
    page_row = db.get(CollaborationTreePage, (task.id, tree_root, 0))
    original_zstd = page_row.entries_zstd
    page_row.entries_zstd = b"not-a-zstd-frame"
    db.commit()
    with pytest.raises(HTTPException) as corrupted_page:
        router.snapshot("ws-1", "task-1", "snap-target", base_snapshot_id="snap-base", user=_user(), db=db)
    assert corrupted_page.value.status_code == 409
    assert corrupted_page.value.detail["code"] == "COLLABORATION_CONTENT_ERROR"
    assert not full_reads
    page_row.entries_zstd = original_zstd
    db.commit()


def test_hot_advance_download_uses_pages_without_full_manifest_expansion(db, monkeypatch):
    task = _seed(db)
    base_files = _files(2600)
    base_repo = _repository(base_files, base_commit_sha="b" * 40)
    base_row, _ = _snapshot(db, task, "snap-base", [base_repo])
    target_files = [dict(item) for item in base_files]
    target_files[3] = {
        **target_files[3],
        "sha256": _sha("advance-3"),
        "content_sha256": _sha("advance-3"),
        "size": 4,
    }
    target_repo = _repository(target_files, base_commit_sha="c" * 40)
    _snapshot(db, task, "snap-target", [target_repo])

    def fail_full(*_args, **_kwargs):
        raise AssertionError("full inventory read during comparable advance download")

    monkeypatch.setattr(manifest_store, "read_manifest", fail_full)
    monkeypatch.setattr(manifest_store, "verified_inventory", fail_full)
    monkeypatch.setattr(service, "get_snapshot", fail_full)
    wire = router.snapshot("ws-1", "task-1", "snap-target", base_snapshot_id="snap-base", user=_user(), db=db)
    assert wire["delta"] == {
        "base_snapshot_id": "snap-base",
        "base_repository_set_digest": base_row.manifest_json["repository_set_digest"],
    }
    repo = wire["repositories"][0]
    assert repo["base_commit_sha"] == "c" * 40
    assert [item["path"] for item in repo["files"]] == ["bulk/000003.txt"]
    for key in ("tree_root", "total_entries", "total_bytes", "files_digest", "page_summaries"):
        assert key not in repo


LATEST_SNAPSHOT_PATH = "/workspaces/ws-1/tasks/task-1/collaboration/latest-snapshot"
SNAPSHOT_PATH = "/workspaces/ws-1/tasks/task-1/collaboration/snapshots"


@contextmanager
def _route(db):
    app = FastAPI()
    app.include_router(router.router)
    app.dependency_overrides[get_current_user] = _user
    app.dependency_overrides[get_db] = lambda: db
    with TestClient(app) as client:
        yield client


def _managed(db, task, snapshot_id, *, phase="READY", progress_snapshot_id=None):
    repo = _repository([], "repo-1")
    if db.get(TaskRepository, "repo-1") is None:
        db.add(
            TaskRepository(
                id="repo-1",
                task_id=task.id,
                repository_id=repo["repository_id"],
                repo_url=repo["repo_url"],
                repo_name="repo-1",
                repo_slug=repo["repo_slug"],
                branch_name=repo["branch_name"],
                base_commit_sha=repo["base_commit_sha"],
                rel_path=repo["rel_path"],
                state=TaskRepositoryState.READY,
            )
        )
    digest = content.digest([{key: value for key, value in repo.items() if key != "files"}])
    state = db.get(CollaborationState, task.id)
    if state is None:
        state = CollaborationState(
            task_id=task.id,
            enabled=False,
            sync_phase=phase,
            state_version=1,
            workspace_revision=1,
            session_generation=task.session_generation,
            session_revision=task.session_revision,
            repository_set_digest=digest,
            snapshot_id=snapshot_id,
            progress_snapshot_id=progress_snapshot_id,
            lease_epoch=1,
        )
        db.add(state)
    else:
        state.sync_phase = phase
        state.snapshot_id = snapshot_id
        state.progress_snapshot_id = progress_snapshot_id
    db.commit()
    return state


def _count_tree_roots(monkeypatch):
    reads = []
    real = manifest_store.read_tree_root

    def spy(db_arg, snapshot):
        reads.append((snapshot.task_id, snapshot.content_digest))
        return real(db_arg, snapshot)

    monkeypatch.setattr(manifest_store, "read_tree_root", spy)
    return reads


def _forbid_full_reads(monkeypatch):
    def fail(*_args, **_kwargs):
        raise AssertionError("full inventory read during hot download")

    monkeypatch.setattr(manifest_store, "read_manifest", fail)
    monkeypatch.setattr(manifest_store, "verified_inventory", fail)
    monkeypatch.setattr(service, "get_snapshot", fail)


def test_latest_snapshot_route_same_snapshot_reuses_verified_root_without_read_manifest(db, monkeypatch):
    task = _seed(db)
    target_row, _ = _snapshot(db, task, "snap-target", [_repository(_files(2600))])
    _managed(db, task, "snap-target")
    full = manifest_store.read_manifest(db, target_row)
    task_id, target_digest = task.id, target_row.content_digest
    reads = _count_tree_roots(monkeypatch)
    _forbid_full_reads(monkeypatch)

    with _route(db) as client:
        response = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-target"})

    assert response.status_code == 200, response.text
    wire = response.json()
    assert wire["delta"] == {"base_snapshot_id": "snap-target"}
    assert wire["snapshot_id"] == "snap-target"
    repo = wire["repositories"][0]
    assert repo["files"] == [] and repo["deleted"] == []
    assert delta.expand(full, wire) == full
    assert reads == [(task_id, target_digest)]


def test_latest_snapshot_route_reuses_root_for_distinct_snapshots_with_same_content_digest(db, monkeypatch):
    task = _seed(db)
    repositories = [_repository(_files(2600))]
    base_row, digest = _snapshot(db, task, "snap-base", repositories)
    target_row, target_digest = _snapshot(db, task, "snap-target", repositories)
    assert target_row.content_digest == target_digest == digest
    _managed(db, task, "snap-target")
    base_full = manifest_store.read_manifest(db, base_row)
    target_full = manifest_store.read_manifest(db, target_row)
    task_id = task.id
    reads = _count_tree_roots(monkeypatch)
    _forbid_full_reads(monkeypatch)

    with _route(db) as client:
        response = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})

    assert response.status_code == 200, response.text
    wire = response.json()
    assert wire["delta"] == {"base_snapshot_id": "snap-base"}
    assert wire["snapshot_id"] == "snap-target"
    assert all(repo["files"] == [] and repo["deleted"] == [] for repo in wire["repositories"])
    assert delta.expand(base_full, wire) == target_full
    assert reads == [(task_id, digest)]


def test_latest_snapshot_route_multi_page_diff_matches_snapshot_endpoint_without_read_manifest(db, monkeypatch):
    task = _seed(db)
    base_files = _files(2600)
    base_row, _ = _snapshot(db, task, "snap-base", [_repository(base_files)])
    target_files = [dict(item) for item in base_files]
    for index in (3, 2200):
        target_files[index] = {
            **target_files[index],
            "sha256": _sha(f"changed-{index}"),
            "content_sha256": _sha(f"changed-{index}"),
            "size": 4,
        }
    target_files.pop(380)
    target_row, _ = _snapshot(db, task, "snap-target", [_repository(target_files)])
    _managed(db, task, "snap-target")
    base_full = manifest_store.read_manifest(db, base_row)
    target_full = manifest_store.read_manifest(db, target_row)
    task_id = task.id
    base_digest, target_digest = base_row.content_digest, target_row.content_digest
    reads = _count_tree_roots(monkeypatch)
    _forbid_full_reads(monkeypatch)

    with _route(db) as client:
        response = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert response.status_code == 200, response.text
        wire = response.json()
        assert reads == [(task_id, base_digest), (task_id, target_digest)]
        assert wire["delta"] == {"base_snapshot_id": "snap-base"}
        assert wire["snapshot_id"] == "snap-target"
        repo = wire["repositories"][0]
        assert [item["path"] for item in repo["files"]] == ["bulk/000003.txt", "bulk/002200.txt"]
        assert repo["deleted"] == ["bulk/000380.txt"]
        assert delta.expand(base_full, wire) == target_full
        snapshot = client.get(SNAPSHOT_PATH + "/snap-target", params={"base_snapshot_id": "snap-base"})
    assert snapshot.status_code == 200, snapshot.text
    assert snapshot.json() == wire


def test_latest_snapshot_route_selects_progress_only_in_active_phase_without_read_manifest(db, monkeypatch):
    task = _seed(db)
    base_files = _files(20)
    _snapshot(db, task, "snap-base", [_repository(base_files)])
    progress_files = [dict(item) for item in base_files]
    progress_files[1] = {**progress_files[1], "sha256": _sha("progress-1"), "content_sha256": _sha("progress-1")}
    progress_row, _ = _snapshot(db, task, "snap-progress", [_repository(progress_files)])
    final_files = [dict(item) for item in base_files]
    final_files[2] = {**final_files[2], "sha256": _sha("final-2"), "content_sha256": _sha("final-2")}
    final_row, _ = _snapshot(db, task, "snap-final", [_repository(final_files)])
    _managed(db, task, "snap-final", phase="RUNNING", progress_snapshot_id="snap-progress")
    base_full = manifest_store.read_manifest(db, db.get(CollaborationSnapshot, "snap-base"))
    progress_full = manifest_store.read_manifest(db, progress_row)
    final_full = manifest_store.read_manifest(db, final_row)
    task_id = task.id
    _forbid_full_reads(monkeypatch)

    with _route(db) as client:
        active = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert active.status_code == 200, active.text
        assert active.json()["snapshot_id"] == "snap-progress"
        assert "bulk/000001.txt" in [item["path"] for item in active.json()["repositories"][0]["files"]]
        assert delta.expand(base_full, active.json()) == progress_full
        state = db.get(CollaborationState, task_id)
        state.sync_phase = "READY"
        db.commit()
        idle = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert idle.status_code == 200, idle.text
        assert idle.json()["snapshot_id"] == "snap-final"
        assert "bulk/000002.txt" in [item["path"] for item in idle.json()["repositories"][0]["files"]]
        assert delta.expand(base_full, idle.json()) == final_full
        state = db.get(CollaborationState, task_id)
        state.sync_phase = "RUNNING"
        state.progress_snapshot_id = None
        db.commit()
        active_without_progress = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert active_without_progress.status_code == 200, active_without_progress.text
        assert active_without_progress.json()["snapshot_id"] == "snap-final"


def test_latest_snapshot_route_keeps_managed_session_and_repository_checks(db, monkeypatch):
    task = _seed(db)
    _snapshot(db, task, "snap-target", [_repository(_files(10))])
    _managed(db, task, "snap-target")
    task_id = task.id
    _forbid_full_reads(monkeypatch)

    with _route(db) as client:
        task_row = db.get(Task, task_id)
        task_row.session_revision = 1
        db.commit()
        changed_session = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-target"})
        assert changed_session.status_code == 409
        assert changed_session.json()["detail"]["code"] == "SESSION_CHANGED"
        task_row = db.get(Task, task_id)
        task_row.session_revision = 0
        db.commit()
        repo = db.get(TaskRepository, "repo-1")
        repo.base_commit_sha = "c" * 40
        db.commit()
        changed_repository = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-target"})
        assert changed_repository.status_code == 409
        assert changed_repository.json()["detail"]["code"] == "REPOSITORY_SET_CHANGED"


def test_latest_snapshot_route_rejects_cross_task_anchor_and_target(db, monkeypatch):
    task = _seed(db)
    _snapshot(db, task, "snap-target", [_repository(_files(10))])
    _managed(db, task, "snap-target")
    other = Task(
        id="task-2",
        workspace_id="ws-1",
        creator_id="user-1",
        name="Other",
        project_path="G:/tmp/task-2",
        status="RUNNING",
    )
    db.add(other)
    db.commit()
    _snapshot(db, other, "snap-other", [_repository(_files(5), "repo-2")])
    task_id = task.id
    reads = _count_tree_roots(monkeypatch)
    _forbid_full_reads(monkeypatch)

    with _route(db) as client:
        anchor = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-other"})
        assert anchor.status_code == 404
        assert anchor.json()["detail"]["code"] == "SNAPSHOT_NOT_FOUND"
        state = db.get(CollaborationState, task_id)
        state.snapshot_id = "snap-other"
        db.commit()
        target = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-target"})
        assert target.status_code == 404
        assert target.json()["detail"]["code"] == "SNAPSHOT_NOT_FOUND"
    assert reads == []


def test_latest_snapshot_route_rejects_corrupt_or_missing_tree_without_full_fallback(db, monkeypatch):
    task = _seed(db)
    base_files = _files(2600)
    _snapshot(db, task, "snap-base", [_repository(base_files)])
    target_files = [dict(item) for item in base_files]
    target_files[3] = {
        **target_files[3],
        "sha256": _sha("changed-3"),
        "content_sha256": _sha("changed-3"),
        "size": 4,
    }
    _, target_digest = _snapshot(db, task, "snap-target", [_repository(target_files)])
    _managed(db, task, "snap-target")
    task_id = task.id
    _forbid_full_reads(monkeypatch)

    with _route(db) as client:
        tree_row = db.get(CollaborationTreeRoot, (task_id, target_digest))
        original_meta = json.loads(json.dumps(tree_row.repositories_meta_json))
        tampered = json.loads(json.dumps(original_meta))
        tampered["repositories"][0]["tree_root"] = "0" * 64
        tree_row.repositories_meta_json = tampered
        db.commit()
        corrupted_root = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert corrupted_root.status_code == 409
        assert corrupted_root.json()["detail"]["code"] == "COLLABORATION_CONTENT_ERROR"
        assert "TREE_ROOT_MISMATCH" in corrupted_root.json()["detail"]["message"]
        db.get(CollaborationTreeRoot, (task_id, target_digest)).repositories_meta_json = original_meta
        db.commit()

        tree_root = original_meta["repositories"][0]["tree_root"]
        page_row = db.get(CollaborationTreePage, (task_id, tree_root, 0))
        original_zstd = page_row.entries_zstd
        page_row.entries_zstd = b"not-a-zstd-frame"
        db.commit()
        corrupted_page = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert corrupted_page.status_code == 409
        assert corrupted_page.json()["detail"]["code"] == "COLLABORATION_CONTENT_ERROR"
        assert "TREE_PAGE_CORRUPT" in corrupted_page.json()["detail"]["message"]
        db.get(CollaborationTreePage, (task_id, tree_root, 0)).entries_zstd = original_zstd
        db.commit()

        db.delete(db.get(CollaborationTreePage, (task_id, tree_root, 0)))
        db.commit()
        missing_page = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert missing_page.status_code == 409
        assert missing_page.json()["detail"]["code"] == "COLLABORATION_CONTENT_ERROR"
        assert "TREE_PAGE_NOT_FOUND" in missing_page.json()["detail"]["message"]


def test_latest_snapshot_route_preserves_checkout_anchor_and_wrong_anchor_fallback(db, monkeypatch):
    task = _seed(db)
    initial_files = _files(3, seed="initial")
    initial_repos = [_repository(initial_files)]
    proofs, changes = initial_delivery.between(initial_repos, initial_repos)
    delivery = {"checkout": proofs, "changes": changes}
    initial_row, _ = _snapshot(
        db, task, "snap-initial", initial_repos, {"source": "INITIAL", "checkout_delivery": delivery}
    )
    anchor = initial_delivery.checkout_anchor(initial_row.manifest_json, proofs)
    target_files = [
        {**initial_files[0], "sha256": _sha("checkout-0"), "content_sha256": _sha("checkout-0"), "size": 4},
        dict(initial_files[1]),
        {
            "path": "bulk/000003.txt",
            "sha256": _sha("checkout-new"),
            "content_sha256": _sha("checkout-new"),
            "size": 4,
            "mode": "100644",
        },
    ]
    target_row, _ = _snapshot(db, task, "snap-target", [_repository(target_files)])
    _managed(db, task, "snap-target")
    initial_full = manifest_store.read_manifest(db, initial_row)
    target_full = manifest_store.read_manifest(db, target_row)
    reads = _count_tree_roots(monkeypatch)
    with _route(db) as client:
        response = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": anchor})
        assert response.status_code == 200, response.text
        wire = response.json()
        assert wire["delta"] == {"base_snapshot_id": anchor}
        assert wire["snapshot_id"] == "snap-target"
        repo = wire["repositories"][0]
        assert [item["path"] for item in repo["files"]] == ["bulk/000000.txt", "bulk/000003.txt"]
        assert repo["deleted"] == ["bulk/000002.txt"]
        base = {**initial_full, "snapshot_id": anchor}
        assert delta.expand(base, wire) == target_full
        wrong = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "checkout:" + "0" * 64})
        assert wrong.status_code == 200, wrong.text
        assert wrong.json() == target_full
    assert reads == []


def test_latest_snapshot_route_advance_delta_matches_snapshot_endpoint_without_read_manifest(db, monkeypatch):
    task = _seed(db)
    base_files = _files(12)
    base_row, _ = _snapshot(db, task, "snap-base", [_repository(base_files)])
    advance_files = [dict(item) for item in base_files]
    advance_files[5] = {
        **advance_files[5],
        "sha256": _sha("advance-5"),
        "content_sha256": _sha("advance-5"),
        "size": 4,
    }
    _snapshot(db, task, "snap-target", [_repository(advance_files, base_commit_sha="c" * 40)])
    _managed(db, task, "snap-target")
    base_set_digest = base_row.manifest_json["repository_set_digest"]
    _forbid_full_reads(monkeypatch)

    with _route(db) as client:
        response = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert response.status_code == 200, response.text
        wire = response.json()
        assert wire["delta"] == {
            "base_snapshot_id": "snap-base",
            "base_repository_set_digest": base_set_digest,
        }
        repo = wire["repositories"][0]
        assert repo["base_commit_sha"] == "c" * 40
        assert [item["path"] for item in repo["files"]] == ["bulk/000005.txt"]
        snapshot = client.get(SNAPSHOT_PATH + "/snap-target", params={"base_snapshot_id": "snap-base"})
    assert snapshot.status_code == 200, snapshot.text
    assert snapshot.json() == wire


def test_latest_snapshot_route_scope_change_returns_full_target(db):
    task = _seed(db)
    _snapshot(db, task, "snap-base", [_repository(_files(8))])
    target_repo = {**_repository(_files(8, seed="new")), "branch_name": "dev"}
    target_row, _ = _snapshot(db, task, "snap-target", [target_repo])
    _managed(db, task, "snap-target")
    target_full = manifest_store.read_manifest(db, target_row)

    with _route(db) as client:
        response = client.post(LATEST_SNAPSHOT_PATH, json={"base_snapshot_id": "snap-base"})
        assert response.status_code == 200, response.text
        wire = response.json()
        assert "delta" not in wire
        assert wire == target_full
        snapshot = client.get(SNAPSHOT_PATH + "/snap-target", params={"base_snapshot_id": "snap-base"})
    assert snapshot.status_code == 200, snapshot.text
    assert snapshot.json() == wire


def test_unmanaged_download_reuses_unchanged_snapshot_without_read_manifest(environment, monkeypatch):
    db, task, root = environment
    (root / "api" / "same.txt").write_text("cloud latest")
    first = session.latest_snapshot(db, task, "u", None)
    db.commit()
    assert len(first["repositories"]) == 2
    base_row = db.get(CollaborationSnapshot, first["snapshot_id"])
    base_full = manifest_store.read_manifest(db, base_row)
    reads = _count_tree_roots(monkeypatch)
    real_inventory = service._inventory
    inventory_calls = []

    def capture_spy(*args, **kwargs):
        captured = real_inventory(*args, **kwargs)
        inventory_calls.append((args, kwargs, content.digest(captured)))
        return captured

    monkeypatch.setattr(service, "_inventory", capture_spy)
    _forbid_full_reads(monkeypatch)

    wire = session.download(db, task, "u", base_row.id)
    db.commit()

    assert wire["snapshot_id"] == base_row.id
    assert wire["delta"] == {"base_snapshot_id": base_row.id}
    assert all(not repo["files"] and not repo["deleted"] for repo in wire["repositories"])
    assert delta.expand(base_full, wire) == base_full
    assert reads == [(task.id, base_row.content_digest)]
    assert len(inventory_calls) == 1
    args, kwargs, digest = inventory_calls[0]
    assert args[0] is task and args[1] == task.project_path
    assert kwargs.get("stable") is True and digest == base_row.content_digest
    assert db.get(CollaborationState, task.id) is None


def test_unmanaged_download_does_not_reuse_previous_after_session_change(environment, monkeypatch):
    db, task, root = environment
    (root / "api" / "same.txt").write_text("cloud latest")
    first = session.latest_snapshot(db, task, "u", None)
    db.commit()
    base_row = db.get(CollaborationSnapshot, first["snapshot_id"])
    task.session_revision += 1
    db.commit()
    reads = _count_tree_roots(monkeypatch)
    _forbid_full_reads(monkeypatch)

    wire = session.download(db, task, "u", base_row.id)

    target_row = db.get(CollaborationSnapshot, wire["snapshot_id"])
    assert target_row.id != base_row.id
    assert target_row.source == "DOWNLOAD"
    assert target_row.content_digest == base_row.content_digest
    assert target_row.manifest_json["session_revision"] == 1
    assert wire["delta"] == {"base_snapshot_id": base_row.id}
    assert all(not repo["files"] and not repo["deleted"] for repo in wire["repositories"])
    assert reads == [(task.id, base_row.content_digest)]
    assert db.get(CollaborationState, task.id) is None


def test_unmanaged_download_captures_changes_and_uses_page_diff(environment, monkeypatch):
    db, task, root = environment
    (root / "api" / "same.txt").write_text("base")
    first = session.latest_snapshot(db, task, "u", None)
    db.commit()
    base_row = db.get(CollaborationSnapshot, first["snapshot_id"])
    base_full = manifest_store.read_manifest(db, base_row)
    (root / "api" / "same.txt").write_text("edited")
    reads = _count_tree_roots(monkeypatch)
    real_read_manifest = manifest_store.read_manifest
    real_verified_inventory = manifest_store.verified_inventory
    _forbid_full_reads(monkeypatch)

    wire = session.download(db, task, "u", base_row.id)
    target_row = db.get(CollaborationSnapshot, wire["snapshot_id"])
    with monkeypatch.context() as restore:
        restore.setattr(manifest_store, "read_manifest", real_read_manifest)
        restore.setattr(manifest_store, "verified_inventory", real_verified_inventory)
        target_full = manifest_store.read_manifest(db, target_row)
    db.commit()

    assert target_row.source == "DOWNLOAD"
    assert target_row.content_digest != base_row.content_digest
    assert wire["delta"] == {"base_snapshot_id": base_row.id}
    changed = next(repo for repo in wire["repositories"] if repo["task_repository_id"] == "api")
    assert [item["path"] for item in changed["files"]] == ["same.txt"]
    assert all(not repo["deleted"] for repo in wire["repositories"])
    assert delta.expand(base_full, wire) == target_full
    assert reads == [(task.id, base_row.content_digest), (task.id, target_row.content_digest)]
    assert db.get(CollaborationState, task.id) is None


def test_unmanaged_download_keeps_no_writer_guard(environment):
    from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus

    db, task, _ = environment
    db.add(
        AiJob(
            id="writer-job",
            task_id=task.id,
            workspace_id=task.workspace_id,
            creator_id="user-1",
            channel=AiJobChannel.TASK_CHAT,
            queue_key="task_chat:t",
            status=AiJobStatus.RUNNING,
        )
    )
    db.commit()
    with pytest.raises(service.CollaborationError) as blocked:
        session.download(db, task, "u", None)
    assert blocked.value.code == "WRITER_ACTIVE"
    assert db.query(CollaborationSnapshot).count() == 0
    assert db.get(CollaborationState, task.id) is None

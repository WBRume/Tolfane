import shutil
from types import SimpleNamespace

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

from app.dependencies import get_current_user, get_db
from app.domains.management.models.management import SddManagementRepository
from app.domains.task.models.task import SddTask
from app.domains.task.models.task_repository import SddTaskRepository
from app.domains.workspace_collaboration import review, router
from app.domains.workspace_collaboration.models import CollaborationSnapshot, CollaborationState
from tests.workspace_collaboration.test_service import enabled, git
from tests.workspace_collaboration.test_service import environment as repository_environment

environment = repository_environment
URL = "/workspaces/w/tasks/t/collaboration/review/parallel"


@pytest.fixture
def pair(environment):
    db, task, root = environment
    file = root / "api/same.txt"
    file.write_bytes(b"first\nsecond\nthird\n")
    git(file.parent, "commit", "-am", "shared")
    repo = db.get(SddTaskRepository, "api")
    repo.base_commit_sha = git(file.parent, "rev-parse", "HEAD")
    repo.repository_id = "shared"
    db.add(SddManagementRepository(id="shared", name="Example", git_url=repo.repo_url))
    peer_root = root.parent / "peer"
    shutil.copytree(file.parent, peer_root / "api")
    peer = SddTask(id="peer", name="Peer", workspace_id="w", creator_id="u", project_path=str(peer_root))
    db.add(peer)
    db.add(
        SddTaskRepository(
            id="peer-api",
            task_id=peer.id,
            repository_id=repo.repository_id,
            repo_url=repo.repo_url,
            repo_name="api",
            repo_slug="api",
            branch_name=repo.branch_name,
            base_commit_sha=repo.base_commit_sha,
            rel_path="api",
            state=repo.state,
        )
    )
    db.commit()
    file.write_bytes(b"mine\r\nsecond\r\nthird\r\n")
    (root / "web/same.txt").write_bytes(b"web")
    enabled(environment)
    diff = review.diff(db, task, "u")
    assert diff["parallel_review"]
    db.commit()
    app = FastAPI()
    app.include_router(router.router)
    user = SimpleNamespace(id="u")
    app.dependency_overrides[get_current_user] = lambda: user
    app.dependency_overrides[get_db] = lambda: db
    with TestClient(app) as client:
        yield client, {"snapshot_id": diff["cloud_snapshot_id"]}, (db, peer, peer_root), user


@pytest.mark.parametrize(
    "other,status",
    [
        (b"first\nsecond\nother\n", "combined"),
        (b"other\nsecond\nthird\n", "conflict"),
        (b"\x00image", "unsupported"),
        (None, "structural"),
        (b"mine\nsecond\nthird\n", None),
        (b"first\nsecond\nthird\n", None),
    ],
)
def test_parallel_snapshot_comparison_is_read_only(pair, environment, other, status):
    client, body, peer_env, _ = pair
    db, task, root = environment
    path = peer_env[2] / "api/same.txt"
    if other is None:
        path.unlink()
    else:
        path.write_bytes(other)
    enabled(peer_env)
    total = db.query(CollaborationSnapshot).count()
    items = client.post(URL, json=body).json()["items"]
    if status is None:
        assert items == []
        return
    assert [item["task_repository_id"] for item in items] == ["api"]
    result = client.post(URL, json={**body, "selection": items[0]}).json()
    assert result["status"] == status
    if status == "combined":
        assert result["combined"] == "mine\nsecond\nother\n"
    else:
        assert "combined" not in result
    assert (root / "api/same.txt").read_bytes() == b"mine\r\nsecond\r\nthird\r\n"
    assert db.get(CollaborationState, task.id).snapshot_id == body["snapshot_id"]
    assert db.query(CollaborationSnapshot).count() == total


def test_parallel_review_fences_identity_membership_and_withdrawal(pair):
    client, body, peer_env, user = pair
    db, peer, root = peer_env
    (root / "api/same.txt").write_bytes(b"other")
    enabled(peer_env)
    listing = client.post(URL, json=body).json()
    selection = listing["items"][0]
    poll = {**body, "revision": listing["revision"]}
    assert client.post(URL, json=poll).json() == {"unchanged": True}
    for patch in ({"peer_snapshot_id": "old"}, {"path": "../same.txt"}, {"task_repository_id": "web"}):
        assert client.post(URL, json={**body, "selection": {**selection, **patch}}).status_code == 409
    assert client.post(URL, json={"snapshot_id": "old"}).status_code == 409
    user.id = "outsider"
    assert client.post(URL, json=body).status_code == 403
    user.id = "u"
    peer.business_state = "TASK_FAILED"
    db.commit()
    assert client.post(URL, json=poll).json()["items"] == []
    assert client.post(URL, json={**body, "selection": selection}).status_code == 409
    peer.business_state = "TASK_IN_PROGRESS"
    peer.workspace_id = "elsewhere"
    db.commit()
    assert client.post(URL, json=body).json()["items"] == []
    assert client.post(URL, json={**body, "selection": selection}).status_code == 404

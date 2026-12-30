import shutil
from pathlib import Path
from types import SimpleNamespace

import pytest
from workspace_collaboration import test_service as shared

from app.domains.auth.models.user import User, WorkspaceMember, WorkspaceRole
from app.domains.notification.models.notification import UserNotification
from app.domains.task.models.chat import ChatMessage, MessageRole
from app.domains.task.models.chat_submission import TaskChatSubmission
from app.domains.task.models.task import Task
from app.domains.workspace_collaboration import expert, followup, joint, permit, service
from app.workspace_node.identity import digest, repository_identity

environment = shared.environment


def test_review_endpoint_uses_the_authenticated_workspace_expert(conflict):
    from fastapi import FastAPI
    from fastapi.testclient import TestClient

    from app.dependencies import get_current_user, get_db
    from app.domains.workspace_collaboration import router

    db, _, _, _ = conflict
    db.commit()
    actor = SimpleNamespace(id="z")
    app = FastAPI()
    app.include_router(router.router)
    app.include_router(router.reviews)
    app.dependency_overrides[get_current_user] = lambda: actor
    app.dependency_overrides[get_db] = lambda: db
    path = "/workspaces/w/tasks/t/collaboration/review/expert"
    with TestClient(app) as client:
        (row,) = client.get(path).json()
        assert row["can_review"]
        payload = {"task_id": "x", "version": row["version"]}
        actor.id = "u"
        assert client.post(path, json=payload).status_code == 409
        actor.id = "z"
        response = client.post(path, json=payload)
        assert response.status_code == 200, response.text
        assert response.json()["reviewer_id"] == "z"
        retry = client.post(path, json=payload)
        assert retry.status_code == 200 and retry.json() == response.json()
        assert client.post(path, json={**payload, "task_id": "y"}).status_code == 409
        actor.id = "y"
        (receipt,) = client.get(path, params={"version": row["version"]}).json()
        assert not receipt["can_review"] and receipt["selected"] == "x"
        actor.id = "outside"
        assert client.get(path).status_code == 403


@pytest.fixture
def conflict(environment, monkeypatch):
    db, task, _ = environment
    state = shared.enabled(environment)
    for uid in ("x", "y", "z"):
        db.add(User(id=uid, email=uid + "@test.local", display_name=uid, hashed_password="x"))
        db.add(
            WorkspaceMember(id=uid, workspace_id="w", user_id=uid, role=WorkspaceRole.DEVELOPER, is_expert=uid == "z")
        )
    for uid in "xy":
        db.add(
            Task(
                id=uid,
                workspace_id="w",
                creator_id=uid,
                name=uid,
                project_path=str(Path(task.project_path).parent / uid),
                status=shared.TaskStatus.ROUND_COMPLETED,
                execution_location="SERVER",
                session_generation=1,
                session_revision=0,
            )
        )
    db.flush()
    task.status = shared.TaskStatus.ROUND_COMPLETED
    for uid in "xy":
        other = db.get(Task, uid)
        shutil.copytree(task.project_path, other.project_path)
        for r in service.repository_metadata(db, task):
            db.add(
                shared.TaskRepository(
                    id=uid + r["task_repository_id"],
                    task_id=uid,
                    repo_name=r["repo_slug"],
                    state=shared.TaskRepositoryState.READY,
                    **{k: v for k, v in r.items() if k != "task_repository_id"},
                )
            )
        db.flush()
        enabled = service.enable(db, other, uid, shared.enable_request(db, other))
        joint.save(
            other,
            {
                "job": "job",
                "epoch": 1,
                "running": False,
                "snapshot": enabled["snapshot_id"],
                "revision": uid,
                "matches": True,
                "cancelled": False,
            },
        )
    db.add(
        ChatMessage(
            id="m",
            task_id="x",
            creator_id="z",
            role=MessageRole.USER,
            content="review",
            workspace_id="w",
            session_generation=1,
        )
    )
    task.task_meta_json = {
        **task.task_meta_json,
        "joint": {
            "job": "job",
            "epoch": 1,
            "running": False,
            "snapshot": state["snapshot_id"],
            "revision": "t",
            "matches": True,
            "cancelled": False,
        },
    }
    db.flush()
    choices = {
        k: {
            "head": k,
            "job": "job",
            "open": False,
            "stale": False,
            "isolated": k != "t",
            "source": "return " + k,
            "projections": {user: "return " + (k if user == k else "base") for user in "txy"},
        }
        for k in "txy"
    }
    slot = digest([repository_identity(service.repository_metadata(db, task)[0]), "a.ts", 2])
    facts = {
        "status": "review",
        "key": "a" * 64,
        "revision": "t",
        "runs": [],
        "paths": [],
        "path_count": 0,
        "members": {k: k for k in "txy"},
        "disputes": [{"path": "a.ts", "line": 2, "slot": slot, "choices": choices}],
    }
    monkeypatch.setattr(joint, "call", lambda *a, **k: facts)
    return db, task, state, facts


def test_owner_inbox_and_delivery_gate(conflict):
    db, task, state, facts = conflict
    db.get(WorkspaceMember, "member").is_expert = True
    db.flush()
    for _ in range(2):
        expert.notify(db, task, facts)
    msg = db.query(UserNotification).one()
    assert msg.recipient_user_id == "u"
    (row,) = expert.view(db, task, "u")
    assert row["options"][0]["task_id"] == "t"
    assert msg.payload_json["version"] == row["version"]
    req = SimpleNamespace(note="核对", version=row["version"], task_id="t")
    grant = SimpleNamespace(snapshot_id=state["snapshot_id"], binding_id=state["binding_id"])
    with pytest.raises(service.CollaborationError):
        expert.decide(db, task, "z", req)
    with pytest.raises(service.CollaborationError):
        permit.issue(db, task, "u", grant)
    accepted = expert.decide(db, task, "u", req)
    assert expert.decide(db, task, "u", req) == accepted
    assert db.query(UserNotification).count() == 4
    with pytest.raises(service.CollaborationError):
        expert.decide(db, task, "z", req)
    with pytest.raises(service.CollaborationError):
        expert.decide(db, task, "u", SimpleNamespace(version=req.version, task_id="t", note="另一结论"))
    with pytest.raises(service.CollaborationError):
        permit.issue(db, task, "u", grant)
    state = service.get_state(db, task)
    review = state["joint"]
    assert review["status"] == "expert_aligning"
    with pytest.raises(service.CollaborationError, match="专家决定"):
        service.request_input(db, task, "unrelated", "u")
    with pytest.raises(service.CollaborationError):
        joint.accept(
            db,
            task,
            "u",
            SimpleNamespace(version=review["version"], snapshot_id=state["snapshot_id"], **shared.fence(state)),
        )
    facts["disputes"][0]["choices"]["y"]["source"] = "new"
    with pytest.raises(service.CollaborationError):
        permit.issue(db, task, "u", grant)
    (archived,) = expert.view(db, task, "u", req.version)
    assert not archived["can_review"] and archived["selected"] == "t"
    assert archived["options"][-1]["source"] != "new"


def test_participant_stale_and_no_expert(conflict):
    db, task, state, facts = conflict
    peer = facts["disputes"][0]["choices"]["y"]
    peer["open"] = True
    expert.notify(db, task, facts)
    assert not db.query(UserNotification).count()
    peer["open"] = False
    expert.notify(db, task, facts)
    assert db.query(UserNotification).one().recipient_user_id == "z"
    (row,) = expert.view(db, task, "z")
    assert row["role"] == "participant" and row["options"][0]["task_id"] == "x"
    req = SimpleNamespace(note="核对", version=row["version"], task_id="x")
    peer["stale"] = True
    with pytest.raises(service.CollaborationError):
        expert.decide(db, task, "z", req)
    peer["stale"] = False
    expert.decide(db, task, "z", req)
    assert service.get_state(db, task)["joint"]["status"] == "expert_aligning"
    db.get(ChatMessage, "m").session_generation = 0
    db.flush()
    assert not expert.gate(db, task, facts)
    db.get(WorkspaceMember, "z").is_expert = False
    db.flush()
    assert not expert.gate(db, task, facts)


def test_unfinished_rework_retains_the_output(conflict):
    db, task, state, facts = conflict
    facts.update(disputes=[], status="unfinished")
    from app.domains.workspace_collaboration.models import CollaborationState

    path = Path(task.project_path) / "api" / "change.ts"
    path.write_text("return 1;")
    row = db.get(CollaborationState, task.id)
    output = service._capture(db, task, row, "AGENT_OUTPUT", stable=True)
    service._publish(row, output)
    joint.save(task, {**joint.context(task), "snapshot": output["snapshot_id"]})
    state = service.get_state(db, task)
    req = SimpleNamespace(version=state["joint"]["version"], snapshot_id=state["snapshot_id"], **shared.fence(state))
    updated = joint.rework(db, task, "u", req)
    assert updated["snapshot_id"] != output["snapshot_id"] and not path.exists()
    assert service.get_snapshot(db, task.id, output["snapshot_id"])["source"] == "AGENT_OUTPUT"
    assert joint.context(task) is None
    with pytest.raises(service.CollaborationError):
        joint.rework(db, task, "u", req)


def test_many_decisions_one_submission_per_task_and_recovery(conflict):
    db, task, _, facts = conflict
    first = facts["disputes"][0]
    repo = service.repository_metadata(db, task)[0]
    facts["disputes"].append(dict(first, line=3, slot=digest([repository_identity(repo), "a.ts", 3])))
    expert.notify(db, task, facts)
    entries = followup.inbox(db, "w", "z")
    assert len(entries) == 2
    for index, entry in enumerate(entries):
        expert.decide(db, task, "z", SimpleNamespace(note="明确", task_id="x", version=entry["version"]))
        for _ in range(2):
            for ident in followup.pending(db):
                followup.advance(db, ident)
        assert db.query(TaskChatSubmission).count() == index * 3
    for row in db.query(TaskChatSubmission):
        rules = followup.rules(db, db.get(Task, row.task_id), row.id)
        assert len(rules) == 2
        assert all(rule["projections"] == first["choices"]["x"]["projections"] for rule in rules)
        assert "本任务独立代码" in row.metadata_json["_collaboration_control"]["prompt"]
        assert "明确" in row.metadata_json["_collaboration_control"]["prompt"]
        assert not followup.rules(db, db.get(Task, row.task_id), "forged")
    db.query(TaskChatSubmission).filter_by(task_id="t").one().status = "FAILED"
    db.flush()
    followup.advance(db, followup.pending(db)[0])
    assert service.get_state(db, task)["joint"]["status"] == "expert_blocked"


def test_advance_cannot_resume_changed_inputs(conflict):
    db, task, _, facts = conflict
    (row,) = expert.view(db, task, "z")
    expert.decide(db, task, "z", SimpleNamespace(note="", task_id="x", version=row["version"]))
    db.get(Task, "x").session_revision += 1
    db.flush()
    followup.advance(db, followup.pending(db)[0])
    assert not db.query(TaskChatSubmission).count()
    assert followup.inbox(db, "w", "z")[0]["phase"] == "BLOCKED"


def test_expert_followup_does_not_spawn_code_quality_repairs(conflict):
    db, task, _, facts = conflict
    (review,) = expert.view(db, task, "z")
    expert.decide(db, task, "z", SimpleNamespace(version=review["version"], task_id="x", note=""))
    (ident,) = followup.pending(db)
    followup.advance(db, ident)
    for receipt in db.query(TaskChatSubmission):
        receipt.status = "SUCCEEDED"
        receipt.ai_job_id = "job"
        receipt.active_task_id = None
        row = db.get(followup.CollaborationState, receipt.task_id)
        row.sync_phase = "DELIVERY_PENDING"
        row.pending_submission_id = None
    db.flush()
    facts.update(aligned=[review["version"]], disputes=[])

    def evidence(task, *args):
        hints = [{"function": "charge", "parameter": "user", "path": "order.ts"}] if task.id == "x" else []
        return dict(facts, revision=task.id, diagnostics=hints)

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(joint, "call", evidence)
        followup.advance(db, ident)
        assert db.query(TaskChatSubmission).count() == 3
        assert followup.inbox(db, "w", "z")[0]["phase"] == "DONE"


def test_decision_without_complete_independent_views_does_not_queue(conflict):
    db, task, _, facts = conflict
    facts["disputes"][0]["choices"]["x"]["projections"].pop("t")
    (entry,) = expert.view(db, task, "z")
    with pytest.raises(service.CollaborationError, match="独立修改"):
        expert.decide(db, task, "z", SimpleNamespace(note="", task_id="x", version=entry["version"]))
    assert db.query(TaskChatSubmission).count() == 0

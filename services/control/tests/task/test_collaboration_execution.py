"""Exercise the real submission/job barriers with durable collaboration rows."""

import asyncio
import json
from datetime import datetime, timedelta
from types import SimpleNamespace

import pytest

from app.core.subprocess_runner import run_git
from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.ai.services.jobs import store as job_store
from app.domains.auth.models.user import User, Workspace, WorkspaceMember, WorkspaceRole
from app.domains.task.models.chat_submission import TaskChatSubmission
from app.domains.task.models.session_turn import TaskSessionTurn
from app.domains.task.models.task import Task, TaskStatus
from app.domains.task.models.task_repository import TaskRepository, TaskRepositoryState
from app.domains.task.services import chat_submission_service as submissions
from app.domains.task.services import task_session_service as turns
from app.domains.workspace_collaboration import content, hooks, manifest_store, service
from app.domains.workspace_collaboration.models import CollaborationSnapshot, CollaborationState


@pytest.fixture
def collaboration_db(db):
    db.add(User(id="u", email="collaboration-execution@test.local", hashed_password="x", display_name="User"))
    db.add(Workspace(id="w", name="Workspace", owner_id="u"))
    db.add(WorkspaceMember(workspace_id="w", user_id="u", role=WorkspaceRole.OWNER))
    task = Task(
        id="t",
        workspace_id="w",
        creator_id="u",
        name="Task",
        project_path="/unused",
        status=TaskStatus.RUNNING,
        agent_backend="mock",
        session_generation=1,
        session_revision=0,
    )
    db.add(task)
    db.add(
        TaskRepository(
            id="api",
            task_id="t",
            repo_url="https://example.test/api.git",
            repo_name="api",
            repo_slug="api",
            branch_name="release/2.x",
            base_commit_sha="a" * 40,
            rel_path="api",
            state=TaskRepositoryState.READY,
        )
    )
    db.commit()
    repositories = service.repository_metadata(db, task)
    manifest = {
        "snapshot_id": "input",
        "task_id": "t",
        "workspace_revision": 2,
        "repositories": [{**repo, "files": []} for repo in repositories],
    }
    db.add(
        CollaborationSnapshot(
            id="input",
            task_id="t",
            manifest_json={key: value for key, value in manifest.items() if key != "repositories"},
            content_digest=manifest_store.store_repositories(db, "t", manifest["repositories"]),
            source="HUMAN_HANDOFF",
        )
    )
    state = CollaborationState(
        task_id="t",
        enabled=True,
        sync_phase="READY",
        state_version=1,
        workspace_revision=2,
        session_generation=1,
        session_revision=0,
        repository_set_digest=content.digest(repositories),
        binding_id="binding",
        driver_user_id="u",
        client_id="desktop",
        instance_id="instance",
        lease_epoch=1,
        lease_expires_at=datetime.utcnow() + timedelta(minutes=5),
        snapshot_id="input",
        input_snapshot_id="input",
        reconciled_revision=2,
    )
    db.add(state)
    db.commit()
    return db


def accept(db, message_id="message"):
    result = submissions._accept_sync(
        db,
        "t",
        "u",
        message_id,
        "Update login",
        {
            "collaboration": {
                "client_id": "desktop",
                "instance_id": "instance",
                "binding_id": "binding",
                "lease_epoch": 1,
            }
        },
    )
    db.commit()
    return db.get(TaskChatSubmission, result["id"])


def fixed_input(db, receipt):
    state = db.get(CollaborationState, "t")
    state.input_submission_id = receipt.id
    db.commit()


def test_message_is_durable_while_waiting_for_actual_input(collaboration_db):
    db = collaboration_db
    receipt = accept(db)
    assert submissions._load_preparation(db, receipt.id) is None
    assert receipt.status == "PREPARING"
    assert db.query(AiJob).count() == 0
    assert db.get(CollaborationState, "t").pending_submission_id == receipt.id
    fixed_input(db, receipt)
    prepared = submissions._load_preparation(db, receipt.id)
    assert prepared["context_json"]["submission_id"] == receipt.id
    assert db.query(AiJob).count() == 0


@pytest.mark.parametrize("phase", ["PREPARING", "RECOVERY_REQUIRED"])
def test_interrupt_cancels_preparing_message_without_an_agent_job(collaboration_db, phase):
    from app.domains.task.services import task_session_control_service as controls

    db = collaboration_db
    receipt = accept(db)
    state = db.get(CollaborationState, "t")
    state.sync_phase = phase
    if phase == "RECOVERY_REQUIRED":
        state.recovery_kind = "SERVER_INPUT"
        state.recovery_operation_id = "lost-handoff"
    db.commit()
    result, target = controls._accept_interrupt_command(db, "t", "u", "stop-preparation", None, "cancel preparation")
    assert target is None
    assert receipt.status == "FAILED"
    assert receipt.active_task_id is None
    assert state.pending_submission_id is None
    assert state.sync_phase == ("RECOVERY_REQUIRED" if phase == "RECOVERY_REQUIRED" else "READY")
    assert result["status"] == "INTERRUPTED"
    assert result["submission"]["status"] == "FAILED"
    assert db.query(AiJob).count() == 0


def test_another_desktop_cannot_submit_using_same_user(collaboration_db):
    db = collaboration_db
    with pytest.raises(submissions.SubmissionError, match="bound desktop"):
        submissions._accept_sync(db, "t", "u", "web", "Update login", {"collaboration": {"client_id": "other"}})
    db.rollback()
    assert db.query(TaskChatSubmission).count() == 0
    assert db.get(CollaborationState, "t").sync_phase == "READY"


@pytest.mark.parametrize("phase", ["READY", "DELIVERY_PENDING", "CONFLICT_PENDING", "RECOVERY_REQUIRED"])
def test_cloud_message_uses_fixed_server_code_without_a_desktop_lease(collaboration_db, phase):
    from app.domains.workspace_collaboration.models import CollaborationHandoff
    from app.domains.workspace_collaboration.schemas import DriverOperation

    db = collaboration_db
    state = db.get(CollaborationState, "t")
    state.sync_phase = phase
    state.recovery_kind = "LOCAL_DELIVERY" if phase == "RECOVERY_REQUIRED" else None
    state.lease_expires_at = datetime.utcnow() - timedelta(minutes=5)
    result = submissions._accept_sync(db, "t", "u", "cloud-message", "Read cloud code", {})
    db.commit()
    assert submissions._load_preparation(db, result["id"]) is not None
    assert state.input_snapshot_id == "input"
    assert state.input_submission_id == result["id"]
    assert service.get_state(db, db.get(Task, "t"))["input_mode"] == "CLOUD"
    # Reconnection must not cancel an already prepared cloud-only message.
    service.claim_driver(
        db,
        db.get(Task, "t"),
        "u",
        DriverOperation(operation_id="connect", client_id="desktop", instance_id="instance"),
    )
    assert db.get(TaskChatSubmission, result["id"]).status == "PREPARING"
    state.lease_expires_at = datetime.utcnow() - timedelta(minutes=5)
    accepted = service.authorize_execution(db, db.get(Task, "t"), result["id"], "cloud-job")
    assert accepted["snapshot_id"] == "input"
    assert state.sync_phase == "RUNNING"
    assert service.validate_execution(db, db.get(Task, "t"), "cloud-job")["snapshot_id"] == "input"
    assert db.query(CollaborationHandoff).count() == 0


@pytest.mark.parametrize(
    "phase,kind", [("RUNNING", None), ("RECOVERY_REQUIRED", "SERVER_INPUT"), ("RECOVERY_REQUIRED", "SERVER_OUTPUT")]
)
def test_cloud_message_still_respects_server_writer_and_recovery(collaboration_db, phase, kind):
    db = collaboration_db
    state = db.get(CollaborationState, "t")
    state.sync_phase = phase
    state.recovery_kind = kind
    with pytest.raises(submissions.SubmissionError, match="云端执行或工作区恢复"):
        submissions._accept_sync(db, "t", "u", "cloud-blocked", "Read cloud code", {})


def failed_cloud_output(db, status):
    state = db.get(CollaborationState, "t")
    state.enabled = False
    state.binding_id = state.lease_expires_at = None
    state.driver_user_id = state.client_id = state.instance_id = None
    state.run_id, state.sync_phase = "prior", "RECOVERY_REQUIRED"
    state.recovery_kind, state.recovery_message = "SERVER_OUTPUT", "capture failed"
    db.add(
        AiJob(
            id="prior",
            task_id="t",
            workspace_id="w",
            creator_id="u",
            channel=AiJobChannel.TASK_CHAT,
            queue_key="TASK_CHAT:t",
            status=status,
            prompt_text="prior",
            session_generation=state.session_generation,
            session_revision=state.session_revision,
        )
    )
    db.commit()
    return state


@pytest.mark.parametrize(
    "status",
    [AiJobStatus.SUCCESS, AiJobStatus.CANCELLED, AiJobStatus.FAILED, AiJobStatus.INTERRUPTED],
)
def test_cloud_retry_pins_real_final_output_before_new_input(collaboration_db, monkeypatch, tmp_path, status):
    db = collaboration_db
    state = failed_cloud_output(db, status)
    task = db.get(Task, "t")
    root = tmp_path / "task"
    (root / "api").mkdir(parents=True)
    task.project_path = str(root)
    assert run_git(["init"], cwd=str(root / "api")).returncode == 0
    (root / "api/result.md").write_bytes(b"prior output")
    monkeypatch.setattr(content.settings, "TASK_SESSION_SNAPSHOT_ROOT", str(tmp_path / "private"))
    monkeypatch.setattr(content.settings, "COLLABORATION_SNAPSHOT_ROOT", str(tmp_path / "collaboration"))
    calls = []

    def checkpoint(_task, job, *, stop, cancel):
        calls.append((job, stop, cancel))

    monkeypatch.setattr(service.joint, "checkpoint", checkpoint)
    result = submissions._accept_sync(db, "t", "u", "resend", "Read previous work", {})
    db.commit()
    assert calls == [("prior", True, status in {AiJobStatus.CANCELLED, AiJobStatus.FAILED})]
    assert state.sync_phase == "PREPARING" and state.run_id is None
    assert state.snapshot_id == state.input_snapshot_id != "input"
    assert state.recovery_kind is state.recovery_message is None
    assert state.workspace_revision == 3 and not state.enabled
    assert state.pending_submission_id == result["id"] == state.input_submission_id
    final = service.get_snapshot(db, "t", state.input_snapshot_id)
    assert final["source"] == "AGENT_OUTPUT" and final["run_id"] == "prior"
    assert [file["path"] for file in final["repositories"][0]["files"]] == ["result.md"]
    assert submissions._load_preparation(db, result["id"]) is not None
    assert db.query(AiJob).count() == 1


@pytest.mark.parametrize("case", ["missing", "restore", "input", "orphan", "stale", "driver", "failed_capture"])
def test_cloud_retry_never_discards_recovery_evidence(collaboration_db, monkeypatch, case):
    from app.domains.workspace_collaboration.session import request_cloud_input

    db = collaboration_db
    state = failed_cloud_output(db, AiJobStatus.ORPHANED if case == "orphan" else AiJobStatus.SUCCESS)
    if case == "missing":
        state.run_id = "absent"
    if case == "restore":
        state.restore_operation_id = "undo"
    if case == "input":
        state.recovery_kind = "SERVER_INPUT"
    if case == "stale":
        db.get(AiJob, "prior").session_revision = 5
    if case == "driver":
        state.enabled = True
    db.commit()
    calls = []

    def fail_capture(*args, **kwargs):
        calls.append(1)
        raise OSError("node restarted")

    monkeypatch.setattr(service, "_capture", fail_capture)
    with pytest.raises(service.CollaborationError, match="云端|会话") as caught:
        request_cloud_input(db, db.get(Task, "t"), state, "next")
    assert calls == ([1] if case == "failed_capture" else [])
    assert "node restarted" not in str(caught.value)
    db.commit()
    assert state.sync_phase == "RECOVERY_REQUIRED"
    assert state.recovery_message == "capture failed" and state.snapshot_id == "input"
    assert state.pending_submission_id is None


def test_first_desktop_connection_retries_cloud_output_before_issuing_lease(collaboration_db, monkeypatch, tmp_path):
    from app.domains.workspace_collaboration.schemas import EnableRequest

    db = collaboration_db
    state = failed_cloud_output(db, AiJobStatus.SUCCESS)
    task = db.get(Task, "t")
    root = tmp_path / "task"
    (root / "api").mkdir(parents=True)
    task.project_path = str(root)
    assert run_git(["init"], cwd=str(root / "api")).returncode == 0
    (root / "api/result.md").write_bytes(b"captured for desktop")
    monkeypatch.setattr(content.settings, "TASK_SESSION_SNAPSHOT_ROOT", str(tmp_path / "private"))
    monkeypatch.setattr(content.settings, "COLLABORATION_SNAPSHOT_ROOT", str(tmp_path / "collaboration"))
    request = EnableRequest(
        operation_id="enable",
        client_id="desktop",
        instance_id="instance",
        checkout=service.repository_metadata(db, task),
    )
    result = service.enable(db, task, "u", request)
    db.commit()
    assert result["enabled"] and result["sync_phase"] == "DELIVERY_PENDING"
    assert result["snapshot_id"] != "input" and result["snapshot_id"] == state.snapshot_id
    assert state.recovery_kind is state.recovery_message is None
    again = service.enable(db, task, "u", request)
    assert again["snapshot_id"] == result["snapshot_id"]
    assert db.query(CollaborationSnapshot).filter_by(source="AGENT_OUTPUT").count() == 1


def test_job_creation_cannot_bypass_input_barrier(collaboration_db):
    db = collaboration_db
    with pytest.raises(service.CollaborationError, match="complete local input"):
        job_store.create_task_chat_job(
            db, workspace_id="w", task_id="t", creator_id="u", prompt_text="bypass", commit=False
        )
    db.rollback()
    assert db.query(AiJob).count() == 0


def test_browser_request_waits_for_bound_desktop_input(collaboration_db):
    db = collaboration_db
    result = submissions._accept_sync(
        db,
        "t",
        "u",
        "browser-request",
        "Update login",
        {"collaboration": {"request_driver_input": True, "binding_id": "binding", "lease_epoch": 1}},
    )
    db.commit()
    assert submissions._load_preparation(db, result["id"]) is None
    assert db.get(CollaborationState, "t").sync_phase == "PREPARING"
    assert db.query(AiJob).count() == 0


def test_browser_request_cannot_reuse_old_binding(collaboration_db):
    db = collaboration_db
    with pytest.raises(submissions.SubmissionError):
        submissions._accept_sync(
            db,
            "t",
            "u",
            "browser-stale",
            "Update login",
            {"collaboration": {"request_driver_input": True, "binding_id": "old-binding", "lease_epoch": 1}},
        )
    db.rollback()
    assert db.get(CollaborationState, "t").sync_phase == "READY"
    assert db.query(TaskChatSubmission).count() == 0


@pytest.mark.parametrize("initial_generation", [0, 1])
def test_fixed_input_is_bound_to_one_job_after_checkpoint_preparation(
    collaboration_db, monkeypatch, initial_generation, tmp_path
):
    from app.domains.task.services import context_token_service
    from app.domains.task.services import task_session_snapshot_service as snapshots

    db = collaboration_db
    task = db.get(Task, "t")
    task.session_generation = initial_generation
    root = tmp_path / "task"
    (root / "api").mkdir(parents=True)
    assert run_git(["init"], cwd=str(root / "api")).returncode == 0
    task.project_path = str(root)
    monkeypatch.setattr(content.settings, "TASK_SESSION_SNAPSHOT_ROOT", str(tmp_path / "private"))
    monkeypatch.setattr(content.settings, "COLLABORATION_SNAPSHOT_ROOT", str(tmp_path / "collaboration"))
    checkpoint = snapshots._create_checkpoint_sync(str(root), ["api"], "none", None, "w", "Workspace", "t", "Task")
    private_path = content.ObjectStore(task).root / "snapshots" / "input.json"
    private_path.parent.mkdir(parents=True)
    private_path.write_text(json.dumps({"worktree": checkpoint["worktree"]}), encoding="utf-8")
    db.get(CollaborationState, "t").session_generation = initial_generation
    db.commit()
    monkeypatch.setattr(context_token_service, "seed_snapshot_for_job", lambda *a, **k: None)
    receipt = accept(db)
    fixed_input(db, receipt)
    prepared = turns._prepare_chat_turn_sync(
        db,
        task_id="t",
        content="Update login",
        prompt="Update login",
        session_id=None,
        fresh_session=False,
        submission_id=receipt.id,
    )
    db.commit()
    prepared["actor_user_id"] = "u"
    assert prepared["pinned_worktree"] == checkpoint["worktree"]
    created = turns._persist_chat_turn_sync(
        db,
        prepared=prepared,
        content="Update login",
        prompt="Update login",
        context_json={"submission_id": receipt.id},
        client_message_id="message",
    )
    state = db.get(CollaborationState, "t")
    job = db.get(AiJob, created.job_id)
    assert state.sync_phase == "RUNNING"
    assert state.run_id == job.id
    assert state.session_revision == job.session_revision == 1
    assert state.session_generation == job.session_generation == 1
    assert job.context_json["collaboration"]["snapshot_id"] == "input"
    assert job.context_json["collaboration"]["submission_id"] == receipt.id
    assert not service.input_ready(db, "t", receipt.id)
    turn = db.query(TaskSessionTurn).filter_by(ai_job_id=job.id).one()
    monkeypatch.setattr(content, "ObjectStore", lambda _: SimpleNamespace(root=tmp_path))
    for source in ("PROGRESS", "AGENT_OUTPUT"):
        manifest = service._snapshot(db, db.get(Task, "t"), state, source, [])
        assert manifest["session_turn_id"] == turn.id
        assert manifest["turn_index"] == turn.turn_index
        assert manifest["turn_title"] == "Update login"
        assert manifest["turn_created_at"] == turn.created_at.isoformat()
        # Inventories are compressed separately; the persisted header does not
        # duplicate repositories. Compare through the public snapshot reader.
        assert service.get_snapshot(db, "t", manifest["snapshot_id"]) == manifest
    state.run_id = "missing-historical-job"
    assert "turn_index" not in service._snapshot(db, db.get(Task, "t"), state, "AGENT_OUTPUT", [])


def test_preparation_failure_keeps_already_accepted_input(collaboration_db):
    db = collaboration_db
    receipt = accept(db)
    fixed_input(db, receipt)
    submissions._fail_sync(db, receipt.id, "checkpoint failed")
    db.commit()
    state = db.get(CollaborationState, "t")
    assert state.sync_phase == "READY"
    assert state.snapshot_id == "input"
    assert state.workspace_revision == 2
    assert receipt.status == "FAILED"
    assert receipt.active_task_id is None


@pytest.mark.parametrize("status", [AiJobStatus.SUCCESS, AiJobStatus.CANCELLED])
def test_stale_job_delivery_cannot_change_current_round(collaboration_db, status):
    db = collaboration_db
    state = db.get(CollaborationState, "t")
    state.sync_phase, state.run_id = "RUNNING", "new"
    db.add(
        AiJob(
            id="old",
            task_id="t",
            workspace_id="w",
            creator_id="u",
            channel=AiJobChannel.TASK_CHAT,
            queue_key="TASK_CHAT:t",
            status=status,
            prompt_text="old",
        )
    )
    db.commit()
    hooks._settle_job(db, "old")
    assert state.sync_phase == "RUNNING"
    assert state.run_id == "new"


def test_unconfirmed_stop_never_publishes_final_code(collaboration_db):
    db = collaboration_db
    state = db.get(CollaborationState, "t")
    state.sync_phase, state.run_id = "RUNNING", "orphan"
    db.add(
        AiJob(
            id="orphan",
            task_id="t",
            workspace_id="w",
            creator_id="u",
            channel=AiJobChannel.TASK_CHAT,
            queue_key="TASK_CHAT:t",
            status=AiJobStatus.ORPHANED,
            prompt_text="uncertain",
        )
    )
    db.commit()
    hooks._settle_job(db, "orphan")
    assert state.sync_phase == "STOPPING"
    assert state.snapshot_id == "input"
    assert db.query(CollaborationSnapshot).count() == 1


@pytest.mark.asyncio
async def test_duplicate_terminal_notifications_share_one_capture(monkeypatch):
    started, release = asyncio.Event(), asyncio.Event()
    calls = 0

    async def capture(_body):
        nonlocal calls
        calls += 1
        started.set()
        await release.wait()

    monkeypatch.setattr(hooks, "run_db_txn", capture)
    first = asyncio.create_task(hooks.settle_job("concurrent-final"))
    await started.wait()
    await hooks.settle_job("concurrent-final")
    assert calls == 1
    release.set()
    await first
    assert "concurrent-final" not in hooks._settling_jobs


@pytest.mark.asyncio
async def test_competing_process_final_capture_is_deferred_without_recovery(monkeypatch):
    calls = 0

    async def busy(_body):
        nonlocal calls
        calls += 1
        raise service.CollaborationError("TASK_BUSY", "Another process is capturing")

    monkeypatch.setattr(hooks, "run_db_txn", busy)
    await hooks.settle_job("process-final")
    assert calls == 1
    assert "process-final" not in hooks._settling_jobs


@pytest.mark.parametrize("phase", ["DELIVERY_PENDING", "CONFLICT_PENDING", "READY"])
def test_late_failed_capture_cannot_overwrite_completed_delivery(collaboration_db, phase):
    state = collaboration_db.get(CollaborationState, "t")
    state.sync_phase, state.run_id = phase, "finished"
    service.mark_recovery(collaboration_db, "t", "late failure", expected_run_id="finished")
    assert state.sync_phase == phase
    assert state.recovery_kind is None


def test_state_events_commit_final_phase_and_do_not_escape_rollback(collaboration_db):
    from app.domains.task.models.task_event_outbox import TaskEventOutbox

    db = collaboration_db
    state = db.get(CollaborationState, "t")
    service._bump(state)
    state.sync_phase = "CONFLICT_PENDING"
    service._bump(state)
    state.progress_seq = 3
    db.commit()
    events = db.query(TaskEventOutbox).all()
    assert len(events) == 1
    assert events[0].payload_json["event_type"] == "workspace_collaboration_update"
    assert events[0].payload_json["sync_phase"] == "CONFLICT_PENDING"
    assert events[0].payload_json["state_version"] == state.state_version
    assert events[0].payload_json["progress_seq"] == 3
    service._bump(state)
    state.sync_phase = "READY"
    db.rollback()
    db.commit()
    assert db.query(TaskEventOutbox).count() == 1


@pytest.mark.parametrize("initial_generation", [0, 1])
def test_start_is_preparation_not_an_immediate_job(collaboration_db, initial_generation):
    from app.domains.task.services.task_session_control_service import start_task_session_sync

    db = collaboration_db
    db.get(Task, "t").status = TaskStatus.INITIALIZED
    db.get(Task, "t").session_generation = initial_generation
    db.get(CollaborationState, "t").session_generation = initial_generation
    db.commit()
    result = start_task_session_sync(
        db, ws_id="w", task_id="t", creator_id="u", prompt="Initial context", user_display="Start task"
    )
    db.commit()
    assert result["job_id"] is None
    assert result["submission"]["status"] == "PREPARING"
    assert db.get(Task, "t").session_generation == db.get(CollaborationState, "t").session_generation == 1
    assert db.query(AiJob).count() == 0
    receipt = db.get(TaskChatSubmission, result["submission"]["id"])
    fixed_input(db, receipt)
    prepared = submissions._load_preparation(db, receipt.id)
    assert prepared["prompt_text"] == "Initial context"
    assert prepared["fresh_session"] is True


def test_resume_receipt_is_idempotent_and_preserves_pre_input_metadata(collaboration_db):
    from app.domains.workspace_collaboration.control import existing_resume, resume_submission

    db = collaboration_db
    task = db.get(Task, "t")
    task.status = TaskStatus.INTERRUPTED
    db.add(
        AiJob(
            id="interrupted",
            task_id="t",
            workspace_id="w",
            creator_id="u",
            channel=AiJobChannel.TASK_CHAT,
            queue_key="TASK_CHAT:t",
            status=AiJobStatus.INTERRUPTED,
            prompt_text="old",
            session_id="interrupted-provider-session",
            session_generation=task.session_generation,
            session_revision=task.session_revision,
        )
    )
    db.commit()
    receipt = resume_submission(
        db,
        "t",
        "u",
        {"prompt_text": "continue", "old_job_id": None, "session_id": None},
        "resume-key",
        {"pre_input_id": "pre-input"},
    )
    db.commit()
    assert existing_resume(db, "t", "u", "resume-key", "continue", False)["submission"]["id"] == receipt["id"]
    row = db.get(TaskChatSubmission, receipt["id"])
    assert row.metadata_json["pre_input_id"] == "pre-input"
    assert row.metadata_json["resumed_from_job_id"] == "interrupted"
    assert task.status == TaskStatus.RUNNING
    assert task.session_id == "interrupted-provider-session"
    assert db.query(AiJob).count() == 1

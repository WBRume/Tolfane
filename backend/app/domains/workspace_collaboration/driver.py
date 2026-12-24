"""Desktop driver lease, fence validation and shared collaboration state guards."""

from datetime import datetime, timedelta

from sqlalchemy.orm import object_session

from app.domains.task.models.task import SddTask, TaskType

from .models import CollaborationState
from .schemas import Fence, LeaseRequest

LEASE_SECONDS = 60


class CollaborationError(ValueError):
    def __init__(self, code: str, message: str, status_code: int = 409):
        super().__init__(message)
        self.code = code
        self.status_code = status_code


def fail(code: str, message: str) -> None:
    raise CollaborationError(code, message)


def check_task(task: SddTask) -> None:
    if task.task_type == TaskType.DIAGNOSIS:
        fail("TASK_TYPE_UNSUPPORTED", "问题定位任务不支持本地协同")
    if task.execution_location != "SERVER":
        fail("SERVER_TASK_REQUIRED", "Local collaboration is available only for server tasks")


def check_session(state: CollaborationState, task: SddTask) -> None:
    check_task(task)
    if (state.session_generation, state.session_revision) != (task.session_generation, task.session_revision):
        fail("SESSION_CHANGED", "Task session changed; collaboration must be reconciled")


def check_driver_identity(state: CollaborationState, user_id: str, request: LeaseRequest) -> None:
    if not state.enabled:
        fail("COLLABORATION_DISABLED", "Local collaboration is disabled")
    if (state.driver_user_id, state.client_id, state.instance_id, state.lease_epoch) != (
        user_id,
        request.client_id,
        request.instance_id,
        request.lease_epoch,
    ):
        fail("DRIVER_REQUIRED", "Only the active desktop instance can perform this operation")


def check_driver(state: CollaborationState, user_id: str, request: LeaseRequest) -> None:
    check_driver_identity(state, user_id, request)
    if state.lease_expires_at <= datetime.utcnow():
        fail("LEASE_EXPIRED", "The desktop collaboration lease expired")


def complete_driver_operation(state: CollaborationState, user_id: str, request: LeaseRequest) -> None:
    # Entry validated the live lease; the held task/state locks reserve this
    # epoch until installation finishes and prevent takeover or heartbeat writes.
    check_driver_identity(state, user_id, request)
    state.lease_expires_at = datetime.utcnow() + timedelta(seconds=LEASE_SECONDS)


def reserve_driver_lease(state: CollaborationState) -> tuple | None:
    if not state.enabled or state.lease_expires_at <= datetime.utcnow():
        return None
    return (state.driver_user_id, state.client_id, state.instance_id, state.lease_epoch)


def renew_reserved_lease(state: CollaborationState, reserved: tuple | None) -> None:
    if state.enabled and reserved == (state.driver_user_id, state.client_id, state.instance_id, state.lease_epoch):
        state.lease_expires_at = datetime.utcnow() + timedelta(seconds=LEASE_SECONDS)


def check_fence(state: CollaborationState, task: SddTask, user_id: str, request: Fence) -> None:
    check_driver(state, user_id, request)
    check_session(state, task)
    if (request.session_generation, request.session_revision) != (state.session_generation, state.session_revision):
        fail("SESSION_CHANGED", "Request belongs to an old task session")
    if request.expected_state_version != state.state_version:
        fail("STATE_VERSION_MISMATCH", "Collaboration state changed; refresh before retrying")
    if request.expected_workspace_revision != state.workspace_revision:
        fail("WORKSPACE_REVISION_MISMATCH", "Request targets an old code revision")


def bump(state: CollaborationState) -> None:
    state.state_version += 1
    db = object_session(state)
    if db is not None:
        from .events import emit_state

        emit_state(db, state)

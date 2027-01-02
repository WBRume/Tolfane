"""Creation and the first confirmed prompt have independent, durable receipts."""

from __future__ import annotations

import json

from app.domains.task.models.task import Task, TaskStatus, TaskType
from app.domains.task.services import status_machine as sm

KEY = "queued-first-turn"


def available(task):
    return (
        task.execution_location == "SERVER"
        and task.task_type == TaskType.DEVELOPMENT
        and (task.task_meta_json or {}).get("early_session") is True
    )


def accept(db, *, workspace, task_id, actor, command, prompt, auto):
    from app.domains.task.services import task_session_control_service as control

    task = db.query(Task).filter_by(id=task_id, workspace_id=workspace).with_for_update().one_or_none()
    if not task or task.status != TaskStatus.PROVISIONING or not available(task):
        return None
    if actor != task.creator_id or task.baselined_at or task.spec_doc_path:
        raise control.TaskSessionControlError("Task cannot start during setup", status_code=409)
    control._assert_no_preparing_submission(db, task_id)
    control._require_new_session_allowed(db, task)
    if supports_inference(db, task):
        # No Git I/O or workspace lock in the confirmation transaction.
        # Registration and the first chat job have independent owners.
        prompts = control.build_session_prompt(task, prompt)
        return control.start_task_session_sync(
            db,
            ws_id=workspace,
            task_id=task_id,
            creator_id=actor,
            prompt=prompts["prompt"],
            user_display=prompts["user_display"],
            sop_auto_run=auto,
            command_id=command,
            command_reason=json.dumps([prompt, auto], ensure_ascii=False),
            parallel=True,
        )
    replay = sm.receipt(db, task_id, KEY)
    try:
        sm.dispatch(
            db,
            task,
            sm.Trigger.CONFIRM_START,
            event_key=KEY,
            actor_id=actor,
            content={"command": command, "prompt": prompt, "auto": auto},
        )
    except sm.StatusTransitionError as exc:
        raise control.TaskSessionControlError("Initial prompt already confirmed", status_code=409) from exc
    if not replay:
        display = control.build_session_prompt(task, prompt)["user_display"]
        message = control.task_conversation_messages.save_chat_message(
            db,
            task_id=task_id,
            workspace_id=workspace,
            creator_id=actor,
            role="user",
            content=display,
            message_type="text",
            metadata_json={"source": "task_start", "fresh_session": True, "initial_prompt": True},
            session_generation=max(1, int(task.session_generation or 0)),
            commit=False,
        )
        replay = {"command": command, "auto": auto, "message": message.id, "explicit": prompt}
        sm.remember_command_result(db, task.id, KEY, replay)
    return {**sm.snapshot(task), "start_queued": True, "message_id": replay["message"]}


def pending(db, task):
    return sm.receipt(db, task.id, KEY) if available(task) else None


def supports_inference(db, task):
    from app.agents.selection import resolve_task_backend
    from app.workspace_node.client import task_profile

    return bool(
        (task_profile(task) or {}).get("strategy") == "xfs_reflink"
        and task.repo_bindings
        and not task.skill_links
        and resolve_task_backend(db, task.id) == "opencode"
    )


def launching(task):
    return bool((task.task_meta_json or {}).get("launch_job"))


def input_pending(task):
    return launching(task) and not task.task_meta_json.get("launch_ready")


def release(db, task):
    """Called with the ready transition's row lock in the same transaction."""
    from app.domains.auth.models.user import WorkspacePermission
    from app.domains.task.models.chat import ChatMessage
    from app.domains.task.services import task_session_control_service as control
    from app.domains.workspace.services.workspace_service import user_has_permission

    request = pending(db, task)
    if not request:
        return None
    if not user_has_permission(db, task.workspace_id, task.creator_id, WorkspacePermission.START_TASK):
        raise ValueError("Start permission revoked during setup")
    message = db.query(ChatMessage).filter_by(id=request["message"], task_id=task.id, creator_id=task.creator_id).one()
    state = control.load_start_task_context_sync(
        db, ws_id=task.workspace_id, task_id=task.id, requested_prompt=message.content
    )
    if state["user_display"] != message.content:
        raise ValueError("First prompt changed")
    reason = json.dumps([request["explicit"], request["auto"]], ensure_ascii=False)
    result = control.start_task_session_sync(
        db,
        ws_id=task.workspace_id,
        task_id=task.id,
        creator_id=task.creator_id,
        prompt=state["prompt"],
        user_display=message.content,
        sop_auto_run=request["auto"],
        command_id=request["command"],
        command_reason=reason,
        accepted_message=message,
    )
    return result["job_id"]

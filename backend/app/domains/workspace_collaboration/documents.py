"""Repository-free coauthoring binds one explicitly named file to the task's chat lifecycle."""

import re
from pathlib import PurePosixPath
from uuid import uuid4

from app.domains.ai.models.ai_job import AiJobStatus, SddAiJob
from app.domains.task.models.chat_submission import TaskChatSubmission
from app.workspace_host.joint import markdown

from . import content, joint, service
from .models import CollaborationOperation

INVITATION = re.compile(r"^\s*共写《([^《》\r\n]{1,160}\.(?:md|markdown))》", re.I)
KIND = "DOCUMENT_TURN"


def requested(db, task, job, submission, current):
    prior = (current or {}).get("document")
    if not submission:
        return prior
    entry = db.get(TaskChatSubmission, submission)
    if not entry or entry.task_id != task.id or entry.creator_id != job.creator_id:
        return prior
    match = INVITATION.match(entry.content)
    if not match:
        return prior
    name = content.validate_path(match[1])
    if "/" in name or name.startswith(".") or len(name.encode()) > 240 or any(ord(c) < 32 for c in name):
        raise ValueError("共写文件名无效，请使用任务根目录的 Markdown 文件名")
    if prior and prior != name:
        raise ValueError("请先退出当前共写文档")
    if service.has_repository_bindings(db, task):
        raise ValueError("有仓库的任务请先开启本地协同，在仓库内编辑 Markdown")
    return name


def operation(db, task_id, job_id):
    return (
        db.query(CollaborationOperation)
        .filter_by(task_id=task_id, kind=KIND, operation_id="document-" + job_id)
        .first()
    )


def prepare(db, task, job, name, current, rules):
    service._check_task(task)
    epoch = int(job.attempt_count or 0)
    if current and current["running"] and current["job"] != job.id:
        raise ValueError("上轮共写尚未完成")
    record = operation(db, task.id, job.id)
    if not record:
        record = CollaborationOperation(
            id=str(uuid4()),
            task_id=task.id,
            kind=KIND,
            operation_id="document-" + job.id,
            payload_hash=content.digest([task.workspace_id, name, task.session_generation]),
            status="RUNNING",
            result_json={"job": job.id},
        )
        db.add(record)
        db.flush()
    if record.status != "RUNNING" or record.payload_hash != content.digest(
        [task.workspace_id, name, task.session_generation]
    ):
        raise ValueError("共写版本已变化")
    path = joint.call(
        task,
        "prepare",
        job=job.id,
        epoch=epoch,
        workspace=task.workspace_id,
        repositories=[],
        input_id=job.id,
        generation=task.session_generation,
        inventory=None,
        document=name,
        rules=rules,
    )
    joint.save(task, {"job": job.id, "epoch": epoch, "directory": path, "document": name, "running": True})
    return bool(job.session_id and (not current or current["directory"] != path))


def settle(db, task, job, current):
    record = operation(db, task.id, job.id)
    if not record or record.status == "COMPLETED":
        return
    if record.status == "RUNNING":
        cancelled = job.status != AiJobStatus.SUCCESS
        cut = joint.checkpoint(task, job.id, stop=True, cancel=cancelled)
        joint.save(task, dict(current, running=False, revision=cut["revision"], cancelled=cancelled))
        record.status = "COMPLETED" if cancelled else "CHECKING"
    else:
        cut = joint.call(task, "evidence")
    if record.status == "CHECKING" and cut["status"] != "pending":
        from . import expert

        expert.notify(db, task, cut)
        record.status = "COMPLETED"


def pending(db):
    return [
        row[0]
        for row in db.query(SddAiJob.id)
        .join(
            CollaborationOperation,
            (CollaborationOperation.task_id == SddAiJob.task_id)
            & (CollaborationOperation.operation_id == "document-" + SddAiJob.id),
        )
        .filter(
            CollaborationOperation.kind == KIND,
            CollaborationOperation.status.in_(["RUNNING", "CHECKING"]),
            SddAiJob.status.in_(
                [AiJobStatus.SUCCESS, AiJobStatus.CANCELLED, AiJobStatus.FAILED, AiJobStatus.INTERRUPTED]
            ),
        )
        .order_by(CollaborationOperation.created_at)
        .limit(50)
    ]


def leave(db, task, user_id, name):
    current = joint.context(task)
    if not current or current.get("document") != name or current["running"]:
        service._fail("DOCUMENT_CHANGED", "文档已变化或还在编写中")
    if task.creator_id != user_id:
        raise service.CollaborationError("DOCUMENT_OWNER", "请由任务创建者退出共写", 403)
    service._assert_no_writer(db, task.id)
    joint.withdraw(task)
    return {"left": True}


def preview(db, task, user_id, request):
    service._check_task(task)
    current = joint.context(task)
    if not current or current.get("cancelled"):
        return None
    key = content.validate_path(request.path)
    if not markdown.supported(key):
        raise ValueError("请选择 Markdown 文档")
    if current.get("document"):
        if current["document"] != key or request.repository != "workspace":
            return None
    else:
        if request.repository == "workspace":
            return None
        repo = next(
            (r for r in service.repository_metadata(db, task) if r["task_repository_id"] == request.repository), None
        )
        if not repo:
            raise ValueError("仓库已变化")
        key = (PurePosixPath(repo["rel_path"]) / key).as_posix()
    from . import followup

    pending = followup.hold(db, task, None)
    if pending and request.version:
        service._fail("JOINT_CHANGED", "专家结论尚未完成复核")
    result = joint.call(
        task, "document", key=key, workspace=task.workspace_id, job=current["job"], expected=request.version
    )
    if result and pending:
        result["status"] = "unfinished" if pending["status"] == "expert_blocked" else "writing"
    return result

"""Expert review of an exact contested revision. Approval never applies a peer's patch."""

from collections import defaultdict
from uuid import uuid4

from sqlalchemy.exc import IntegrityError

from app.domains.auth.models.user import WorkspaceMember
from app.domains.notification.services.notification_service import create_notifications
from app.domains.task.models.chat import ChatMessage, MessageRole
from app.domains.task.models.pre_input import PreInputStatus, TaskPreInput, TaskPreInputContribution
from app.domains.task.models.session_turn import TaskSessionTurn
from app.domains.task.models.task import Task
from app.workspace_node.identity import digest

from . import followup, joint, service
from .models import CollaborationOperation, CollaborationState


def _assign(db, workspace, choices):
    tasks = {t.id: t for t in db.query(Task).filter(Task.workspace_id == workspace, Task.id.in_(choices)).all()}
    if set(tasks) != set(choices):
        service._fail("JOINT_CHANGED", "Conflict participants changed")
    experts = {uid for (uid,) in db.query(WorkspaceMember.user_id).filter_by(workspace_id=workspace, is_expert=True)}
    owners = {t.id: {t.creator_id} for t in tasks.values() if t.creator_id in experts}
    if owners or not experts:
        return tasks, "owner", owners
    # An invitation or following a task is not a contribution to this generation.
    messages = (
        db.query(ChatMessage)
        .join(Task, ChatMessage.task_id == Task.id)
        .filter(
            ChatMessage.task_id.in_(choices),
            ChatMessage.workspace_id == workspace,
            ChatMessage.role == MessageRole.USER,
            ChatMessage.session_generation == Task.session_generation,
        )
    )
    peers = defaultdict(set)
    for t, uid in messages.with_entities(ChatMessage.task_id, ChatMessage.creator_id).filter(
        ChatMessage.creator_id.in_(experts)
    ):
        peers[t].add(uid)
    submitted = (
        messages.join(TaskPreInput, TaskPreInput.submitted_message_id == ChatMessage.id)
        .join(TaskPreInputContribution, TaskPreInputContribution.pre_input_id == TaskPreInput.id)
        .filter(
            TaskPreInput.workspace_id == workspace,
            TaskPreInput.task_id == ChatMessage.task_id,
            TaskPreInput.status == PreInputStatus.SUBMITTED,
            TaskPreInputContribution.user_id.in_(experts),
        )
    )
    for t, uid in submitted.with_entities(ChatMessage.task_id, TaskPreInputContribution.user_id):
        peers[t].add(uid)
    return tasks, "participant", peers


def requirement(db, task, job):
    msg = (
        db.query(ChatMessage)
        .join(TaskSessionTurn, TaskSessionTurn.user_message_id == ChatMessage.id)
        .filter(ChatMessage.task_id == task.id, ChatMessage.role == MessageRole.USER, TaskSessionTurn.ai_job_id == job)
        .first()
    )
    if not msg:
        msg = (
            db.query(ChatMessage)
            .filter_by(task_id=task.id, role=MessageRole.USER, session_generation=task.session_generation)
            .order_by(ChatMessage.created_at.desc(), ChatMessage.id.desc())
            .first()
        )
    return (msg.content if msg else task.description or task.name).strip()[:6000]


def _reviews(db, task, facts, *, viewer=None, notify=False):
    for item in facts.get("disputes", []):
        choices = item["choices"]
        if task.id not in choices or not choices.keys() <= facts["members"].keys():
            service._fail("JOINT_CHANGED", "Cannot verify conflict participants")
        tasks, role, eligible = _assign(db, task.workspace_id, choices)
        if not eligible and item.get("editorial"):
            invited = {
                uid
                for (uid,) in db.query(WorkspaceMember.user_id).filter_by(
                    workspace_id=task.workspace_id, is_expert=True
                )
            }
            if invited:
                eligible = {min(choices): invited}
        if not eligible:
            continue
        actors = set.union(*eligible.values())
        version = digest([task.workspace_id, item, role, {k: sorted(v) for k, v in eligible.items()}])
        running = any(x["open"] for x in choices.values())
        stale = any(x["stale"] or x["head"] != facts["members"][k] for k, x in choices.items())
        # The collision index keeps the previous publication during an active
        # turn. Do not send a second ballot pairing it with a new peer revision.
        for participant, option in choices.items():
            ctx = joint.context(tasks[participant])
            if not ctx:
                continue
            running |= bool(ctx.get("running"))
            stale |= (
                ctx.get("matches") is False
                or bool(ctx.get("cancelled"))
                or ctx.get("revision") != option["head"]
                or ctx.get("job") != option.get("job")
            )
        frozen = running or stale
        op = (
            db.query(CollaborationOperation)
            .filter_by(task_id=task.id, operation_id="expert-" + version, kind="EXPERT_REVIEW")
            .one_or_none()
        )
        selected = op.result_json["task_id"] if op else None
        preferred = sorted(eligible)
        row = {
            "slot": item["slot"],
            "question": "同一处代码有不同改法，采用哪一种？",
            "phase": "OPEN",
            "anchor": preferred[0],
            "version": version,
            "path": item["path"],
            "line": item["line"],
            "role": role,
            "selected": selected,
            "can_review": viewer in actors and not selected and not frozen,
            "waiting": frozen,
            "stale": stale and not running,
            "options": [
                {
                    "task_id": k,
                    "name": tasks[k].name,
                    "requirement": requirement(db, tasks[k], choices[k].get("job")),
                    "preferred": k in eligible,
                    "isolated": choices[k]["isolated"],
                    "source": choices[k]["source"],
                }
                for k in sorted(choices, key=lambda k: (k not in eligible, k))
            ],
        }
        if ranges := item.get("ranges"):
            spans = "、".join(str(lo + 1) if hi == lo + 1 else f"{lo + 1}–{hi}" for lo, hi in ranges)
            row["question"] = f"同一组任务在 {item['path'].split('/')[-1]} 第 {spans} 行有不同实现，采用哪项需求？"
        if not frozen and item["slot"] in facts.get("shadow_versions", {}):
            row["shadow"] = facts.get("shadows", {}).get(item["slot"])
            row["shadow_pending"] = not row["shadow"] or row["shadow"]["status"] == "pending"
        if editorial := item.get("editorial"):
            row.update(question=editorial["question"], editorial=editorial)
        if notify and not selected and not frozen:
            followup.index(db, row, actors)
            for uid in actors:
                source = next(t for t in preferred if uid in eligible[t])
                title = "待验收 · 你的任务存在互斥修改" if role == "owner" else "请参与验收 · 你参与的任务存在互斥修改"
                if "editorial" in item:
                    title = {
                        "sentence": "待验收 · 同一段正文有不同写法",
                        "mixed": "待验收 · 代码与文档不一致",
                        "chapters": "待验收 · 章节内容不一致",
                    }[item["editorial"]["kind"]]
                _notify(db, [uid], tasks[source], row, version, title, "expert-" + uid)
        yield row


def _notify(db, users, task, item, version, title, kind, actor=None):
    create_notifications(
        db,
        users,
        type="joint_expert_review",
        title=title,
        body=item["question"],
        payload_json={"task_id": task.id, "workspace_id": task.workspace_id, "version": version},
        workspace_id=task.workspace_id,
        actor_id=actor,
        dedupe_key=f"joint-{kind}-{version}",
    )


def notify(db, task, cut):
    ctx = joint.context(task)
    if ctx and (ctx.get("cancelled") or ctx.get("matches") is False):
        return
    if cut.get("status") == "pending":
        if len(cut.get("members", {})) > 1:
            followup.watch(db, task, cut)
        return
    rows = list(_reviews(db, task, cut, notify=True))
    if cut.get("status") in {"verified", "covered", "review", "overlap", "semantic_conflict"}:
        followup.retire_outdated(db, task, {row["version"] for row in rows})


def gate(db, task, facts):
    reviews = list(_reviews(db, task, facts))
    if not reviews:
        return None
    pending = next((r for r in reviews if not r["selected"]), reviews[0])
    return {"status": "expert_pending" if not pending["selected"] else "expert_aligning", "version": pending["version"]}


def view(db, task, user_id, version=None):
    # A receipt remains readable after a new generation. History is never
    # consulted by gate() or decide() for a different version.
    if version:
        receipt = (
            db.query(CollaborationOperation)
            .filter_by(task_id=task.id, kind="EXPERT_REVIEW", operation_id="expert-" + version)
            .one_or_none()
        )
        if receipt:
            return [followup.detail(db, receipt)]
    if not joint.context(task):
        return []
    facts = joint.call(task, "evidence")
    if version and facts.get("status") == "pending":
        service._fail("TASK_BUSY", "正在核对当前冲突版本")
    return [
        row
        for row in _reviews(db, task, facts, viewer=user_id)
        if not version or row["version"] == version
    ]


def decide(db, task, user_id, request):
    selected = request.task_id
    # A network timeout can arrive after commit. The same actor and the
    # exact same signed option and instruction can read the original result.
    receipt = (
        db.query(CollaborationOperation)
        .filter_by(task_id=task.id, operation_id="expert-" + request.version, kind="EXPERT_REVIEW")
        .one_or_none()
    )
    if receipt:
        saved = receipt.result_json
        if (
            saved["task_id"] == selected
            and saved["reviewer_id"] == user_id
            and saved["receipt"]["note"] == request.note.strip()
        ):
            return {key: saved[key] for key in ("task_id", "reviewer_id", "role", "version")}
        service._fail("JOINT_CHANGED", "此版本已有其他验收结论，请刷新")
    facts = joint.call(task, "evidence") if joint.context(task) else {}
    if facts.get("status") == "pending":
        service._fail("TASK_BUSY", "正在核对当前冲突版本")
    row = next((r for r in _reviews(db, task, facts, viewer=user_id) if r["version"] == request.version), None)
    if not row or row["waiting"]:
        service._fail("JOINT_CHANGED", "Reopen the current conflict")
    if task.baselined_at or not row["can_review"]:
        service._fail("EXPERT_REQUIRED", "Only the designated workspace experts may decide")
    ids = [o["task_id"] for o in row["options"]]
    if selected not in ids:
        service._fail("JOINT_CHANGED", "Invalid task selection")
    result = {"task_id": selected, "reviewer_id": user_id, "role": row["role"], "version": request.version}
    item = next(i for i in facts["disputes"] if i["slot"] == row["slot"])
    rule = {
        "version": request.version,
        "path": row["path"],
        "line": row["line"],
        "slot": item["slot"],
        "winner": selected,
        "source": item["choices"][selected]["source"],
        "heads": {k: c["head"] for k, c in item["choices"].items()},
        "jobs": {k: c["job"] for k, c in item["choices"].items()},
    }
    note = request.note.strip()
    if "editorial" in row:
        editorial = row["editorial"]
        if not note or selected != editorial["leaders"][0]:
            service._fail("INVALID_DECISION", "请明确填写最终验收结论，任务归属不能更改")
        rule["editorial"] = {**editorial, "instruction": note}
    else:
        projections = item["choices"][selected].get("projections")
        if (
            not isinstance(projections, dict)
            or projections.keys() != item["choices"].keys()
            or any(
                not isinstance(line, str) or not line or len(line.encode()) > 8192 or any(c in line for c in "\r\n\0")
                for line in projections.values()
            )
        ):
            service._fail("JOINT_CHANGED", "无法核对各任务的独立修改，请重新查看冲突")
        rule["projections"] = projections
        if "ranges" in item:
            rule["ranges"] = item["ranges"]
    record = {**result, "rule": rule, "receipt": {**row, "note": note, "selected": selected, "can_review": False}}
    followup.index(db, row, {user_id})
    try:
        with db.begin_nested():
            for participant in sorted(ids):
                db.add(
                    CollaborationOperation(
                        id=str(uuid4()),
                        task_id=participant,
                        operation_id="expert-" + request.version,
                        kind="EXPERT_REVIEW",
                        status="QUEUED",
                        payload_hash=digest(record),
                        result_json=record,
                    )
                )
            db.flush()
    except IntegrityError:
        service._fail("JOINT_CHANGED", "This version was already decided")
    tasks = (
        db.query(Task)
        .filter(Task.workspace_id == task.workspace_id, Task.id.in_(ids))
        .order_by(Task.id)
        .with_for_update()
        .all()
    )
    followup.validate(db, tasks, [rule])
    followup.case(db, row["version"], row["anchor"]).status = "QUEUED"
    if any(t.baselined_at for t in tasks) or len(tasks) != len(ids):
        service._fail("JOINT_CHANGED", "A participant has moved on")
    primary = next(t for t in tasks if t.id == selected)
    members = {uid for (uid,) in db.query(WorkspaceMember.user_id).filter_by(workspace_id=task.workspace_id)}
    _notify(
        db,
        sorted({t.creator_id for t in tasks} & members),
        primary,
        row,
        request.version,
        "专家已确认验收结论 · " + row["path"] if "editorial" in row else "专家已确认 · " + primary.name,
        "decision",
        user_id,
    )
    for state in (
        db.query(CollaborationState)
        .filter(CollaborationState.task_id.in_(ids))
        .order_by(CollaborationState.task_id)
        .with_for_update()
    ):
        service._bump(state)
    return result

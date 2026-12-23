"""Expert review of an exact contested revision. Approval never applies a peer's patch."""

from collections import defaultdict
from uuid import uuid4

from sqlalchemy.exc import IntegrityError

from app.domains.auth.models.user import WorkspaceMember
from app.domains.notification.services.notification_service import create_notifications
from app.domains.task.models.chat import ChatMessage, MessageRole
from app.domains.task.models.pre_input import PreInputStatus, SddTaskPreInput, SddTaskPreInputContribution
from app.domains.task.models.session_turn import TaskSessionTurn
from app.domains.task.models.task import SddTask
from app.workspace_host.joint import contracts
from app.workspace_host.joint.trees import digest

from . import followup, joint, service
from .models import CollaborationOperation, CollaborationState


def _assign(db, workspace, choices):
    tasks = {
        t.id: t for t in db.query(SddTask).filter(SddTask.workspace_id == workspace, SddTask.id.in_(choices)).all()
    }
    if set(tasks) != set(choices):
        service._fail("JOINT_CHANGED", "Conflict participants changed")
    experts = {uid for (uid,) in db.query(WorkspaceMember.user_id).filter_by(workspace_id=workspace, is_expert=True)}
    owners = {t.id: {t.creator_id} for t in tasks.values() if t.creator_id in experts}
    if owners or not experts:
        return tasks, "owner", owners
    # An invitation or following a task is not a contribution to this generation.
    messages = (
        db.query(ChatMessage)
        .join(SddTask, ChatMessage.task_id == SddTask.id)
        .filter(
            ChatMessage.task_id.in_(choices),
            ChatMessage.workspace_id == workspace,
            ChatMessage.role == MessageRole.USER,
            ChatMessage.session_generation == SddTask.session_generation,
        )
    )
    peers = defaultdict(set)
    for t, uid in messages.with_entities(ChatMessage.task_id, ChatMessage.creator_id).filter(
        ChatMessage.creator_id.in_(experts)
    ):
        peers[t].add(uid)
    submitted = (
        messages.join(SddTaskPreInput, SddTaskPreInput.submitted_message_id == ChatMessage.id)
        .join(SddTaskPreInputContribution, SddTaskPreInputContribution.pre_input_id == SddTaskPreInput.id)
        .filter(
            SddTaskPreInput.workspace_id == workspace,
            SddTaskPreInput.task_id == ChatMessage.task_id,
            SddTaskPreInput.status == PreInputStatus.SUBMITTED,
            SddTaskPreInputContribution.user_id.in_(experts),
        )
    )
    for t, uid in submitted.with_entities(ChatMessage.task_id, SddTaskPreInputContribution.user_id):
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
        frozen = running or stale
        op = (
            db.query(CollaborationOperation)
            .filter_by(task_id=task.id, operation_id="expert-" + version, kind="EXPERT_REVIEW")
            .one_or_none()
        )
        selected = op.result_json["task_id"] if op else None
        preferred = sorted(eligible)
        briefs = facts.get("briefs", {})
        question = next(
            (briefs[k]["question"] for k in [*preferred, *sorted(choices)] if briefs.get(k, {}).get("question")), None
        )
        row = {
            "slot": item["slot"],
            "question": question or "这些需求无法同时生效，采用哪一种？",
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
                    "requirement": choices[k].get("intent") or requirement(db, tasks[k], choices[k].get("job")),
                    "impact": briefs.get(k, {}).get("impact", ""),
                    "tradeoff": briefs.get(k, {}).get("tradeoff", ""),
                    "preferred": k in eligible,
                    "isolated": choices[k]["isolated"],
                    "source": choices[k]["source"],
                }
                for k in sorted(choices, key=lambda k: (k not in eligible, k))
            ],
        }
        if editorial := item.get("editorial"):
            row.update(question=editorial["question"], editorial=editorial)
        if contract := item.get("contract"):
            row.update(question=contract["question"], contract=contract)
        if notify and not selected and not frozen:
            followup.index(db, row, actors)
            for uid in actors:
                source = next(t for t in preferred if uid in eligible[t])
                title = "待验收 · 你的任务存在互斥修改" if role == "owner" else "请参与验收 · 你参与的任务存在互斥修改"
                if "contract" in item:
                    title = "待验收 · 并行任务存在业务取舍" if role == "owner" else "请参与验收 · 并行任务存在业务取舍"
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
    list(_reviews(db, task, cut, notify=True))
    if cut.get("status") == "pending" and len(cut["members"]) > 1:
        followup.watch(db, task, cut)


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
    return [
        row
        for row in _reviews(db, task, joint.call(task, "evidence"), viewer=user_id)
        if not version or row["version"] == version
    ]


def decide(db, task, user_id, request):
    selected = request.task_id
    facts = joint.call(task, "evidence") if joint.context(task) else {}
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
    if "contract" in row:
        try:
            rule["contract"] = contracts.bind(row, selected, request.comparison, request.target, note)
        except ValueError as exc:
            service._fail("INVALID_CONTRACT", str(exc))
        row = {**row, "contract": rule["contract"]}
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
        db.query(SddTask)
        .filter(SddTask.workspace_id == task.workspace_id, SddTask.id.in_(ids))
        .order_by(SddTask.id)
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

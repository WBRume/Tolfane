"""Business rules must survive two asynchronous checkpoints without changing authors."""

from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import followup

FILE = "生鲜.md"


def test_submission_success_does_not_mean_all_author_outputs_are_installed(monkeypatch):
    from app.domains.task.models.chat_submission import TaskChatSubmission
    from app.domains.task.models.task import Task

    tasks = {k: SimpleNamespace(id=k, baselined_at=None) for k in "ab"}
    ctx = {k: {"running": k == "b", "job": k, "revision": k, "cancelled": False, "document": FILE} for k in tasks}
    rows = [
        SimpleNamespace(task_id=k, result_json={"submission": k, "version": "v", "rule": {"editorial": {}}})
        for k in tasks
    ]

    def get(cls, k):
        if cls is TaskChatSubmission:
            return SimpleNamespace(status="SUCCEEDED", ai_job_id=k)
        if cls is Task:
            return tasks[k]
        return None

    db = SimpleNamespace(get=get)
    monkeypatch.setattr(followup.joint, "context", lambda task: ctx[task.id])
    monkeypatch.setattr(followup.joint, "call", lambda *_: pytest.fail("read the whole batch before checking evidence"))
    assert not followup._finished(db, rows)
    ctx["b"]["running"] = False

    def verified(task, _):
        return {
            "revision": task.id,
            "status": "review",
            "aligned": ["v"],
            "editorial_approved": ["v"],
            "document_check": {"proof": [{"path": FILE, "quote": "5小时"}]},
            "disputes": [],
        }

    monkeypatch.setattr(followup.joint, "call", verified)
    assert followup._finished(db, rows)
    assert all(row.result_json["proof"] for row in rows)
    ctx["b"]["job"] = "changed"
    with pytest.raises(followup.service.CollaborationError):
        followup._recheck(db, rows)

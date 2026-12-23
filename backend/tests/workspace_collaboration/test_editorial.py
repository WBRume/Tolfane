"""Business rules must survive two asynchronous checkpoints without changing authors."""

from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import followup
from app.workspace_host.joint import alignment, compose, document_review, editorial, markdown

FILE = "生鲜.md"
A = "# 生鲜\n\n## 送达\n同城4小时送达。\n"
B = "\n## 包装\n冷链包装。\n"


def text(s):
    return s.encode(), False


def member(ident):
    return {"id": ident, "document": FILE, "workspace": "w", "private": [], "head": ident, "job": ident, "open": False}


def test_drafts_survive_without_polluting_an_independent_chapter(monkeypatch):
    layer = markdown.Chapters(FILE)
    layer.apply("a", text(A), ["1"])
    members = [member(k) for k in "abc"]
    for m, n, tail in [(members[1], "6", B), (members[2], "8", "")]:
        clean, drafts = layer.separate(m["id"], text(A.replace("4", n) + tail))
        assert clean == text(A + tail)
        own, _ = layer.extract(m["id"], None, None, clean)
        assert own == (text("# 生鲜\n" + tail) if tail else None)
        m["proposals"] = {"slot": dict(drafts[0], key=FILE)}
    parts = editorial._parts({FILE: layer}, members)
    check = editorial._evaluate(None, members, parts, [])
    (issue,) = check["issues"]
    assert [issue["choices"][k]["source"] for k in "abc"] == [f"同城{n}小时送达。" for n in "468"]
    assert issue["editorial"]["leaders"] == ["a"]
    assert issue["editorial"]["writes"]["c"] == []
    observer = dict(members[2], rules=[issue])
    assert alignment.reads(observer) == {FILE}
    with pytest.raises(compose.Conflict):
        editorial.check_writes(observer, [FILE])


def test_independent_verdict_must_quote_every_file(monkeypatch):
    repo = {"repository_id": "r", "repo_url": "repo", "branch_name": "main", "base_commit_sha": "v"}
    members = [dict(member(k), document=None, repositories=[dict(repo, rel_path=k)]) for k in "ab"]
    parts = [
        {"key": "a/p.py", "authors": ["a"], "title": "退票", "code": True, "body": "return d <= 5", "line": 1},
        {"key": "a/help.md", "authors": ["b"], "title": "期限", "code": False, "body": "8天内可退款", "line": 3},
    ]
    response = {
        "status": "conflict",
        "issues": [{"left": 0, "right": 1, "a": "d <= 5", "b": "8天内", "reason": "第6天可否退票？"}],
    }
    monkeypatch.setattr(document_review, "_opinion", lambda *_: response)
    (issue,) = editorial._evaluate(None, members, parts, [])["issues"]
    rule = issue["editorial"]
    assert rule["kind"] == "mixed" and rule["leaders"] == ["a"]
    assert rule["reads"]["b"] == ["b/help.md", "b/p.py"]
    assert rule["writes"] == {"a": ["a/p.py"], "b": ["b/help.md"]}
    rule["instruction"] = "9天内可退"
    parts[0]["body"] = "return d <= 9"
    parts[1]["body"] = "9天内可退款"
    proof = [{"index": 0, "quote": "d <= 9"}]
    monkeypatch.setattr(document_review, "ask", lambda *_: {"pass": True, "proof": proof})
    with pytest.raises(ValueError, match="Incomplete"):
        editorial._approved(None, members, parts, [issue])
    proof.append({"index": 1, "quote": "8天内"})
    with pytest.raises(ValueError, match="Missing"):
        editorial._approved(None, members, parts, [issue])
    proof[1]["quote"] = "9天内"
    assert len(editorial._approved(None, members, parts, [issue])) == 2


def test_submission_success_does_not_mean_all_author_outputs_are_installed(monkeypatch):
    from app.domains.task.models.chat_submission import TaskChatSubmission
    from app.domains.task.models.task import SddTask

    tasks = {k: SimpleNamespace(id=k, baselined_at=None) for k in "ab"}
    ctx = {k: {"running": k == "b", "job": k, "revision": k, "cancelled": False, "document": FILE} for k in tasks}
    rows = [
        SimpleNamespace(task_id=k, result_json={"submission": k, "version": "v", "rule": {"editorial": {}}})
        for k in tasks
    ]

    def get(cls, k):
        if cls is TaskChatSubmission:
            return SimpleNamespace(status="SUCCEEDED", ai_job_id=k)
        if cls is SddTask:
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

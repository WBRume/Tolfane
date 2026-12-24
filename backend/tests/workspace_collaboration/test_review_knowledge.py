from types import SimpleNamespace

from app.domains.workspace_collaboration import review_knowledge


def test_skills_rag_is_scoped_opt_in_and_advisory():
    calls = []

    def recall(q):
        calls.append(q)
        return [review_knowledge.Recommendation("guide", "example")]

    adapter = SimpleNamespace(recall=recall, publish=lambda ctx, **kw: calls.append((ctx, kw)))
    row = {"version": "case", "path": "a.ts", "can_review": True, "selected": None, "question": "ok?"}
    assert review_knowledge.provider() is None
    assert review_knowledge.enrich(None, "workspace", "user", [row]) == [row]
    assert not calls
    review_knowledge.enrich(adapter, "workspace", "user", [dict(row, can_review=False)])
    assert not calls
    review_knowledge.enrich(adapter, "workspace", "user", [row])
    assert row["selected"] is None and row["references"][0]["source"] == "guide"
    assert calls[0].workspace == "workspace" and calls[0].actor == "user"
    review_knowledge.publish(adapter, calls[0], SimpleNamespace(task_id="a", note="ok"))
    assert calls[-1][1] == {"task": "a", "note": "ok"}

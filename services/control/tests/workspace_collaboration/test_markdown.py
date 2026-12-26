from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import documents

NAME = "售后.md"


def test_only_explicit_chat_and_same_workspace_path_can_enrol(monkeypatch):
    task = SimpleNamespace(id="a")
    job = SimpleNamespace(creator_id="u")
    source = SimpleNamespace(task_id="a", creator_id="u", content="请写《售后.md》")
    db = SimpleNamespace(get=lambda *args: source)
    monkeypatch.setattr(documents.service, "has_repository_bindings", lambda *args: False)
    assert not documents.requested(db, task, job, "s", None)
    source.content = "共写《售后.md》，完善退款"
    assert documents.requested(db, task, job, "s", None) == NAME
    source.task_id = "b"
    assert not documents.requested(db, task, job, "s", None)
    source.task_id = "a"
    source.content = "共写《../售后.md》"
    with pytest.raises(ValueError):
        documents.requested(db, task, job, "s", None)

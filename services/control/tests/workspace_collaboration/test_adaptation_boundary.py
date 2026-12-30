"""An update is an extra candidate, never a switch away from the sealed author."""

from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import joint


def test_adaptation_preserves_the_session_directory_and_sealed_author(monkeypatch):
    state = {"directory": "/development/a", "running": False, "matches": True, "revision": "sealed"}
    task = SimpleNamespace(task_meta_json={"joint": state}, project_path="/delivery/a")
    monkeypatch.setattr(joint.client, "task_profile", lambda task: {"strategy": "xfs_reflink"})
    monkeypatch.setattr(joint, "withdraw", lambda task: pytest.fail("lost the active session"))
    job = SimpleNamespace(context_json={"job_kind": "TASK_REPOSITORY_ADAPT"})
    assert joint.prepare(None, task, job, "attempt") is False
    assert joint.context(task) is state
    assert joint.directory(task) == "/development/a"
    for patch in ({"running": True}, {"matches": False}, {"cancelled": True}):
        task.task_meta_json["joint"] = {**state, **patch}
        with pytest.raises(ValueError, match="idle sealed task"):
            joint.prepare(None, task, job, "attempt")

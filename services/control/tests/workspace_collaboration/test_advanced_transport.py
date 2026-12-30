from copy import deepcopy

import pytest

from app.domains.workspace_collaboration import delta, service


def test_only_download_may_span_tips_with_identical_scope(monkeypatch):
    files = [{"path": name, "sha256": name} for name in ("keep", "edited", "deleted")]
    base = {
        "task_id": "t",
        "repository_set_digest": "b",
        "snapshot_id": "s",
        "repositories": [
            {
                "task_repository_id": "tr",
                "repository_id": "r",
                "branch_name": "master",
                "base_commit_sha": "before",
                "repo_url": "https://example.org/r.git",
                "repo_slug": "r",
                "rel_path": ".",
                "files": files,
            }
        ],
    }
    target = deepcopy(base)
    target.update(repository_set_digest="a", snapshot_id="next")
    repo = target["repositories"][0]
    repo.update(base_commit_sha="after")
    repo["files"][1]["sha256"] = "new"
    repo["files"].pop()
    monkeypatch.setattr(service, "get_snapshot", lambda *_: base)
    patch = delta.for_download(None, "t", "s", target)
    assert patch["delta"] == {"base_snapshot_id": "s", "base_repository_set_digest": "b"}
    assert patch["repositories"][0]["files"] == [{"path": "edited", "sha256": "new"}]
    assert patch["repositories"][0]["deleted"] == ["deleted"]
    assert delta.between(base, target) is target
    with pytest.raises(ValueError, match="BASE_MISMATCH"):
        delta.expand(base, patch)
    for field in ("branch_name", "task_repository_id", "repository_id", "repo_url", "rel_path", "repo_slug"):
        other = deepcopy(target)
        other["repositories"][0][field] = "changed"
        assert delta.for_download(None, "t", "s", other) is other
    target["repositories"].append(repo)
    assert delta.for_download(None, "t", "s", target) is target


def test_shadow_settings_enforce_repo_and_workspace_privileges(monkeypatch):
    from types import SimpleNamespace
    from unittest.mock import MagicMock

    from fastapi import HTTPException
    from pydantic import ValidationError

    from app.domains.workspace_collaboration import router
    from app.workspace_node import client

    db, dispatch = MagicMock(), MagicMock(return_value=None)
    db.get.return_value = SimpleNamespace(owner_id="owner", workspace_host="host")
    membership = SimpleNamespace(is_expert=False)
    monkeypatch.setattr(router.workspace_service, "get_workspace_member", lambda *_: membership)
    monkeypatch.setattr(client, "call", dispatch)
    update = router.VerificationProfile(enabled=True, tests="verify {files}")
    with pytest.raises(HTTPException) as denied:
        router._verification(db, "w", "repo", "reader", update)
    assert denied.value.status_code == 403
    assert not dispatch.called
    membership.is_expert = True
    result = router._verification(db, "w", "repo", "reviewer", update)
    assert result["editable"] and dispatch.call_args.kwargs["verification"] == update.model_dump()
    membership.is_expert = False
    router._verification(db, "w", "repo", "owner", router.ResetVerification(reset=True))
    assert dispatch.call_args.kwargs["verification"] == {"reset": True}
    with pytest.raises(ValidationError):
        router.ResetVerification(reset=False)
    for bad in ("line\nbreak", "界" * 343, "\x7f"):
        with pytest.raises(ValidationError):
            router.VerificationProfile(enabled=True, tests=bad)
    db.query.return_value.filter_by.return_value.first.return_value = None
    with pytest.raises(HTTPException) as unknown:
        router._verification(db, "w", "repo", "owner", update)
    assert unknown.value.status_code == 404

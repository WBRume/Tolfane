from uuid import uuid4

import httpx
import pytest

from app.config import settings
from app.core.git_failures import failure_code, redact
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.workflow.services import workspace_failure
from app.workspace_node import client


@pytest.mark.parametrize(
    ("status", "code", "seconds"),
    [
        ("PENDING", "WORKSPACE_AGENT_REPLY_TIMEOUT", 285),
        ("FAILED", "GIT_CLONE_TIMEOUT", 900),
        ("COMPLETED", None, None),
    ],
)
def test_read_timeout_checks_same_receipt_and_preserves_confirmed_git_failure(monkeypatch, status, code, seconds):
    operation = str(uuid4())
    calls = []

    def respond(request):
        calls.append((request.method, request.url.path))
        if request.method == "POST":
            raise httpx.ReadTimeout("read expired", request=request)
        return httpx.Response(
            200,
            json={
                "status": status,
                "failure": {
                    "code": "GIT_CLONE_TIMEOUT",
                    "message": "clone timed out",
                    "operation_id": operation,
                    "timeout_seconds": 900,
                    "status_code": 504,
                },
                "result": ["ready"],
            },
        )

    with httpx.Client(base_url="http://node.test", transport=httpx.MockTransport(respond)) as http:
        monkeypatch.setattr(client, "_configured_http", lambda: http)
        monkeypatch.setattr(settings, "WORKSPACE_AGENT_TIMEOUT_SECONDS", 300)
        payload = {"id": operation}
        if code:
            with pytest.raises(GitWorktreeError) as failure:
                client._request("POST", "operations", payload)
            assert failure.value.code == code
            assert failure.value.operation_id == operation
            assert failure.value.timeout_seconds == pytest.approx(seconds, abs=0.2)
        else:
            assert client._request("POST", "operations", payload)["result"] == ["ready"]
    assert calls == [("POST", "/operations"), ("GET", f"/operations/{operation}")]


@pytest.mark.parametrize(
    ("error_type", "code"),
    [(httpx.ConnectTimeout, "WORKSPACE_AGENT_CONNECT_TIMEOUT"), (httpx.ConnectError, "WORKSPACE_AGENT_UNREACHABLE")],
)
def test_connect_failure_does_not_produce_pending_receipt(monkeypatch, error_type, code):
    calls = []

    def respond(request):
        calls.append(request.method)
        raise error_type("could not connect", request=request)

    with httpx.Client(base_url="http://node.test", transport=httpx.MockTransport(respond)) as http:
        monkeypatch.setattr(client, "_configured_http", lambda: http)
        with pytest.raises(GitWorktreeError) as failure:
            client._request("POST", "operations", {"id": str(uuid4())})
    assert failure.value.code == code
    assert failure.value.operation_id is None
    assert calls == ["POST", "POST"]


@pytest.mark.parametrize(
    ("detail", "code"),
    [
        ("Authentication failed", "GIT_AUTH_FAILED"),
        ("couldn't find remote ref refs/heads/master", "GIT_REF_NOT_FOUND"),
        ("Repository not found", "GIT_REPOSITORY_NOT_FOUND"),
        ("unable to access: Could not resolve host", "GIT_REMOTE_UNREACHABLE"),
        ("fatal: No space left on device", "WORKSPACE_DISK_FULL"),
    ],
)
def test_git_diagnostics_classify_actual_git_output(detail, code):
    assert failure_code(detail) == code


def test_historical_pending_receipt_resolves_to_confirmation_without_guessing_timeout():
    operation = str(uuid4())
    result = {
        "repositories": [{"repo_name": "dsh", "branch_name": "master"}],
        "repository_materialization": {"repositories": [{"repo_name": "dsh", "state": "FAILED"}]},
    }
    issue = workspace_failure.from_job(
        result, f"dsh: 工作区操作结果待确认，请继续同一操作（{operation}）。", stage="FAILED"
    )
    assert issue.operation_id == operation
    assert issue.code == "WORKSPACE_OPERATION_UNCONFIRMED"
    assert issue.stage == "MATERIALIZE_REPOS"
    assert (issue.repository, issue.branch) == ("dsh", "master")
    assert issue.timeout_seconds is None
    assert "secret" not in redact("fatal: https://alice:secret@example.test/repo?token=secret")

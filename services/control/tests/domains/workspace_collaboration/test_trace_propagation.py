"""Cross-process trace propagation between control plane, node client and web."""

import json
import re
from types import SimpleNamespace

import httpx
import pytest
from fastapi import APIRouter, Depends, FastAPI
from fastapi.testclient import TestClient

from app.domains.workspace_collaboration import metrics, permit_timing, router
from app.domains.workspace_collaboration.models import CollaborationPerformance
from app.workspace_node import client


@pytest.mark.parametrize(
    "value",
    [
        "trace-01",
        "web:enable:1234abcd",
        "a.b_c:d-e",
        "req-0123456789abcdef",
        "a" * 96,
    ],
)
def test_sanitize_trace_token_accepts_contract_tokens(value):
    assert metrics.sanitize_trace_token(value) == value


@pytest.mark.parametrize(
    "value",
    [
        None,
        "",
        " ",
        "trace id",
        "trace\nid",
        "trace\r\nX-Injected: 1",
        "https://evil.test/trace",
        "trace/../secret",
        "trace%2f..",
        "<script>alert(1)</script>",
        "trace;drop table",
        "trace'quote",
        'trace"quote',
        "trace\tid",
        "trace?token=secret",
        "trace#fragment",
        "中文追踪",
        "a" * 97,
    ],
)
def test_sanitize_trace_token_rejects_unsafe_values(value):
    assert metrics.sanitize_trace_token(value) is None


def test_bind_trace_nested_context_and_reset():
    assert metrics.current_trace() == {"trace_id": None, "operation_id": None, "parent_op_id": None}
    assert metrics.trace_headers() == {}

    with metrics.bind_trace("trace-outer", "op-outer", "parent-outer"):
        assert metrics.current_trace() == {
            "trace_id": "trace-outer",
            "operation_id": "op-outer",
            "parent_op_id": "parent-outer",
        }
        assert metrics.trace_headers() == {
            "X-Tolfane-Trace-Id": "trace-outer",
            "X-Tolfane-Op-Id": "op-outer",
            "X-Tolfane-Parent-Op-Id": "parent-outer",
        }
        with metrics.bind_trace("trace-inner", "op-inner"):
            assert metrics.current_trace() == {
                "trace_id": "trace-inner",
                "operation_id": "op-inner",
                "parent_op_id": None,
            }
            assert metrics.trace_headers() == {
                "X-Tolfane-Trace-Id": "trace-inner",
                "X-Tolfane-Op-Id": "op-inner",
            }
        assert metrics.current_trace() == {
            "trace_id": "trace-outer",
            "operation_id": "op-outer",
            "parent_op_id": "parent-outer",
        }

    assert metrics.current_trace() == {"trace_id": None, "operation_id": None, "parent_op_id": None}
    assert metrics.trace_headers() == {}


def test_bind_trace_drops_invalid_optional_tokens_and_generates_trace_id():
    with metrics.bind_trace("bad trace\nvalue", "bad op", "https://evil.test/parent") as context:
        assert re.fullmatch(r"req-[0-9a-f]{16}", context["trace_id"])
        assert context["operation_id"] is None
        assert context["parent_op_id"] is None
        assert metrics.trace_headers() == {"X-Tolfane-Trace-Id": context["trace_id"]}
    assert metrics.current_trace()["trace_id"] is None


def test_trace_id_uses_bound_context_versions_and_op_id():
    assert metrics.trace_id("task-1") == "task-1"
    assert metrics.trace_id("task-1", state_version=2) == "task-1:v2"
    assert metrics.trace_id("task-1", state_version=2, op_id="op-9") == "task-1:op-9"
    assert metrics.trace_id("task-1", state_version=1) != metrics.trace_id("task-1", state_version=2)
    assert metrics.trace_id("task-1", state_version=2, op_id="bad op") == "task-1:v2"
    with metrics.bind_trace("trace-bound", "op-bound", "parent-bound"):
        assert metrics.trace_id("task-1", state_version=9, op_id="ignored") == "trace-bound"
    assert metrics.trace_id("task-1", state_version=3) == "task-1:v3"


def test_record_enriches_metadata_with_trace_and_caller_counts(db):
    started = metrics.now()
    with metrics.bind_trace("trace-record", "op-record", "parent-record"):
        metrics.record(
            db,
            "task-record",
            metrics.trace_id("task-record", 4),
            "local_collaboration_enable",
            started,
            metadata={"repositories": 2, "files": 5},
        )
    db.commit()
    row = db.query(CollaborationPerformance).filter_by(task_id="task-record").one()
    assert row.trace_id == "trace-record"
    metadata = row.metadata_json
    assert isinstance(metadata["utc_ms"], int) and metadata["utc_ms"] > 0
    assert metadata["operation_id"] == "op-record"
    assert metadata["parent_op_id"] == "parent-record"
    assert metadata["repositories"] == 2 and metadata["files"] == 5
    assert "private" not in json.dumps(metadata)


def test_record_without_trace_omits_optional_metadata(db):
    metrics.record(db, "task-plain", "task-plain:v1", "initial_snapshot", metrics.now(), metadata={"files": 1})
    db.commit()
    metadata = db.query(CollaborationPerformance).filter_by(task_id="task-plain").one().metadata_json
    assert isinstance(metadata["utc_ms"], int) and metadata["utc_ms"] > 0
    assert "operation_id" not in metadata
    assert "parent_op_id" not in metadata
    assert metadata["files"] == 1


def test_permit_timing_logs_trace_context(monkeypatch):
    captured = {}

    def bind(**kwargs):
        captured.update(kwargs)
        return SimpleNamespace(info=lambda text: None)

    monkeypatch.setattr(permit_timing, "_log", SimpleNamespace(bind=bind))
    with metrics.bind_trace("trace-permit", "op-permit", "parent-permit"):
        with permit_timing.measure("task-permit", "issue"):
            permit_timing.mark("lock")
    assert captured["task_id"] == "task-permit"
    assert captured["trace_id"] == "trace-permit"
    assert captured["operation_id"] == "op-permit"
    assert captured["parent_op_id"] == "parent-permit"
    assert "private contents" not in json.dumps(captured)


def test_workspace_node_client_propagates_trace_headers():
    captured = []

    def respond(request):
        captured.append(request)
        return httpx.Response(200, json={"status": "COMPLETED", "result": {"ok": True}})

    http = httpx.Client(
        base_url="http://node.test/",
        headers={"Authorization": "Bearer agent-secret"},
        transport=httpx.MockTransport(respond),
    )
    try:
        with metrics.bind_trace("trace-node", "op-node", "parent-node"):
            assert client._request("POST", "operations", {"id": "op-1"}, http=http, timeout=30)["result"] == {
                "ok": True
            }
            assert client._stream({"id": "op-2"}, http=http, timeout=30)["result"] == {"ok": True}
            assert client._stream({"id": "op-3"}, stop=True, http=http, timeout=30)["result"] == {"ok": True}
        assert client._request("POST", "operations", {"id": "op-4"}, http=http, timeout=30)["result"] == {"ok": True}
    finally:
        http.close()

    assert [request.method for request in captured] == ["POST", "POST", "DELETE", "POST"]
    for request in captured[:3]:
        assert request.headers["authorization"] == "Bearer agent-secret"
        assert request.headers["x-tolfane-trace-id"] == "trace-node"
        assert request.headers["x-tolfane-op-id"] == "op-node"
        assert request.headers["x-tolfane-parent-op-id"] == "parent-node"
    assert captured[1].headers["prefer"] == "respond-async"
    assert "prefer" not in captured[2].headers
    assert "x-tolfane-trace-id" not in captured[3].headers
    assert captured[3].headers["authorization"] == "Bearer agent-secret"


def test_router_trace_dependency_binds_and_resets():
    trace_router = APIRouter(dependencies=[Depends(router._trace_dependency)])

    @trace_router.get("/async-trace")
    async def async_trace():
        return metrics.current_trace()

    @trace_router.get("/sync-trace")
    def sync_trace():
        return metrics.current_trace()

    test_app = FastAPI()
    test_app.include_router(trace_router)
    with TestClient(test_app) as test_client:
        response = test_client.get(
            "/async-trace",
            headers={
                "X-Tolfane-Trace-Id": "trace-router",
                "X-Tolfane-Op-Id": "op-router",
                "X-Tolfane-Parent-Op-Id": "parent-router",
            },
        )
        assert response.status_code == 200
        assert response.json() == {
            "trace_id": "trace-router",
            "operation_id": "op-router",
            "parent_op_id": "parent-router",
        }
        response = test_client.get("/sync-trace", headers={"X-Tolfane-Trace-Id": "trace-sync"})
        assert response.status_code == 200
        assert response.json() == {"trace_id": "trace-sync", "operation_id": None, "parent_op_id": None}
        response = test_client.get("/async-trace", headers={"X-Tolfane-Trace-Id": "bad trace\nHeader: inject"})
        assert response.status_code == 200
        body = response.json()
        assert re.fullmatch(r"req-[0-9a-f]{16}", body["trace_id"])
        assert body["operation_id"] is None and body["parent_op_id"] is None
    assert metrics.current_trace() == {"trace_id": None, "operation_id": None, "parent_op_id": None}

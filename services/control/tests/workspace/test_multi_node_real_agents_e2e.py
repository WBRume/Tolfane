"""Real dual workspace-agent process end-to-end isolation, storage and outage checks."""

import asyncio
import base64
import json
import os
import sqlite3
import threading
import time
import uuid
from contextlib import ExitStack
from dataclasses import replace
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
import websockets
from fastapi import FastAPI
from fastapi.testclient import TestClient
from sqlalchemy import create_engine, event
from sqlalchemy.orm import sessionmaker
from websockets.exceptions import ConnectionClosed

from app.agents.domain_tools import binding as tool_binding
from app.core import distributed_lock as dl
from app.database import Base
from app.dependencies import get_current_user, get_db, require_admin
from app.domains.asset.models.asset import Asset, AssetType, AssetVersion
from app.domains.asset.services.document import storage as asset_storage
from app.domains.auth.models.user import User, Workspace
from app.domains.system_config.models.execution_node import ExecutionNode
from app.domains.system_config.routers import admin_storage
from app.domains.system_config.services import admin_storage_service
from app.domains.task.models.task import Task
from app.domains.task.routers.task import models as task_models
from app.domains.task.services.provisioning.creation import create_task_record_for_provision
from app.domains.task.services.task_workspace import documents
from app.domains.workflow.models.provision_job import ProvisionJobStatus
from app.domains.workflow.services import provision_job_service
from app.domains.workspace.routers import workspace as workspace_router
from app.workspace_node import client as workspace_host
from app.workspace_node import maintenance
from app.workspace_node.agent_endpoints import encrypt_agent_endpoints
from app.workspace_node.health import health_monitor
from app.workspace_node.registry import encrypt_secret, registry
from tests.ai.jobs.ai_job_test_utils import patch_ai_job_db
from tests.ai.jobs.domain_job_test_utils import run_provision_job
from tests.lock_fakes import TestLockProvider
from tests.native_agent import running_native_node


class _OpenCodeContext:
    def __init__(self, node_id: str, password: str) -> None:
        self.node_id = node_id
        self.password = password
        self.provider = f"provider-{node_id}"
        self.model_id = f"model-{node_id}"
        self.requests: list[tuple[str, str | None]] = []
        self._lock = threading.Lock()
        self._server = _OpenCodeHTTPServer(self)
        host, port = self._server.server_address[:2]
        self.url = f"http://{host}:{port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    @property
    def expected_auth(self) -> str:
        encoded = base64.b64encode(f"opencode:{self.password}".encode()).decode()
        return f"Basic {encoded}"

    @property
    def model_row(self) -> dict:
        return {
            "id": self.model_id,
            "providerID": self.provider,
            "name": f"Model {self.node_id}",
            "enabled": True,
            "time": {"released": 1000},
        }

    @property
    def model_ref(self) -> dict:
        return {"providerID": self.provider, "id": self.model_id}

    def record(self, path: str, auth: str | None) -> None:
        with self._lock:
            self.requests.append((path, auth))

    def clear(self) -> None:
        with self._lock:
            self.requests.clear()

    def paths(self) -> list[str]:
        with self._lock:
            return [path for path, _ in self.requests]

    def auth_headers(self) -> list[str | None]:
        with self._lock:
            return [auth for _, auth in self.requests]

    def __enter__(self):
        self._thread.start()
        return self

    def __exit__(self, *_exc):
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)
        return False


class _OpenCodeHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, context: _OpenCodeContext) -> None:
        super().__init__(("127.0.0.1", 0), _OpenCodeHandler)
        self.context = context


class _OpenCodeHandler(BaseHTTPRequestHandler):
    server: _OpenCodeHTTPServer

    def log_message(self, format, *args) -> None:
        return

    def do_GET(self) -> None:
        context = self.server.context
        path = self.path.split("?", 1)[0]
        auth = self.headers.get("Authorization")
        context.record(path, auth)
        if auth != context.expected_auth:
            self._json(401, {"error": "unauthorized"})
            return
        if path == "/api/info":
            self._json(200, {"version": "2.4.2"})
        elif path == "/api/model":
            self._json(200, {"data": [context.model_row]})
        elif path == "/api/integration":
            self._json(200, {"data": []})
        elif path == "/api/config":
            self._json(200, [{"info": {"default_agent": "build", "model": context.model_ref}}])
        elif path == "/api/agent":
            self._json(200, {"data": [{"id": "build", "model": context.model_ref}]})
        else:
            self._json(404, {"error": "not found"})

    def _json(self, status: int, payload) -> None:
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class _FakeRedis:
    async def set(self, key, value, *, nx: bool = False, ex=None) -> bool:
        assert nx is True and ex
        return True


def _create_database(tmp_path: Path):
    engine = create_engine(
        f"sqlite:///{(tmp_path / 'control-e2e.db').as_posix()}",
        connect_args={"check_same_thread": False, "timeout": 30},
    )

    @event.listens_for(engine, "connect")
    def _sqlite_pragmas(connection, _record):
        cursor = connection.cursor()
        cursor.execute("PRAGMA journal_mode=WAL")
        cursor.close()

    Base.metadata.create_all(engine)
    return engine, sessionmaker(autocommit=False, autoflush=False, bind=engine, expire_on_commit=False)


def _add_execution_node(factory, config, *, password: str, max_workspaces: int):
    opencode = dict(config.agent_endpoint("opencode") or {})
    opencode.update({"username": "opencode", "password": password})
    config = replace(
        config,
        agent_endpoints={"opencode": opencode},
        agent_address_generations={"opencode": 1},
        workspace_agent_timeout_seconds=10.0,
        max_workspaces=max_workspaces,
        max_concurrent_sessions=4,
        data_root=None,
        path_style=None,
    )
    registry.register(config)
    with factory() as db:
        row = ExecutionNode(
            id=str(uuid.uuid4()),
            node_id=config.node_id,
            display_name=f"Node {config.node_id}",
            description="",
            storage_strategy=config.storage_strategy,
            status="enabled",
            workspace_agent_url=config.workspace_agent_url,
            workspace_agent_token_encrypted=encrypt_secret(config.workspace_agent_token),
            workspace_agent_timeout_seconds=config.workspace_agent_timeout_seconds,
            agent_endpoints_encrypted=encrypt_agent_endpoints(config.agent_endpoints),
            agent_address_generations=dict(config.agent_address_generations),
            max_workspaces=config.max_workspaces,
            max_concurrent_sessions=config.max_concurrent_sessions,
            data_root=None,
            path_style=None,
            revision=1,
        )
        db.add(row)
        db.commit()
    return config


def _node_state(root: Path, namespace: str, key: str):
    db_path = root / "node" / "store.sqlite3"
    with sqlite3.connect(str(db_path), timeout=5) as connection:
        row = connection.execute("SELECT v FROM state WHERE ns = ? AND k = ?", (namespace, key)).fetchone()
    return json.loads(row[0]) if row else None


def _create_managed_workspace(client, factory, actor_id, name, target_node_id=None):
    payload = {
        "name": name,
        "project_name": "E2E Project",
        "product_name": "E2E Product",
        "repositories": [],
    }
    if target_node_id is not None:
        payload["target_node_id"] = target_node_id
    response = client.post("/api/workspaces", json=payload)
    assert response.status_code == 202, response.text
    job_id = response.json()["job_id"]
    asyncio.run(run_provision_job(provision_job_service, job_id))
    with factory() as db:
        job = provision_job_service.get_job(db, job_id)
        assert job is not None
        assert job.status == ProvisionJobStatus.SUCCESS, job.error_message
        workspace = db.get(Workspace, job.workspace_id)
        assert workspace is not None
        workspace.agent_backend = "opencode"
        workspace.plan_doc_roots = ["docs", "docs/specs"]
        db.commit()
        return workspace.id, workspace.project_path, dict(job.context_json or {})


def _materialize_task(factory, actor_id, workspace_id: str, label: str):
    with factory() as db:
        admin = db.get(User, actor_id)
        task = create_task_record_for_provision(db, admin, workspace_id, name=f"Task {label}")
        task.agent_backend = "opencode"
        db.commit()
        task_id = task.id
    with factory() as db:
        task = db.get(Task, task_id)
        workspace = db.get(Workspace, workspace_id)
        workspace_host.task_call(task, "task.register", workspace_path=workspace.project_path, repositories=[])
        workspace_host.task_call(task, "task.materialize")
        project_path = task.project_path
        assert Path(project_path).is_dir()
        created = documents.save_plan_doc(task, "specs", f"# {label}\n", path="docs/specs/note.md")
        assert created["relative_path"] == "docs/specs/note.md"
        asset_id = f"asset-{label}"
        content = f"# asset {label}\n".encode()
        asset_ref = asset_storage.write_original_file(task, SimpleNamespace(id=asset_id), "v1", "spec.md", content)
        assert asset_ref.startswith("workspace-asset://")
        with asset_storage.open_original(asset_ref) as original:
            assert original.read() == content
        db.add_all(
            [
                Asset(
                    id=asset_id,
                    task_id=task.id,
                    workspace_id=workspace_id,
                    creator_id=actor_id,
                    asset_type=AssetType.SPEC,
                    name="spec.md",
                ),
                AssetVersion(
                    asset_id=asset_id,
                    version_no=1,
                    original_path=asset_ref,
                    created_by=actor_id,
                ),
            ]
        )
        db.commit()
        return {
            "label": label,
            "task_id": task.id,
            "project_path": project_path,
            "asset_id": asset_id,
            "asset_ref": asset_ref,
        }


def _relay_read(node_id: str, task_id: str, expected_root: Path) -> str:
    async def exchange():
        config = registry.require(node_id)
        run_id = str(uuid.uuid4())
        socket_url = tool_binding._node_socket_url(config, run_id)
        async with websockets.connect(
            socket_url,
            additional_headers={"Authorization": "Bearer " + config.workspace_agent_token},
            open_timeout=5,
            close_timeout=2,
        ) as socket:
            await socket.send(json.dumps({"node_id": node_id, "view": None, "task_id": task_id}))
            ready = json.loads(await socket.recv())
            assert ready["node_reader"] is True
            assert Path(ready["directory"]).resolve().is_relative_to(expected_root.resolve())
            result = await asyncio.to_thread(
                tool_binding._node_read,
                config.profile(),
                run_id,
                {"path": "docs/specs/note.md", "start_line": 1, "max_lines": 50},
            )
            assert result["kind"] == "file"
            return result["text"]

    return asyncio.run(exchange())


def _assert_relay_scope_rejected(node_id: str, task_id: str) -> None:
    async def attempt():
        config = registry.require(node_id)
        run_id = str(uuid.uuid4())
        socket_url = tool_binding._node_socket_url(config, run_id)
        async with websockets.connect(
            socket_url,
            additional_headers={"Authorization": "Bearer " + config.workspace_agent_token},
            open_timeout=5,
            close_timeout=2,
        ) as socket:
            await socket.send(json.dumps({"node_id": node_id, "view": None, "task_id": task_id}))
            with pytest.raises(ConnectionClosed):
                await socket.recv()

    asyncio.run(attempt())


def _write_stale_trash(root: Path, name: str) -> Path:
    stale = root / "trash" / name
    stale.mkdir(parents=True, exist_ok=True)
    (stale / "old.txt").write_text("old", encoding="utf-8")
    old = time.time() - 200 * 3600
    os.utime(stale, (old, old))
    return stale


def test_two_real_workspace_agents_isolation_storage_and_crash_recovery(monkeypatch, tmp_path):
    _engine, factory = _create_database(tmp_path)
    patch_ai_job_db(monkeypatch, factory)
    monkeypatch.setattr(provision_job_service, "SessionLocal", factory)
    monkeypatch.setattr(provision_job_service, "schedule_job", lambda *_: None)
    from app.domains.workspace_collaboration import prewarm

    monkeypatch.setattr(prewarm, "schedule", lambda *_: None)
    monkeypatch.setattr(dl, "_PROVIDER", TestLockProvider(backend_name="redis"))
    monkeypatch.setattr(admin_storage_service, "get_redis_client", AsyncMock(return_value=_FakeRedis()))
    monkeypatch.setattr(
        admin_storage_service,
        "_local_stats",
        lambda refresh_usage: {
            "usage": {"status": "ready", "scanned_at": 1, "retry_after_seconds": 60},
            "volumes": [],
            "directories": [],
        },
    )

    with factory() as db:
        admin = User(
            id=str(uuid.uuid4()),
            email=f"e2e-{uuid.uuid4().hex[:8]}@test.local",
            hashed_password="x",
            display_name="E2E Admin",
            is_admin=True,
        )
        db.add(admin)
        db.commit()
        actor_id = admin.id

    app = FastAPI()
    app.include_router(workspace_router.router, prefix="/api")
    app.include_router(task_models.router, prefix="/api")
    app.include_router(admin_storage.router, prefix="/api")
    actor = SimpleNamespace(id=actor_id, is_admin=True, display_name="E2E Admin")

    def override_db():
        session = factory()
        try:
            yield session
        finally:
            session.close()

    app.dependency_overrides[get_db] = override_db
    app.dependency_overrides[get_current_user] = lambda: actor
    app.dependency_overrides[require_admin] = lambda: actor

    procs_a: list = []
    procs_b: list = []
    with ExitStack() as stack:
        oc_a = stack.enter_context(_OpenCodeContext("node-a", "pass-a"))
        oc_b = stack.enter_context(_OpenCodeContext("node-b", "pass-b"))
        data_root_a = stack.enter_context(
            running_native_node(
                tmp_path / "native-a",
                node_id="node-a",
                opencode_url=oc_a.url,
                process_handle=procs_a,
            )
        )
        data_root_b = stack.enter_context(
            running_native_node(
                tmp_path / "native-b",
                node_id="node-b",
                opencode_url=oc_b.url,
                process_handle=procs_b,
            )
        )
        root_a, root_b = Path(data_root_a).resolve(), Path(data_root_b).resolve()
        assert root_a != root_b
        _add_execution_node(factory, registry.require("node-a"), password="pass-a", max_workspaces=1)
        _add_execution_node(factory, registry.require("node-b"), password="pass-b", max_workspaces=10)

        health_monitor.clear()
        snapshots = asyncio.run(health_monitor.probe_all_nodes(timeout=4.0))
        assert set(snapshots) == {"node-a", "node-b"}
        for node_id in ("node-a", "node-b"):
            snapshot = snapshots[node_id]
            assert snapshot.health_status == "healthy", (
                snapshot.workspace_agent_error_code,
                snapshot.agents["opencode"].error_code,
            )
            assert snapshot.workspace_agent_ok and snapshot.agent_ok("opencode")
        assert oc_a.paths().count("/api/info") == 1 and oc_b.paths().count("/api/info") == 1
        assert all(auth == oc_a.expected_auth for auth in oc_a.auth_headers())
        assert all(auth == oc_b.expected_auth for auth in oc_b.auth_headers())
        with factory() as db:
            row_a = db.query(ExecutionNode).filter_by(node_id="node-a").one()
            row_b = db.query(ExecutionNode).filter_by(node_id="node-b").one()
            assert Path(row_a.data_root).resolve() == root_a
            assert Path(row_b.data_root).resolve() == root_b
            expected_style = "windows" if os.name == "nt" else "posix"
            assert row_a.path_style == row_b.path_style == expected_style
        profile_a = registry.require("node-a").profile()
        profile_b = registry.require("node-b").profile()
        assert profile_a and Path(profile_a["data_root"]).resolve() == root_a
        assert profile_b and Path(profile_b["data_root"]).resolve() == root_b

        with TestClient(app) as client:
            ws_a_id, project_a, context_a = _create_managed_workspace(
                client, factory, actor_id, "Alpha", target_node_id="node-a"
            )
            assert context_a["target_node_id"] == "node-a"
            assert context_a["allocation_mode"] == "manual"
            assert context_a["workspace_host"]["node_id"] == "node-a"
            path_a = Path(project_a).resolve()
            assert path_a.is_dir() and path_a.is_relative_to(root_a)
            assert not path_a.is_relative_to(root_b)
            assert not (root_b / "workspaces" / path_a.name).exists()

            ws_b_id, project_b, context_b = _create_managed_workspace(client, factory, actor_id, "Beta")
            assert context_b["target_node_id"] == "node-b"
            assert context_b["allocation_mode"] == "auto"
            assert context_b["workspace_host"]["node_id"] == "node-b"
            path_b = Path(project_b).resolve()
            assert path_b.is_dir() and path_b.is_relative_to(root_b)
            assert not path_b.is_relative_to(root_a)
            assert not (root_a / "workspaces" / path_b.name).exists()

            task_a = _materialize_task(factory, actor_id, ws_a_id, "a")
            task_b = _materialize_task(factory, actor_id, ws_b_id, "b")
            for info, root, other in ((task_a, root_a, root_b), (task_b, root_b, root_a)):
                task_dir = Path(info["project_path"]).resolve()
                assert task_dir.is_dir() and task_dir.is_relative_to(root)
                assert not task_dir.is_relative_to(other)
                note = task_dir / "docs" / "specs" / "note.md"
                assert note.read_text(encoding="utf-8").strip() == f"# {info['label']}"
                asset_file = root / "assets" / info["task_id"] / info["asset_id"] / "v1" / "spec.md"
                assert asset_file.is_file()
                assert asset_file.read_text(encoding="utf-8").strip() == f"# asset {info['label']}"
                assert not (other / "assets" / info["task_id"]).exists()

            oc_a.clear()
            oc_b.clear()
            models_a = client.get(f"/api/workspaces/{ws_a_id}/agent-models")
            assert models_a.status_code == 200, models_a.text
            body_a = models_a.json()
            assert body_a["backend"] == "opencode" and body_a["error"] is None
            assert [option["value"] for option in body_a["options"]] == ["provider-node-a/model-node-a"]
            assert "/api/model" in oc_a.paths() and "/api/model" not in oc_b.paths()

            oc_a.clear()
            oc_b.clear()
            models_b = client.get(f"/api/workspaces/{ws_b_id}/agent-models")
            assert models_b.status_code == 200, models_b.text
            body_b = models_b.json()
            assert body_b["backend"] == "opencode" and body_b["error"] is None
            assert [option["value"] for option in body_b["options"]] == ["provider-node-b/model-node-b"]
            assert "/api/model" in oc_b.paths() and "/api/model" not in oc_a.paths()

            assert _relay_read("node-a", task_a["task_id"], root_a) == "# a"
            assert _relay_read("node-b", task_b["task_id"], root_b) == "# b"
            _assert_relay_scope_rejected("node-b", task_a["task_id"])
            _assert_relay_scope_rejected("node-a", task_b["task_id"])

            recorded_calls: list[tuple[str, str | None]] = []
            real_call = workspace_host.call

            def spy_call(name, /, *, profile=None, node_id=None, **kwargs):
                target = node_id
                if target is None and isinstance(profile, dict):
                    target = profile.get("node_id")
                recorded_calls.append((name, target))
                return real_call(name, profile=profile, node_id=node_id, **kwargs)

            monkeypatch.setattr(workspace_host, "call", spy_call)

            overview_b = client.get("/api/admin/storage/overview", params={"node_id": "node-b"})
            assert overview_b.status_code == 200, overview_b.text
            body = overview_b.json()
            assert body["selected_node_id"] == "node-b"
            assert body["node"]["status"] == "online" and body["node"]["node_id"] == "node-b"
            cards = {card["node_id"]: card for card in body["nodes"]}
            assert set(cards) == {"node-a", "node-b"}
            assert cards["node-a"]["workspace_count"] == 1
            assert cards["node-b"]["workspace_count"] == 1
            assert ("node.stats", "node-b") in recorded_calls
            assert ("node.stats", "node-a") in recorded_calls

            recorded_calls.clear()
            overview_a = client.get("/api/admin/storage/overview", params={"node_id": "node-a"})
            assert overview_a.status_code == 200, overview_a.text
            body = overview_a.json()
            assert body["selected_node_id"] == "node-a"
            assert body["node"]["status"] == "online" and body["node"]["node_id"] == "node-a"
            assert ("node.stats", "node-a") in recorded_calls
            assert ("node.stats", "node-b") in recorded_calls

            recorded_calls.clear()
            collected = client.post("/api/admin/storage/collect", params={"node_id": "node-b"})
            assert collected.status_code == 200, collected.text
            assert collected.json() == {"status": "completed", "node_id": "node-b"}
            assert ("node.collect", "node-b") in recorded_calls
            assert ("node.collect", "node-a") not in recorded_calls
            references_b = _node_state(root_b, "gc", "references")
            references_a = _node_state(root_a, "gc", "references")
            assert references_b is not None
            assert references_b["assets"] == [task_b["asset_ref"]]
            assert task_a["asset_ref"] not in references_b["assets"]
            assert references_a is None

            stale_a = _write_stale_trash(root_a, "stale-a")
            stale_b = _write_stale_trash(root_b, "stale-b")
            recorded_calls.clear()
            purged = client.post("/api/admin/storage/purge-expired", params={"node_id": "node-b"})
            assert purged.status_code == 200, purged.text
            purge_body = purged.json()
            assert purge_body["node_id"] == "node-b"
            assert purge_body["trash"]["removed"] >= 1
            assert not stale_b.exists() and stale_a.exists()
            assert ("node.purge_expired", "node-b") in recorded_calls
            assert ("node.purge_expired", "node-a") not in recorded_calls

            proc_a = procs_a[0]
            assert proc_a.poll() is None
            proc_a.terminate()
            proc_a.wait(8)
            assert proc_a.poll() is not None

            snapshots = asyncio.run(health_monitor.probe_all_nodes(timeout=2.0))
            assert snapshots["node-a"].health_status in {"degraded", "unhealthy"}
            assert snapshots["node-a"].workspace_agent_ok is False
            assert snapshots["node-b"].health_status == "healthy"
            assert snapshots["node-b"].workspace_agent_ok and snapshots["node-b"].agent_ok("opencode")

            dead_overview = client.get("/api/admin/storage/overview", params={"node_id": "node-a"})
            assert dead_overview.status_code == 200, dead_overview.text
            dead_body = dead_overview.json()
            assert dead_body["selected_node_id"] == "node-a"
            assert dead_body["node"]["status"] == "unreachable"
            assert dead_body["node"]["node_id"] == "node-a"
            assert dead_body["node"]["error_code"]

            rejected = client.post(
                "/api/workspaces",
                json={
                    "name": "Dead Target",
                    "project_name": "E2E Project",
                    "product_name": "E2E Product",
                    "repositories": [],
                    "target_node_id": "node-a",
                },
            )
            assert rejected.status_code == 503, rejected.text
            assert rejected.json()["code"] == "NODE_UNHEALTHY"

            ws_c_id, project_c, context_c = _create_managed_workspace(client, factory, actor_id, "Gamma")
            assert context_c["target_node_id"] == "node-b"
            assert context_c["allocation_mode"] == "auto"
            path_c = Path(project_c).resolve()
            assert path_c.is_dir() and path_c.is_relative_to(root_b)
            assert not path_c.is_relative_to(root_a)

            task_c = _materialize_task(factory, actor_id, ws_c_id, "c")
            task_dir_c = Path(task_c["project_path"]).resolve()
            assert task_dir_c.is_dir() and task_dir_c.is_relative_to(root_b)
            with factory() as db:
                task = db.get(Task, task_c["task_id"])
                saved = documents.read_plan_doc(task, "specs", path="docs/specs/note.md")
                assert saved["content"].strip() == "# c"
            assert _relay_read("node-b", task_c["task_id"], root_b) == "# c"

            recorded_calls.clear()
            overview_b2 = client.get("/api/admin/storage/overview", params={"node_id": "node-b"})
            assert overview_b2.status_code == 200, overview_b2.text
            body_b2 = overview_b2.json()
            assert body_b2["selected_node_id"] == "node-b"
            assert body_b2["node"]["status"] == "online" and body_b2["node"]["node_id"] == "node-b"
            cards_b2 = {card["node_id"]: card for card in body_b2["nodes"]}
            assert cards_b2["node-a"]["workspace_count"] == 1
            assert cards_b2["node-b"]["workspace_count"] == 2
            assert cards_b2["node-a"]["online"] is False
            assert ("node.stats", "node-b") in recorded_calls
            assert ("node.stats", "node-a") not in recorded_calls

            recorded_calls.clear()
            collected_b2 = client.post("/api/admin/storage/collect", params={"node_id": "node-b"})
            assert collected_b2.status_code == 200, collected_b2.text
            assert collected_b2.json() == {"status": "completed", "node_id": "node-b"}
            assert ("node.collect", "node-b") in recorded_calls

            config_a = registry.require("node-a")
            config_b = registry.require("node-b")
            state_a = maintenance._NodeMaintenanceState()
            state_b = maintenance._NodeMaintenanceState()

            async def run_rounds():
                return await asyncio.wait_for(
                    asyncio.gather(
                        maintenance._run_node_guarded(config_a, state_a),
                        maintenance._run_node_guarded(config_b, state_b),
                    ),
                    timeout=15,
                )

            recorded_calls.clear()
            started = time.monotonic()
            result_a, result_b = asyncio.run(run_rounds())
            elapsed = time.monotonic() - started
            assert result_b is True and state_b.failures == 0
            assert result_a is False and state_a.failures >= 1
            assert elapsed < 10
            assert ("node.collect", "node-b") in recorded_calls
            assert ("node.collect", "node-a") in recorded_calls

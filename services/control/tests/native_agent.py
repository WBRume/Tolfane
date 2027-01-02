"""Isolated real Rust execution node for control-plane integration tests."""

import os
import secrets
import socket
import subprocess
import time
from contextlib import contextmanager
from datetime import datetime, timezone
from pathlib import Path
from tempfile import TemporaryDirectory

import httpx
import pytest
from pydantic import SecretStr

from app.config import settings
from app.core.source_validation import git, revision
from app.workspace_node import client
from app.workspace_node.health import AgentHealthStatus, NodeHealthSnapshot, health_monitor
from app.workspace_node.registry import ExecutionNodeConfig, registry


@contextmanager
def running_native_node(
    tmp_path,
    *,
    node_id: str = "test-node",
    strategy: str = "worktree",
    opencode_url: str = "http://127.0.0.1:4097",
    process_handle: list | None = None,
):
    root = Path(tmp_path)
    root.mkdir(parents=True, exist_ok=True)
    suffix = ".exe" if os.name == "nt" else ""
    binary = os.getenv(
        "WORKSPACE_AGENT_BINARY",
        str(Path(__file__).resolve().parents[3] / "target/debug" / ("workspace-agent" + suffix)),
    )
    if not Path(binary).is_file():
        pytest.fail("Build the Rust test dependency with cargo build -p workspace-agent")
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        bind = f"127.0.0.1:{listener.getsockname()[1]}"
    url = "http://" + bind
    token = secrets.token_hex(32)
    env = {k: v for k, v in os.environ.items() if not k.startswith("WORKSPACE_")}
    env.update(
        WORKSPACE_AGENT_BIND=bind,
        WORKSPACE_AGENT_TOOL_URL=url,
        WORKSPACE_DATA_ROOT=str(root),
        WORKSPACE_NODE_ID=node_id,
        WORKSPACE_STORAGE_STRATEGY=strategy,
        WORKSPACE_AGENT_TOKEN=token,
    )
    config = ExecutionNodeConfig(
        id=f"test-{node_id}",
        node_id=node_id,
        display_name=node_id,
        description="",
        storage_strategy=strategy,
        status="enabled",
        workspace_agent_url=url,
        workspace_agent_token=token,
        workspace_agent_timeout_seconds=float(getattr(settings, "WORKSPACE_AGENT_TIMEOUT_SECONDS", 300.0) or 300.0),
        max_workspaces=50,
        max_concurrent_sessions=10,
        data_root=None,
        path_style=None,
        revision=1,
        agent_endpoints={
            "opencode": {
                "url": opencode_url,
                "username": "opencode",
                "password": "",
            }
        },
        agent_address_generations={"opencode": 1},
    )
    previous_settings = {
        key: getattr(settings, key)
        for key in (
            "WORKSPACE_AGENT_URL",
            "WORKSPACE_AGENT_TOKEN",
            "WORKSPACE_NODE_ID",
            "WORKSPACE_STORAGE_STRATEGY",
        )
    }
    previous_config = registry.get(node_id)
    previous_health = health_monitor.get(node_id)
    settings.WORKSPACE_AGENT_URL = url
    settings.WORKSPACE_AGENT_TOKEN = SecretStr(token)
    settings.WORKSPACE_NODE_ID = node_id
    settings.WORKSPACE_STORAGE_STRATEGY = strategy
    registry.register(config)
    proc = subprocess.Popen([binary], env=env, stdin=subprocess.DEVNULL)
    if process_handle is not None:
        process_handle.append(proc)
    try:
        deadline = time.monotonic() + 15
        with httpx.Client(trust_env=False, timeout=1) as probe:
            while True:
                if proc.poll() is not None or time.monotonic() > deadline:
                    pytest.fail(f"Node startup failed (exit {proc.poll()})")
                try:
                    if probe.get(url + "/health").status_code == 401:
                        break
                except httpx.TransportError:
                    pass
                time.sleep(0.05)
        remote = client.node_identity(node_id)
        data_root = Path(remote["data_root"])
        assert data_root.resolve() == root.resolve()
        now = datetime.now(timezone.utc).isoformat()
        capacity = remote.get("capacity") if isinstance(remote.get("capacity"), dict) else None
        health_monitor.record_snapshot(
            NodeHealthSnapshot(
                node_id=node_id,
                health_status="healthy",
                workspace_agent_ok=True,
                agents={"opencode": AgentHealthStatus(ok=True)},
                latency_ms=1,
                identity={
                    "node_id": node_id,
                    "strategy": strategy,
                    "data_root": remote["data_root"],
                    "path_style": remote["path_style"],
                },
                capacity=capacity,
                last_checked_at=now,
                last_healthy_at=now,
                consecutive_failures=0,
            )
        )
        yield data_root
    finally:
        try:
            registry.http_client(node_id).close()
        except Exception:
            pass
        if previous_config is not None:
            registry.register(previous_config)
        else:
            registry.unregister(node_id)
        if previous_health.health_status != "unknown":
            health_monitor.record_snapshot(previous_health)
        else:
            health_monitor.remove(node_id)
        for key, value in previous_settings.items():
            setattr(settings, key, value)
        if proc.poll() is None:
            proc.terminate()
        proc.wait(8)


@pytest.fixture(params=["worktree", "xfs_reflink"])
def storage_root(request, tmp_path):
    xfs = request.param == "xfs_reflink"
    parent = os.getenv("TEST_XFS_ROOT") if xfs else tmp_path
    if not parent:
        pytest.skip("set TEST_XFS_ROOT on Linux XFS")
    with TemporaryDirectory(prefix="native-", dir=parent) as root:
        with running_native_node(root, strategy=request.param) as data_root:
            yield data_root


def profile_for_root(root):
    resolved = Path(root).resolve()
    for config in registry.list_all():
        profile = config.profile()
        if profile is not None and Path(profile["data_root"]).resolve() == resolved:
            return profile
    return client.node_profile("test-node")


def commit(repo, message):
    git(repo, "add", "-A")
    git(repo, "-c", "user.name=Workspace Test", "-c", "user.email=workspace@example.test", "commit", "-m", message)
    return revision(repo, "HEAD")


def repository(root, name="example"):
    repo = root / "imports" / name
    repo.mkdir()
    git(repo, "init", "-b", "main")
    git(repo, "config", "core.autocrlf", "false")
    (repo / ".gitignore").write_bytes(b"ignored/\n")
    (repo / "README.md").write_bytes(b"baseline\n")
    (repo / "unchanged.bin").write_bytes(b"shared block".ljust(128 * 1024, b"?"))
    commit(repo, "baseline")
    return repo


def spec(root, repo, ref="main"):
    return {
        "workspace_path": (root / "workspaces" / "test").as_posix(),
        "repositories": [{"relative": "example", "url": str(repo), "ref": ref}],
    }


def task(root, repo, task_id, ref="main", *, profile=None):
    profile = profile or profile_for_root(root)
    client.call("task.register", profile=profile, task_id=task_id, **spec(root, repo, ref))
    client.call("task.materialize", profile=profile, task_id=task_id)
    return root / "tasks" / task_id / "example"

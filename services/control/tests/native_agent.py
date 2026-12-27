"""Isolated real Rust execution node for control-plane integration tests."""

import os
import secrets
import socket
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory

import httpx
import pytest
from pydantic import SecretStr

from app.config import settings
from app.core.source_validation import git, revision
from app.workspace_node import client


@pytest.fixture(params=["worktree", "xfs_reflink"])
def storage_root(request, tmp_path, monkeypatch):
    xfs = request.param == "xfs_reflink"
    parent = os.getenv("TEST_XFS_ROOT") if xfs else tmp_path
    if not parent:
        pytest.skip("set TEST_XFS_ROOT on Linux XFS")
    suffix = ".exe" if os.name == "nt" else ""
    binary = os.getenv(
        "WORKSPACE_AGENT_BINARY",
        str(Path(__file__).resolve().parents[3] / "target/debug" / ("workspace-agent" + suffix)),
    )
    if not Path(binary).is_file():
        pytest.fail("Build the Rust test dependency with cargo build -p workspace-agent")
    with TemporaryDirectory(prefix="native-", dir=parent) as root:
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            bind = f"127.0.0.1:{listener.getsockname()[1]}"
        url = "http://" + bind
        token = secrets.token_hex(32)
        env = {k: v for k, v in os.environ.items() if not k.startswith("WORKSPACE_")}
        env.update(
            WORKSPACE_AGENT_BIND=bind,
            WORKSPACE_AGENT_TOOL_URL=url,
            WORKSPACE_DATA_ROOT=root,
            WORKSPACE_NODE_ID="test-node",
            WORKSPACE_STORAGE_STRATEGY=request.param,
            WORKSPACE_AGENT_TOKEN=token,
        )
        monkeypatch.setattr(settings, "WORKSPACE_AGENT_URL", url)
        monkeypatch.setattr(settings, "WORKSPACE_AGENT_TOKEN", SecretStr(token))
        monkeypatch.setattr(settings, "WORKSPACE_NODE_ID", "test-node")
        monkeypatch.setattr(settings, "WORKSPACE_STORAGE_STRATEGY", request.param)
        proc = subprocess.Popen([binary], env=env, stdin=subprocess.DEVNULL)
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
            profile = client.current_profile()
            assert Path(profile["data_root"]).resolve() == Path(root).resolve()
            yield Path(profile["data_root"])
        finally:
            client._configured_http().close()
            client._http.cache_clear()
            client._remote_identity.cache_clear()
            if proc.poll() is None:
                proc.terminate()
            proc.wait(8)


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


def task(root, repo, task_id, ref="main"):
    client.call("task.register", task_id=task_id, **spec(root, repo, ref))
    client.call("task.materialize", task_id=task_id)
    return root / "tasks" / task_id / "example"

"""Real Git repositories: object-library trial merge, review and installation."""

from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4

import pytest

from app.config import settings
from app.domains.auth.models.user import User, Workspace
from app.domains.task.models.task import Task, TaskStatus
from app.domains.task.models.task_repository import TaskRepository, TaskRepositoryState
from app.domains.task.services.repository_updates import git, service, storage
from app.domains.workspace_collaboration import advancement


def write(root: Path, path: str, text):
    file = root / path
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_bytes(text if isinstance(text, bytes) else text.encode())


def commit(root: Path) -> str:
    git.git(root, "add", "-A")
    git.git(root, "commit", "-m", "test")
    return git.git(root, "rev-parse", "HEAD")


@pytest.fixture
def env(db, tmp_path, monkeypatch):
    monkeypatch.setattr(settings, "TASK_SESSION_SNAPSHOT_ROOT", str(tmp_path / "snapshots"))
    user, workspace, task_id = (str(uuid4()) for _ in range(3))
    db.add(User(id=user, email="merge@test.local", display_name="Reviewer", hashed_password="x"))
    db.add(Workspace(id=workspace, name="Object merge", owner_id=user))
    root = tmp_path / "task"
    root.mkdir()
    task = Task(
        id=task_id,
        workspace_id=workspace,
        creator_id=user,
        name="Object merge test",
        project_path=str(root),
        execution_location="SERVER",
        status=TaskStatus.ROUND_COMPLETED,
        session_generation=1,
        session_revision=0,
        session_id="object-merge-session",
    )
    db.add(task)
    db.commit()

    def add_repo(name: str = "api", branch: str = "main", files=None, executable=()):
        files = {"base.txt": "base\n"} if files is None else files
        remote = tmp_path / ("remote-" + name)
        checkout = root / name
        remote.mkdir(parents=True)
        git.git(remote, "init", "-b", branch)
        git.git(remote, "config", "core.autocrlf", "false")
        for path, text in files.items():
            write(remote, path, text)
        git.git(remote, "add", "-A")
        for path in executable:
            git.git(remote, "update-index", "--chmod=+x", "--", path)
        git.git(remote, "commit", "-m", "base")
        sha = git.git(remote, "rev-parse", "HEAD")
        git.git(root, "clone", "--no-hardlinks", "-c", "core.autocrlf=false", str(remote), str(checkout))
        git.git(checkout, "config", "core.autocrlf", "false")
        row = TaskRepository(
            id=str(uuid4()),
            task_id=task.id,
            repo_url=str(remote),
            repo_name=name,
            repo_slug=name,
            branch_name=branch,
            base_commit_sha=sha,
            rel_path=name,
            state=TaskRepositoryState.READY,
        )
        db.add(row)
        db.commit()
        return SimpleNamespace(remote=remote, checkout=checkout, row=row, sha=sha)

    yield SimpleNamespace(db=db, task=task, root=root, user=user, add_repo=add_repo)
    db.rollback()


def prepare(env):
    result = service.prepare(env.db, env.task, env.task.creator_id)
    env.db.commit()
    return result


def apply_plan(env, plan):
    result = service.apply(env.db, env.task, env.task.creator_id, plan["id"], plan["version"])
    env.db.commit()
    return result


def stored_plan(env):
    return storage.load(env.task)


def test_clean_object_merge_never_creates_candidate_tree_and_installs(env):
    repo = env.add_repo()
    write(repo.checkout, "task-only.txt", "task output\n")
    write(repo.remote, "remote-only.txt", "upstream\n")
    target = commit(repo.remote)
    heads_before = git.git(repo.checkout, "rev-parse", "HEAD")

    plan = prepare(env)
    operation_dir = storage.directory(env.task, plan["id"])
    assert not (operation_dir / "candidate").exists()
    assert plan["state"] == "READY"
    item = plan["repositories"][0]
    assert item["mode"] == "OBJECT_MERGE" and item["absorbed"] is False
    record = stored_plan(env)["repositories"][0]
    assert record["object_candidate"] is True
    assert record["has_conflicts"] is False and record["result_tree"]
    assert set(git.entries(repo.checkout, record["result_tree"])) == {"base.txt", "remote-only.txt", "task-only.txt"}
    assert git.git(repo.checkout, "rev-parse", "HEAD") == heads_before
    assert not (repo.checkout / "remote-only.txt").exists()
    for prefix in ("task", "base", "remote", "result"):
        ref = git.operation_ref({**record, "operation_id": plan["id"]}, prefix)
        assert git.git(repo.checkout, "rev-parse", ref)

    applied = apply_plan(env, plan)
    assert applied["state"] == "APPLIED"
    assert git.git(repo.checkout, "rev-parse", "HEAD") == target
    assert (repo.checkout / "task-only.txt").read_text() == "task output\n"
    assert (repo.checkout / "remote-only.txt").read_text() == "upstream\n"
    saved = stored_plan(env)
    candidate = saved["repositories"][0]["candidate"]
    assert git.git(repo.checkout, "rev-parse", f"refs/workspace/updates/{candidate}/before") == heads_before
    assert git.git(repo.checkout, "rev-parse", f"refs/workspace/updates/{candidate}/result") == candidate
    assert git.tree(repo.checkout) == saved["repositories"][0]["result_tree"]

    service.discard(env.db, env.task, env.task.creator_id, plan["id"], saved["version"])
    env.db.commit()
    ops = git.command(repo.checkout, "for-each-ref", "--format=%(refname)", f"refs/workspace/ops/{plan['id']}/")
    assert ops.stdout == b""


def test_same_line_conflict_stages_resolve_finish_and_install(env):
    repo = env.add_repo(files={"shared.txt": "line1\nline2\nline3\n"})
    write(repo.checkout, "shared.txt", "line1\ntask line\nline3\n")
    write(repo.remote, "shared.txt", "line1\nremote line\nline3\n")
    target = commit(repo.remote)
    plan = prepare(env)
    assert plan["state"] == "CONFLICTS"
    item = plan["repositories"][0]
    assert item["has_conflicts"] is True
    record = stored_plan(env)["repositories"][0]
    stages = record["conflicts"]["shared.txt"]
    assert set(stages) == {"base", "remote", "task"}
    assert stages["base"]["oid"] == git.entries(repo.checkout, record["base"])["shared.txt"]["oid"]
    assert stages["remote"]["oid"] == git.entries(repo.checkout, target)["shared.txt"]["oid"]
    assert stages["task"]["oid"] == git.entries(repo.checkout, record["task_commit"])["shared.txt"]["oid"]
    detail = service.file_detail(env.task, plan["id"], item["id"], "shared.txt")
    assert detail["versions"]["task"]["text"] == "line1\ntask line\nline3\n"
    assert detail["versions"]["remote"]["text"] == "line1\nremote line\nline3\n"
    assert "<<<<<<<" in detail["versions"]["result"]["text"]

    plan = service.resolve(
        env.db,
        env.task,
        env.task.creator_id,
        plan["id"],
        plan["version"],
        item["id"],
        "shared.txt",
        "edit",
        "line1\nresolved\nline3\n",
    )
    env.db.commit()
    assert plan["state"] == "READY"
    applied = apply_plan(env, plan)
    assert applied["state"] == "APPLIED"
    assert (repo.checkout / "shared.txt").read_text() == "line1\nresolved\nline3\n"
    assert git.git(repo.checkout, "rev-parse", "HEAD") == target


def test_directory_file_conflict_is_blocking_even_without_stage_rows(env):
    repo = env.add_repo(files={"entry": "base\n"})
    (repo.checkout / "entry").unlink()
    write(repo.checkout, "entry/inside.txt", "task directory\n")
    write(repo.remote, "entry", "remote file\n")
    commit(repo.remote)
    plan = prepare(env)
    assert plan["state"] == "CONFLICTS"
    item = plan["repositories"][0]
    assert item["has_conflicts"] is True
    record = stored_plan(env)["repositories"][0]
    assert record["has_conflicts"] is True
    assert record["conflict_messages"]
    assert any(
        "CONFLICT" in message["type"] or "file/directory" in message["message"]
        for message in record["conflict_messages"]
    )
    assert git.unresolved({"has_conflicts": True, "conflicts": {}, "resolved": []}) is True
    with pytest.raises(git.UpdateError):
        apply_plan(env, plan)
    assert (repo.checkout / "entry/inside.txt").read_text() == "task directory\n"


def test_delete_rename_and_executable_mode_only_changes(env):
    repo = env.add_repo(
        files={"del.txt": "delete me\n", "old.txt": "rename body\n", "tool.sh": "echo hi\n"},
    )
    (repo.checkout / "del.txt").unlink()
    (repo.checkout / "old.txt").rename(repo.checkout / "new.txt")
    git.git(repo.checkout, "update-index", "--chmod=+x", "--", "tool.sh")
    write(repo.remote, "remote.txt", "remote\n")
    target = commit(repo.remote)
    plan = prepare(env)
    assert plan["state"] == "READY"
    record = stored_plan(env)["repositories"][0]
    entries = git.entries(repo.checkout, record["result_tree"])
    assert "del.txt" not in entries and "old.txt" not in entries
    assert entries["new.txt"]["oid"] == git.entries(repo.checkout, record["task_commit"])["new.txt"]["oid"]
    assert entries["tool.sh"]["mode"] == "100755"
    applied = apply_plan(env, plan)
    assert applied["state"] == "APPLIED"
    assert not (repo.checkout / "del.txt").exists() and not (repo.checkout / "old.txt").exists()
    assert (repo.checkout / "new.txt").read_text() == "rename body\n"
    assert (repo.checkout / "remote.txt").read_text() == "remote\n"
    assert git.git(repo.checkout, "rev-parse", "HEAD") == target


def test_fully_absorbed_output_is_flagged_without_empty_commit(env):
    repo = env.add_repo(files={"shared.txt": "base\n"})
    write(repo.checkout, "shared.txt", "same task change\n")
    write(repo.remote, "shared.txt", "same task change\n")
    target = commit(repo.remote)
    plan = prepare(env)
    assert plan["state"] == "READY"
    item = plan["repositories"][0]
    assert item["absorbed"] is True and item["has_output"] is True
    assert item["files"] == []
    assert plan["absorbed"] is True
    record = stored_plan(env)["repositories"][0]
    assert record["absorbed"] is True
    assert record["result_tree"] == git.git(repo.checkout, "rev-parse", f"{target}^{{tree}}")
    applied = apply_plan(env, plan)
    assert applied["state"] == "APPLIED"
    saved = stored_plan(env)
    assert saved["repositories"][0]["candidate"] == target
    assert git.git(repo.checkout, "rev-parse", "HEAD") == target
    assert git.git(repo.checkout, "status", "--porcelain") == ""
    assert saved["repositories"][0]["result_tree"] == git.git(repo.checkout, "rev-parse", f"{target}^{{tree}}")


def test_negative_refusals_source_compare_target_advance_and_multi_repo_restore(env, monkeypatch, tmp_path):
    repo = env.add_repo()
    write(repo.checkout, "task.txt", "task\n")
    write(repo.remote, "remote.txt", "remote\n")
    commit(repo.remote)
    plan = prepare(env)
    # Source changed after preview.
    write(repo.checkout, "later.txt", "later\n")
    with pytest.raises(git.UpdateError, match="预览后发生变化"):
        apply_plan(env, plan)
    (repo.checkout / "later.txt").unlink()

    # Target advanced before install.
    write(repo.remote, "advanced.txt", "advanced\n")
    commit(repo.remote)
    with pytest.raises(git.UpdateError, match="全部仓库已恢复"):
        apply_plan(env, plan)
    assert not (repo.checkout / "remote.txt").exists()
    assert not (repo.checkout / "advanced.txt").exists()
    assert (repo.checkout / "task.txt").read_text() == "task\n"
    assert git.git(repo.checkout, "rev-parse", "HEAD") == repo.sha

    # Second repository install failure compensates both repositories.
    other = env.add_repo("web", "release")
    write(repo.checkout, "task.txt", "task\n")
    write(other.checkout, "web-task.txt", "web task\n")
    write(repo.remote, "remote2.txt", "remote2\n")
    write(other.remote, "web-remote.txt", "web remote\n")
    commit(repo.remote)
    commit(other.remote)
    plan = prepare(env)
    original_install, calls = git.install, []

    def fail_second(*args, **kwargs):
        calls.append(1)
        if len(calls) == 2:
            raise OSError("simulated second repository failure")
        return original_install(*args, **kwargs)

    monkeypatch.setattr(git, "install", fail_second)
    with pytest.raises(git.UpdateError, match="全部仓库已恢复"):
        apply_plan(env, plan)
    assert len(calls) == 2
    for checkout, repo_sha, kept, absent in (
        (repo.checkout, repo.sha, "task.txt", "remote2.txt"),
        (other.checkout, other.sha, "web-task.txt", "web-remote.txt"),
    ):
        assert git.git(checkout, "rev-parse", "HEAD") == repo_sha
        assert (checkout / kept).exists()
        assert not (checkout / absent).exists()

    # Untrusted local merge driver is rejected before merge-tree executes.
    git.git(repo.checkout, "config", "merge.evil.driver", "touch hacked && false")
    write(repo.checkout, ".gitattributes", "base.txt merge=evil\n")
    with pytest.raises(git.UpdateError) as driver_error:
        prepare(env)
    assert driver_error.value.code == "UNSUPPORTED_REPOSITORY"
    assert not (repo.checkout / "hacked").exists()
    git.git(repo.checkout, "config", "--unset-all", "merge.evil.driver")
    (repo.checkout / ".gitattributes").unlink()

    # No common ancestor is rejected.
    broken = env.add_repo("orphan", "main")
    git.git(broken.remote, "checkout", "--orphan", "other")
    git.git(broken.remote, "rm", "-rf", ".")
    write(broken.remote, "unrelated.txt", "unrelated\n")
    commit(broken.remote)
    git.git(broken.remote, "branch", "-M", "main")
    write(broken.checkout, "task-orphan.txt", "task\n")
    with pytest.raises(git.UpdateError) as exc_info:
        prepare(env)
    assert exc_info.value.code == "NO_COMMON_BASE"


def test_rewritten_or_diverged_target_baseline_is_rejected(env, tmp_path):
    remote = tmp_path / "remote-diverged"
    remote.mkdir()
    git.git(remote, "init", "-b", "main")
    git.git(remote, "config", "core.autocrlf", "false")
    write(remote, "a.txt", "old\n")
    git.git(remote, "add", "-A")
    git.git(remote, "commit", "-m", "older")
    older = git.git(remote, "rev-parse", "HEAD")
    write(remote, "base.txt", "base\n")
    git.git(remote, "add", "-A")
    git.git(remote, "commit", "-m", "baseline")
    baseline = git.git(remote, "rev-parse", "HEAD")
    checkout = env.root / "diverged"
    git.git(env.root, "clone", "--no-hardlinks", "-c", "core.autocrlf=false", str(remote), str(checkout))
    env.db.add(
        TaskRepository(
            id=str(uuid4()),
            task_id=env.task.id,
            repo_url=str(remote),
            repo_name="diverged",
            repo_slug="diverged",
            branch_name="main",
            base_commit_sha=baseline,
            rel_path="diverged",
            state=TaskRepositoryState.READY,
        )
    )
    env.db.commit()
    write(checkout, "task.txt", "task\n")
    git.git(remote, "reset", "--hard", older)
    write(remote, "rewritten.txt", "rewritten\n")
    git.git(remote, "add", "-A")
    git.git(remote, "commit", "-m", "rewritten")
    with pytest.raises(git.UpdateError) as error:
        prepare(env)
    assert error.value.code == "BASELINE_CHANGED"
    assert not (checkout / "rewritten.txt").exists()


def test_advancement_probe_batching_cache_and_timing_metrics(monkeypatch):
    advancement.start()

    class Rows:
        def __init__(self, rows):
            self.rows = rows

        def filter_by(self, **kwargs):
            return self

        def all(self):
            return self.rows

    class FakeDB:
        def __init__(self, tasks, rows):
            self.tasks = tasks
            self.rows = rows

        def get(self, model, ident):
            return self.tasks.get(ident)

        def query(self, model):
            return Rows(self.rows.get("all", []))

    monkeypatch.setattr(advancement, "_eligible", lambda task: True)
    calls = []

    def fake_targets(task, action, **data):
        calls.append(task.id)
        return {"r1": "target-1"} if task.id == "t1" else {"r2": "target-1"}

    monkeypatch.setattr(advancement.joint, "call", fake_targets)
    advancement._probe_cache.clear()
    advancement._probe_locks.clear()
    row1 = SimpleNamespace(id="r1", repo_url="https://Example.COM/org/repo.git/", branch_name="main", ref_type="BRANCH")
    row2 = SimpleNamespace(id="r2", repo_url="https://example.com/org/repo.git", branch_name="main", ref_type="BRANCH")
    task1 = SimpleNamespace(id="t1", workspace_id="w1", task_meta_json={})
    task2 = SimpleNamespace(id="t2", workspace_id="w1", task_meta_json={})
    db1 = FakeDB({"t1": task1}, {"all": [row1]})
    db2 = FakeDB({"t2": task2}, {"all": [row2]})
    assert advancement._probe(db1, "t1") == {"r1": "target-1"}
    assert advancement._probe(db2, "t2") == {"r2": "target-1"}
    assert calls == ["t1"]

    # Timing metadata and status separation: preview READY is not installed.
    advancement._statuses.clear()
    recorded = []
    monkeypatch.setattr(advancement.metrics, "record", lambda *args, **kwargs: recorded.append((args, kwargs)))
    monkeypatch.setattr(advancement.followup, "hold", lambda *args: None)
    task = SimpleNamespace(
        id="task-1",
        workspace_id="w1",
        creator_id="u1",
        baselined_at=None,
        status="ROUND_COMPLETED",
        session_generation=1,
        session_revision=0,
        task_meta_json={"joint": {"revision": 1, "matches": True}},
        execution_location="SERVER",
    )
    state = SimpleNamespace(sync_phase="READY")
    fake_db = FakeDB({"task-1": task}, {})
    fake_db.states = {"task-1": state}
    fake_db.get = lambda model, ident: task if model is Task else state
    fake_db.add = lambda obj: None
    monkeypatch.setattr(
        advancement.service,
        "repository_metadata",
        lambda db, t: [{"task_repository_id": "r1", "base_commit_sha": "old"}],
    )
    monkeypatch.setattr(advancement.joint, "call", lambda t, action, **data: {"status": "verified"})
    monkeypatch.setattr(advancement.updates, "idle", lambda db, t: None)
    preview = {
        "id": "op",
        "version": 1,
        "state": "READY",
        "absorbed": False,
        "repositories": [{"id": "r1", "target": "new"}],
    }
    monkeypatch.setattr(advancement.updates, "prepare", lambda *args, **kwargs: preview)
    applied = []

    def fake_apply(*args):
        applied.append(1)
        return {"state": "APPLIED"}

    monkeypatch.setattr(advancement.updates, "apply", fake_apply)
    advancement._adopt(fake_db, "task-1", {"r1": "new"}, discover_ms=12.5, queue_ms=3.25)
    assert applied == [1]
    metadata = recorded[-1][1]["metadata"]
    assert metadata["discover_ms"] == 12.5 and metadata["queue_ms"] == 3.25
    assert isinstance(metadata["adopt_ms"], (int, float)) and metadata["adopt_ms"] >= 0
    assert advancement.status("task-1")["state"] == "installed"

    monkeypatch.setattr(advancement.updates, "apply", lambda *args: {"state": "READY"})
    advancement._adopt(fake_db, "task-1", {"r1": "new"}, discover_ms=1.0, queue_ms=2.0)
    assert advancement.status("task-1")["state"] == "receivable"
    assert advancement.status("task-1")["installed"] is False
    assert advancement.MAX_CONCURRENT_ADOPTIONS == 1


@pytest.mark.asyncio
async def test_advancement_wake_runs_immediately_and_throttles_shortly(monkeypatch):
    advancement.start()
    calls = []

    async def fake_observe():
        calls.append(1)

    monkeypatch.setattr(advancement, "_observe", fake_observe)
    advancement._next = advancement.monotonic() + 15
    advancement.wake("new_target")
    pending = advancement._pending
    assert pending is not None
    await pending
    assert calls == [1]
    advancement.wake("duplicate")
    pending_duplicate = advancement._pending
    if pending_duplicate is not None:
        await pending_duplicate
    assert calls == [1]
    advancement._wake_next = 0.0
    advancement.wake("receive")
    await advancement._pending
    assert calls == [1, 1]

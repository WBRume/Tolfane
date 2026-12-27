"""Register under the workspace lock; materialize under the task bootstrap lock."""

import os

from sqlalchemy.orm import Session

from app.domains.auth.models.user import Workspace
from app.domains.task.models.task import Task, TaskStatus
from app.domains.task.models.task_repository import TaskRepositoryState
from app.domains.task.services import git_worktree_service as git
from app.domains.task.services.task_repository_details import (
    LEGACY_CHECKOUT_KEY,
    read_commit_info,
    save_commit_snapshot,
)
from app.domains.task.services.task_workspace import repositories
from app.workspace_node import client as workspace_host

from .first_turn import launching

REGISTRATION_KEY = "provision_worktrees"


def _align_workspace_baselines(workspace, profile, workspace_repos, task_repos) -> None:
    changed = {}
    for repo in task_repos:
        binding = workspace_repos.get(repo.rel_path)
        if binding is None or repo.base_commit_sha == binding.base_commit_sha:
            continue
        if (repo.repo_url, repo.branch_name, repo.ref_type or "BRANCH") == (
            binding.repo_url,
            binding.branch_name,
            binding.ref_type or "BRANCH",
        ):
            changed[repo.rel_path] = (binding, repo.base_commit_sha)
    if not changed:
        return
    if not profile:
        for binding, sha in changed.values():
            binding.base_commit_sha = sha
        return

    # A replayed task registration can predate another task's refresh. Read
    # the node's published workspace heads before writing the database record.
    heads = workspace_host.call(
        "workspace.baselines", profile=profile, workspace_path=workspace.project_path, workspace_id=workspace.id
    )
    for head in heads:
        if head["relative"] in changed:
            binding, _ = changed[head["relative"]]
            if (head["url"], head["ref"], head["ref_type"]) == (
                binding.repo_url,
                binding.branch_name,
                binding.ref_type or "BRANCH",
            ):
                binding.base_commit_sha = head["sha"]


def register_worktrees(db: Session, *, workspace_id: str, task_id: str) -> None:
    """Pin commits and persist ownership before releasing the workspace lock."""
    task = db.query(Task).filter_by(id=task_id, workspace_id=workspace_id).one()
    workspace = db.get(Workspace, workspace_id)
    if workspace is None:
        raise ValueError("Workspace not found")
    if task.status == TaskStatus.INITIALIZED:
        return  # Re-delivery after readiness was committed, before job success.
    if task.status != TaskStatus.PROVISIONING and not launching(task):
        raise ValueError("Task no longer provisioning")
    if (task.task_meta_json or {}).get(REGISTRATION_KEY):
        return  # Resume the original pinned commits, never fetch again.
    task_repos = repositories.get_task_repositories(db, task.id)
    existing = {row.repo_slug: row for row in workspace.repositories}
    profile = workspace_host.task_profile(task)
    entries = []
    if profile:
        specs = [
            {
                "relative": repo.rel_path,
                "url": repo.repo_url,
                "ref": repo.branch_name,
                "ref_type": repo.ref_type
                or (
                    "TAG"
                    if repo.repo_slug in existing
                    and existing[repo.repo_slug].ref_type == "TAG"
                    and existing[repo.repo_slug].branch_name == repo.branch_name
                    else "BRANCH"
                ),
            }
            for repo in task_repos
        ]
        if not specs and workspace.git_repo_url:
            specs.append({"url": workspace.git_repo_url})
        # Transport retries share a request UUID. A new job delivery needs a
        # fresh receipt, with task ownership and pinned SHAs held by the node.
        entries = workspace_host.task_call(
            task,
            "task.register",
            workspace_path=workspace.project_path,
            repositories=specs,
        )
        # Registration may overlap a confirmed first turn. Merge only into
        # the current metadata under the task lock after the remote operation.
        db.refresh(task, with_for_update=True)
        by_path = {entry["relative"]: entry for entry in entries}
        for repo in task_repos:
            entry = by_path[repo.rel_path]
            repo.base_commit_sha = entry["sha"]
            repo.ref_type = entry["ref_type"]
            entry["repository_id"] = repo.id
            save_commit_snapshot(task, repo.id, entry["commit"])
        if not task_repos and entries:
            entry = entries[0]
            details = {
                "branch_name": entry["ref"],
                "task_branch": git.task_branch_name(task.id),
                "base_commit_sha": entry["sha"],
                "base_commit": entry["commit"],
            }
            task.task_meta_json = {**task.task_meta_json, LEGACY_CHECKOUT_KEY: details}
    elif task_repos:
        bindings = repositories.build_task_worktree_bindings(db, workspace, task)
        git.create_task_worktrees(base_bindings=bindings, task_root=task.project_path, task_id=task.id, checkout=False)
        bases = {binding.repo_slug: binding.base_dir for binding in bindings}
        for repo in task_repos:
            path = os.path.join(task.project_path, repo.rel_path)
            sha = git.read_repo_head_sha(path)
            repo.base_commit_sha = sha
            save_commit_snapshot(task, repo.id, read_commit_info(path, sha))
            entries.append({"repository_id": repo.id, "base": bases[repo.repo_slug], "path": path, "sha": sha})
    else:
        details = {}
        git.create_task_worktree(
            repo_path=workspace.project_path,
            task_id=task.id,
            task_project_path=task.project_path,
            expected_git_repo_url=workspace.git_repo_url,
            checkout_details=details,
            checkout=False,
        )
        task.task_meta_json = {**(task.task_meta_json or {}), LEGACY_CHECKOUT_KEY: details}
        entries.append({"base": workspace.project_path, "path": task.project_path, "sha": details["base_commit_sha"]})
    if any(not entry["sha"] for entry in entries):
        raise ValueError("Registered worktree has no pinned commit")
    _align_workspace_baselines(workspace, profile, existing, task_repos)
    task.task_meta_json = {**(task.task_meta_json or {}), REGISTRATION_KEY: {"version": 1, "entries": entries}}
    db.commit()


def materialize_worktrees(db: Session, task: Task, checkpoint) -> bool:
    """Return false for legacy/direct callers without a staged registration."""
    receipt = (task.task_meta_json or {}).get(REGISTRATION_KEY)
    if not receipt:
        return False
    if receipt.get("files_ready"):
        return True
    if workspace_host.task_profile(task):
        checkpoint()
        workspace_host.task_call(task, "task.materialize")
    else:
        for entry in receipt["entries"]:
            checkpoint()
            git.checkout_registered_worktree(
                repo_path=entry["base"], task_path=entry["path"], task_id=task.id, sha=entry["sha"]
            )
    checkpoint()
    db.refresh(task, with_for_update=True)
    for repo in repositories.get_task_repositories(db, task.id):
        repo.state = TaskRepositoryState.READY
        repo.error_message = None
    task.task_meta_json = {**task.task_meta_json, REGISTRATION_KEY: {**receipt, "files_ready": True}}
    # Re-delivery must not reset files after skill materialization or snapshots.
    db.commit()
    return True

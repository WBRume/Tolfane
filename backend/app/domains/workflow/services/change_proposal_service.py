"""
Change proposal orchestration and local agent result persistence.
"""

from __future__ import annotations

import os
from datetime import datetime
from typing import Any

from sqlalchemy import func
from sqlalchemy.orm import Session, joinedload

from app.domains.asset.models.asset import AssetVersion
from app.domains.auth.models.user import User, Workspace, WorkspaceMember
from app.domains.task.models.task import Task
from app.domains.task.services import git_patch_service
from app.domains.workflow.models.task_change import (
    ChangeProposalFileType,
    ChangeProposalStatus,
    TaskChangeProposal,
    TaskChangeProposalFile,
    TaskChangeProposalRepo,
    TaskConflictReport,
    TaskVerificationRun,
    VerificationRunStatus,
)
from app.domains.workflow.services import change_artifact_service


class ChangeProposalError(ValueError):
    def __init__(self, message: str, *, status_code: int = 400):
        super().__init__(message)
        self.status_code = status_code


def _as_value(value: Any) -> str:
    return value.value if hasattr(value, "value") else str(value)


def _next_task_sequence(db: Session, task_id: str, column) -> int:
    current = db.query(func.max(column)).filter(TaskChangeProposal.task_id == task_id).scalar()
    return int(current or 0) + 1


def _normalize_file_type(value: str) -> ChangeProposalFileType:
    normalized = str(value or "").strip().lower()
    try:
        return ChangeProposalFileType(normalized)
    except ValueError:
        return ChangeProposalFileType.MODIFIED


def _normalize_datetime(value: datetime | None) -> datetime | None:
    return value if isinstance(value, datetime) else None


def _ensure_base_matches(proposal: TaskChangeProposal, base_commit_sha: str) -> None:
    expected = str(proposal.base_commit_sha or "").strip()
    actual = str(base_commit_sha or "").strip()
    if not actual:
        raise ChangeProposalError("base_commit_sha is required", status_code=422)
    if expected and actual != expected:
        raise ChangeProposalError(
            "Patch base commit does not match proposal base_commit_sha",
            status_code=409,
        )


def get_visible_task(db: Session, *, task_id: str, user_id: str) -> Task | None:
    return (
        db.query(Task)
        .join(WorkspaceMember, WorkspaceMember.workspace_id == Task.workspace_id)
        .filter(Task.id == task_id, WorkspaceMember.user_id == user_id)
        .first()
    )


def list_agent_tasks(
    db: Session,
    *,
    user_id: str,
    page: int = 1,
    page_size: int = 20,
) -> tuple[list[dict[str, Any]], int]:
    query = (
        db.query(Task)
        .join(WorkspaceMember, WorkspaceMember.workspace_id == Task.workspace_id)
        .filter(WorkspaceMember.user_id == user_id)
    )
    total = query.count()
    tasks = query.order_by(Task.created_at.desc()).offset((max(1, page) - 1) * page_size).limit(page_size).all()
    return [serialize_agent_task(db, task) for task in tasks], total


def serialize_agent_task(db: Session, task: Task) -> dict[str, Any]:
    latest = get_latest_task_proposal(db, task_id=task.id)
    return {
        "id": task.id,
        "workspace_id": task.workspace_id,
        "creator_id": task.creator_id,
        "name": task.name,
        "description": task.description,
        "git_repo_url": task.git_repo_url,
        "status": _as_value(task.status),
        "current_phase": task.current_phase,
        "error_message": task.error_message,
        "created_at": task.created_at,
        "updated_at": task.updated_at,
        "latest_change_proposal_id": latest.id if latest else None,
    }


def get_visible_proposal(
    db: Session,
    *,
    proposal_id: str,
    user_id: str,
) -> TaskChangeProposal | None:
    return (
        db.query(TaskChangeProposal)
        .options(joinedload(TaskChangeProposal.files))
        .join(WorkspaceMember, WorkspaceMember.workspace_id == TaskChangeProposal.workspace_id)
        .filter(TaskChangeProposal.id == proposal_id, WorkspaceMember.user_id == user_id)
        .first()
    )


def get_latest_task_proposal(db: Session, *, task_id: str) -> TaskChangeProposal | None:
    return (
        db.query(TaskChangeProposal)
        .filter(TaskChangeProposal.task_id == task_id)
        .order_by(TaskChangeProposal.patch_set_no.desc(), TaskChangeProposal.created_at.desc())
        .first()
    )


def list_proposal_files(db: Session, *, proposal_id: str) -> list[TaskChangeProposalFile]:
    return (
        db.query(TaskChangeProposalFile)
        .filter(TaskChangeProposalFile.proposal_id == proposal_id)
        .order_by(TaskChangeProposalFile.file_path.asc())
        .all()
    )


def create_change_proposal(
    db: Session,
    *,
    task: Task,
    workspace: Workspace | None,
    creator_id: str,
    summary: str | None = None,
    risk_notes: str | None = None,
) -> TaskChangeProposal:
    from app.domains.local_resource.service import require_operation
    from app.domains.workspace_collaboration.service import CollaborationError, assert_mutation_allowed

    try:
        assert_mutation_allowed(db, task.id)
    except CollaborationError as exc:
        raise ChangeProposalError(str(exc), status_code=exc.status_code) from exc

    require_operation(db, task, creator_id, "generate_patch")
    try:
        snapshots = git_patch_service.generate_task_repo_patch_snapshots(task, workspace, db=db)
        primary = snapshots[0]
        proposal_no = _next_task_sequence(db, task.id, TaskChangeProposal.proposal_no)
        patch_set_no = _next_task_sequence(db, task.id, TaskChangeProposal.patch_set_no)
        proposal = TaskChangeProposal(
            task_id=task.id,
            workspace_id=task.workspace_id,
            proposal_no=proposal_no,
            patch_set_no=patch_set_no,
            status=ChangeProposalStatus.GENERATED,
            base_repo_url=primary.repo_url,
            base_branch=primary.base_branch,
            base_commit_sha=primary.base_commit_sha,
            cloud_task_branch=primary.cloud_task_branch,
            cloud_head_sha=primary.cloud_head_sha,
            changed_files_count=sum(item.changed_files_count for item in snapshots),
            insertions=sum(item.insertions for item in snapshots),
            deletions=sum(item.deletions for item in snapshots),
            summary=(summary or "").strip() or f"Change proposal #{proposal_no}",
            risk_notes=(risk_notes or "").strip() or None,
        )
        db.add(proposal)
        db.flush()

        for snapshot in snapshots:
            repo_patch = TaskChangeProposalRepo(
                proposal_id=proposal.id,
                repository_id=snapshot.repository_id,
                repo_url=snapshot.repo_url,
                repo_name=snapshot.repo_name,
                repo_slug=snapshot.repo_slug,
                base_branch=snapshot.base_branch,
                base_commit_sha=snapshot.base_commit_sha,
                cloud_task_branch=snapshot.cloud_task_branch,
                cloud_head_sha=snapshot.cloud_head_sha,
                changed_files_count=snapshot.changed_files_count,
                insertions=snapshot.insertions,
                deletions=snapshot.deletions,
            )
            db.add(repo_patch)
            db.flush()

            patch_asset, patch_version = change_artifact_service.create_patch_asset(
                db,
                task,
                creator_id=creator_id,
                proposal_no=proposal_no,
                patch_set_no=patch_set_no,
                patch_text=snapshot.patch_text,
                repo_slug=(snapshot.repo_slug if snapshot.repo_slug != "repo" else None),
                metadata={
                    "proposal_id": proposal.id,
                    "repo_patch_id": repo_patch.id,
                    "repository_id": snapshot.repository_id,
                    "repo_slug": snapshot.repo_slug,
                    "base_branch": snapshot.base_branch,
                    "base_commit_sha": snapshot.base_commit_sha,
                    "cloud_task_branch": snapshot.cloud_task_branch,
                    "cloud_head_sha": snapshot.cloud_head_sha,
                    "changed_files_count": snapshot.changed_files_count,
                    "insertions": snapshot.insertions,
                    "deletions": snapshot.deletions,
                },
            )
            repo_patch.patch_asset_id = patch_asset.id
            repo_patch.patch_asset_version_id = patch_version.id

            if snapshot is primary:
                proposal.patch_asset_id = patch_asset.id
                proposal.patch_asset_version_id = patch_version.id

            for change in snapshot.files:
                db.add(
                    TaskChangeProposalFile(
                        proposal_id=proposal.id,
                        repository_id=snapshot.repository_id,
                        proposal_repo_id=repo_patch.id,
                        file_path=change.file_path,
                        old_path=change.old_path,
                        new_path=change.new_path,
                        change_type=_normalize_file_type(change.change_type),
                        insertions=int(change.insertions or 0),
                        deletions=int(change.deletions or 0),
                        diff_excerpt=change.diff_excerpt,
                        is_binary=bool(change.is_binary),
                    )
                )

        db.commit()
        db.refresh(proposal)
        return proposal
    except Exception:
        db.rollback()
        raise


def list_proposal_repo_patches(
    db: Session,
    *,
    proposal_id: str,
) -> list[TaskChangeProposalRepo]:
    return (
        db.query(TaskChangeProposalRepo)
        .filter(TaskChangeProposalRepo.proposal_id == proposal_id)
        .order_by(TaskChangeProposalRepo.created_at.asc())
        .all()
    )


def read_repo_patch_file(
    db: Session,
    repo_patch: TaskChangeProposalRepo,
) -> tuple[bytes, str]:
    version_id = str(repo_patch.patch_asset_version_id or "").strip()
    if not version_id:
        raise ChangeProposalError("Patch artifact is missing", status_code=404)
    version = db.query(AssetVersion).filter(AssetVersion.id == version_id).first()
    if not version:
        raise ChangeProposalError("Patch artifact version not found", status_code=404)
    abs_path = os.path.abspath(str(version.original_path or "").strip())
    if not abs_path or not os.path.isfile(abs_path):
        raise ChangeProposalError("Patch file not found", status_code=404)
    with open(abs_path, "rb") as handle:
        raw = handle.read()
    filename = os.path.basename(abs_path) or f"change-proposal-repo-{repo_patch.repo_slug}.patch"
    return raw, filename


def serialize_repo_patch(
    db: Session,
    repo_patch: TaskChangeProposalRepo,
    *,
    include_patch_text: bool = False,
) -> dict[str, Any]:
    payload: dict[str, Any] = {
        "id": repo_patch.id,
        "proposal_id": repo_patch.proposal_id,
        "repository_id": repo_patch.repository_id,
        "repo_url": repo_patch.repo_url,
        "repo_name": repo_patch.repo_name,
        "repo_slug": repo_patch.repo_slug,
        "base_branch": repo_patch.base_branch,
        "base_commit_sha": repo_patch.base_commit_sha,
        "cloud_task_branch": repo_patch.cloud_task_branch,
        "cloud_head_sha": repo_patch.cloud_head_sha,
        "changed_files_count": repo_patch.changed_files_count,
        "insertions": repo_patch.insertions,
        "deletions": repo_patch.deletions,
        "patch_asset_id": repo_patch.patch_asset_id,
        "patch_asset_version_id": repo_patch.patch_asset_version_id,
        "created_at": repo_patch.created_at,
    }
    if include_patch_text:
        raw, _filename = read_repo_patch_file(db, repo_patch)
        payload["patch_text"] = raw.decode("utf-8", errors="replace")
    return payload


def mark_patch_downloaded(db: Session, proposal: TaskChangeProposal) -> TaskChangeProposal:
    if proposal.status in {ChangeProposalStatus.DRAFT, ChangeProposalStatus.GENERATED}:
        proposal.status = ChangeProposalStatus.DOWNLOADED
        db.commit()
        db.refresh(proposal)
    return proposal


def read_patch_file(db: Session, proposal: TaskChangeProposal) -> tuple[bytes, str]:
    version_id = str(proposal.patch_asset_version_id or "").strip()
    if not version_id:
        raise ChangeProposalError("Patch artifact is missing", status_code=404)
    version = db.query(AssetVersion).filter(AssetVersion.id == version_id).first()
    if not version:
        raise ChangeProposalError("Patch artifact version not found", status_code=404)
    abs_path = os.path.abspath(str(version.original_path or "").strip())
    if not abs_path or not os.path.isfile(abs_path):
        raise ChangeProposalError("Patch file not found", status_code=404)
    with open(abs_path, "rb") as handle:
        raw = handle.read()
    filename = os.path.basename(abs_path) or f"change-proposal-{proposal.proposal_no}.patch"
    return raw, filename


def record_apply_result(
    db: Session,
    *,
    task: Task,
    user: User,
    proposal_id: str,
    status: str,
    base_commit_sha: str,
    local_head_sha: str | None = None,
    message: str | None = None,
) -> TaskChangeProposal:
    proposal = db.query(TaskChangeProposal).filter(TaskChangeProposal.id == proposal_id).first()
    if not proposal or proposal.task_id != task.id:
        raise ChangeProposalError("Change proposal not found", status_code=404)
    _ = user
    _ensure_base_matches(proposal, base_commit_sha)
    normalized = str(status or "").strip().lower()
    if normalized == "applied":
        proposal.status = ChangeProposalStatus.APPLIED
    elif normalized == "conflict":
        proposal.status = ChangeProposalStatus.CONFLICT
    elif normalized == "rejected":
        proposal.status = ChangeProposalStatus.REJECTED
    else:
        raise ChangeProposalError("Invalid apply result status", status_code=422)
    if message:
        proposal.risk_notes = "\n\n".join(part for part in [proposal.risk_notes, str(message).strip()] if part)
    _ = local_head_sha
    db.commit()
    db.refresh(proposal)
    return proposal


def create_verification_run(
    db: Session,
    *,
    task: Task,
    user: User,
    proposal_id: str,
    agent_id: str | None,
    machine_name: str | None,
    os_name: str | None,
    command: str | None,
    status: str,
    duration_ms: int | None,
    base_commit_sha: str,
    local_head_sha: str | None,
    log_excerpt: str | None,
    started_at: datetime | None,
    finished_at: datetime | None,
) -> TaskVerificationRun:
    proposal = db.query(TaskChangeProposal).filter(TaskChangeProposal.id == proposal_id).first()
    if not proposal or proposal.task_id != task.id:
        raise ChangeProposalError("Change proposal not found", status_code=404)
    _ensure_base_matches(proposal, base_commit_sha)
    try:
        normalized_status = VerificationRunStatus(str(status or "running").strip().lower())
    except ValueError as exc:
        raise ChangeProposalError("Invalid verification run status", status_code=422) from exc

    run = TaskVerificationRun(
        task_id=task.id,
        workspace_id=task.workspace_id,
        proposal_id=proposal.id,
        user_id=user.id,
        agent_id=(agent_id or "").strip() or None,
        machine_name=(machine_name or "").strip() or None,
        os_name=(os_name or "").strip() or None,
        command=(command or "").strip() or None,
        status=normalized_status,
        duration_ms=duration_ms,
        base_commit_sha=base_commit_sha,
        local_head_sha=(local_head_sha or "").strip() or None,
        log_excerpt=(log_excerpt or "").strip() or None,
        started_at=_normalize_datetime(started_at),
        finished_at=_normalize_datetime(finished_at),
    )
    db.add(run)
    if normalized_status == VerificationRunStatus.SUCCESS:
        proposal.status = ChangeProposalStatus.VERIFIED
    elif normalized_status == VerificationRunStatus.CONFLICT:
        proposal.status = ChangeProposalStatus.CONFLICT
    db.commit()
    db.refresh(run)
    return run


def attach_verification_log(
    db: Session,
    *,
    task: Task,
    run_id: str,
    user: User,
    file_name: str,
    file_content: bytes,
    log_excerpt: str | None = None,
) -> TaskVerificationRun:
    run = db.query(TaskVerificationRun).filter(TaskVerificationRun.id == run_id).first()
    if not run or run.task_id != task.id:
        raise ChangeProposalError("Verification run not found", status_code=404)
    asset, version, excerpt = change_artifact_service.create_verification_log_asset(
        db,
        task,
        creator_id=user.id,
        run_id=run.id,
        file_name=file_name,
        file_content=file_content,
        metadata={"proposal_id": run.proposal_id},
    )
    run.log_asset_id = asset.id
    run.log_asset_version_id = version.id
    run.log_excerpt = (log_excerpt or "").strip() or excerpt
    db.commit()
    db.refresh(run)
    return run


def create_conflict_report(
    db: Session,
    *,
    task: Task,
    user: User,
    proposal_id: str,
    agent_id: str | None,
    machine_name: str | None,
    base_commit_sha: str,
    local_head_sha: str | None,
    conflicted_files: Any,
    git_apply_stderr: str | None,
    conflict_excerpt: str | None,
    report_file_name: str | None = None,
    report_file_content: bytes | None = None,
) -> TaskConflictReport:
    proposal = db.query(TaskChangeProposal).filter(TaskChangeProposal.id == proposal_id).first()
    if not proposal or proposal.task_id != task.id:
        raise ChangeProposalError("Change proposal not found", status_code=404)
    _ensure_base_matches(proposal, base_commit_sha)

    report = TaskConflictReport(
        task_id=task.id,
        workspace_id=task.workspace_id,
        proposal_id=proposal.id,
        user_id=user.id,
        agent_id=(agent_id or "").strip() or None,
        machine_name=(machine_name or "").strip() or None,
        base_commit_sha=base_commit_sha,
        local_head_sha=(local_head_sha or "").strip() or None,
        conflicted_files_json=conflicted_files,
        git_apply_stderr=(git_apply_stderr or "").strip() or None,
        conflict_excerpt=(conflict_excerpt or "").strip() or None,
    )
    db.add(report)
    db.flush()

    if report_file_content:
        asset, version, excerpt = change_artifact_service.create_conflict_report_asset(
            db,
            task,
            creator_id=user.id,
            report_id=report.id,
            file_name=report_file_name or f"conflict-report-{report.id}.log",
            file_content=report_file_content,
            metadata={"proposal_id": proposal.id},
        )
        report.report_asset_id = asset.id
        report.report_asset_version_id = version.id
        if not report.conflict_excerpt:
            report.conflict_excerpt = excerpt
    elif not report.conflict_excerpt and report.git_apply_stderr:
        report.conflict_excerpt = report.git_apply_stderr[:12000]

    proposal.status = ChangeProposalStatus.CONFLICT
    db.commit()
    db.refresh(report)
    return report

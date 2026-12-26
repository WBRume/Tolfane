"""
API MOCK Project Service.
"""

from sqlalchemy.orm import Session

from app.domains.api_mock.models.api_mock import ApiMockProject
from app.domains.task.models.task import Task

from .utils import _ensure_temp_parent, _temp_workspace_path


def _task_in_workspace(db: Session, workspace_id: str, task_id: str) -> Task | None:
    return (
        db.query(Task)
        .filter(
            Task.workspace_id == workspace_id,
            Task.id == task_id,
        )
        .first()
    )


def get_project_by_task(db: Session, workspace_id: str, task_id: str) -> ApiMockProject | None:
    return (
        db.query(ApiMockProject)
        .filter(
            ApiMockProject.workspace_id == workspace_id,
            ApiMockProject.task_id == task_id,
        )
        .first()
    )


def get_project_by_id(db: Session, project_id: str) -> ApiMockProject | None:
    return db.query(ApiMockProject).filter(ApiMockProject.id == project_id).first()


def ensure_project(db: Session, workspace_id: str, task_id: str, creator_id: str) -> ApiMockProject:
    task = _task_in_workspace(db, workspace_id, task_id)
    if not task:
        raise ValueError("Task not found in workspace")

    project = get_project_by_task(db, workspace_id, task_id)
    if project:
        return project

    temp_path = _temp_workspace_path(workspace_id, task_id)
    _ensure_temp_parent(temp_path)

    project = ApiMockProject(
        workspace_id=workspace_id,
        task_id=task_id,
        creator_id=creator_id,
        proxy_enabled=False,
        proxy_base_url=task.git_repo_url,
        temp_workspace_path=temp_path,
    )
    db.add(project)
    db.commit()
    db.refresh(project)
    return project


def update_project_settings(
    db: Session,
    project: ApiMockProject,
    *,
    proxy_enabled: bool | None = None,
    proxy_base_url: str | None = None,
) -> ApiMockProject:
    if proxy_enabled is not None:
        project.proxy_enabled = bool(proxy_enabled)

    if proxy_base_url is not None:
        project.proxy_base_url = proxy_base_url.strip() or None

    db.commit()
    db.refresh(project)
    return project

"""Requirement 读侧：工作区列表（树/平铺/子级）与详情。

一次性声明列表卡片所需的全部关联加载（消除 N+1），排序键在内存比较。
"""

from __future__ import annotations

from datetime import datetime
from typing import Any

from sqlalchemy import func, or_, select
from sqlalchemy.orm import Session, aliased, selectinload

from app.domains.task.models.task import Task
from app.domains.workspace_asset.models.workspace_asset import (
    Requirement,
    TaskRequirement,
)
from app.domains.workspace_asset.schemas.workspace_asset import (
    RequirementDetailResponse,
    RequirementOptionsResponse,
    WorkspaceAssetsRequirementsResponse,
)
from app.domains.workspace_asset.services.common.primitives import (
    collection_state,
    enum_value,
    make_connection,
)
from app.domains.workspace_asset.services.requirements.delivery import (
    OPEN_STATUSES,
    READY_STATUSES,
    activity_times,
    matches_work_scope,
)
from app.domains.workspace_asset.services.requirements.presenters import (
    requirement_audit_response,
    requirement_linked_task,
    requirement_summary,
    requirement_task_links,
)

_REQUIREMENT_SORT_FIELDS = {
    "created_at",
    "updated_at",
    "title",
    "status",
    "priority",
    "child_count",
    "related_task_count",
}


def list_requirement_options(
    db: Session,
    workspace_id: str,
    *,
    q: str | None = None,
    ids: list[str] | None = None,
    page: int = 1,
    page_size: int = 40,
    scope: str = "all",
    parent_id: str | None = None,
) -> RequirementOptionsResponse:
    """SQL-paged picker: no bodies, evidence, child trees or audit collections."""
    query = db.query(Requirement).filter(Requirement.workspace_id == workspace_id)
    if scope == "roots":
        query = query.filter(Requirement.parent_requirement_id.is_(None))
    elif scope == "children":
        query = query.filter(Requirement.parent_requirement_id == parent_id) if parent_id else query.filter(False)
    if ids is not None:
        query = query.filter(Requirement.id.in_(ids))
    search = str(q or "").strip()
    if search:
        query = query.filter(
            or_(
                Requirement.id.ilike(f"%{search}%"),
                Requirement.title.ilike(f"%{search}%"),
                Requirement.source_ref.ilike(f"%{search}%"),
            )
        )
    total = query.count()
    parent = aliased(Requirement)
    child = aliased(Requirement)
    child_count = (
        select(func.count(child.id))
        .where(
            child.parent_requirement_id == Requirement.id,
            child.workspace_id == workspace_id,
        )
        .correlate(Requirement)
        .scalar_subquery()
    )
    items = (
        query.outerjoin(parent, Requirement.parent_requirement_id == parent.id)
        .with_entities(
            Requirement.id,
            Requirement.title,
            Requirement.status,
            Requirement.source_ref,
            Requirement.parent_requirement_id,
            parent.title.label("parent_title"),
            child_count.label("child_count"),
        )
        .order_by(Requirement.updated_at.desc(), Requirement.id.asc())
        .offset((page - 1) * page_size)
        .limit(page_size)
        .all()
    )
    return RequirementOptionsResponse(
        items=[
            {
                "id": item.id,
                "title": item.title,
                "status": enum_value(item.status),
                "source_ref": item.source_ref,
                "parent_requirement_id": item.parent_requirement_id,
                "parent_title": item.parent_title,
                "child_count": item.child_count,
                "can_link_task": item.child_count == 0,
            }
            for item in items
        ],
        total=total,
        page=page,
        page_size=page_size,
    )


def requirement_load_options() -> tuple[Any, ...]:
    return (
        selectinload(Requirement.owner),
        selectinload(Requirement.reviewer),
        selectinload(Requirement.acceptor),
        selectinload(Requirement.predecessor),
        selectinload(Requirement.child_requirements).selectinload(Requirement.reviewer),
        selectinload(Requirement.child_requirements).selectinload(Requirement.acceptor),
        selectinload(Requirement.child_requirements).selectinload(Requirement.predecessor),
        selectinload(Requirement.child_requirements).selectinload(Requirement.owner),
        selectinload(Requirement.parent_requirement),
        selectinload(Requirement.child_requirements),
        selectinload(Requirement.child_requirements).selectinload(Requirement.task_links),
        selectinload(Requirement.child_requirements)
        .selectinload(Requirement.task_links)
        .selectinload(TaskRequirement.task)
        .selectinload(Task.requirement_links),
        selectinload(Requirement.child_requirements)
        .selectinload(Requirement.task_links)
        .selectinload(TaskRequirement.task)
        .selectinload(Task.evidence_items),
        selectinload(Requirement.child_requirements)
        .selectinload(Requirement.task_links)
        .selectinload(TaskRequirement.task)
        .selectinload(Task.human_reviews),
        selectinload(Requirement.child_requirements)
        .selectinload(Requirement.task_links)
        .selectinload(TaskRequirement.task)
        .selectinload(Task.human_deltas),
        selectinload(Requirement.child_requirements).selectinload(Requirement.evidence_items),
        selectinload(Requirement.child_requirements).selectinload(Requirement.audit_logs),
        selectinload(Requirement.task_links).selectinload(TaskRequirement.task).selectinload(Task.requirement_links),
        selectinload(Requirement.task_links).selectinload(TaskRequirement.task).selectinload(Task.evidence_items),
        selectinload(Requirement.task_links).selectinload(TaskRequirement.task).selectinload(Task.human_reviews),
        selectinload(Requirement.task_links).selectinload(TaskRequirement.task).selectinload(Task.human_deltas),
        selectinload(Requirement.task_links).selectinload(TaskRequirement.task).selectinload(Task.creator),
        selectinload(Requirement.child_requirements)
        .selectinload(Requirement.task_links)
        .selectinload(TaskRequirement.task)
        .selectinload(Task.creator),
        selectinload(Requirement.evidence_items),
        selectinload(Requirement.audit_logs),
    )


def _requirement_sort_key(requirement: Requirement, sort_by: str) -> Any:
    if sort_by == "title":
        return (requirement.title or "").lower()
    if sort_by == "status":
        return enum_value(requirement.status)
    if sort_by == "priority":
        return requirement.priority or ""
    if sort_by == "updated_at":
        return requirement.updated_at or requirement.created_at or datetime.min
    if sort_by == "child_count":
        return len(requirement.child_requirements or [])
    if sort_by == "related_task_count":
        return len(requirement_task_links(requirement))
    return requirement.created_at or datetime.min


def get_requirement(
    db: Session, workspace_id: str, requirement_id: str, *, for_update: bool = False
) -> Requirement | None:
    query = (
        db.query(Requirement)
        .options(*requirement_load_options())
        .filter(Requirement.workspace_id == workspace_id, Requirement.id == requirement_id)
    )
    if for_update:
        query = query.populate_existing().with_for_update()
    return query.first()


def list_requirements(
    db: Session,
    workspace_id: str,
    *,
    q: str | None = None,
    status: str | None = None,
    priority: str | None = None,
    source_kind: str | None = None,
    parent_id: str | None = None,
    scope: str = "tree",
    sort_by: str = "created_at",
    sort_order: str = "desc",
    page: int = 1,
    page_size: int = 50,
    work_scope: str = "all",
    actor_id: str = "",
) -> WorkspaceAssetsRequirementsResponse:
    scope_value = "flat" if work_scope != "all" else scope if scope in {"tree", "flat", "children"} else "tree"
    sort_value = sort_by if sort_by in _REQUIREMENT_SORT_FIELDS else "created_at"
    page_value = max(1, int(page or 1))
    page_size_value = max(1, min(200, int(page_size or 50)))

    query = db.query(Requirement).options(*requirement_load_options()).filter(Requirement.workspace_id == workspace_id)
    if scope_value == "tree":
        query = query.filter(Requirement.parent_requirement_id.is_(None))
    elif scope_value == "children":
        if parent_id:
            query = query.filter(Requirement.parent_requirement_id == parent_id)
        else:
            query = query.filter(Requirement.parent_requirement_id.isnot(None))
    elif parent_id:
        query = query.filter(Requirement.parent_requirement_id == parent_id)

    search = str(q or "").strip()
    if search:
        like = f"%{search}%"
        query = query.filter(
            or_(Requirement.title.ilike(like), Requirement.body.ilike(like), Requirement.source_ref.ilike(like))
        )
    if status:
        query = query.filter(Requirement.status == status)
    if priority:
        query = query.filter(Requirement.priority == priority)
    if source_kind:
        query = query.filter(Requirement.source_kind == source_kind)

    if work_scope != "all":
        query = query.filter(Requirement.status.in_(OPEN_STATUSES), ~Requirement.child_requirements.any())
        if work_scope == "mine":
            query = query.filter(Requirement.owner_id == actor_id)
        elif work_scope == "claimable":
            query = query.filter(Requirement.owner_id.is_(None), Requirement.status.in_(READY_STATUSES))
    requirements = query.all()
    starts = None
    if work_scope != "all":
        starts = _activity_times(db, workspace_id, requirements)
        requirements = [item for item in requirements if matches_work_scope(item, starts, work_scope, actor_id)]
    reverse = sort_order != "asc"
    requirements = sorted(requirements, key=lambda item: _requirement_sort_key(item, sort_value), reverse=reverse)
    total = len(requirements)
    offset = (page_value - 1) * page_size_value
    page_items = requirements[offset : offset + page_size_value]
    if starts is None:
        starts = _activity_times(db, workspace_id, page_items)
    return WorkspaceAssetsRequirementsResponse(
        workspace_id=workspace_id,
        items=[
            requirement_summary(item, include_linked_tasks=True, include_children=scope_value == "tree", starts=starts)
            for item in page_items
        ],
        total=total,
        page=page_value,
        page_size=page_size_value,
        scope=scope_value,
        state=collection_state(total, "Requirement source is not connected or has no records."),
        connection_status=[
            make_connection(
                "requirement_source",
                "Requirement source",
                "AVAILABLE" if total else "NOT_CONNECTED",
                "Workspace-level requirement records are available."
                if total
                else "Waiting for requirement source connection.",
            )
        ],
    )


def _activity_times(db: Session, workspace_id: str, requirements: list[Requirement]) -> dict[str, datetime]:
    return activity_times(
        db,
        workspace_id,
        (
            link.task_id
            for requirement in requirements
            for item in [requirement, *requirement.child_requirements]
            for link in item.task_links
        ),
    )


def get_requirement_detail(db: Session, workspace_id: str, requirement_id: str) -> RequirementDetailResponse | None:
    requirement = get_requirement(db, workspace_id, requirement_id)
    if not requirement:
        return None
    links = sorted(requirement.task_links or [], key=lambda item: item.created_at, reverse=True)
    logs = sorted(requirement.audit_logs or [], key=lambda item: item.created_at, reverse=True)
    starts = _activity_times(db, workspace_id, [requirement])
    return RequirementDetailResponse(
        requirement=requirement_summary(requirement, include_linked_tasks=True, include_children=True, starts=starts),
        linked_tasks=[requirement_linked_task(link) for link in links],
        children=[
            requirement_summary(child, include_linked_tasks=True, starts=starts)
            for child in sorted(
                requirement.child_requirements or [],
                key=lambda item: item.created_at or datetime.min,
                reverse=True,
            )
        ],
        audit_logs=[requirement_audit_response(log) for log in logs],
    )

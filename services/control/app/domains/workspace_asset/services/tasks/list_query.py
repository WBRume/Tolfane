from typing import Any

from sqlalchemy import and_, case, exists, func, or_, select
from sqlalchemy.orm import Session, raiseload

from app.domains.ai.models.ai_job import AiJob
from app.domains.asset.models.asset import Asset, AssetType
from app.domains.task.models.chat import ChatMessage, MessageRole
from app.domains.task.models.pre_input import TaskPreInput, TaskPreInputMention
from app.domains.task.models.task import PlanNode, Task, TaskFollower
from app.domains.workspace_asset.models.workspace_asset import (
    Clarification,
    Decision,
    Evidence,
    EvidenceSourceType,
    EvidenceStatus,
    HumanDelta,
    HumanReview,
    HumanReviewStatus,
    Requirement,
    TaskRequirement,
)
from app.domains.workspace_asset.schemas.workspace_asset import (
    TaskListSummaryStats,
    WorkspaceAssetsTasksResponse,
)
from app.domains.workspace_asset.services.common.primitives import enum_value
from app.domains.workspace_asset.services.tasks.presenters import task_summary


def _task_count_subqueries() -> dict[str, Any]:
    """requirement_count / evidence_count 的相关标量子查询，供 SQL 排序使用。"""
    requirement_count = (
        select(func.count(TaskRequirement.id))
        .where(TaskRequirement.task_id == Task.id)
        .correlate(Task)
        .scalar_subquery()
    )
    evidence_count = (
        select(func.count(Evidence.id)).where(Evidence.task_id == Task.id).correlate(Task).scalar_subquery()
    )
    return {"requirement_count": requirement_count, "evidence_count": evidence_count}


def _task_sort_expressions(sort_by: str) -> list[Any]:
    """排序白名单 -> SQL 表达式（与旧内存排序键等价）。"""
    count_sq = _task_count_subqueries()
    if sort_by == "name":
        return [func.lower(Task.name)]
    if sort_by == "status":
        return [Task.status]
    if sort_by == "current_phase":
        return [func.coalesce(Task.current_phase, "")]
    if sort_by == "updated_at":
        return [func.coalesce(Task.updated_at, Task.created_at)]
    if sort_by == "requirement_count":
        return [count_sq["requirement_count"]]
    if sort_by == "evidence_count":
        return [count_sq["evidence_count"]]
    return [Task.created_at]


def _requirement_title_exists(pattern: str):
    return exists().where(
        TaskRequirement.task_id == Task.id,
        TaskRequirement.requirement_id == Requirement.id,
        Requirement.title.ilike(pattern),
    )


def _load_page_items(db: Session, page_ids: list[str]) -> list[Task]:
    """Load page entities only; all relationship counts are aggregated in SQL."""
    loaded = db.query(Task).options(raiseload("*")).filter(Task.id.in_(page_ids)).all()
    by_id = {task.id: task for task in loaded}
    return [by_id[task_id] for task_id in page_ids if task_id in by_id]


def _page_related_counts(db: Session, page_ids: list[str]) -> dict[str, dict[str, int]]:
    models = {
        "requirement_count": TaskRequirement,
        "ai_run_count": AiJob,
        "human_review_count": HumanReview,
        "human_delta_count": HumanDelta,
        "decision_count": Decision,
        "clarification_count": Clarification,
    }
    counts = {
        task_id: dict.fromkeys([*models, "evidence_count", "confirmed_evidence_count", "human_confirmation_count"], 0)
        for task_id in page_ids
    }
    if not page_ids:
        return counts
    for key, model in models.items():
        for task_id, count in (
            db.query(model.task_id, func.count(model.id)).filter(model.task_id.in_(page_ids)).group_by(model.task_id)
        ):
            counts[task_id][key] = count
    confirmed = Evidence.status == EvidenceStatus.CONFIRMED
    human = and_(
        confirmed,
        Evidence.source_type == EvidenceSourceType.HUMAN_CONFIRMATION,
        Evidence.confirmed_by_id.isnot(None),
        Evidence.confirmed_by_id != "",
        Evidence.confirmed_at.isnot(None),
    )
    for task_id, total, confirmed_count, human_count in (
        db.query(
            Evidence.task_id,
            func.count(Evidence.id),
            func.sum(case((confirmed, 1), else_=0)),
            func.sum(case((human, 1), else_=0)),
        )
        .filter(Evidence.task_id.in_(page_ids))
        .group_by(Evidence.task_id)
    ):
        counts[task_id].update(
            evidence_count=total,
            confirmed_evidence_count=confirmed_count,
            human_confirmation_count=human_count,
        )
    return counts


def _page_asset_counts(
    db: Session,
    workspace_id: str,
    page_ids: list[str],
) -> tuple:
    """当前页任务的 spec / plan 资产与 plan 节点计数，2 条 GROUP BY 汇总。"""
    spec_counts: dict[str, int] = {}
    plan_asset_counts: dict[str, int] = {}
    plan_node_counts: dict[str, int] = {}
    if not page_ids:
        return spec_counts, plan_asset_counts, plan_node_counts

    asset_count_rows = (
        db.query(Asset.task_id, Asset.asset_type, func.count(Asset.id))
        .filter(
            Asset.workspace_id == workspace_id,
            Asset.task_id.in_(page_ids),
            Asset.asset_type.in_([AssetType.SPEC, AssetType.PLAN]),
        )
        .group_by(Asset.task_id, Asset.asset_type)
        .all()
    )
    for row_task_id, row_asset_type, row_count in asset_count_rows:
        type_value = enum_value(row_asset_type)
        if type_value == AssetType.SPEC.value:
            spec_counts[str(row_task_id)] = int(row_count)
        elif type_value == AssetType.PLAN.value:
            plan_asset_counts[str(row_task_id)] = int(row_count)

    plan_node_rows = (
        db.query(PlanNode.task_id, func.count(PlanNode.id))
        .filter(
            PlanNode.workspace_id == workspace_id,
            PlanNode.task_id.in_(page_ids),
        )
        .group_by(PlanNode.task_id)
        .all()
    )
    plan_node_counts = {str(row[0]): int(row[1]) for row in plan_node_rows}
    return spec_counts, plan_asset_counts, plan_node_counts


def list_tasks(
    db: Session,
    workspace_id: str,
    *,
    q: str | None = None,
    requirement_q: str | None = None,
    status: str | None = None,
    current_phase: str | None = None,
    relation: str | None = None,
    current_user_id: str | None = None,
    sort_by: str = "created_at",
    sort_order: str = "desc",
    page: int = 1,
    page_size: int = 50,
) -> WorkspaceAssetsTasksResponse:
    sort_value = (
        sort_by
        if sort_by
        in {
            "created_at",
            "updated_at",
            "name",
            "status",
            "current_phase",
            "requirement_count",
            "evidence_count",
        }
        else "created_at"
    )
    page_value = max(1, int(page or 1))
    page_size_value = max(1, min(200, int(page_size or 50)))

    # 过滤查询只负责筛 id；实体加载（selectinload）推迟到拿到分页 id 之后，
    # 避免为排序/分页把整个 workspace 的任务和关联全量拉进内存。
    query = db.query(Task).filter(Task.workspace_id == workspace_id)

    # 搜索用 EXISTS 子查询而非 outerjoin，避免关联行膨胀，也无需再去重。
    search = str(q or "").strip()
    if search:
        like = f"%{search}%"
        query = query.filter(
            or_(
                Task.name.ilike(like),
                Task.description.ilike(like),
                _requirement_title_exists(like),
            )
        )
    if requirement_q:
        req_like = f"%{str(requirement_q).strip()}%"
        query = query.filter(_requirement_title_exists(req_like))

    if status:
        query = query.filter(Task.status == status)
    if current_phase:
        query = query.filter(Task.current_phase == current_phase)

    normalized_relations = {value.strip().lower() for value in str(relation or "").split(",") if value.strip()}
    normalized_relations.discard("all")
    actor_id = str(current_user_id or "").strip()
    if normalized_relations and actor_id:
        relation_filters = []
        if "created_by_me" in normalized_relations:
            relation_filters.append(Task.creator_id == actor_id)
        if "messaged_by_me" in normalized_relations:
            relation_filters.append(
                exists().where(
                    ChatMessage.task_id == Task.id,
                    ChatMessage.workspace_id == workspace_id,
                    ChatMessage.creator_id == actor_id,
                    ChatMessage.role == MessageRole.USER,
                )
            )
        if "followed_by_me" in normalized_relations:
            relation_filters.append(
                exists().where(
                    TaskFollower.task_id == Task.id,
                    TaskFollower.workspace_id == workspace_id,
                    TaskFollower.user_id == actor_id,
                )
            )
        if "mentioned_me" in normalized_relations:
            relation_filters.append(
                exists().where(
                    TaskPreInput.task_id == Task.id,
                    TaskPreInput.workspace_id == workspace_id,
                    TaskPreInputMention.pre_input_id == TaskPreInput.id,
                    TaskPreInputMention.user_id == actor_id,
                )
            )
        if relation_filters:
            query = query.filter(or_(*relation_filters))

    # 排序与分页下推 SQL，只取当前页的任务 id。
    reverse = sort_order != "asc"
    order_by = [expr.desc() if reverse else expr.asc() for expr in _task_sort_expressions(sort_value)]
    order_by.append(Task.id.desc() if reverse else Task.id.asc())

    total = query.with_entities(func.count(Task.id)).scalar() or 0
    offset = (page_value - 1) * page_size_value
    page_ids = [
        row[0] for row in query.with_entities(Task.id).order_by(*order_by).offset(offset).limit(page_size_value).all()
    ]
    page_items = _load_page_items(db, page_ids) if page_ids else []

    # 汇总统计均为独立 count/EXISTS 查询，覆盖整个 workspace（不受列表过滤影响）。
    review_pending_count = (
        db.query(func.count(Task.id.distinct()))
        .join(HumanReview, Task.id == HumanReview.task_id)
        .filter(
            Task.workspace_id == workspace_id,
            HumanReview.status.in_(
                [
                    HumanReviewStatus.OPEN,
                    HumanReviewStatus.IN_REVIEW,
                    HumanReviewStatus.NEED_CLARIFICATION,
                    HumanReviewStatus.NEED_EVIDENCE,
                    HumanReviewStatus.REJECTED,
                    HumanReviewStatus.REOPENED,
                ]
            ),
        )
        .scalar()
        or 0
    )

    clarification_pending_count = (
        db.query(func.count(Task.id.distinct()))
        .join(Clarification, Task.id == Clarification.task_id)
        .filter(Task.workspace_id == workspace_id, Clarification.status.in_(["OPEN", "ANSWERED", "REJECTED"]))
        .scalar()
        or 0
    )

    human_delta_count = (
        db.query(func.count(Task.id.distinct()))
        .join(HumanDelta, Task.id == HumanDelta.task_id)
        .filter(Task.workspace_id == workspace_id)
        .scalar()
        or 0
    )

    # “待补证据”= 有需求关联但没有任何已确认证据的任务数；
    # 用 EXISTS / NOT EXISTS 下推 SQL，替代原来的全量加载 + Python 循环。
    evidence_missing_count = (
        db.query(func.count(Task.id))
        .filter(
            Task.workspace_id == workspace_id,
            exists().where(TaskRequirement.task_id == Task.id),
            ~exists().where(
                Evidence.task_id == Task.id,
                Evidence.status == EvidenceStatus.CONFIRMED,
            ),
        )
        .scalar()
        or 0
    )

    stats = TaskListSummaryStats(
        review_pending_count=review_pending_count,
        evidence_missing_count=evidence_missing_count,
        human_delta_count=human_delta_count,
        clarification_pending_count=clarification_pending_count,
    )

    following_ids = set()
    if current_user_id and page_ids:
        following_ids = {
            str(task_id)
            for (task_id,) in db.query(TaskFollower.task_id)
            .filter(
                TaskFollower.workspace_id == workspace_id,
                TaskFollower.user_id == str(current_user_id),
                TaskFollower.task_id.in_(page_ids),
            )
            .all()
        }

    spec_counts, plan_asset_counts, plan_node_counts = _page_asset_counts(db, workspace_id, page_ids)
    related_counts = _page_related_counts(db, page_ids)

    return WorkspaceAssetsTasksResponse(
        workspace_id=workspace_id,
        items=[
            task_summary(
                db,
                item,
                is_following=item.id in following_ids,
                counts={
                    **related_counts[item.id],
                    "spec_count": spec_counts.get(item.id, 0),
                    "plan_asset_count": plan_asset_counts.get(item.id, 0),
                    "plan_node_count": plan_node_counts.get(item.id, 0),
                },
            )
            for item in page_items
        ],
        total=total,
        page=page_value,
        page_size=page_size_value,
        stats=stats,
    )

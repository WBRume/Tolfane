"""Query task records and follower relationships without provisioning resources."""

from sqlalchemy import exists, or_
from sqlalchemy.orm import Session, joinedload, selectinload

from app.domains.task.models.chat import ChatMessage, MessageRole
from app.domains.task.models.pre_input import TaskPreInput, TaskPreInputMention
from app.domains.task.models.task import Task, TaskFollower, TaskStatus
from app.domains.workspace_asset.models.workspace_asset import TaskRequirement


def filtered_task_query(
    db: Session,
    workspace_id: str,
    status_filter: str | None = None,
    *,
    task_type: str | None = None,
    relation: str | None = None,
    current_user_id: str | None = None,
    requirement_id: str | None = None,
    independent: bool = False,
    following: bool = False,
    search: str | None = None,
):
    query = db.query(Task).filter(Task.workspace_id == workspace_id)

    linked = exists().where(
        TaskRequirement.task_id == Task.id,
        TaskRequirement.workspace_id == workspace_id,
    )
    if independent:
        query = query.filter(~linked)
    if requirement_id:
        query = query.filter(linked.where(TaskRequirement.requirement_id == requirement_id))
    if following:
        query = query.filter(
            exists().where(
                TaskFollower.task_id == Task.id,
                TaskFollower.workspace_id == workspace_id,
                TaskFollower.user_id == str(current_user_id or ""),
            )
        )

    visible = Task.status != TaskStatus.PROVISIONING
    if current_user_id:
        visible = or_(
            visible, (Task.creator_id == current_user_id) & Task.task_meta_json["early_session"].as_boolean().is_(True)
        )
    query = query.filter(visible)

    if status_filter:
        query = query.filter(Task.status == status_filter)

    if task_type:
        query = query.filter(Task.task_type == task_type)

    keyword = str(search or "").strip()
    if keyword:
        query = query.filter(
            or_(
                Task.name.icontains(keyword, autoescape=True),
                Task.id.icontains(keyword, autoescape=True),
            )
        )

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

    return query


def with_task_list_details(query):
    return query.options(
        joinedload(Task.creator),
        selectinload(Task.requirement_links).selectinload(TaskRequirement.requirement),
    )


def list_tasks(
    db: Session,
    workspace_id: str,
    status_filter: str | None = None,
    page: int = 1,
    page_size: int = 20,
    task_type: str | None = None,
    relation: str | None = None,
    current_user_id: str | None = None,
    requirement_id: str | None = None,
    independent: bool = False,
    following: bool = False,
    with_total: bool = True,
    limit: int | None = None,
    search: str | None = None,
) -> tuple[list[Task], int]:
    query = filtered_task_query(
        db,
        workspace_id,
        status_filter,
        task_type=task_type,
        relation=relation,
        current_user_id=current_user_id,
        requirement_id=requirement_id,
        independent=independent,
        following=following,
        search=search,
    )
    total = query.count() if with_total else 0
    fetch_limit = page_size if limit is None else limit
    items = (
        with_task_list_details(query)
        .order_by(Task.created_at.desc(), Task.id.desc())
        .offset((page - 1) * page_size)
        .limit(fetch_limit)
        .all()
    )
    return items, total


def list_following_task_ids(
    db: Session,
    workspace_id: str,
    user_id: str,
    task_ids: list[str] | None = None,
) -> set[str]:
    query = db.query(TaskFollower.task_id).filter(
        TaskFollower.workspace_id == workspace_id,
        TaskFollower.user_id == str(user_id),
    )
    if task_ids is not None:
        if not task_ids:
            return set()
        query = query.filter(TaskFollower.task_id.in_(task_ids))
    return {str(task_id) for (task_id,) in query.all()}


def get_task(db: Session, task_id: str, workspace_id: str) -> Task | None:
    return (
        db.query(Task)
        .options(
            joinedload(Task.creator),
            selectinload(Task.requirement_links).selectinload(TaskRequirement.requirement),
        )
        .filter(Task.id == task_id, Task.workspace_id == workspace_id)
        .first()
    )

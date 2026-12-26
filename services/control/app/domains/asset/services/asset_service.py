"""
资产检索服务
"""

from sqlalchemy.orm import Session

from app.domains.asset.models.asset import Asset, AssetType
from app.domains.task.models.task import Task, TaskStatus


def search_assets(
    db: Session,
    workspace_id: str,
    task_id: str | None = None,
    asset_type: str | None = None,
    keyword: str | None = None,
    creator_id: str | None = None,
    include_unfinished_task_spec: bool = False,
    page: int = 1,
    page_size: int = 20,
) -> tuple[list[Asset], int]:
    query = db.query(Asset).join(Task, Task.id == Asset.task_id).filter(Asset.workspace_id == workspace_id)

    if not include_unfinished_task_spec:
        query = query.filter(~((Asset.asset_type == AssetType.SPEC) & (Task.status != TaskStatus.COMPLETED)))

    if task_id:
        query = query.filter(Asset.task_id == task_id)
    if asset_type:
        try:
            normalized_type = asset_type if isinstance(asset_type, AssetType) else AssetType(asset_type)
        except ValueError:
            return [], 0
        query = query.filter(Asset.asset_type == normalized_type)
    if creator_id:
        query = query.filter(Asset.creator_id == creator_id)
    if keyword:
        query = query.filter(Asset.name.contains(keyword) | Asset.content_text.contains(keyword))

    total = query.count()
    items = query.order_by(Asset.created_at.desc()).offset((page - 1) * page_size).limit(page_size).all()
    return items, total


def get_asset_by_id(db: Session, workspace_id: str, asset_id: str) -> Asset | None:
    return db.query(Asset).filter(Asset.id == asset_id, Asset.workspace_id == workspace_id).first()


def get_task_asset_by_type(
    db: Session,
    *,
    task_id: str,
    asset_type: AssetType | str,
) -> Asset | None:
    normalized = asset_type if isinstance(asset_type, AssetType) else AssetType(asset_type)
    return (
        db.query(Asset)
        .filter(
            Asset.task_id == task_id,
            Asset.asset_type == normalized,
        )
        .order_by(Asset.created_at.asc())
        .first()
    )


def get_spec_asset_by_task(db: Session, task_id: str) -> Asset | None:
    """任务的 SPEC 文档资产（业务上每个任务只有一份 SPEC）。"""
    return get_task_asset_by_type(db, task_id=task_id, asset_type=AssetType.SPEC)


def get_diagnosis_doc_asset_by_task_and_name(db: Session, task_id: str, file_name: str) -> Asset | None:
    return (
        db.query(Asset)
        .filter(
            Asset.task_id == task_id,
            Asset.asset_type == AssetType.DIAGNOSIS_DOC,
            Asset.name == file_name,
        )
        .order_by(Asset.created_at.asc())
        .first()
    )

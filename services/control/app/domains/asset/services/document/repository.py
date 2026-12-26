"""资产文档版本的数据查询（document 子包的读侧仓储）。"""

from __future__ import annotations

from sqlalchemy.orm import Session

from app.domains.asset.models.asset import Asset, AssetVersion
from app.domains.task.models.task import Task


def list_asset_versions(db: Session, asset_id: str) -> list[AssetVersion]:
    return (
        db.query(AssetVersion)
        .filter(AssetVersion.asset_id == asset_id)
        .order_by(AssetVersion.version_no.desc(), AssetVersion.created_at.desc())
        .all()
    )


def get_asset_version(db: Session, asset_id: str, version_id: str) -> AssetVersion | None:
    return (
        db.query(AssetVersion)
        .filter(
            AssetVersion.asset_id == asset_id,
            AssetVersion.id == version_id,
        )
        .first()
    )


def next_version_no(db: Session, asset_id: str) -> int:
    """Allocate the next version while holding the asset lock."""
    latest = (
        db.query(AssetVersion.version_no)
        .filter(AssetVersion.asset_id == asset_id)
        .order_by(AssetVersion.version_no.desc())
        .with_for_update()
        .first()
    )
    return int(latest[0] if latest else 0) + 1


def task_for_asset(db: Session, asset: Asset) -> Task:
    task = db.query(Task).filter(Task.id == asset.task_id).first()
    if not task:
        raise ValueError(f"Task not found for asset {asset.id}")
    return task

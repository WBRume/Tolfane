"""Read-only collaboration snapshot lookup and version-tree page access."""

from sqlalchemy.orm import Session

from app.domains.task.models.task import Task

from . import manifest_store
from .driver import CollaborationError, check_task
from .models import CollaborationSnapshot


def snapshot_record(db: Session, task_id: str, snapshot_id: str) -> CollaborationSnapshot:
    row = db.query(CollaborationSnapshot).filter_by(task_id=task_id, id=snapshot_id).first()
    if not row:
        raise CollaborationError("SNAPSHOT_NOT_FOUND", "Collaboration snapshot not found", 404)
    return row


def get_snapshot(db: Session, task_id: str, snapshot_id: str) -> dict:
    return manifest_store.read_manifest(db, snapshot_record(db, task_id, snapshot_id))


def get_snapshot_tree(db: Session, task: Task, snapshot_id: str) -> dict:
    check_task(task)
    row = snapshot_record(db, task.id, snapshot_id)
    tree = manifest_store.snapshot_tree(db, row)
    header = {
        key: value
        for key, value in (row.manifest_json or {}).items()
        if key not in {"repositories", "checkout_delivery", "snapshot_id", "task_id"}
    }
    return {
        **tree,
        **header,
        "snapshot_id": row.id,
        "task_id": row.task_id,
        "repositories": tree["repositories"],
    }


def get_snapshot_page(
    db: Session, task: Task, snapshot_id: str, task_repository_id: str, page_index: int = 0, cursor: str | None = None
) -> dict:
    check_task(task)
    return manifest_store.snapshot_page(
        db, snapshot_record(db, task.id, snapshot_id), task_repository_id, page_index, cursor
    )

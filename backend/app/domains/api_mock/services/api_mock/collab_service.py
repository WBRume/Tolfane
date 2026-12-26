"""
API MOCK Collab Service.
"""

from typing import Any

from sqlalchemy.orm import Session

from app.domains.api_mock.models.api_mock import ApiMockCollabEvent, ApiMockCollabEventType, ApiMockProject

from .endpoint_service import get_endpoint


def list_collab_events(
    db: Session,
    project: ApiMockProject,
    *,
    limit: int = 100,
) -> list[ApiMockCollabEvent]:
    return (
        db.query(ApiMockCollabEvent)
        .filter(ApiMockCollabEvent.project_id == project.id)
        .order_by(ApiMockCollabEvent.created_at.desc())
        .limit(max(1, min(limit, 500)))
        .all()
    )


def create_collab_event(
    db: Session,
    project: ApiMockProject,
    *,
    user_id: str,
    event_type: ApiMockCollabEventType,
    endpoint_id: str | None,
    payload: dict[str, Any] | None,
) -> ApiMockCollabEvent:
    if endpoint_id:
        endpoint = get_endpoint(db, project, endpoint_id)
        if not endpoint:
            raise ValueError("Endpoint not found")

    event = ApiMockCollabEvent(
        project_id=project.id,
        endpoint_id=endpoint_id,
        user_id=user_id,
        event_type=event_type,
        payload_json=payload,
    )
    db.add(event)
    db.commit()
    db.refresh(event)
    return event

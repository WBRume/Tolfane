"""Platform user permissions and account directory."""

from typing import Literal

from fastapi import APIRouter, Depends, HTTPException, Query
from pydantic import BaseModel, ConfigDict
from sqlalchemy import func, select
from sqlalchemy.orm import Session, selectinload

from app.core.logging import audit_log
from app.core.transaction_lock import lock_write_transaction
from app.dependencies import get_db, require_admin
from app.domains.auth.models.user import User, Workspace
from app.domains.auth.schemas.auth import UserProfileResponse

router = APIRouter(prefix="/admin/users", tags=["Platform Users"])
UserFilter = Literal["all", "admin", "workspace_creator", "member"]


class PlatformPermissions(BaseModel):
    model_config = ConfigDict(extra="forbid")

    is_admin: bool | None = None
    can_create_workspace: bool | None = None


class PlatformUser(UserProfileResponse):
    owned_workspace_count: int


class UserSummary(BaseModel):
    total_users: int
    admin_count: int
    workspace_creator_count: int


class PlatformUsersPage(BaseModel):
    items: list[PlatformUser]
    total: int
    page: int
    page_size: int
    summary: UserSummary


def _accounts(db: Session):
    workspace_count = select(func.count(Workspace.id)).where(Workspace.owner_id == User.id).correlate(User)
    return db.query(User, workspace_count.scalar_subquery()).options(selectinload(User.oauth_identities))


def _serialize(user: User, workspace_count: int) -> PlatformUser:
    return PlatformUser(
        **UserProfileResponse.model_validate(user).model_dump(exclude={"bound_providers"}),
        bound_providers=sorted({identity.provider for identity in user.oauth_identities}),
        owned_workspace_count=workspace_count,
    )


@router.get("", response_model=PlatformUsersPage)
def list_users(
    keyword: str = Query("", max_length=255),
    filter: UserFilter = "all",
    page: int = Query(1, ge=1),
    page_size: int = Query(20, ge=1, le=100),
    current_user: User = Depends(require_admin),
    db: Session = Depends(get_db),
) -> PlatformUsersPage:
    conditions = []
    if term := keyword.strip():
        conditions.append(
            User.email.icontains(term, autoescape=True) | User.display_name.icontains(term, autoescape=True)
        )
    if filter == "admin":
        conditions.append(User.is_admin.is_(True))
    elif filter == "workspace_creator":
        conditions.append(User.can_create_workspace.is_(True))
    elif filter == "member":
        conditions.extend((User.is_admin.is_(False), User.can_create_workspace.is_(False)))

    total_users, admins, creators = db.query(
        func.count(User.id),
        func.count(User.id).filter(User.is_admin.is_(True)),
        func.count(User.id).filter(User.can_create_workspace.is_(True)),
    ).one()
    rows = (
        _accounts(db)
        .filter(*conditions)
        .order_by(User.created_at.desc(), User.id)
        .offset((page - 1) * page_size)
        .limit(page_size)
        .all()
    )
    return PlatformUsersPage(
        items=[_serialize(user, count) for user, count in rows],
        total=db.query(func.count(User.id)).filter(*conditions).scalar(),
        page=page,
        page_size=page_size,
        summary=UserSummary(total_users=total_users, admin_count=admins, workspace_creator_count=creators),
    )


@router.patch("/{user_id}/permissions", response_model=PlatformUser)
def update_permissions(
    user_id: str,
    data: PlatformPermissions,
    current_user: User = Depends(require_admin),
    db: Session = Depends(get_db),
) -> PlatformUser:
    changes = data.model_dump(exclude_none=True)
    if not changes:
        raise HTTPException(status_code=400, detail="请提供要修改的平台权限")

    lock_write_transaction(db, "platform-user-permissions")
    db.refresh(current_user)
    require_admin(current_user)
    entry = _accounts(db).filter(User.id == user_id).populate_existing().first()
    if entry is None:
        raise HTTPException(status_code=404, detail="用户不存在")
    user, workspace_count = entry
    if changes.get("is_admin") is False:
        if user.id == current_user.id:
            raise HTTPException(status_code=400, detail="不能撤销自己的平台管理员身份")
        if user.is_admin and db.query(User.id).filter(User.is_admin.is_(True)).count() <= 1:
            raise HTTPException(status_code=409, detail="必须保留至少一名平台管理员")

    before = {"is_admin": user.is_admin, "can_create_workspace": user.can_create_workspace}
    for field, value in changes.items():
        setattr(user, field, value)
    after = {**before, **changes}
    result = _serialize(user, workspace_count)
    db.commit()
    audit_log(
        action="update_user_platform_permissions",
        outcome="success",
        resource_type="user",
        resource_id=user_id,
        user_id=current_user.id,
        before=before,
        after=after,
    )
    return result

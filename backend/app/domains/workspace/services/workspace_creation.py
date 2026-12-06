"""Permission checks and path reservations for workspace provisioning."""

import datetime
import ntpath
import os
import posixpath
import re
from pathlib import Path, PurePath, PureWindowsPath

from sqlalchemy.orm import Session

from app.domains.auth.models.user import User, Workspace
from app.domains.system_config.services import system_config_service as configs
from app.domains.task.services.git_worktree_service import GitWorktreeError
from app.domains.workflow.models.provision_job import ProvisionJobStatus, ProvisionJobType, SddProvisionJob
from app.workspace_host import client as workspace_host

CREATION_LOCK = "workspace-creation"
_WINDOWS_DEVICES = {"con", "prn", "aux", "nul", *(f"{kind}{n}" for kind in ("com", "lpt") for n in range(1, 10))}
_BATCH_SIZE = 24
_MAX_SEQUENCE = 9999
_MAX_PATH_LENGTH = 500
_SUFFIX_LENGTH = len("-00000000-0000")


def can_user_create_workspace(db: Session, user: User) -> bool:
    return bool(user.is_admin) or (
        bool(user.can_create_workspace)
        and configs.get_config_str(db, configs.CONFIG_WORKSPACE_CREATE_POLICY) == "authorized_users"
    )


def require_workspace_creation_permission(db: Session, user: User) -> None:
    if not can_user_create_workspace(db, user):
        raise GitWorktreeError(
            "当前账号未获工作区创建权限",
            status_code=403,
            code="WORKSPACE_CREATE_FORBIDDEN",
        )


def slugify_workspace_dir_name(name: str, *, max_chars: int = 120) -> str:
    cleaned = re.sub(r'[\\/:*?"<>|\x00-\x1f]+', "-", name)
    slug = re.sub(r"-{2,}", "-", cleaned).strip("-. ")[:max_chars].rstrip("-. ") or "workspace"[:max_chars]
    if slug.split(".", 1)[0].lower() in _WINDOWS_DEVICES:
        slug = f"workspace-{slug}"[:max_chars].rstrip("-. ")
    # A filesystem name can have a smaller byte budget than its character budget.
    return slug.encode("utf-8")[:240].decode("utf-8", errors="ignore").rstrip("-. ")


def _workspace_base(db: Session, profile: dict | None) -> PurePath:
    if profile:
        return workspace_host.path_type(profile)(profile["data_root"], "workspaces")
    configured = configs.get_config_str(db, configs.CONFIG_WORKSPACE_ROOT_DIR)
    if not configured:
        raise GitWorktreeError(
            "请管理员先配置工作区根目录",
            status_code=400,
            code="WORKSPACE_ROOT_DIR_NOT_CONFIGURED",
        )
    try:
        base = Path(configured).expanduser().resolve() / configs.WORKSPACE_BASE_SEGMENT
    except (OSError, RuntimeError) as exc:
        raise GitWorktreeError(
            "工作区根目录不可用，请联系管理员", status_code=400, code="WORKSPACE_ROOT_DIR_INVALID"
        ) from exc
    if base.is_symlink() or (base.exists() and not base.is_dir()):
        raise GitWorktreeError("工作区根目录不可用，请联系管理员", status_code=400, code="WORKSPACE_ROOT_DIR_INVALID")
    return base


def _reservations(db: Session, current_job: SddProvisionJob | None):
    query = db.query(SddProvisionJob.id, SddProvisionJob.context_json, SddProvisionJob.created_at).filter(
        SddProvisionJob.job_type == ProvisionJobType.CREATE_WORKSPACE,
        SddProvisionJob.status.in_((ProvisionJobStatus.PENDING, ProvisionJobStatus.RUNNING)),
    )
    if current_job is not None:
        query = query.filter(SddProvisionJob.id != current_job.id)
    return query.all()


def _candidate_paths(base, profile, slug, occupied, *, duplicate: bool, preferred: str | None) -> str:
    day = datetime.date.today().strftime("%Y%m%d")
    path_module = ntpath if isinstance(base, PureWindowsPath) else posixpath
    path_type = type(base)
    occupied = {path_type(path_module.normpath(value)) for value in occupied if value}
    if any(base.is_relative_to(path) for path in occupied if path.is_absolute()):
        raise GitWorktreeError("工作区根目录已被其他工作区绑定", status_code=409, code="WORKSPACE_PATH_CONFLICT")

    def free(names: list[str]) -> str | None:
        paths = [base / name for name in names]
        candidates = [
            path
            for path in paths
            if not any(path.is_relative_to(other) or other.is_relative_to(path) for other in occupied)
        ]
        if not candidates:
            return None
        if profile:
            existing = set(
                workspace_host.call(
                    "workspace.existing_dirs", profile=profile, names=[path.name for path in candidates]
                )
            )
        else:
            existing = {path.name for path in candidates if os.path.lexists(path)}
        return next(
            (path.as_posix() if profile else str(path) for path in candidates if path.name not in existing), None
        )

    initial = [] if duplicate else [slug]
    if preferred:
        path = path_type(path_module.normpath(preferred))
        suffix = re.escape(slug) + r"-[0-9]{8}-[0-9]{1,4}"
        if path.parent == base and (path.name == slug or re.fullmatch(suffix, path.name)):
            initial.insert(0, path.name)
    for start in range(2, _MAX_SEQUENCE + 1, _BATCH_SIZE):
        names = [f"{slug}-{day}-{n}" for n in range(start, min(start + _BATCH_SIZE, _MAX_SEQUENCE + 1))]
        if start == 2:
            names = list(dict.fromkeys([*initial, *names]))
        if available := free(names):
            return available
    raise GitWorktreeError("没有可用的工作区目录", status_code=409, code="WORKSPACE_PATH_CONFLICT")


def plan_workspace_creation(
    db: Session,
    user: User,
    name: str,
    *,
    preflight: bool = False,
    job: SddProvisionJob | None = None,
) -> dict:
    require_workspace_creation_permission(db, user)
    name = name.strip()
    if not name:
        raise GitWorktreeError("请输入工作区名称", status_code=400, code="WORKSPACE_NAME_REQUIRED")
    profile = workspace_host.current_profile()
    base = _workspace_base(db, profile)
    workspace_rows = db.query(Workspace.id, Workspace.name, Workspace.project_path).all()
    other_jobs = _reservations(db, job)
    conflicts = [row for row in workspace_rows if row.name.strip().lower() == name.lower()]
    queued_conflict = any(
        str((item.context_json or {}).get("name") or "").strip().lower() == name.lower()
        and (job is None or (item.created_at, item.id) < (job.created_at, job.id))
        for item in other_jobs
    )
    duplicate = bool(conflicts) or queued_conflict
    blocked = duplicate and not configs.get_config_bool(db, configs.CONFIG_WORKSPACE_ALLOW_DUPLICATE_NAME)
    if blocked and not preflight:
        raise GitWorktreeError("已存在同名工作区", status_code=409, code="WORKSPACE_NAME_DUPLICATE")
    path = None
    path_auto_suffixed = False
    if not blocked and (not preflight or user.is_admin):
        room = _MAX_PATH_LENGTH - len(str(base)) - 1 - _SUFFIX_LENGTH
        if room < 1:
            raise GitWorktreeError("工作区根目录过长，请联系管理员", status_code=400, code="WORKSPACE_ROOT_DIR_INVALID")
        slug = slugify_workspace_dir_name(name, max_chars=min(room, 120))
        context = (job.context_json or {}) if job is not None else {}
        path = _candidate_paths(
            base,
            profile,
            slug,
            [
                *(row.project_path for row in workspace_rows),
                *((row.context_json or {}).get("project_path") for row in other_jobs),
            ],
            duplicate=duplicate,
            preferred=context.get("project_path") if context.get("auto_project_path") else None,
        )
        path_auto_suffixed = type(base)(path).name != slug
    response = {
        "workspace_root_configured": True,
        "name_conflict": duplicate,
        "name_blocked": blocked,
        "name_conflict_workspaces": [
            {"id": row.id, "name": row.name, **({"project_path": row.project_path} if user.is_admin else {})}
            for row in conflicts
        ],
        "resolved_project_path": path,
    }
    if user.is_admin:
        response["path_auto_suffixed"] = path_auto_suffixed
    return response

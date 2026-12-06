"""Remove server filesystem details at response and export boundaries."""

import json
import re
from typing import Any

_PATH_FIELDS = {
    "archive_path",
    "base_dir",
    "baseline_dir",
    "checkpoint_path",
    "data_root",
    "git_dir",
    "managed_workspace_base",
    "project_path",
    "resolved_project_path",
    "snapshot_path",
    "task_root",
    "temp_workspace_path",
    "workspace_path",
    "workspace_root_dir",
    "worktree_path",
}
_PUBLIC_VALUES = {"rel_path", "plan_doc_roots"}
_REPOSITORY_URL_FIELDS = {"git_repo_url", "repo_url"}
_LOCAL_PATH_FIELDS = {"local_worktree_path", "mapped_repo_root", "project_path", "task_root", "worktree_path"}
_ABSOLUTE = r"(?:[A-Za-z]:[\\/]|\\\\|//(?=[^/\s])|/(?!/))"
_LOCAL_REPOSITORY_URL = re.compile(rf"^\s*(?:file://|{_ABSOLUTE})", re.IGNORECASE)
_TEXT_PATHS = re.compile(
    r"(?P<url>(?:[a-z][a-z0-9+.-]*://|[\w.-]+@[\w.-]+:)[^\s<>]+)"
    rf"|(?P<quote>['\"\x60]){_ABSOLUTE}[^'\"\x60\r\n]+(?P=quote)"
    rf"|(?<![\w/\\]){_ABSOLUTE}[^\s'\"\x60<>),;\]]+",
    re.IGNORECASE,
)


def redact_server_text(value: str | None) -> str | None:
    if value is None:
        return None
    return _TEXT_PATHS.sub(
        lambda match: (
            match["url"] if match["url"] and not match["url"].lower().startswith("file://") else "<workspace>"
        ),
        value,
    )


def redact_repository_url(value: str | None) -> str | None:
    return "<workspace>" if value and _LOCAL_REPOSITORY_URL.match(value) else value


def redact_server_log(value: str) -> str:
    if value.lstrip().startswith(("{", "[")):
        try:
            payload = json.loads(value)
        except json.JSONDecodeError:
            pass
        else:
            return json.dumps(redact_server_paths(payload), ensure_ascii=False)
    return redact_server_text(value)


def redact_server_paths(value: Any, *, local_paths: bool = False) -> Any:
    if isinstance(value, dict):
        result = {}
        for key, item in value.items():
            if key in _PUBLIC_VALUES or (local_paths and key in _LOCAL_PATH_FIELDS):
                result[key] = item
            elif key in _REPOSITORY_URL_FIELDS and isinstance(item, str):
                result[key] = redact_repository_url(item)
            elif key == "url" and isinstance(item, str) and not item.lower().startswith("file://"):
                result[key] = item
            elif key not in _PATH_FIELDS:
                result[key] = redact_server_paths(item, local_paths=local_paths)
        return result
    if isinstance(value, (tuple, list)):
        return [redact_server_paths(item, local_paths=local_paths) for item in value]
    if isinstance(value, str) and not local_paths:
        return redact_server_text(value)
    return value

"""Local control-plane bookkeeping. Managed file access belongs to the node."""

import json
import os
import re
from pathlib import Path
from uuid import uuid4

from app.domains.task.services.git_worktree_service import GitWorktreeError


def segment(value: str) -> str:
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,159}", value) or value.endswith("."):
        raise GitWorktreeError("工作区资源标识无效。", status_code=400)
    return value


def inside(root: Path, value: str | Path, *, equal: bool = False) -> Path:
    path = Path(value)
    if (
        not path.is_absolute()
        or ".." in path.parts
        or not path.is_relative_to(root)
        or (path == root and not equal)
        or path.resolve() != path
    ):
        raise GitWorktreeError("路径超出工作区资源范围或经过符号链接。", status_code=400)
    return path


def read_json(path: Path, default=None):
    try:
        return json.loads(path.read_bytes())
    except FileNotFoundError:
        return default


def write_json(path: Path, value) -> None:
    temporary = path.with_name(f".{path.name}-{uuid4().hex}")
    try:
        with temporary.open("x", encoding="utf-8") as output:
            json.dump(value, output, ensure_ascii=True, separators=(",", ":"))
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
        if os.name != "nt":
            fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
    finally:
        temporary.unlink(missing_ok=True)

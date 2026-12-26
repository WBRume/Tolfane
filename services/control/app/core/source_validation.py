"""Validation of local imports and non-managed source inspection."""

import hashlib
import os
import posixpath
from collections import OrderedDict
from functools import lru_cache
from pathlib import Path
from threading import Lock
from urllib.parse import urlsplit, urlunsplit

from app.config import settings
from app.core.git_failures import SSH_HOST_KEY_MESSAGES, failure_code, redact, timeout_code
from app.core.subprocess_runner import ProcessTimeoutError, run_git
from app.domains.task.services.git_worktree_service import GitWorktreeError

LFS_ERROR = "当前创建工作区暂不支持包含 Git LFS 的仓库，请移除 LFS 依赖或改用非 LFS 仓库"
SUBMODULE_ERROR = "当前创建工作区暂不支持包含 Git 子模块的仓库，请移除子模块或改用不含子模块的仓库"
_blob_flags: OrderedDict[bytes, tuple[bool, bool]] = OrderedDict()
_blob_flags_lock = Lock()


def git_result(root: Path | str, *args: str, data: bytes | None = None, env=None):
    try:
        return run_git(
            list(args),
            cwd=str(root),
            decode_text=False,
            input_data=data,
            env_extra=env,
            timeout_seconds=settings.GIT_CLONE_TIMEOUT_SECONDS if args[0] == "clone" else None,
        )
    except ProcessTimeoutError as exc:
        raise GitWorktreeError(
            f"Git {'无进展超时' if exc.idle else '操作超时'}（{args[0]}，{exc.timeout_seconds:g} 秒）。",
            status_code=504,
            code=timeout_code(args[0], idle=exc.idle),
            timeout_seconds=exc.timeout_seconds,
        ) from exc
    except OSError as exc:
        code = "GIT_UNAVAILABLE" if isinstance(exc, FileNotFoundError) else failure_code(str(exc))
        raise GitWorktreeError(f"Git 无法执行（{args[0]}）。", status_code=500, code=code) from exc


def git_bytes(root: Path | str, *args: str, data: bytes | None = None, env=None) -> bytes:
    result = git_result(root, *args, data=data, env=env)
    if result.returncode:
        detail = result.stderr.decode("utf-8", "replace").strip()
        code = failure_code(detail)
        message = SSH_HOST_KEY_MESSAGES.get(code) or f"Git 操作失败 ({args[0]})：{redact(detail)[-900:]}"
        raise GitWorktreeError(message, code=code)
    return result.stdout


def git(root: Path | str, *args: str, env=None) -> str:
    return git_bytes(root, *args, env=env).decode("utf-8", "surrogateescape").strip()


def revision(root: Path | str, ref: str) -> str:
    return git(root, "rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}")


@lru_cache(maxsize=256)
def validate_commit(root: str, sha: str, *, guard_links: bool = False) -> None:
    """Check immutable objects before a Git checkout can run filters."""
    candidates = {}
    for row in git_bytes(root, "ls-tree", "-rlz", "--full-tree", sha).split(b"\0"):
        if not row:
            continue
        header, name = row.split(b"\t", 1)
        mode, _, oid, size = header.split()
        if mode == b"160000":
            raise GitWorktreeError(SUBMODULE_ERROR, status_code=422, code="GIT_SUBMODULE_UNSUPPORTED")
        basename = name.rsplit(b"/", 1)[-1]
        if basename == b".lfsconfig":
            raise GitWorktreeError(LFS_ERROR, status_code=422, code="GIT_LFS_UNSUPPORTED")
        if mode == b"120000":
            if guard_links:
                git_link_target = git_bytes(root, "cat-file", "blob", oid.decode())
                target = git_link_target.replace(b"\\", b"/")
                destination = posixpath.normpath(posixpath.join(posixpath.dirname(name), target))
                if (
                    target.startswith(b"/")
                    or b":" in target
                    or destination == b".."
                    or destination.startswith(b"../")
                    or b".git" in destination.lower().split(b"/")
                ):
                    raise GitWorktreeError(
                        "仓库包含指向任务目录外或 Git 控制目录的符号链接。",
                        status_code=422,
                        code="GIT_UNSAFE_SYMLINK",
                    )
            continue
        if basename == b".gitattributes" or (size.isdigit() and int(size) <= 1024):
            candidates[oid] = candidates.get(oid, False) or basename == b".gitattributes"

    _validate_blobs(root, candidates)


def _validate_blobs(root: str, candidates: dict[bytes, bool]) -> None:
    pending = []
    with _blob_flags_lock:
        for oid, attributes in candidates.items():
            if oid not in _blob_flags:
                pending.append(oid)
            else:
                _reject_blob(_blob_flags[oid], attributes)
                _blob_flags.move_to_end(oid)
    objects = pending
    for offset in range(0, len(objects), 256):
        query = b"\n".join(objects[offset : offset + 256]) + b"\n"
        output = git_bytes(root, "cat-file", "--batch", data=query)
        start = 0
        while start < len(output):
            end = output.index(b"\n", start)
            oid, kind, size = output[start:end].split()
            if kind != b"blob":
                raise GitWorktreeError("仓库对象无效。")
            next_start = end + 1 + int(size)
            content = output[end + 1 : next_start]
            start = next_start + 1
            flags = (
                content.startswith(
                    (b"version https://git-lfs.github.com/spec/v1", b"version https://hawser.github.com/spec/v1")
                ),
                any(
                    not line.lstrip().startswith(b"#") and b"filter=lfs" in line.split()[1:]
                    for line in content.splitlines()
                ),
            )
            with _blob_flags_lock:
                _blob_flags[oid] = flags
                _blob_flags.move_to_end(oid)
                if len(_blob_flags) > 65536:
                    _blob_flags.popitem(last=False)
            _reject_blob(flags, candidates[oid])


def _reject_blob(flags: tuple[bool, bool], attributes: bool) -> None:
    pointer, filter_lfs = flags
    if pointer or (attributes and filter_lfs):
        raise GitWorktreeError(LFS_ERROR, status_code=422, code="GIT_LFS_UNSUPPORTED")


def repo_key(url: str) -> str:
    if "://" in url:
        parts = urlsplit(url)
        userinfo, separator, host = parts.netloc.rpartition("@")
        netloc = userinfo + separator + host.lower()
        url = urlunsplit((parts.scheme.lower(), netloc, parts.path.rstrip("/"), parts.query, ""))
    elif Path(url).is_absolute():
        url = os.path.normcase(os.path.normpath(url))
    return hashlib.sha256(url.encode()).hexdigest()

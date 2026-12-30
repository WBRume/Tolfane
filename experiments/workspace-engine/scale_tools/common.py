"""Shared validation, hashing, git and parsing helpers for scale_tools."""

from __future__ import annotations

import hashlib
import os
import re
import subprocess
import time
from pathlib import Path
from typing import Iterable

ALLOWED_REF_PREFIX = "refs/heads/qa/path-a/"
ZERO_OID = "0" * 40

_REF_FORBIDDEN = ("~", "^", ":", "?", "*", "[", "\\", "@{", "//")
_PREFIX_FORBIDDEN = ':"?*[~^'


class GitError(RuntimeError):
    """Raised when a git invocation exits with a non-zero status."""

    def __init__(self, args: list[str], returncode: int, stderr: str, cwd: str | None = None):
        self.git_args = list(args)
        self.returncode = returncode
        self.stderr_text = stderr
        self.cwd = cwd
        msg = f"git command failed (rc={returncode}): git {' '.join(args)}"
        if stderr.strip():
            msg += f"\n{stderr.strip()}"
        super().__init__(msg)


def validate_qa_ref(ref: str) -> str:
    """Validate a QA ref and return it unchanged.

    Only refs under ``refs/heads/qa/path-a/`` are allowed.  ``..``, whitespace,
    control characters and characters git forbids in refnames are rejected.
    """
    if not isinstance(ref, str):
        raise ValueError("ref must be a string")
    if not ref.startswith(ALLOWED_REF_PREFIX):
        raise ValueError(f"ref must start with {ALLOWED_REF_PREFIX!r}: {ref!r}")
    if len(ref) == len(ALLOWED_REF_PREFIX):
        raise ValueError(f"ref needs a name after {ALLOWED_REF_PREFIX!r}: {ref!r}")
    if ".." in ref:
        raise ValueError(f"ref must not contain '..': {ref!r}")
    for ch in ref:
        if ch.isspace() or ord(ch) < 0x20 or ord(ch) == 0x7F:
            raise ValueError(f"ref must not contain whitespace or control characters: {ref!r}")
    for bad in _REF_FORBIDDEN:
        if bad in ref:
            raise ValueError(f"ref contains forbidden sequence {bad!r}: {ref!r}")
    if ref.endswith("/") or ref.endswith(".") or ref.endswith(".lock"):
        raise ValueError(f"ref has an invalid ending: {ref!r}")
    for comp in ref.split("/"):
        if not comp or comp.startswith(".") or comp.endswith(".lock") or comp == "@":
            raise ValueError(f"ref contains an invalid component {comp!r}: {ref!r}")
    return ref


def validate_rel_prefix(prefix: str) -> str:
    """Normalize and validate a repository-relative path prefix.

    Backslashes are converted to ``/``, empty and ``.`` components are dropped.
    Absolute paths, drive-letter paths, ``..``, ``.git`` and whitespace or
    control characters are rejected.
    """
    if not isinstance(prefix, str):
        raise ValueError("prefix must be a string")
    norm = prefix.replace("\\", "/")
    if not norm:
        raise ValueError("prefix must not be empty")
    if norm.startswith("/") or re.match(r"^[A-Za-z]:", norm):
        raise ValueError(f"prefix must be repository-relative: {prefix!r}")
    for ch in norm:
        if ch.isspace() or ord(ch) < 0x20 or ord(ch) == 0x7F:
            raise ValueError(f"prefix must not contain whitespace or control characters: {prefix!r}")
        if ch in _PREFIX_FORBIDDEN:
            raise ValueError(f"prefix contains forbidden character {ch!r}: {prefix!r}")
    parts: list[str] = []
    for part in norm.split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            raise ValueError(f"prefix must not contain '..': {prefix!r}")
        if part.lower() == ".git":
            raise ValueError(f"prefix must not contain '.git': {prefix!r}")
        parts.append(part)
    if not parts:
        raise ValueError(f"prefix has no usable path component: {prefix!r}")
    return "/".join(parts)


def run_git(
    bare: Path,
    args: list[str],
    *,
    git_bin: str = "git",
    input_bytes: bytes | None = None,
    env_extra: dict[str, str] | None = None,
    check: bool = True,
) -> subprocess.CompletedProcess[bytes]:
    """Run git inside ``bare`` and return the completed byte process."""
    cmd = [git_bin, *args]
    env = os.environ.copy()
    env.setdefault("GIT_TERMINAL_PROMPT", "0")
    if env_extra:
        env.update({str(k): str(v) for k, v in env_extra.items()})
    kwargs: dict = {
        "cwd": str(bare),
        "env": env,
        "capture_output": True,
    }
    if input_bytes is None:
        kwargs["stdin"] = subprocess.DEVNULL
    else:
        kwargs["input"] = input_bytes
    proc = subprocess.run(cmd, **kwargs)
    if check and proc.returncode != 0:
        stderr = proc.stderr.decode("utf-8", "replace")
        raise GitError(args, proc.returncode, stderr, cwd=str(bare))
    return proc


def run_fast_import(bare: Path, chunks: Iterable[bytes], *, git_bin: str = "git") -> None:
    """Stream a ``git fast-import --done`` command stream into ``bare``."""
    cmd = [git_bin, "fast-import", "--quiet", "--done"]
    env = os.environ.copy()
    env.setdefault("GIT_TERMINAL_PROMPT", "0")
    proc = subprocess.Popen(
        cmd,
        cwd=str(bare),
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None
    try:
        for chunk in chunks:
            if chunk:
                proc.stdin.write(chunk)
    except BrokenPipeError:
        pass
    try:
        out, err = proc.communicate()
    except BaseException:
        proc.kill()
        proc.wait()
        raise
    if proc.returncode != 0:
        raise GitError(
            ["fast-import", "--quiet", "--done"],
            proc.returncode,
            err.decode("utf-8", "replace"),
            cwd=str(bare),
        )


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        for block in iter(lambda: fh.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def utc_ms() -> int:
    return time.time_ns() // 1_000_000


def parse_diff_tree_z(raw: bytes) -> list[dict]:
    """Parse ``git diff-tree -r --no-commit-id --raw -z --no-renames`` output."""
    if not raw:
        return []
    tokens = raw.split(b"\0")
    if tokens and tokens[-1] == b"":
        tokens.pop()
    if len(tokens) % 2 != 0:
        raise ValueError("malformed diff-tree -z output: odd number of NUL-separated fields")
    changes: list[dict] = []
    for i in range(0, len(tokens), 2):
        meta = tokens[i]
        path_raw = tokens[i + 1]
        if not meta.startswith(b":"):
            raise ValueError(f"malformed diff-tree record: {meta!r}")
        fields = meta[1:].split(b" ")
        if len(fields) != 5:
            raise ValueError(f"malformed diff-tree metadata: {meta!r}")
        old_mode, new_mode, old_oid, new_oid, status = (
            fields[0].decode("ascii"),
            fields[1].decode("ascii"),
            fields[2].decode("ascii"),
            fields[3].decode("ascii"),
            fields[4].decode("ascii"),
        )
        changes.append(
            {
                "old_mode": old_mode,
                "new_mode": new_mode,
                "old_oid": old_oid,
                "new_oid": new_oid,
                "status": status,
                "path": path_raw.decode("utf-8", "surrogateescape"),
            }
        )
    return changes


def ls_tree_entries(bare: Path, rev: str, *, git_bin: str = "git") -> list[dict]:
    """Parse ``git ls-tree -r -l -z <rev>`` into dictionaries.

    Returns ``[{mode, kind, oid, size, path}]``; ``size`` is ``None`` when git
    reports ``-`` (for example for gitlink entries).
    """
    raw = run_git(bare, ["ls-tree", "-r", "-l", "-z", rev], git_bin=git_bin).stdout
    entries: list[dict] = []
    for record in raw.split(b"\0"):
        if not record:
            continue
        if b"\t" not in record:
            raise ValueError(f"malformed ls-tree record: {record!r}")
        head, path_raw = record.split(b"\t", 1)
        fields = head.decode("ascii", "strict").split()
        if len(fields) != 4:
            raise ValueError(f"malformed ls-tree metadata: {head!r}")
        mode, kind, oid, size_raw = fields
        size = None if size_raw == "-" else int(size_raw)
        entries.append(
            {
                "mode": mode,
                "kind": kind,
                "oid": oid,
                "size": size,
                "path": path_raw.decode("utf-8", "surrogateescape"),
            }
        )
    return entries

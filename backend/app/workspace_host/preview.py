"""Isolated working directories for node-owned attempts."""

import logging
import shutil
import time
from contextlib import nullcontext
from pathlib import Path

from app.config import settings
from app.domains.task.services.git_worktree_service import GitWorktreeError

from . import candidates, repo_generations
from .layout import inside, read_json, segment, write_json

logger = logging.getLogger(__name__)
RELAY_LOCK = "domain-tool-relay"


def _record(host, preview_id: str) -> tuple[Path, Path]:
    key = segment(preview_id)
    state = inside(host.layout.root / "state", host.layout.root / "state" / "previews")
    state.mkdir(exist_ok=True)
    directory = host.layout.scoped("previews", host.layout.root / "previews" / key)
    return inside(state, state / f"{key}.json"), directory


def prepare(host, workspace_path: str | None, preview_id: str, specs, pins, *, relay: bool = False) -> dict:
    record, directory = _record(host, preview_id)
    with host.layout.lock("preview", preview_id):
        if record.with_suffix(".released").exists():
            raise GitWorktreeError("预览作业已释放。", status_code=410)
        current = read_json(record)
        if current and current.get("ready"):
            return {"path": directory.as_posix()}
        if current:
            _discard(host, record, directory, current)
        if workspace_path is None and (specs or pins):
            raise GitWorktreeError("准备仓库视图需要工作区目录。", status_code=400)
        entries_context = (
            host._prepare_group(host.workspace(workspace_path), specs, checkout=False, pins=pins)
            if workspace_path is not None
            else nullcontext([])
        )
        with entries_context as entries:
            payload = {
                "expires": time.time() + 24 * 3600,
                "entries": entries,
                "relay": relay,
                "ready": False,
                "boot_id": repo_generations.boot_id(),
            }
            if host.pool:
                for entry in entries:
                    repo_generations.note_binding(host.layout, Path(entry["base"]))
            write_json(record, payload)
            try:
                directory.mkdir(exist_ok=True)
                for entry in entries:
                    base = Path(entry["base"])
                    checkout = inside(directory, directory / entry["relative"], equal=True)
                    with host.layout.repository_lock(base) if host.pool else nullcontext():
                        candidates.register(host, base, checkout, entry["sha"])
                    candidates.populate(host, base, checkout, entry["sha"], repo_locked=not host.pool)
                write_json(record, {**payload, "ready": True})
            except BaseException:
                _discard(host, record, directory, payload, repo_locked=not host.pool)
                raise
        return {"path": directory.as_posix()}


def _discard(host, record: Path, directory: Path, state: dict, *, repo_locked: bool = False) -> None:
    for entry in state["entries"]:
        base = host.layout.scoped(host.storage.repository_namespace, entry["base"])
        candidates.remove(
            host, base, inside(directory, directory / entry["relative"], equal=True), repo_locked=repo_locked
        )
    if directory.is_dir():
        shutil.rmtree(directory)
    record.with_suffix(".result").unlink(missing_ok=True)
    record.unlink(missing_ok=True)


def native_preview_protected(state: dict, boot: str | None) -> bool:
    # An issued native view may be used until explicit release or a node reboot.
    return bool(state.get("ready") and not state.get("relay") and (not boot or state.get("boot_id") in (None, boot)))


def release(host, preview_id: str, *, expired_only: bool = False) -> bool:
    record, directory = _record(host, preview_id)
    with host.layout.lock("preview", preview_id, timeout=0 if expired_only else 300):
        state = read_json(record)
        if expired_only and state and native_preview_protected(state, repo_generations.boot_id()):
            return False
        if not expired_only:
            # A release can arrive before the server starts a timed-out prepare request.
            grace = max(900, 2 * settings.WORKSPACE_AGENT_TIMEOUT_SECONDS)
            write_json(record.with_suffix(".released"), {"expires": time.time() + grace})
        if state and (not expired_only or state["expires"] <= time.time()):
            write_json(record, {**state, "ready": False, "expires": 0})
            _discard(host, record, directory, state)
            return True
        return False


def collect(host) -> dict[str, int]:
    root = host.layout.root / "state" / "previews"
    removed = retained = 0
    for record in root.glob("*.json"):
        try:
            state = None if record.is_symlink() else read_json(record)
            if state and state["expires"] <= time.time():
                # A relay owns its working directory for the lifetime of its connection.
                lock = host.layout.lock(RELAY_LOCK, record.stem, timeout=0) if state.get("relay") else nullcontext()
                with lock:
                    if release(host, record.stem, expired_only=True):
                        removed += 1
                    else:
                        retained += 1
        except GitWorktreeError as exc:
            retained += 1
            if exc.code != "WORKSPACE_RESOURCE_BUSY":
                logger.exception("Preview checkout release deferred for %s", record.stem)
        except (OSError, ValueError, KeyError, TypeError):
            retained += 1
            logger.exception("Preview checkout release deferred for %s", record.stem)
    now = time.time()
    for marker in root.glob("*.released"):
        try:
            with host.layout.lock("preview", marker.stem, timeout=0):
                if (released := read_json(marker)) and released["expires"] <= now:
                    marker.unlink(missing_ok=True)
        except (GitWorktreeError, OSError, ValueError, KeyError, TypeError):
            continue
    return {"removed": removed, "retained": retained}

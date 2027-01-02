"""
Git remote reference helpers for the management domain.

Uses git ls-remote (read-only) to validate repository accessibility and to
verify that a branch or tag exists before a product/repository binding is
created.
"""

from __future__ import annotations

import subprocess

from app.core.git_failures import SSH_HOST_KEY_MESSAGES, redact, ssh_host_key_failure

_GIT_TIMEOUT_SECONDS = 60


class GitRefAccessError(ValueError):
    def __init__(self, message: str, *, status_code: int = 400):
        super().__init__(message)
        self.status_code = status_code


def _run_ls_remote(
    git_url: str,
    *,
    patterns: list[str] | None = None,
    timeout: int = _GIT_TIMEOUT_SECONDS,
) -> subprocess.CompletedProcess[str]:
    from app.core.subprocess_runner import ProcessTimeoutError, run_git

    args = ["-c", "protocol.file.allow=always", "ls-remote"]
    if patterns:
        args.extend(patterns)
    args.extend(("--", str(git_url or "").strip()))
    try:
        return run_git(args, timeout_seconds=timeout)
    except FileNotFoundError as exc:
        raise GitRefAccessError("Git executable not found in PATH", status_code=500) from exc
    except ProcessTimeoutError as exc:
        raise GitRefAccessError(f"Git ls-remote timed out after {timeout}s: {git_url}", status_code=409) from exc


def parse_ls_remote_output(output: str) -> list[tuple[str, str, str]]:
    """Parse ls-remote output into [(ref_type, ref_name, sha), ...]."""
    entries: list[tuple[str, str, str]] = []
    for raw in output.splitlines():
        line = raw.strip()
        if not line or line.startswith("From "):
            continue
        parts = line.split("	")
        if len(parts) < 2:
            continue
        sha = parts[0].strip()
        ref = parts[1].strip()
        if ref == "HEAD":
            continue
        if ref.startswith("refs/heads/"):
            entries.append(("BRANCH", ref[len("refs/heads/") :], sha))
        elif ref.startswith("refs/tags/"):
            entries.append(("TAG", ref[len("refs/tags/") :], sha))
    return entries


_NODE_FALLBACK_CODES = frozenset(
    {
        "WORKSPACE_AGENT_UNREACHABLE",
        "WORKSPACE_AGENT_CONNECT_TIMEOUT",
        "WORKSPACE_AGENT_READ_TIMEOUT",
        "WORKSPACE_AGENT_INVALID_RESPONSE",
    }
)


def _raise_ref_error(exc: Exception) -> None:
    message = str(exc)
    host_key_code = getattr(exc, "code", None) or ssh_host_key_failure(message)
    status_code = int(getattr(exc, "status_code", 0) or 400)
    raise GitRefAccessError(SSH_HOST_KEY_MESSAGES.get(str(host_key_code), message), status_code=status_code) from exc


def _is_node_transport_failure(exc: Exception) -> bool:
    if getattr(exc, "code", None) in _NODE_FALLBACK_CODES:
        return True
    return int(getattr(exc, "status_code", 0) or 0) >= 500


def _explicit_ref_node(node_id: str):
    from app.workspace_node.health import health_monitor
    from app.workspace_node.registry import registry

    config = registry.get(node_id)
    if config is None:
        raise GitRefAccessError(f"执行节点不存在：{node_id}", status_code=404)
    if config.status == "disabled":
        raise GitRefAccessError(f"执行节点已禁用：{node_id}", status_code=409)
    snapshot = health_monitor.get(node_id)
    if snapshot.health_status != "unknown" and not snapshot.workspace_agent_ok:
        raise GitRefAccessError(f"执行节点当前不可达：{node_id}", status_code=503)
    return config


def _ordered_ref_nodes():
    from app.workspace_node.health import health_monitor
    from app.workspace_node.registry import registry

    candidates = [node for node in registry.list_all() if node.status in {"enabled", "draining"}]

    def priority(node):
        snapshot = health_monitor.get(node.node_id)
        if snapshot.health_status == "unknown":
            return 1
        return 0 if snapshot.workspace_agent_ok else 2

    return sorted(candidates, key=lambda node: (priority(node), node.node_id))


def _hosted_refs(url: str, node_id: str | None) -> list[tuple[str, str, str]]:
    from app.workspace_node import client as workspace_host

    if node_id:
        target = str(node_id).strip()
        config = _explicit_ref_node(target)
        try:
            return [tuple(item) for item in workspace_host.call("workspace.refs", node_id=config.node_id, url=url)]
        except ValueError as exc:
            _raise_ref_error(exc)
    failures = 0
    for candidate in _ordered_ref_nodes():
        try:
            return [tuple(item) for item in workspace_host.call("workspace.refs", node_id=candidate.node_id, url=url)]
        except ValueError as exc:
            if not _is_node_transport_failure(exc):
                _raise_ref_error(exc)
            failures += 1
    if failures:
        raise GitRefAccessError("所有执行节点均不可达，无法读取远端仓库引用。", status_code=503)
    raise GitRefAccessError("没有可用的执行节点，无法读取远端仓库引用。", status_code=503)


def fetch_remote_refs(
    git_url: str,
    *,
    node_id: str | None = None,
    timeout: int = _GIT_TIMEOUT_SECONDS,
) -> list[tuple[str, str, str]]:
    url = str(git_url or "").strip()
    if not url:
        raise GitRefAccessError("git_url is required", status_code=400)
    from app.workspace_node import client as workspace_host

    if workspace_host.enabled():
        return _hosted_refs(url, node_id)
    result = _run_ls_remote(url, patterns=["--heads", "--tags"], timeout=timeout)
    if result.returncode != 0:
        message = (result.stderr or "").strip() or (result.stdout or "").strip()
        if code := ssh_host_key_failure(message):
            raise GitRefAccessError(SSH_HOST_KEY_MESSAGES[code], status_code=409)
        raise GitRefAccessError(
            f"Repository is not accessible: {redact(message) or f'exit code {result.returncode}'}",
            status_code=400,
        )
    return parse_ls_remote_output(result.stdout or "")


def validate_repository_accessible(git_url: str, *, node_id: str | None = None) -> None:
    refs = fetch_remote_refs(git_url, node_id=node_id)
    if not refs:
        raise GitRefAccessError(
            "Repository is accessible but no branch/tag references were found",
            status_code=400,
        )


def _normalize_ref_type(value: str) -> str:
    normalized = str(value or "").strip().upper()
    if normalized not in {"BRANCH", "TAG"}:
        raise GitRefAccessError("ref_type must be BRANCH or TAG", status_code=400)
    return normalized


def validate_ref_exists(git_url: str, ref_type: str, ref_name: str, *, node_id: str | None = None) -> None:
    """Validate that the given branch or tag exists on the remote."""
    normalized_type = _normalize_ref_type(ref_type)
    ref = str(ref_name or "").strip()
    if not ref:
        raise GitRefAccessError("ref_name is required", status_code=400)
    remote_refs = fetch_remote_refs(git_url, node_id=node_id)
    names = {name for ref_type_item, name, _sha in remote_refs if ref_type_item == normalized_type}
    if ref not in names:
        available = ", ".join(sorted(names)[:10]) or "(none)"
        kind = "Branch" if normalized_type == "BRANCH" else "Tag"
        raise GitRefAccessError(
            f"{kind} '{ref}' does not exist in repository. Available: {available}",
            status_code=409,
        )


def list_refs_for_picker(git_url: str, *, node_id: str | None = None) -> dict:
    """Return remote branches and tags for frontend pickers."""
    refs = fetch_remote_refs(git_url, node_id=node_id)
    branches = sorted({name for ref_type, name, _sha in refs if ref_type == "BRANCH"})
    tags = sorted({name for ref_type, name, _sha in refs if ref_type == "TAG"})
    return {
        "git_url": git_url,
        "accessible": True,
        "branches": branches[:200],
        "branch_heads": {name: sha for kind, name, sha in refs if kind == "BRANCH" and name in branches[:200]},
        "tags": tags[:200],
    }


__all__ = [
    "GitRefAccessError",
    "parse_ls_remote_output",
    "fetch_remote_refs",
    "validate_repository_accessible",
    "validate_ref_exists",
    "list_refs_for_picker",
]

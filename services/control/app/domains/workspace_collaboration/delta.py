"""Version-fenced transport patches; full immutable snapshots remain the recovery source."""

from . import identity, manifest_store
from .content import validate_path

_SCOPE_FIELDS = ("task_repository_id", "repository_id", "repo_url", "repo_slug", "rel_path", "branch_name")


def _snapshot_header(snapshot) -> dict:
    header = getattr(snapshot, "manifest_json", None)
    if not isinstance(header, dict):
        raise ValueError("COLLABORATION_SNAPSHOT_HEADER_INVALID")
    return {key: value for key, value in header.items() if key not in {"repositories", "checkout_delivery"}}


def _scope_set(rows):
    return {tuple(row.get(key) for key in _SCOPE_FIELDS) for row in rows}


def _merge_page_patch(target, patch, anchor, *, advance=False, base_repository_set_digest=None):
    changes = {row["task_repository_id"]: row for row in patch["repositories"]}
    repositories = []
    for repo in target["repositories"]:
        change = changes.get(repo["task_repository_id"])
        if change is None:
            raise ValueError("COLLABORATION_PAGE_DIFF_INCOMPLETE")
        repositories.append({**repo, "files": change["files"], "deleted": change["deleted"]})
    header = {"base_snapshot_id": anchor}
    if advance:
        header["base_repository_set_digest"] = base_repository_set_digest
    return {**target, "delta": header, "repositories": repositories}


def _merge_download_patch(target, patch, anchor, *, advance=False, base_repository_set_digest=None):
    if (
        not isinstance(patch, dict)
        or patch.get("base_snapshot_id") != anchor
        or not isinstance(patch.get("repositories"), list)
    ):
        raise ValueError("COLLABORATION_PAGE_DIFF_UNAVAILABLE")
    try:
        return _merge_page_patch(
            target,
            patch,
            anchor,
            advance=advance,
            base_repository_set_digest=base_repository_set_digest,
        )
    except (KeyError, TypeError) as exc:
        raise ValueError("INVALID_TREE_METADATA") from exc


def _download_roots(db, base_row, target_row):
    base_root = manifest_store.read_tree_root(db, base_row)
    # Headers and task/digest bindings were validated by the caller. The same
    # task and content digest address one persisted root row, so verify it once
    # within this request without weakening either snapshot's checks.
    if (base_row.task_id, base_row.content_digest) == (target_row.task_id, target_row.content_digest):
        return base_root, base_root
    return base_root, manifest_store.read_tree_root(db, target_row)


def _page_download(db, base_row, target_row, anchor: str, *, target: dict | None = None) -> dict:
    """One snapshot download path using persisted headers and tree pages only.

    Comparable downloads never call read_manifest. Corruption raises instead of
    falling back to a full target; only a genuinely different repository scope
    returns the full target manifest.
    """
    base_header = _snapshot_header(base_row)
    target_header = _snapshot_header(target_row)
    base_digest = base_header.get("repository_set_digest")
    target_digest = target_header.get("repository_set_digest")
    if not isinstance(base_digest, str) or not base_digest or not isinstance(target_digest, str) or not target_digest:
        raise ValueError("COLLABORATION_SNAPSHOT_HEADER_INVALID")
    base_root, target_root = _download_roots(db, base_row, target_row)
    compact = {
        **target_header,
        "repositories": [manifest_store.public_repository(repo) for repo in target_root["repositories"]],
    }
    if base_digest == target_digest and base_row.task_id == target_row.task_id:
        patch = manifest_store.diff_snapshots_by_pages(
            db, base_row, target_row, advance=False, base_root=base_root, target_root=target_root
        )
        if patch is None:
            raise ValueError("COLLABORATION_PAGE_DIFF_UNAVAILABLE")
        return _merge_download_patch(compact, patch, anchor)
    base_repos = base_root["repositories"]
    target_repos = target_root["repositories"]
    base_scopes = _scope_set(base_repos)
    target_scopes = _scope_set(target_repos)
    if (
        base_row.task_id != target_row.task_id
        or base_scopes != target_scopes
        or len(base_scopes) != len(base_repos)
        or len(target_scopes) != len(target_repos)
    ):
        if target is not None:
            return target
        from . import service

        return service.get_snapshot(db, target_row.task_id, target_row.id)
    patch = manifest_store.diff_snapshots_by_pages(
        db, base_row, target_row, advance=True, base_root=base_root, target_root=target_root
    )
    if patch is None:
        raise ValueError("COLLABORATION_PAGE_DIFF_UNAVAILABLE")
    return _merge_download_patch(
        compact,
        patch,
        anchor,
        advance=True,
        base_repository_set_digest=base_digest,
    )


def for_download(db, task_id: str, anchor: str | None, target: dict) -> dict:
    """Both snapshot endpoints use the same version and checkout proofs."""
    if not anchor:
        return target
    if anchor.startswith("checkout:"):
        from .initial_delivery import checkout_delta

        return checkout_delta(db, task_id, anchor, target)
    from . import service

    if db is not None and target.get("snapshot_id"):
        base_row = service.snapshot_record(db, task_id, anchor)
        target_row = service.snapshot_record(db, task_id, target["snapshot_id"])
        return _page_download(db, base_row, target_row, anchor, target=target)
    base = service.get_snapshot(db, task_id, anchor)
    if base["repository_set_digest"] == target["repository_set_digest"]:
        return between(base, target)
    # Only downloads may span a Git tip change. Never expand an upload
    # against a different repository set, even for the same task.
    base_scopes = _scope_set(base["repositories"])
    target_scopes = _scope_set(target["repositories"])
    if (
        base["task_id"] != target["task_id"]
        or base_scopes != target_scopes
        or len(base_scopes) != len(base["repositories"])
        or len(target_scopes) != len(target["repositories"])
    ):
        return target
    return _patch(base, target, advance=True)


def for_download_snapshot(db, task_id: str, anchor: str, snapshot_id: str) -> dict:
    """Serve a snapshot anchor from persisted headers and affected pages only."""
    from . import service

    if anchor.startswith("checkout:"):
        target = service.get_snapshot(db, task_id, snapshot_id)
        return for_download(db, task_id, anchor, target)
    base_row = service.snapshot_record(db, task_id, anchor)
    target_row = service.snapshot_record(db, task_id, snapshot_id)
    return _page_download(db, base_row, target_row, anchor)


def between(base: dict, target: dict, *, db=None, base_snapshot=None, target_snapshot=None) -> dict:
    if (base["task_id"], base["repository_set_digest"]) != (target["task_id"], target["repository_set_digest"]):
        return target
    if db is not None and base_snapshot is not None and target_snapshot is not None:
        patch = manifest_store.diff_snapshots_by_pages(db, base_snapshot, target_snapshot, advance=False)
        if patch is None:
            raise ValueError("COLLABORATION_PAGE_DIFF_UNAVAILABLE")
        anchor = base.get("snapshot_id") or getattr(base_snapshot, "id", None)
        return _merge_page_patch(target, patch, anchor)
    return _patch(base, target)


def _patch(base, target, *, advance=False):
    old = {repo["task_repository_id"]: repo for repo in base["repositories"]}
    repositories = []
    for repo in target["repositories"]:
        previous = {file["path"]: file for file in old[repo["task_repository_id"]]["files"]}
        current = {file["path"]: file for file in repo["files"]}
        repositories.append(
            {
                **repo,
                "files": [
                    file
                    for name, file in current.items()
                    if (file != previous.get(name) if advance else not identity.same_file(previous.get(name), file))
                ],
                "deleted": sorted(previous.keys() - current.keys()),
            }
        )
    header = {"base_snapshot_id": base["snapshot_id"]}
    if advance:
        header["base_repository_set_digest"] = base["repository_set_digest"]
    return {**target, "delta": header, "repositories": repositories}


def expand(base: dict, incoming: dict) -> dict:
    header = incoming.get("delta")
    if not header:
        if any(repo.get("deleted") for repo in incoming["repositories"]):
            raise ValueError("Deleted paths require a delta base")
        return {
            key: (
                [{k: v for k, v in repo.items() if k != "deleted"} for repo in value]
                if key == "repositories"
                else value
            )
            for key, value in incoming.items()
            if key != "delta"
        }
    if (header["base_snapshot_id"], incoming["task_id"], incoming["repository_set_digest"]) != (
        base["snapshot_id"],
        base["task_id"],
        base["repository_set_digest"],
    ):
        raise ValueError("COLLABORATION_DELTA_BASE_MISMATCH")
    old = {repo["task_repository_id"]: repo for repo in base["repositories"]}
    seen, repositories = set(), []
    for repo in incoming["repositories"]:
        previous = old.get(repo["task_repository_id"])
        if (
            not previous
            or repo["task_repository_id"] in seen
            or any(repo.get(key) != previous.get(key) for key in previous if key != "files")
        ):
            raise ValueError("COLLABORATION_DELTA_REPOSITORY_MISMATCH")
        seen.add(repo["task_repository_id"])
        files = {file["path"]: file for file in previous["files"]}
        touched = set()
        for name in repo.get("deleted", []):
            validate_path(name)
            if name in touched or name not in files:
                raise ValueError("COLLABORATION_DELTA_PATH_MISMATCH")
            touched.add(name)
            del files[name]
        for file in repo["files"]:
            validate_path(file["path"])
            if file["path"] in touched:
                raise ValueError("COLLABORATION_DELTA_PATH_MISMATCH")
            touched.add(file["path"])
            files[file["path"]] = file
        repositories.append(
            {**{k: v for k, v in repo.items() if k not in {"files", "deleted"}}, "files": list(files.values())}
        )
    if seen != old.keys():
        raise ValueError("COLLABORATION_DELTA_REPOSITORY_MISMATCH")
    return {**{k: v for k, v in incoming.items() if k != "delta"}, "repositories": repositories}

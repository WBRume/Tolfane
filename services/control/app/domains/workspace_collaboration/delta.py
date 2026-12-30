"""Version-fenced transport patches; full immutable snapshots remain the recovery source."""

from . import identity, manifest_store
from .content import validate_path

_SCOPE_FIELDS = ("task_repository_id", "repository_id", "repo_url", "repo_slug", "rel_path", "branch_name")


def _merge_page_patch(target, patch, anchor, *, advance=False, base_repository_set_digest=None):
    changes = {row["task_repository_id"]: row for row in patch["repositories"]}
    repositories = []
    for repo in target["repositories"]:
        change = changes.get(repo["task_repository_id"])
        if change is None:
            return None
        repositories.append({**repo, "files": change["files"], "deleted": change["deleted"]})
    header = {"base_snapshot_id": anchor}
    if advance:
        header["base_repository_set_digest"] = base_repository_set_digest
    return {**target, "delta": header, "repositories": repositories}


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
        base_header = base_row.manifest_json or {}
        same_set = base_header.get("repository_set_digest") == target["repository_set_digest"]
        if same_set:
            patch = manifest_store.diff_snapshots_by_pages(db, base_row, target_row, advance=False)
            if patch is not None:
                merged = _merge_page_patch(target, patch, anchor)
                if merged is not None:
                    return merged
        else:
            base_root = manifest_store.read_tree_root(db, base_row)
            if base_root and base_root.get("indexed"):

                def scopes(rows):
                    return {tuple(row.get(k) for k in _SCOPE_FIELDS) for row in rows}

                base_repos = base_root["repositories"]
                target_repos = target["repositories"]
                if (
                    base_row.task_id != target["task_id"]
                    or scopes(base_repos) != scopes(target_repos)
                    or len(scopes(base_repos)) != len(base_repos)
                    or len(scopes(target_repos)) != len(target_repos)
                ):
                    return target
                patch = manifest_store.diff_snapshots_by_pages(db, base_row, target_row, advance=True)
                if patch is not None:
                    merged = _merge_page_patch(
                        target,
                        patch,
                        anchor,
                        advance=True,
                        base_repository_set_digest=base_header.get("repository_set_digest"),
                    )
                    if merged is not None:
                        return merged
    base = service.get_snapshot(db, task_id, anchor)
    if base["repository_set_digest"] == target["repository_set_digest"]:
        return between(base, target)
    # Only downloads may span a Git tip change. Never expand an upload
    # against a different repository set, even for the same task.
    fields = _SCOPE_FIELDS

    def scopes(m):
        return {tuple(row.get(k) for k in fields) for row in m["repositories"]}

    if (
        base["task_id"] != target["task_id"]
        or scopes(base) != scopes(target)
        or len(scopes(base)) != len(base["repositories"])
        or len(scopes(target)) != len(target["repositories"])
    ):
        return target
    return _patch(base, target, advance=True)


def between(base: dict, target: dict, *, db=None, base_snapshot=None, target_snapshot=None) -> dict:
    if (base["task_id"], base["repository_set_digest"]) != (target["task_id"], target["repository_set_digest"]):
        return target
    if db is not None and base_snapshot is not None and target_snapshot is not None:
        patch = manifest_store.diff_snapshots_by_pages(db, base_snapshot, target_snapshot, advance=False)
        if patch is not None:
            anchor = base.get("snapshot_id") or getattr(base_snapshot, "id", None)
            merged = _merge_page_patch(target, patch, anchor)
            if merged is not None:
                return merged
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

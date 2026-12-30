"""Store immutable inventories and V3 tree pages; read pages without full decompression."""

import base64
import hashlib
import json
import time

import zstandard
from sqlalchemy import select
from sqlalchemy.orm import Session

from . import version_tree
from .initial_delivery import files_digest
from .models import (
    CollaborationManifest,
    CollaborationSnapshot,
    CollaborationTreePage,
    CollaborationTreeRoot,
)

PAGE_CURSOR_TTL_MS = 5 * 60 * 1000
_TREE_META_KEYS = {
    "protocol_version",
    "tree_root",
    "total_entries",
    "total_bytes",
    "files_digest",
    "page_summaries",
}


def _compress(raw: bytes) -> bytes:
    return zstandard.ZstdCompressor(level=3).compress(raw)


def store_repositories(db: Session, task_id: str, repositories: list[dict]) -> str:
    raw = encode_repositories(repositories)
    digest = hashlib.sha256(raw).hexdigest()
    return _store_inventory(db, task_id, digest, lambda: (raw, _compress(raw)))


def encode_repositories(repositories: list[dict]) -> bytes:
    return json.dumps(repositories, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()


def pack_repositories(repositories: list[dict]) -> tuple[str, bytes]:
    raw = encode_repositories(repositories)
    return hashlib.sha256(raw).hexdigest(), _compress(raw)


def store_packed(db: Session, task_id: str, digest: str, packed: bytes) -> str:
    raw = _verified_bytes(digest, packed)
    return _store_inventory(db, task_id, digest, lambda: (raw, packed))


def _store_inventory(db: Session, task_id: str, digest: str, materialize) -> str:
    # Collaboration mutations already hold the task row lock. Insert the content
    # before its referencing snapshot, in the same caller-owned transaction.
    table = CollaborationManifest.__table__
    existing = db.execute(
        select(table.c.content_digest).where(table.c.task_id == task_id, table.c.content_digest == digest)
    ).first()
    if existing is None:
        raw, packed = materialize()
        db.execute(
            table.insert().values(
                task_id=task_id,
                content_digest=digest,
                repositories_zstd=packed,
            )
        )
        _store_tree_index(db, task_id, digest, raw, packed)
    return digest


def _loose_repositories(raw: bytes) -> list[dict]:
    try:
        repositories = json.loads(raw)
    except (TypeError, ValueError):
        return []
    if not isinstance(repositories, list):
        return []
    return [
        {key: value for key, value in repo.items() if key not in {"files", "deleted"}}
        for repo in repositories
        if isinstance(repo, dict)
    ]


def _build_tree_index(raw: bytes, packed: bytes) -> tuple[dict, list[tuple]]:
    repositories = json.loads(raw)
    if not isinstance(repositories, list):
        raise ValueError("INVALID_INVENTORY")
    meta_repositories = []
    pages = []
    for repo in repositories:
        if not isinstance(repo, dict):
            raise ValueError("INVALID_INVENTORY")
        files = repo.get("files") or []
        tree = version_tree.build_version_tree(version_tree.leaves_from_repo_files(files))
        meta = {key: value for key, value in repo.items() if key not in {"files", "deleted"}}
        meta.update(
            protocol_version=version_tree.VERSION_TREE_PROTOCOL,
            tree_root=tree["tree_root"],
            total_entries=tree["total_entries"],
            total_bytes=tree["total_bytes"],
            files_digest=files_digest(files),
            page_summaries=[page["summary"] for page in tree["pages"]],
        )
        meta_repositories.append(meta)
        for index, page in enumerate(tree["pages"]):
            pages.append((tree["tree_root"], index, page))
    meta = {
        "protocol_version": version_tree.VERSION_TREE_PROTOCOL,
        "indexed": True,
        "packed_sha256": hashlib.sha256(packed).hexdigest(),
        "repositories": meta_repositories,
    }
    return meta, pages


def _insert_pages(db: Session, task_id: str, pages: list[tuple]) -> None:
    if not pages:
        return
    table = CollaborationTreePage.__table__
    roots = list({tree_root for tree_root, _index, _page in pages})
    existing = {
        (row.tree_root, row.page_hash)
        for row in db.execute(
            select(table.c.tree_root, table.c.page_hash).where(table.c.task_id == task_id, table.c.tree_root.in_(roots))
        ).all()
    }
    seen = set()
    for tree_root, index, page in pages:
        summary = page["summary"]
        key = (tree_root, summary["page_hash"])
        if key in existing or key in seen:
            continue
        seen.add(key)
        entries = json.dumps(page["entries"], sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
        db.execute(
            table.insert().values(
                task_id=task_id,
                tree_root=tree_root,
                page_index=index,
                page_hash=summary["page_hash"],
                first_path=summary["first_path"],
                last_path=summary["last_path"],
                entry_count=summary["count"],
                total_bytes=summary["total_bytes"],
                entries_zstd=_compress(entries),
            )
        )


def _store_tree_index(db: Session, task_id: str, digest: str, raw: bytes, packed: bytes) -> None:
    roots = CollaborationTreeRoot.__table__
    existing = db.execute(
        select(roots.c.content_digest).where(roots.c.task_id == task_id, roots.c.content_digest == digest)
    ).first()
    if existing is not None:
        return
    try:
        meta, pages = _build_tree_index(raw, packed)
    except (KeyError, TypeError, ValueError, UnicodeError):
        # Legacy/synthetic inventories without V3 fields remain readable through
        # verified_inventory; real snapshots always persist full tree metadata.
        meta = {
            "protocol_version": version_tree.VERSION_TREE_PROTOCOL,
            "indexed": False,
            "packed_sha256": hashlib.sha256(packed).hexdigest(),
            "repositories": _loose_repositories(raw),
        }
        pages = []
    db.execute(
        roots.insert().values(
            task_id=task_id,
            content_digest=digest,
            protocol_version=version_tree.VERSION_TREE_PROTOCOL,
            repositories_meta_json=meta,
        )
    )
    _insert_pages(db, task_id, pages)


def verified_inventory(db: Session, snapshot: CollaborationSnapshot) -> bytes:
    row = db.get(CollaborationManifest, (snapshot.task_id, snapshot.content_digest))
    if row is None:
        raise ValueError("Collaboration snapshot inventory is missing")
    return _verified_bytes(snapshot.content_digest, row.repositories_zstd)


def _verified_bytes(digest: str, packed: bytes) -> bytes:
    raw = zstandard.ZstdDecompressor().decompress(packed)
    if hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError("Collaboration snapshot inventory digest differs")
    return raw


def read_manifest(db: Session, snapshot: CollaborationSnapshot) -> dict:
    return {
        **{key: value for key, value in snapshot.manifest_json.items() if key != "checkout_delivery"},
        "repositories": json.loads(verified_inventory(db, snapshot)),
    }


def _validate_repo_meta(repo: dict) -> None:
    if not isinstance(repo, dict):
        raise ValueError("INVALID_TREE_METADATA")
    summaries = repo.get("page_summaries")
    if not isinstance(summaries, list):
        raise ValueError("INVALID_TREE_METADATA")
    tree = {
        "protocol_version": version_tree.VERSION_TREE_PROTOCOL,
        "tree_root": repo.get("tree_root"),
        "total_entries": repo.get("total_entries"),
        "total_bytes": repo.get("total_bytes"),
        "pages": [{"summary": summary, "entries": []} for summary in summaries],
    }
    version_tree.validate_tree_summary(tree)
    if not isinstance(repo.get("files_digest"), str) or len(repo["files_digest"]) != 64:
        raise ValueError("INVALID_TREE_METADATA")


def read_tree_root(db: Session, snapshot: CollaborationSnapshot) -> dict | None:
    """Read persisted repository tree metadata without decompressing any inventory."""
    if db is None:
        return None
    task_id, digest = snapshot.task_id, snapshot.content_digest
    manifest_row = db.get(CollaborationManifest, (task_id, digest))
    if manifest_row is None:
        raise ValueError("Collaboration snapshot inventory is missing")
    packed = manifest_row.repositories_zstd
    root_row = db.get(CollaborationTreeRoot, (task_id, digest))
    if root_row is None:
        raw = _verified_bytes(digest, packed)
        try:
            meta, pages = _build_tree_index(raw, packed)
        except (KeyError, TypeError, ValueError, UnicodeError):
            meta = {
                "protocol_version": version_tree.VERSION_TREE_PROTOCOL,
                "indexed": False,
                "packed_sha256": hashlib.sha256(packed).hexdigest(),
                "repositories": _loose_repositories(raw),
            }
            pages = []
        db.execute(
            CollaborationTreeRoot.__table__.insert().values(
                task_id=task_id,
                content_digest=digest,
                protocol_version=version_tree.VERSION_TREE_PROTOCOL,
                repositories_meta_json=meta,
            )
        )
        _insert_pages(db, task_id, pages)
    else:
        meta = root_row.repositories_meta_json
        if not isinstance(meta, dict):
            raise ValueError("INVALID_TREE_METADATA")
        expected = meta.get("packed_sha256")
        if expected is not None and hashlib.sha256(packed).hexdigest() != expected:
            raise ValueError("Collaboration snapshot inventory digest differs")
        if root_row.protocol_version != version_tree.VERSION_TREE_PROTOCOL:
            raise ValueError("UNSUPPORTED_PROTOCOL_VERSION")
    if not isinstance(meta, dict):
        raise ValueError("INVALID_TREE_METADATA")
    result = {
        "task_id": task_id,
        "content_digest": digest,
        "protocol_version": version_tree.VERSION_TREE_PROTOCOL,
        "indexed": bool(meta.get("indexed")),
        "repositories": meta.get("repositories") or [],
    }
    if result["indexed"]:
        for repo in result["repositories"]:
            _validate_repo_meta(repo)
    return result


def repository_proofs(root: dict) -> tuple:
    if not root or not root.get("indexed"):
        raise ValueError("Collaboration snapshot tree index is not available")
    rows = []
    for repo in root.get("repositories", []):
        try:
            rows.append(
                [
                    repo["task_repository_id"],
                    repo["repository_id"],
                    repo["branch_name"],
                    repo["rel_path"],
                    repo["base_commit_sha"],
                    repo["files_digest"],
                ]
            )
        except KeyError as exc:
            raise ValueError(f"Invalid repository metadata: {exc}") from exc
    return tuple(tuple(row) for row in sorted(rows))


def read_tree_page(db: Session, task_id: str, tree_root: str, page_index: int) -> dict:
    """Decompress exactly one persisted page and verify its hash and summary."""
    if isinstance(page_index, bool) or not isinstance(page_index, int) or page_index < 0:
        raise ValueError("TREE_PAGE_NOT_FOUND")
    row = db.get(CollaborationTreePage, (task_id, tree_root, page_index))
    if row is None:
        raise ValueError("TREE_PAGE_NOT_FOUND")
    raw = zstandard.ZstdDecompressor().decompress(row.entries_zstd)
    entries = json.loads(raw)
    if not isinstance(entries, list) or not entries or len(entries) > version_tree.MAX_PAGE_ENTRIES:
        raise ValueError("PAGE_HASH_MISMATCH")
    if len(entries) != row.entry_count:
        raise ValueError("PAGE_SUMMARY_MISMATCH")
    if version_tree.compute_page_hash(entries) != row.page_hash:
        raise ValueError("PAGE_HASH_MISMATCH")
    total_bytes = sum(entry["size"] for entry in entries)
    if entries[0]["path"] != row.first_path or entries[-1]["path"] != row.last_path or total_bytes != row.total_bytes:
        raise ValueError("PAGE_SUMMARY_MISMATCH")
    summary = {
        "first_path": row.first_path,
        "last_path": row.last_path,
        "count": row.entry_count,
        "total_bytes": row.total_bytes,
        "page_hash": row.page_hash,
    }
    return {"summary": summary, "entries": entries}


def _match_pages(old_summaries: list[dict], new_summaries: list[dict]) -> tuple[list[bool], list[bool], int]:
    new_by_hash = {summary["page_hash"]: index for index, summary in enumerate(new_summaries)}
    old_matched = [False] * len(old_summaries)
    new_matched = [False] * len(new_summaries)
    min_new_index = 0
    skipped = 0
    for old_index, summary in enumerate(old_summaries):
        new_index = new_by_hash.get(summary["page_hash"])
        if new_index is None:
            continue
        if new_index >= min_new_index and new_summaries[new_index] == summary:
            old_matched[old_index] = True
            new_matched[new_index] = True
            min_new_index = new_index + 1
            skipped += 1
    return old_matched, new_matched, skipped


def _load_affected_leaves(db: Session, task_id: str, tree_root: str, summaries: list[dict], matched: list[bool]):
    leaves = []
    folded = set()
    for index, is_matched in enumerate(matched):
        if is_matched:
            continue
        page = read_tree_page(db, task_id, tree_root, index)
        if page["summary"] != summaries[index]:
            raise ValueError("PAGE_SUMMARY_MISMATCH")
        for leaf in page["entries"]:
            lowered = leaf["path"].lower()
            if lowered in folded:
                raise ValueError("PATH_CASE_COLLISION")
            folded.add(lowered)
        leaves.extend(page["entries"])
    return leaves


def _repo_file(leaf: dict) -> dict:
    return {
        "path": leaf["path"],
        "sha256": leaf["raw_sha256"],
        "content_sha256": leaf["content_sha256"],
        "size": leaf["size"],
        "mode": leaf["mode"],
    }


def _comparable_scopes(base_root: dict, target_root: dict, advance: bool) -> dict | None:
    base_repos = {repo.get("task_repository_id"): repo for repo in base_root["repositories"]}
    target_repos = {repo.get("task_repository_id"): repo for repo in target_root["repositories"]}
    if (
        len(base_root["repositories"]) != len(base_repos)
        or len(target_root["repositories"]) != len(target_repos)
        or set(base_repos) != set(target_repos)
    ):
        return None
    for key in set(base_repos) | set(target_repos):
        if not isinstance(key, str):
            return None
        old_meta = {k: v for k, v in base_repos[key].items() if k not in _TREE_META_KEYS and k != "base_commit_sha"}
        new_meta = {k: v for k, v in target_repos[key].items() if k not in _TREE_META_KEYS and k != "base_commit_sha"}
        if old_meta != new_meta:
            return None
        if not advance and base_repos[key].get("base_commit_sha") != target_repos[key].get("base_commit_sha"):
            return None
    return base_repos


def _affected_leaves(db: Session, task_id: str, tree_root: str, summaries: list[dict], matched: list[bool]):
    if matched and all(matched):
        return []
    return _load_affected_leaves(db, task_id, tree_root, summaries, matched)


def _merge_leaf_changes(old_leaves: list[dict], new_leaves: list[dict], advance: bool) -> tuple[list[dict], list[str]]:
    from . import identity

    files = []
    deleted = []
    old_index = 0
    new_index = 0
    while old_index < len(old_leaves) and new_index < len(new_leaves):
        old_leaf = old_leaves[old_index]
        new_leaf = new_leaves[new_index]
        old_bytes = old_leaf["path"].encode("utf-8")
        new_bytes = new_leaf["path"].encode("utf-8")
        if old_bytes < new_bytes:
            deleted.append(old_leaf["path"])
            old_index += 1
        elif old_bytes > new_bytes:
            files.append(_repo_file(new_leaf))
            new_index += 1
        else:
            if old_leaf != new_leaf and (advance or not identity.same_file(_repo_file(old_leaf), _repo_file(new_leaf))):
                files.append(_repo_file(new_leaf))
            old_index += 1
            new_index += 1
    for leaf in old_leaves[old_index:]:
        deleted.append(leaf["path"])
    for leaf in new_leaves[new_index:]:
        files.append(_repo_file(leaf))
    return files, sorted(deleted)


def _diff_repository_pages(
    db: Session, base_snapshot, target_snapshot, old_repo: dict, repo: dict, advance: bool
) -> tuple[dict, int, int, int]:
    old_summaries = old_repo.get("page_summaries") or []
    new_summaries = repo.get("page_summaries") or []
    old_matched, new_matched, skipped = _match_pages(old_summaries, new_summaries)
    old_leaves = _affected_leaves(db, base_snapshot.task_id, old_repo["tree_root"], old_summaries, old_matched)
    new_leaves = _affected_leaves(db, target_snapshot.task_id, repo["tree_root"], new_summaries, new_matched)
    loaded = sum(1 for matched in old_matched if not matched) + sum(1 for matched in new_matched if not matched)
    files, deleted = _merge_leaf_changes(old_leaves, new_leaves, advance)
    change = {"task_repository_id": repo.get("task_repository_id"), "files": files, "deleted": deleted}
    return change, skipped, max(len(old_summaries), len(new_summaries)) - skipped, loaded


def diff_snapshots_by_pages(db: Session, base_snapshot, target_snapshot, *, advance: bool = False) -> dict | None:
    """Diff two snapshots by skipping identical page hashes before loading pages."""
    if db is None or base_snapshot is None or target_snapshot is None:
        return None
    if base_snapshot.task_id != target_snapshot.task_id:
        return None
    base_root = read_tree_root(db, base_snapshot)
    target_root = read_tree_root(db, target_snapshot)
    if not base_root or not target_root or not base_root.get("indexed") or not target_root.get("indexed"):
        return None
    base_repos = _comparable_scopes(base_root, target_root, advance)
    if base_repos is None:
        return None
    total_skipped = 0
    total_affected = 0
    total_loaded = 0
    changes = []
    for repo in target_root["repositories"]:
        old_repo = base_repos[repo.get("task_repository_id")]
        change, skipped, affected, loaded = _diff_repository_pages(
            db, base_snapshot, target_snapshot, old_repo, repo, advance
        )
        changes.append(change)
        total_skipped += skipped
        total_affected += affected
        total_loaded += loaded
    return {
        "base_snapshot_id": getattr(base_snapshot, "id", None),
        "skipped_pages": total_skipped,
        "affected_pages": total_affected,
        "loaded_pages": total_loaded,
        "repositories": changes,
    }


def _snapshot_header(snapshot) -> dict:
    return getattr(snapshot, "manifest_json", None) or {}


def _snapshot_id(snapshot) -> str | None:
    return getattr(snapshot, "id", None) or _snapshot_header(snapshot).get("snapshot_id")


def _scope_digest(snapshot, snapshot_id: str | None) -> str:
    raw = json.dumps(
        [
            "tolfine:version-tree-page:v3",
            snapshot.task_id,
            snapshot_id,
            _snapshot_header(snapshot).get("repository_set_digest"),
            snapshot.content_digest,
        ],
        separators=(",", ":"),
        ensure_ascii=False,
    ).encode()
    return hashlib.sha256(raw).hexdigest()


def cursor_key() -> bytes:
    from app.config import settings

    return hashlib.sha256(b"tolfine:page-cursor-v3\0" + settings.JWT_SECRET_KEY.encode()).digest()


def _now_ms() -> int:
    return int(time.time() * 1000)


def _encode_cursor(cursor: dict) -> str:
    raw = json.dumps(cursor, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def _decode_cursor(token: str) -> dict:
    from .driver import CollaborationError

    try:
        padded = token + "=" * (-len(token) % 4)
        raw = base64.b64decode(padded.encode("ascii"), altchars=b"-_", validate=True)
        value = json.loads(raw)
    except (ValueError, TypeError, UnicodeError) as exc:
        raise CollaborationError("CURSOR_INVALID", "Pagination cursor is invalid", 403) from exc
    if not isinstance(value, dict):
        raise CollaborationError("CURSOR_INVALID", "Pagination cursor is invalid", 403)
    return value


def _check_cursor_shape(cursor: dict) -> None:
    from .driver import CollaborationError

    for field in ("scope_digest", "repo_id", "tree_root", "range_start", "mac"):
        if not isinstance(cursor.get(field), str):
            raise CollaborationError("CURSOR_INVALID", "Pagination cursor is invalid", 403)
    for field in ("page_index", "expires_at_ms"):
        value = cursor.get(field)
        if isinstance(value, bool) or not isinstance(value, int):
            raise CollaborationError("CURSOR_INVALID", "Pagination cursor is invalid", 403)


def snapshot_tree(db: Session, snapshot: CollaborationSnapshot) -> dict:
    from .driver import CollaborationError

    root = read_tree_root(db, snapshot)
    if not root or not root.get("indexed"):
        raise CollaborationError("SNAPSHOT_TREE_UNAVAILABLE", "Snapshot version tree is unavailable", 409)
    header = _snapshot_header(snapshot)
    return {
        "snapshot_id": _snapshot_id(snapshot),
        "task_id": snapshot.task_id,
        "protocol_version": version_tree.VERSION_TREE_PROTOCOL,
        "workspace_revision": header.get("workspace_revision"),
        "session_generation": header.get("session_generation"),
        "session_revision": header.get("session_revision"),
        "repository_set_digest": header.get("repository_set_digest"),
        "source": header.get("source"),
        "repositories": root["repositories"],
    }


def snapshot_page(
    db: Session,
    snapshot: CollaborationSnapshot,
    task_repository_id: str,
    page_index: int = 0,
    cursor: str | None = None,
) -> dict:
    from .driver import CollaborationError

    root = read_tree_root(db, snapshot)
    if not root or not root.get("indexed"):
        raise CollaborationError("SNAPSHOT_TREE_UNAVAILABLE", "Snapshot version tree is unavailable", 409)
    repo = next((item for item in root["repositories"] if item.get("task_repository_id") == task_repository_id), None)
    if repo is None:
        raise CollaborationError("REPOSITORY_NOT_FOUND", "Task repository not found in snapshot", 404)
    if isinstance(page_index, bool) or not isinstance(page_index, int) or page_index < 0:
        raise CollaborationError("PAGE_INDEX_INVALID", "Invalid page index", 400)
    summaries = repo.get("page_summaries") or []
    tree_root = repo["tree_root"]
    if page_index >= len(summaries):
        raise CollaborationError("PAGE_NOT_FOUND", "Version tree page not found", 404)
    snapshot_id = _snapshot_id(snapshot)
    scope = _scope_digest(snapshot, snapshot_id)
    now_ms = _now_ms()
    if cursor is None:
        if page_index != 0:
            raise CollaborationError("CURSOR_REQUIRED", "Pagination cursor is required after the first page", 400)
    else:
        cursor_obj = _decode_cursor(cursor)
        _check_cursor_shape(cursor_obj)
        try:
            version_tree.verify_cursor(cursor_obj, cursor_key(), scope, task_repository_id, tree_root, now_ms)
        except ValueError as exc:
            code = str(exc).split(":", 1)[0]
            raise CollaborationError(code, "Pagination cursor is invalid or expired", 403) from exc
        if cursor_obj["page_index"] != page_index:
            raise CollaborationError("CURSOR_PAGE_MISMATCH", "Cursor does not belong to this page", 400)
        if cursor_obj["range_start"] != summaries[page_index]["first_path"]:
            raise CollaborationError("CURSOR_RANGE_MISMATCH", "Cursor range does not match page", 400)
    try:
        page = read_tree_page(db, snapshot.task_id, tree_root, page_index)
    except ValueError as exc:
        code = str(exc).split(":", 1)[0]
        raise CollaborationError(code, "Version tree page verification failed", 409) from exc
    if page["summary"] != summaries[page_index]:
        raise CollaborationError("PAGE_SUMMARY_MISMATCH", "Version tree page does not match tree root", 409)
    is_last = page_index + 1 >= len(summaries)
    next_cursor = None
    if not is_last:
        next_summary = summaries[page_index + 1]
        next_obj = {
            "scope_digest": scope,
            "repo_id": task_repository_id,
            "tree_root": tree_root,
            "page_index": page_index + 1,
            "range_start": next_summary["first_path"],
            "expires_at_ms": now_ms + PAGE_CURSOR_TTL_MS,
            "mac": "",
        }
        next_cursor = _encode_cursor(version_tree.sign_cursor(next_obj, cursor_key()))
    summary = summaries[page_index]
    return {
        "version": snapshot_id,
        "root": tree_root,
        "page_index": page_index,
        "range": {"first_path": summary["first_path"], "last_path": summary["last_path"]},
        "page_hash": summary["page_hash"],
        "entries": page["entries"],
        "next_cursor": next_cursor,
        "is_last": is_last,
    }

"""Golden, scale, persistence and cursor tests for version tree protocol V3."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
from types import SimpleNamespace

import pytest
import zstandard
from pydantic import ValidationError
from sqlalchemy.orm import Session

from app.domains.workspace_collaboration import (
    content,
    manifest_store,
    permit,
    schemas,
    service,
)
from app.domains.workspace_collaboration import (
    version_tree as vt,
)
from app.domains.workspace_collaboration.initial_delivery import files_digest
from app.domains.workspace_collaboration.models import (
    CollaborationManifest,
    CollaborationSnapshot,
    CollaborationTreePage,
    CollaborationTreeRoot,
)
from tests.task.test_task_chat_history_ordering import _seed_task

GOLDEN_PATH = Path(__file__).resolve().parents[5] / "contracts" / "golden" / "version-tree-v3.json"


def _sha256(value: bytes | str) -> str:
    return hashlib.sha256(value.encode() if isinstance(value, str) else value).hexdigest()


def _leaf(path, mode, alg, seed, raw, norm, visibility):
    oid = _sha256(seed)
    return {
        "path": path,
        "mode": mode,
        "blob_oid": oid[:40] if alg == "sha1" else oid,
        "oid_alg": alg,
        "raw_sha256": _sha256(raw),
        "content_sha256": _sha256(norm),
        "size": len(raw),
        "visibility": visibility,
    }


def _plain(path, seed, value):
    return _leaf(path, "100644", "sha1", seed, value, value, "public")


def _bulk_leaf(index: int) -> dict:
    path = f"bulk/{index:06}.txt"
    return _plain(path, path, b"x")


def _basic_leaves():
    return [
        _plain("src/lib.rs", "b:lib", b""),
        _leaf(
            "docs/文档 说明.md",
            "100644",
            "sha256",
            "b:doc",
            "中文内容\r\n".encode(),
            "中文内容\n".encode(),
            "public",
        ),
        _leaf(
            "README.md",
            "100644",
            "sha1",
            "b:readme",
            b"# Tolfine\r\n\r\nv3\r\n",
            b"# Tolfine\n\nv3\n",
            "public",
        ),
        _leaf("private/secret.key", "100755", "sha1", "b:key", b"secret\n", b"secret\n", "private"),
        _leaf("docs/with space.txt", "100644", "sha256", "b:space", b"space\n", b"space\n", "public"),
        _leaf("docs/latest", "120000", "sha1", "b:link", b"../README.md", b"../README.md", "public"),
    ]


def _delete_before():
    return [
        _plain("src/keep.rs", "b:keep", b"keep\n"),
        _plain("src/rebuild.rs", "b:rebuild-v1", b"v1\n"),
        _plain("src/gone.rs", "b:gone", b"gone\n"),
        _leaf("docs/guide.md", "100644", "sha256", "b:guide", b"guide\n", b"guide\n", "public"),
    ]


def _delete_after():
    return [
        _plain("src/added.rs", "b:added", b"added\n"),
        _plain("src/rebuild.rs", "b:rebuild-v2", b"rebuilt content v2\n"),
        _plain("src/keep.rs", "b:keep", b"keep\n"),
        _leaf("docs/guide.md", "100644", "sha256", "b:guide", b"guide\n", b"guide\n", "public"),
    ]


def _large_leaf(index, modified=False):
    if modified:
        blob, raw, content_value, size = 0x1000000 + index, 0x2000000 + index, 0x3000000 + index, 4096 + index
    else:
        blob, raw, content_value, size = index + 1, 0x100000 + index, 0x200000 + index, 1024 + index
    return {
        "path": f"large/file-{index:04}.dat",
        "mode": "100644",
        "blob_oid": f"{blob:064x}",
        "oid_alg": "sha256",
        "raw_sha256": f"{raw:064x}",
        "content_sha256": f"{content_value:064x}",
        "size": size,
        "visibility": "public",
    }


def _tree_record(tree):
    return {
        "protocol_version": tree["protocol_version"],
        "tree_root": tree["tree_root"],
        "total_entries": tree["total_entries"],
        "total_bytes": tree["total_bytes"],
        "page_summaries": [page["summary"] for page in tree["pages"]],
    }


def _signed_cursor(scope, repo, root, page_index, range_start, expires_at_ms, key):
    cursor = {
        "scope_digest": _sha256(scope),
        "repo_id": repo,
        "tree_root": root,
        "page_index": page_index,
        "range_start": range_start,
        "expires_at_ms": expires_at_ms,
        "mac": "",
    }
    return vt.sign_cursor(cursor, key)


def _invalid_cases():
    oversized = _plain("too/large.bin", "b:too-large", b"x")
    oversized["size"] = vt.MAX_LEAF_SIZE_BYTES + 1
    return [
        {
            "name": "windows_reserved_device_name",
            "kind": "path",
            "path": "dir/CON.txt",
            "expected_error": "PATH_RESERVED_NAME",
        },
        {
            "name": "case_fold_collision",
            "kind": "build",
            "leaves": [_plain("Src/A.rs", "b:upper", b"a\n"), _plain("src/a.rs", "b:lower", b"a\n")],
            "expected_error": "PATH_CASE_COLLISION",
        },
        {
            "name": "parent_escape",
            "kind": "path",
            "path": "../escape",
            "expected_error": "PATH_DOT_SEGMENT",
        },
        {
            "name": "git_control_path",
            "kind": "path",
            "path": ".git/config",
            "expected_error": "PATH_GIT_CONTROL",
        },
        {
            "name": "leaf_over_64_mib",
            "kind": "leaf",
            "leaf": oversized,
            "expected_error": "LEAF_TOO_LARGE",
        },
    ]


def _build_golden():
    empty_tree = vt.build_version_tree([])
    basic_leaves = _basic_leaves()
    basic_tree = vt.build_version_tree(basic_leaves)
    delete_before, delete_after = _delete_before(), _delete_after()
    old_tree, new_tree = vt.build_version_tree(delete_before), vt.build_version_tree(delete_after)
    large_before = [_large_leaf(i) for i in range(2600)]
    large_old = vt.build_version_tree(large_before)
    modifications = [_large_leaf(i, True) for i in (3, 127, 380)]
    large_after = [_large_leaf(i, True) if i in (3, 127, 380) else leaf for i, leaf in enumerate(large_before)]
    large_new = vt.build_version_tree(large_after)
    first_key = "tolfine-version-tree-v3-golden-key"
    second_key = "tolfine-version-tree-v3-golden-key-that-is-longer-than-the-64-byte-hmac-block"
    return {
        "protocol_version": vt.VERSION_TREE_PROTOCOL,
        "constants": {
            "version_tree_protocol": vt.VERSION_TREE_PROTOCOL,
            "min_page_entries": vt.MIN_PAGE_ENTRIES,
            "max_page_entries": vt.MAX_PAGE_ENTRIES,
            "max_page_bytes": vt.MAX_PAGE_BYTES,
            "max_leaf_size_bytes": vt.MAX_LEAF_SIZE_BYTES,
            "path_anchor_mask": vt.PATH_ANCHOR_MASK,
        },
        "hash_domains": {
            "leaf": "tolfane:leaf:v3\x00",
            "page": "tolfane:page:v3\x00",
            "tree": "tolfane:tree:v3\x00",
            "cursor_hmac": "tolfane:cursor:v3\x00",
        },
        "notes": json.loads(GOLDEN_PATH.read_text(encoding="utf-8"))["notes"],
        "cases": {
            "empty_tree": {"leaves": [], "tree": _tree_record(empty_tree)},
            "basic_and_crlf": {"leaves": basic_leaves, "tree": _tree_record(basic_tree)},
            "delete_and_recreate": {
                "before": {"leaves": delete_before, "tree": _tree_record(old_tree)},
                "after": {"leaves": delete_after, "tree": _tree_record(new_tree)},
                "diff": vt.diff_trees(old_tree, new_tree),
            },
            "large_sharded_dir": {
                "before": {"leaves": large_before, "tree": _tree_record(large_old)},
                "modifications": modifications,
                "after": {"tree": _tree_record(large_new)},
                "diff": vt.diff_trees(large_old, large_new),
            },
            "invalid_cases": _invalid_cases(),
        },
        "cursor_vectors": [
            {
                "key_utf8": first_key,
                "cursor": _signed_cursor(
                    "scope:task-1:generation:7",
                    "repo-a",
                    basic_tree["tree_root"],
                    0,
                    "README.md",
                    1800000000000,
                    first_key,
                ),
                "now_ms_valid": 1700000000000,
                "now_ms_expired": 1800000000000,
            },
            {
                "key_utf8": second_key,
                "cursor": _signed_cursor(
                    "scope:task-2:generation:99",
                    "仓库/二",
                    large_new["tree_root"],
                    5,
                    "large/file-0123.dat",
                    1900000000000,
                    second_key,
                ),
                "now_ms_valid": 1899999999999,
                "now_ms_expired": 1900000000000,
            },
        ],
    }


def test_golden_version_tree_v3_matches_byte_for_byte():
    expected = (json.dumps(_build_golden(), indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode("utf-8")
    disk = GOLDEN_PATH.read_bytes()
    assert expected == disk
    golden = json.loads(disk)
    assert golden["protocol_version"] == 3
    assert golden["constants"] == {
        "version_tree_protocol": 3,
        "min_page_entries": 256,
        "max_page_entries": 2048,
        "max_page_bytes": 2 * 1024 * 1024,
        "max_leaf_size_bytes": 64 * 1024 * 1024,
        "path_anchor_mask": 0x03FF,
    }


def test_golden_invalid_cases_raise_expected_codes():
    disk = json.loads(GOLDEN_PATH.read_text(encoding="utf-8"))
    for case in disk["cases"]["invalid_cases"]:
        with pytest.raises(ValueError) as captured:
            if case["kind"] == "path":
                vt.validate_canonical_path(case["path"])
            elif case["kind"] == "leaf":
                vt.leaf_hash(case["leaf"])
            else:
                vt.build_version_tree(case["leaves"])
        assert str(captured.value).startswith(case["expected_error"]), case["name"]


def test_golden_cursor_vectors_sign_verify_and_expire():
    disk = json.loads(GOLDEN_PATH.read_text(encoding="utf-8"))
    for vector in disk["cursor_vectors"]:
        key = vector["key_utf8"].encode("utf-8")
        cursor = dict(vector["cursor"])
        signed = vt.sign_cursor(cursor, key)
        assert signed["mac"] == cursor["mac"]
        vt.verify_cursor(
            signed, key, signed["scope_digest"], signed["repo_id"], signed["tree_root"], vector["now_ms_valid"]
        )
        with pytest.raises(ValueError, match="^CURSOR_EXPIRED"):
            vt.verify_cursor(
                signed, key, signed["scope_digest"], signed["repo_id"], signed["tree_root"], vector["now_ms_expired"]
            )
        tampered = {**signed, "mac": ("0" if signed["mac"][0] != "0" else "1") + signed["mac"][1:]}
        with pytest.raises(ValueError, match="^CURSOR_MAC_INVALID"):
            vt.verify_cursor(
                tampered, key, signed["scope_digest"], signed["repo_id"], signed["tree_root"], vector["now_ms_valid"]
            )


def test_golden_tree_properties_and_boundaries():
    basic = vt.build_version_tree(_basic_leaves())
    assert len(basic["pages"]) == 1
    entries = basic["pages"][0]["entries"]
    assert [entry["path"] for entry in entries] == sorted(entry["path"] for entry in entries)
    assert any(entry["raw_sha256"] != entry["content_sha256"] for entry in entries)
    assert any(entry["mode"] == "120000" for entry in entries)
    assert any(entry["oid_alg"] == "sha1" for entry in entries)
    assert any(entry["oid_alg"] == "sha256" for entry in entries)

    large = vt.build_version_tree([_large_leaf(i) for i in range(2600)])
    assert [page["summary"]["count"] for page in large["pages"]] == [386, 493, 328, 621, 317, 455]
    flattened = [leaf for page in large["pages"] for leaf in page["entries"]]
    assert len(flattened) == 2600
    for page in large["pages"]:
        assert len(page["entries"]) <= vt.MAX_PAGE_ENTRIES
        assert sum(vt.entry_wire_bytes(leaf) for leaf in page["entries"]) <= vt.MAX_PAGE_BYTES
        assert vt.compute_page_hash(page["entries"]) == page["summary"]["page_hash"]

    modified = vt.build_version_tree([_large_leaf(i, i in {3, 127, 380}) for i in range(2600)])
    diff = vt.diff_trees(large, modified)
    assert (diff["skipped_pages"], diff["affected_pages"], len(diff["replacements"])) == (5, 1, 3)
    assert not diff["additions"] and not diff["tombstones"]

    deleted = vt.diff_trees(vt.build_version_tree(_delete_before()), vt.build_version_tree(_delete_after()))
    assert (len(deleted["additions"]), len(deleted["replacements"]), len(deleted["tombstones"])) == (1, 1, 1)
    assert deleted["replacements"][0]["path"] == "src/rebuild.rs"
    assert deleted["tombstones"][0]["path"] == "src/gone.rs"


def test_canonical_path_rules_cover_edge_cases():
    for valid in (
        "README.md",
        "docs/with space.txt",
        "dir/文档 说明.md",
        ".gitignore",
        ".github/workflows/ci.yml",
        "a/b/c/d",
        "COM0",
        "LPT10.txt",
        "foo~bar.txt",
        "longprefix~1.txt",
        "notes~final.txt",
        "a~1~2.txt",
    ):
        vt.validate_canonical_path(valid)
    total_1024 = "/".join(("a" * 255, "b" * 255, "c" * 255, "d" * 253, "ee"))
    total_1025 = "/".join(("a" * 255, "b" * 255, "c" * 255, "d" * 254, "ee"))
    assert (len(total_1024), len(total_1025)) == (1024, 1025)
    vt.validate_canonical_path(total_1024)
    with pytest.raises(ValueError, match="^PATH_TOO_LONG"):
        vt.validate_canonical_path(total_1025)
    with pytest.raises(ValueError, match="^PATH_SEGMENT_TOO_LONG"):
        vt.validate_canonical_path("dir/" + "a" * 256)
    groups = [
        ([""], "PATH_EMPTY"),
        (["a\0b", "a\\b", "C:file", "a/\x01b", "a/\x7fb"], "PATH_INVALID_CHARACTER"),
        (["/leading", "trailing/", "a//b"], "PATH_NOT_CANONICAL"),
        ([".", "..", "../escape", "a/../b"], "PATH_DOT_SEGMENT"),
        (["trailing-space ", "dir/name."], "PATH_SEGMENT_SUFFIX"),
        ([".git/config", "dir/.GIT", "git~1/file", "GIT~1"], "PATH_GIT_CONTROL"),
        (["PROGRA~1", "dir/abc~1.txt"], "PATH_SHORT_NAME"),
        (["dir/COM1", "dir/con.txt", "dir/CON.txt", "dir/NUL.tar.gz", "dir/LPT9.log"], "PATH_RESERVED_NAME"),
    ]
    for paths, code in groups:
        for path in paths:
            with pytest.raises(ValueError, match=f"^{code}"):
                vt.validate_canonical_path(path)


def test_leaf_validation_and_hash_are_stable():
    base = _leaf("docs/file.txt", "100644", "sha1", "b:leaf", b"hello\r\n", b"hello\n", "public")
    digest = vt.leaf_hash(base)
    hasher = hashlib.sha256()
    hasher.update(b"tolfane:leaf:v3\0")
    for field in ("path", "mode", "blob_oid", "oid_alg", "raw_sha256", "content_sha256", "visibility"):
        raw = base[field].encode()
        hasher.update(len(raw).to_bytes(4, "big"))
        hasher.update(raw)
    hasher.update(base["size"].to_bytes(8, "big"))
    assert digest == hasher.hexdigest()
    exact = {**base, "size": vt.MAX_LEAF_SIZE_BYTES}
    assert vt.leaf_hash(exact)
    for mutate, code in (
        ({"mode": "100664"}, "INVALID_FILE_MODE"),
        ({"oid_alg": "sha512"}, "INVALID_OID_ALG"),
        ({"blob_oid": "A" * 40}, "INVALID_BLOB_OID"),
        ({"oid_alg": "sha256"}, "INVALID_BLOB_OID"),
        ({"raw_sha256": "0" * 63}, "INVALID_RAW_SHA256"),
        ({"content_sha256": "G" * 64}, "INVALID_CONTENT_SHA256"),
        ({"size": vt.MAX_LEAF_SIZE_BYTES + 1}, "LEAF_TOO_LARGE"),
        ({"visibility": "internal"}, "INVALID_VISIBILITY"),
    ):
        with pytest.raises(ValueError, match=f"^{code}"):
            vt.leaf_hash({**base, **mutate})
    sha256_leaf = _leaf("docs/sha256.txt", "100755", "sha256", "b:leaf-256", b"x", b"x", "private")
    assert len(vt.leaf_hash(sha256_leaf)) == 64


def test_builder_rejects_duplicates_and_case_collisions():
    with pytest.raises(ValueError, match="^DUPLICATE_PATH"):
        vt.build_version_tree([_plain("src/a.rs", "a", b"x"), _plain("src/a.rs", "a", b"x")])
    for paths in (["Src/A.rs", "src/a.rs"], ["Src/A.rs", "Src/M.rs", "src/a.rs"], ["Ä.txt", "ä.txt"]):
        with pytest.raises(ValueError, match="^PATH_CASE_COLLISION"):
            vt.build_version_tree([_plain(path, path, b"x") for path in paths])


def test_leaves_from_repo_files_fills_defaults_and_preserves_real_fields():
    sha = _sha256(b"hello")
    files = [
        {"path": "a.txt", "sha256": sha, "content_sha256": sha, "size": 5, "mode": "100644"},
        {
            "path": "b.bin",
            "sha256": sha,
            "content_sha256": sha,
            "size": 5,
            "mode": "100755",
            "blob_oid": "1" * 40,
            "oid_alg": "sha1",
            "raw_sha256": sha,
            "visibility": "private",
        },
    ]
    leaves = vt.leaves_from_repo_files(files)
    assert leaves[0] == {
        "path": "a.txt",
        "mode": "100644",
        "blob_oid": sha,
        "oid_alg": "sha256",
        "raw_sha256": sha,
        "content_sha256": sha,
        "size": 5,
        "visibility": "public",
    }
    assert leaves[1]["blob_oid"] == "1" * 40 and leaves[1]["oid_alg"] == "sha1"
    assert leaves[1]["visibility"] == "private" and leaves[1]["mode"] == "100755"
    assert vt.build_version_tree(leaves)["total_entries"] == 2


def test_page_stream_assembler_verifies_stream_and_rejects_bad_states():
    tree = vt.build_version_tree([_large_leaf(i) for i in range(2600)])
    pages = tree["pages"]
    assert len(pages) > 1
    assembler = vt.PageStreamAssembler(tree["tree_root"])
    for index, page in enumerate(pages):
        assert assembler.push_page(index, page, index == len(pages) - 1) is True
    assert assembler.push_page(0, pages[0]) is False
    assert assembler.finalize() == tree

    with pytest.raises(ValueError, match="^PAGE_INDEX_CONFLICT"):
        conflicted = vt.PageStreamAssembler(tree["tree_root"])
        conflicted.push_page(0, pages[0])
        conflicted.push_page(0, pages[1])
    with pytest.raises(ValueError, match="^PAGE_OUT_OF_ORDER"):
        vt.PageStreamAssembler(tree["tree_root"]).push_page(1, pages[1])
    with pytest.raises(ValueError, match="^PAGE_MISSING_BEFORE_LAST"):
        missing = vt.PageStreamAssembler(tree["tree_root"])
        missing.push_page(0, pages[0])
        missing.push_page(2, pages[2], True)
    with pytest.raises(ValueError, match="^PAGE_AFTER_LAST"):
        after = vt.PageStreamAssembler(tree["tree_root"])
        after.push_page(0, pages[0], True)
        after.push_page(1, pages[1])
    with pytest.raises(ValueError, match="^PAGE_STREAM_INCOMPLETE"):
        incomplete = vt.PageStreamAssembler(tree["tree_root"])
        incomplete.push_page(0, pages[0])
        incomplete.finalize()
    with pytest.raises(ValueError, match="^TREE_ROOT_MISMATCH"):
        wrong = vt.PageStreamAssembler("0" * 64)
        for index, page in enumerate(pages):
            wrong.push_page(index, page, index == len(pages) - 1)
        wrong.finalize()
    tampered = json.loads(json.dumps(pages[0]))
    tampered["entries"][0]["size"] += 1
    with pytest.raises(ValueError, match="^PAGE_HASH_MISMATCH"):
        vt.PageStreamAssembler(tree["tree_root"]).push_page(0, tampered)
    empty = vt.PageStreamAssembler(vt.compute_tree_root([]))
    assert empty.finalize()["pages"] == []
    with pytest.raises(ValueError, match="^TREE_ROOT_MISMATCH"):
        vt.PageStreamAssembler("f" * 64).finalize()


def test_supports_all_boundary_sizes_and_schema_content_limits():
    for count in (99_999, 100_000, 100_001, 200_000):
        leaves = [_bulk_leaf(index) for index in range(count)]
        tree = vt.build_version_tree(leaves)
        assert (tree["protocol_version"], tree["total_entries"], tree["total_bytes"]) == (3, count, count)
        assert len(tree["tree_root"]) == 64 and len(tree["pages"]) > 1
        assert tree["pages"][0]["entries"][0]["path"] == "bulk/000000.txt"
        assert tree["pages"][-1]["entries"][-1]["path"] == f"bulk/{count - 1:06}.txt"
        assert sum(len(page["entries"]) for page in tree["pages"]) == count
        summaries = [page["summary"] for page in tree["pages"]]
        assert tree["tree_root"] == vt.compute_tree_root(summaries)
        assert content.manifest_exceeds_limit(None, count, count) is False
        assert content.manifest_exceeds_limit(
            SimpleNamespace(large_manifests=False), count, content.MAX_MANIFEST_BYTES + 1
        )
        assert not content.manifest_exceeds_limit(
            SimpleNamespace(large_manifests=True), count, content.MAX_MANIFEST_BYTES + 1
        )

    files = [
        {
            "path": leaf["path"],
            "sha256": leaf["raw_sha256"],
            "content_sha256": leaf["content_sha256"],
            "size": 1,
            "mode": "100644",
        }
        for leaf in (_bulk_leaf(index) for index in range(200_000))
    ]
    manifest = schemas.RepositoryManifest(
        task_repository_id="repo",
        repository_id="id",
        repo_url="https://example.test/repo.git",
        repo_slug="repo",
        rel_path=".",
        branch_name="main",
        base_commit_sha="a" * 40,
        files=files,
        deleted=[f"deleted/{index}" for index in range(100_001)],
    )
    assert len(manifest.files) == 200_000 and len(manifest.deleted) == 100_001
    receipt = schemas.DeliveryReceipt(
        client_id="c",
        instance_id="i",
        lease_epoch=1,
        expected_state_version=1,
        expected_workspace_revision=0,
        session_generation=0,
        session_revision=0,
        operation_id="op",
        snapshot_id="snap",
        local_scan_id="scan",
        repository_results=[],
        conflicts=[{} for _ in range(100_001)],
        pending_local_changes=[{} for _ in range(100_001)],
    )
    assert len(receipt.conflicts) == 100_001 and len(receipt.pending_local_changes) == 100_001
    with pytest.raises(ValidationError):
        schemas.FileEntry(path="a", sha256="a" * 64, content_sha256="a" * 64, size=64 * 1024 * 1024 + 1)
    with pytest.raises(ValidationError):
        schemas.MissingObjectsRequest(hashes=["a" * 64] * 2001)
    with pytest.raises(ValidationError):
        schemas.Manifest(
            task_id="t",
            session_generation=0,
            session_revision=0,
            repository_set_digest="d",
            repositories=[manifest] * 101,
        )


def _control_files(count=6000):
    files = []
    for index in range(count):
        leaf = _bulk_leaf(index)
        files.append(
            {
                "path": leaf["path"],
                "sha256": leaf["raw_sha256"],
                "content_sha256": leaf["content_sha256"],
                "size": leaf["size"],
                "mode": leaf["mode"],
            }
        )
    return files


def _repository(files, *, branch="main", repo_id="repo-1"):
    return {
        "task_repository_id": repo_id,
        "repository_id": "rid-1",
        "repo_url": "https://example.test/repo.git",
        "repo_slug": "repo",
        "rel_path": ".",
        "branch_name": branch,
        "base_commit_sha": "b" * 40,
        "files": files,
    }


def _snapshot(db, task, snapshot_id, repositories, source="HUMAN_HANDOFF"):
    digest = manifest_store.store_repositories(db, task.id, repositories)
    snapshot = CollaborationSnapshot(
        id=snapshot_id,
        task_id=task.id,
        content_digest=digest,
        source=source,
        manifest_json={
            "protocol_version": 2,
            "snapshot_id": snapshot_id,
            "task_id": task.id,
            "workspace_revision": 1,
            "session_generation": 0,
            "session_revision": 0,
            "repository_set_digest": content.digest(
                [{key: value for key, value in repo.items() if key != "files"} for repo in repositories]
            ),
            "source": source,
        },
    )
    db.add(snapshot)
    db.commit()
    return snapshot, digest


def test_tree_pages_persist_dedup_read_one_page_and_survive_restart(db, monkeypatch):
    task = _seed_task(db)
    files = _control_files()
    repositories = [_repository(files)]
    snapshot, digest = _snapshot(db, task, "snapshot-pages", repositories)

    root = manifest_store.read_tree_root(db, snapshot)
    assert root["indexed"] is True and root["protocol_version"] == 3
    repo_meta = root["repositories"][0]
    expected_tree = vt.build_version_tree(vt.leaves_from_repo_files(files))
    assert repo_meta["tree_root"] == expected_tree["tree_root"]
    assert repo_meta["page_summaries"] == [page["summary"] for page in expected_tree["pages"]]
    assert repo_meta["total_entries"] == 6000 and repo_meta["total_bytes"] == 6000
    assert repo_meta["files_digest"] == files_digest(files)
    assert "files" not in repo_meta and "deleted" not in repo_meta
    assert len(repo_meta["page_summaries"]) > 1
    assert all(len(summary["page_hash"]) == 64 for summary in repo_meta["page_summaries"])

    page_rows = db.query(CollaborationTreePage).filter_by(task_id=task.id, tree_root=repo_meta["tree_root"]).all()
    assert len(page_rows) == len(repo_meta["page_summaries"])
    assert {
        db.query(CollaborationTreePage)
        .filter_by(task_id=task.id, tree_root=repo_meta["tree_root"], page_hash=row.page_hash)
        .count()
        for row in page_rows
    } == {1}
    page_count = db.query(CollaborationTreePage).count()

    # Re-storing the same digest and storing a new digest with the same tree_root
    # must not duplicate page rows.
    assert manifest_store.store_repositories(db, task.id, repositories) == digest
    second_snapshot, second_digest = _snapshot(db, task, "snapshot-pages-2", [_repository(files, branch="feature")])
    assert second_digest != digest
    assert db.query(CollaborationTreePage).count() == page_count
    second_root = manifest_store.read_tree_root(db, second_snapshot)
    assert second_root["repositories"][0]["tree_root"] == repo_meta["tree_root"]

    # Reading a page must not decompress the whole inventory.
    monkeypatch.setattr(
        manifest_store,
        "verified_inventory",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(AssertionError("full inventory decompressed")),
    )
    monkeypatch.setattr(
        manifest_store,
        "read_manifest",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(AssertionError("full manifest read")),
    )
    called = []
    original_decompressor = zstandard.ZstdDecompressor

    def spy_decompressor(*args, **kwargs):
        real = original_decompressor(*args, **kwargs)

        class Wrapper:
            def decompress(self, data, *inner_args, **inner_kwargs):
                called.append(len(data))
                return real.decompress(data, *inner_args, **inner_kwargs)

        return Wrapper()

    monkeypatch.setattr(manifest_store.zstandard, "ZstdDecompressor", spy_decompressor)
    page_zero = manifest_store.snapshot_page(db, snapshot, "repo-1", 0)
    row_zero = db.get(CollaborationTreePage, (task.id, repo_meta["tree_root"], 0))
    assert called == [len(row_zero.entries_zstd)]
    assert page_zero["page_index"] == 0 and page_zero["next_cursor"]
    assert page_zero["range"]["first_path"] == repo_meta["page_summaries"][0]["first_path"]
    assert page_zero["page_hash"] == repo_meta["page_summaries"][0]["page_hash"]
    assert len(page_zero["entries"]) <= vt.MAX_PAGE_ENTRIES

    # Walk all pages through signed cursors and verify the recovered stream.
    batches = [list(page_zero["entries"])]
    current = page_zero
    while not current["is_last"]:
        current = manifest_store.snapshot_page(
            db, snapshot, "repo-1", current["page_index"] + 1, current["next_cursor"]
        )
        assert current["page_index"] == len(batches)
        batches.append(list(current["entries"]))
    assert sum(len(entries) for entries in batches) == 6000
    rebuilt = vt.PageStreamAssembler(repo_meta["tree_root"])
    for index, (summary, entries) in enumerate(zip(repo_meta["page_summaries"], batches, strict=True)):
        rebuilt.push_page(
            index,
            {"summary": summary, "entries": entries},
            index == len(repo_meta["page_summaries"]) - 1,
        )
    assert rebuilt.finalize()["tree_root"] == repo_meta["tree_root"]
    assert len(called) == len(batches)

    # Simulate a process restart with a fresh Session reading persisted pages.
    db.commit()
    engine = db.get_bind()
    with Session(bind=engine) as fresh:
        fresh_root = manifest_store.read_tree_root(fresh, snapshot)
        assert fresh_root["repositories"][0]["tree_root"] == repo_meta["tree_root"]
        fresh_page = manifest_store.snapshot_page(fresh, snapshot, "repo-1", 0)
        assert fresh_page["entries"] == page_zero["entries"]
        raw_page = manifest_store.read_tree_page(fresh, task.id, repo_meta["tree_root"], 1)
        assert raw_page["summary"] == repo_meta["page_summaries"][1]
        assert len(called) == len(batches) + 2


def test_legacy_snapshot_rebuilds_tree_root_once(db, monkeypatch):
    task = _seed_task(db)
    files = _control_files(2600)
    repositories = [_repository(files)]
    digest, packed = manifest_store.pack_repositories(repositories)
    db.add(CollaborationManifest(task_id=task.id, content_digest=digest, repositories_zstd=packed))
    snapshot = CollaborationSnapshot(
        id="legacy-snapshot",
        task_id=task.id,
        content_digest=digest,
        source="HUMAN_HANDOFF",
        manifest_json={"snapshot_id": "legacy-snapshot", "repository_set_digest": "legacy"},
    )
    db.add(snapshot)
    db.commit()
    assert db.get(CollaborationTreeRoot, (task.id, digest)) is None
    assert db.query(CollaborationTreePage).count() == 0
    root = manifest_store.read_tree_root(db, snapshot)
    db.commit()
    assert root["indexed"] and root["repositories"][0]["tree_root"].__len__() == 64
    assert db.get(CollaborationTreeRoot, (task.id, digest)) is not None
    page_count = db.query(CollaborationTreePage).count()
    assert page_count == len(root["repositories"][0]["page_summaries"]) > 0
    monkeypatch.setattr(
        manifest_store,
        "verified_inventory",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(AssertionError("rebuilt twice")),
    )
    again = manifest_store.read_tree_root(db, snapshot)
    assert again["repositories"][0] == root["repositories"][0]
    assert db.query(CollaborationTreePage).count() == page_count


def test_snapshot_tree_and_page_endpoints_reject_tampered_and_cross_bound_cursors(db):
    task = _seed_task(db)
    files = _control_files()
    repositories = [_repository(files)]
    snapshot, _ = _snapshot(db, task, "snapshot-a", repositories)
    other, _ = _snapshot(db, task, "snapshot-b", repositories)

    tree = service.get_snapshot_tree(db, task, "snapshot-a")
    assert tree["snapshot_id"] == "snapshot-a" and tree["protocol_version"] == 3
    repo_ref = tree["repositories"][0]
    for field in ("tree_root", "total_entries", "total_bytes", "page_summaries", "protocol_version"):
        assert field in repo_ref
    assert repo_ref["total_entries"] == 6000 and len(repo_ref["page_summaries"]) > 1

    first = service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 0)
    assert first["page_index"] == 0 and first["is_last"] is False
    second = service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 1, first["next_cursor"])
    assert second["page_index"] == 1 and second["root"] == repo_ref["tree_root"]
    assert sum(len(p["entries"]) for p in (first, second)) <= vt.MAX_PAGE_ENTRIES * 2

    def expect(code, status, call):
        with pytest.raises(service.CollaborationError) as captured:
            call()
        assert captured.value.code == code, captured.value.code
        assert captured.value.status_code == status

    expect("CURSOR_REQUIRED", 400, lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 1))
    expect("PAGE_NOT_FOUND", 404, lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 9999))
    expect("REPOSITORY_NOT_FOUND", 404, lambda: service.get_snapshot_page(db, task, "snapshot-a", "missing", 0))
    expect(
        "CURSOR_PAGE_MISMATCH",
        400,
        lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 2, first["next_cursor"]),
    )

    decoded = manifest_store._decode_cursor(first["next_cursor"])
    tampered = {**decoded, "mac": ("0" if decoded["mac"][0] != "0" else "1") + decoded["mac"][1:]}
    expect(
        "CURSOR_MAC_INVALID",
        403,
        lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 1, manifest_store._encode_cursor(tampered)),
    )
    expect(
        "CURSOR_INVALID",
        403,
        lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 1, "not-a-valid-cursor"),
    )
    expect(
        "CURSOR_SCOPE_MISMATCH",
        403,
        lambda: service.get_snapshot_page(db, task, "snapshot-b", "repo-1", 1, first["next_cursor"]),
    )

    key = manifest_store.cursor_key()
    scope = manifest_store._scope_digest(snapshot, "snapshot-a")
    summary_next = repo_ref["page_summaries"][1]

    def signed(**overrides):
        cursor = {
            "scope_digest": scope,
            "repo_id": "repo-1",
            "tree_root": repo_ref["tree_root"],
            "page_index": 1,
            "range_start": summary_next["first_path"],
            "expires_at_ms": manifest_store._now_ms() + 60_000,
            "mac": "",
        }
        cursor.update(overrides)
        return manifest_store._encode_cursor(vt.sign_cursor(cursor, key))

    expect(
        "CURSOR_REPO_MISMATCH",
        403,
        lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 1, signed(repo_id="repo-other")),
    )
    expect(
        "CURSOR_ROOT_MISMATCH",
        403,
        lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 1, signed(tree_root="0" * 64)),
    )
    expired = manifest_store._encode_cursor(
        vt.sign_cursor(
            {
                "scope_digest": scope,
                "repo_id": "repo-1",
                "tree_root": repo_ref["tree_root"],
                "page_index": 1,
                "range_start": summary_next["first_path"],
                "expires_at_ms": manifest_store._now_ms() - 1,
                "mac": "",
            },
            key,
        )
    )
    expect(
        "CURSOR_EXPIRED",
        403,
        lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 1, expired),
    )
    expect(
        "CURSOR_RANGE_MISMATCH",
        400,
        lambda: service.get_snapshot_page(db, task, "snapshot-a", "repo-1", 1, signed(range_start="wrong/path")),
    )


def test_page_tamper_and_missing_page_are_detected(db):
    task = _seed_task(db)
    files = _control_files(2600)
    repositories = [_repository(files)]
    snapshot, _ = _snapshot(db, task, "snapshot-tamper", repositories)
    root = manifest_store.read_tree_root(db, snapshot)
    tree_root = root["repositories"][0]["tree_root"]
    row = db.get(CollaborationTreePage, (task.id, tree_root, 0))
    original = row.entries_zstd
    row.entries_zstd = zstandard.ZstdCompressor().compress(b"[]")
    db.commit()
    with pytest.raises(ValueError, match="^PAGE_HASH_MISMATCH"):
        manifest_store.read_tree_page(db, task.id, tree_root, 0)
    row.entries_zstd = original
    db.commit()
    assert manifest_store.read_tree_page(db, task.id, tree_root, 0)["entries"]
    with pytest.raises(ValueError, match="^TREE_PAGE_NOT_FOUND"):
        manifest_store.read_tree_page(db, task.id, tree_root, 99)
    row.entries_zstd = zstandard.ZstdCompressor().compress(b"[]")
    db.commit()
    with pytest.raises(service.CollaborationError) as captured:
        service.get_snapshot_page(db, task, "snapshot-tamper", "repo-1", 0)
    assert captured.value.code == "PAGE_HASH_MISMATCH"
    row.entries_zstd = original
    db.commit()
    db.delete(row)
    db.commit()
    with pytest.raises(ValueError, match="^TREE_PAGE_NOT_FOUND"):
        manifest_store.read_tree_page(db, task.id, tree_root, 0)
    with pytest.raises(service.CollaborationError) as captured:
        service.get_snapshot_page(db, task, "snapshot-tamper", "repo-1", 0)
    assert captured.value.code == "TREE_PAGE_NOT_FOUND"


def test_diff_by_pages_skips_unchanged_pages_and_matches_full_delta(db, monkeypatch):
    task = _seed_task(db)
    base_files = _control_files(2600)
    base_repo = _repository(base_files)
    base_snapshot, _ = _snapshot(db, task, "snapshot-base", [base_repo])
    modified_files = [dict(item) for item in base_files]
    modified_files[3]["sha256"] = _sha256(b"changed-3")
    modified_files[3]["content_sha256"] = _sha256(b"changed-3")
    modified_files[127]["sha256"] = _sha256(b"changed-127")
    modified_files[127]["content_sha256"] = _sha256(b"changed-127")
    modified_files[127]["size"] = 4
    modified_files.pop(380)
    target_repo = _repository(modified_files)
    target = {
        **base_snapshot.manifest_json,
        "snapshot_id": "snapshot-target",
        "task_id": task.id,
        "repositories": [target_repo],
    }
    target_snapshot, _ = _snapshot(db, task, "snapshot-target", [target_repo])
    base_root = manifest_store.read_tree_root(db, base_snapshot)
    assert len(base_root["repositories"][0]["page_summaries"]) > 1

    loaded = []
    original_load = manifest_store.read_tree_page

    def spy_load(db_arg, task_id, tree_root, page_index):
        loaded.append(page_index)
        return original_load(db_arg, task_id, tree_root, page_index)

    monkeypatch.setattr(manifest_store, "read_tree_page", spy_load)
    patch = manifest_store.diff_snapshots_by_pages(db, base_snapshot, target_snapshot)
    assert patch["skipped_pages"] > 0 and patch["affected_pages"] >= 1
    assert len(loaded) < 2 * len(base_root["repositories"][0]["page_summaries"])
    change = patch["repositories"][0]
    assert [item["path"] for item in change["files"]] == sorted(item["path"] for item in change["files"])
    by_path = {item["path"]: item for item in change["files"]}
    assert by_path["bulk/000003.txt"]["size"] == 1
    assert by_path["bulk/000127.txt"]["size"] == 4
    assert change["deleted"] == ["bulk/000380.txt"]

    from app.domains.workspace_collaboration import delta

    def fake_get_snapshot(db_arg, task_id, snapshot_id):
        if snapshot_id == "snapshot-base":
            return manifest_store.read_manifest(db_arg, base_snapshot)
        raise AssertionError("full base manifest must not be loaded")

    monkeypatch.setattr(service, "get_snapshot", fake_get_snapshot)
    result = delta.for_download(db, task.id, "snapshot-base", target)
    assert result["delta"] == {"base_snapshot_id": "snapshot-base"}
    repo_result = result["repositories"][0]
    assert {item["path"] for item in repo_result["files"]} == {
        "bulk/000003.txt",
        "bulk/000127.txt",
    }
    assert repo_result["deleted"] == ["bulk/000380.txt"]
    monkeypatch.setattr(
        service,
        "get_snapshot",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(AssertionError("missing fast path")),
    )
    direct = delta.between(
        {**base_snapshot.manifest_json, "repositories": [base_repo]},
        target,
        db=db,
        base_snapshot=base_snapshot,
        target_snapshot=target_snapshot,
    )
    assert direct["delta"] == {"base_snapshot_id": "snapshot-base"}


def test_permit_reads_persisted_proofs_without_decompressing_inventory(db, monkeypatch):
    task = _seed_task(db)
    files = _control_files(2600)
    repositories = [_repository(files)]
    snapshot, digest = _snapshot(db, task, "snapshot-permit", repositories)
    monkeypatch.setattr(permit, "_proofs", {})
    monkeypatch.setattr(
        manifest_store,
        "verified_inventory",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(AssertionError("inventory decompressed")),
    )
    proof = permit._verified_repositories(db, snapshot)
    assert proof == (
        (
            "repo-1",
            "rid-1",
            "main",
            ".",
            "b" * 40,
            manifest_store.files_digest(files),
        ),
    )
    assert permit._verified_repositories(db, snapshot) is proof

    # Tampering with the compressed inventory bytes is still detected cheaply.
    row = db.get(CollaborationManifest, (task.id, digest))
    row.repositories_zstd = zstandard.ZstdCompressor().compress(b"[]")
    db.commit()
    with pytest.raises(ValueError, match="digest differs"):
        permit._verified_repositories(db, snapshot)


def test_legacy_permit_fallback_and_tree_metadata_tamper_rejected(db):
    task = _seed_task(db)
    files = _control_files(2600)
    repositories = [_repository(files)]
    digest, packed = manifest_store.pack_repositories(repositories)
    db.add(CollaborationManifest(task_id=task.id, content_digest=digest, repositories_zstd=packed))
    snapshot = CollaborationSnapshot(
        id="snapshot-legacy-permit",
        task_id=task.id,
        content_digest=digest,
        source="HUMAN_HANDOFF",
        manifest_json={"snapshot_id": "snapshot-legacy-permit"},
    )
    db.add(snapshot)
    db.commit()
    proof = permit._verified_repositories(db, snapshot)
    assert proof[0][-1] == manifest_store.files_digest(files)
    row = db.get(CollaborationTreeRoot, (task.id, digest))
    meta = json.loads(json.dumps(row.repositories_meta_json))
    meta["repositories"][0]["tree_root"] = "0" * 64
    row.repositories_meta_json = meta
    db.commit()
    with pytest.raises(ValueError, match="TREE_ROOT_MISMATCH"):
        manifest_store.read_tree_root(db, snapshot)

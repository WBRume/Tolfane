"""Pytest coverage for scale_tools seed/advance helpers on temporary bare repos."""

from __future__ import annotations

import argparse
import ast
import hashlib
import json
import os
import posixpath
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

import pytest

_ENGINE_DIR = Path(__file__).resolve().parents[1]
if str(_ENGINE_DIR) not in sys.path:
    sys.path.insert(0, str(_ENGINE_DIR))

from scale_tools import GENERATOR_VERSION
from scale_tools.advance import (
    AdvanceError,
    BaselineMismatchError,
    PatchShaMismatchError,
    TreeMismatchError,
    advance_repo,
    register_parser as register_advance_parser,
)
from scale_tools.common import (
    ALLOWED_REF_PREFIX,
    GitError,
    ls_tree_entries,
    parse_diff_tree_z,
    run_git,
    sha256_bytes,
    sha256_file,
    validate_qa_ref,
    validate_rel_prefix,
)
from scale_tools.seed import register_parser as register_seed_parser, seed_repo

GIT = "git"
PREFIX = "qa_scale_gen"
SEED = 20261230
BASE_FILES = {
    "src/service/app.py": b"VALUE = 1\n\n\ndef run() -> int:\n    return VALUE\n",
    "src/service/client.ts": b"export const client: string = 'real';\n",
    "README.md": b"# Real fixture\n\nReal files only.\n",
}


def _rev_parse(repo: Path, rev: str) -> str:
    res = run_git(repo, ["rev-parse", "--verify", rev], git_bin=GIT, check=False)
    assert res.returncode == 0, f"rev-parse failed for {rev}: {res.stderr.decode('utf-8', 'replace')}"
    return res.stdout.decode("ascii").strip()


def _entries_by_path(repo: Path, rev: str) -> dict[str, dict]:
    return {e["path"]: e for e in ls_tree_entries(repo, rev, git_bin=GIT)}


def _blob_bytes(repo: Path, oid: str) -> bytes:
    return run_git(repo, ["cat-file", "blob", oid], git_bin=GIT).stdout


def _init_bare(
    tmp_path: Path, name: str = "repo.git", files: dict[str, bytes] | None = None
) -> tuple[Path, str]:
    bare = tmp_path / name
    run_git(tmp_path, ["init", "--bare", "--quiet", str(bare)], git_bin=GIT)
    payload = bytearray(
        b"commit refs/heads/main\n"
        b"committer Test <test@example.invalid> 1700000000 +0000\n"
        b"data 5\nbase\n"
    )
    source_files = BASE_FILES if files is None else files
    for path, content in source_files.items():
        if not content.endswith(b"\n"):
            content = content + b"\n"
        payload += f"M 100644 inline {path}\n".encode("utf-8")
        payload += b"data %d\n" % len(content) + content
    payload += b"done\n"
    res = subprocess.run(
        [GIT, "-C", str(bare), "fast-import", "--quiet", "--done"],
        input=bytes(payload),
        capture_output=True,
    )
    assert res.returncode == 0, res.stderr.decode("utf-8", "replace")
    return bare, _rev_parse(bare, "refs/heads/main")


@pytest.fixture()
def seeded(tmp_path: Path) -> dict:
    bare, source_sha = _init_bare(tmp_path)
    ref = ALLOWED_REF_PREFIX + "scale/seed-advance"
    stats = seed_repo(bare, ref, source_sha, 32, SEED)
    assert stats["synthetic_paths"] == 29
    return {"bare": bare, "ref": ref, "source_sha": source_sha, "stats": stats, "path": tmp_path}


def test_validate_helpers() -> None:
    ok = ALLOWED_REF_PREFIX + "suite/one"
    assert validate_qa_ref(ok) == ok
    bad_refs = [
        "refs/heads/main",
        ALLOWED_REF_PREFIX,
        ALLOWED_REF_PREFIX + "../escape",
        ALLOWED_REF_PREFIX + "a/../b",
        ALLOWED_REF_PREFIX + "bad space",
        ALLOWED_REF_PREFIX + "bad\tname",
        ALLOWED_REF_PREFIX + "ctrl\x01name",
        ALLOWED_REF_PREFIX + "tilde~name",
        ALLOWED_REF_PREFIX + "colon:name",
        ALLOWED_REF_PREFIX + "x.lock",
        "refs/heads/qa/path-b/other",
    ]
    for ref in bad_refs:
        with pytest.raises(ValueError):
            validate_qa_ref(ref)

    assert validate_rel_prefix("qa_scale_gen") == "qa_scale_gen"
    assert validate_rel_prefix("./qa_scale_gen/") == "qa_scale_gen"
    assert validate_rel_prefix("qa\\scale//gen/") == "qa/scale/gen"
    for prefix in ["", "/abs", "C:/abs", "a/../b", "../up", ".git", "a/.git/b", "a b", "a\x00b"]:
        with pytest.raises(ValueError):
            validate_rel_prefix(prefix)


def test_parse_and_hash_helpers(tmp_path: Path) -> None:
    bare, source = _init_bare(tmp_path)
    entries = ls_tree_entries(bare, source, git_bin=GIT)
    assert {e["path"] for e in entries} == set(BASE_FILES)
    assert all(
        e["mode"] == "100644" and e["kind"] == "blob" and e["size"] > 0 for e in entries
    )
    assert parse_diff_tree_z(b"") == []
    with pytest.raises(ValueError):
        parse_diff_tree_z(b"not-a-record")
    with pytest.raises(ValueError):
        parse_diff_tree_z(b":100644 100644 a b M\0only-one-side\0extra\0")

    sample = tmp_path / "sample.bin"
    sample.write_bytes(b"hello scale tools")
    expected = hashlib.sha256(b"hello scale tools").hexdigest()
    assert sha256_bytes(b"hello scale tools") == expected
    assert sha256_file(sample) == expected


def test_seed_builds_tree_and_stats(seeded: dict) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    source_sha: str = seeded["source_sha"]
    stats: dict = seeded["stats"]

    entries = ls_tree_entries(bare, ref, git_bin=GIT)
    by_path = {e["path"]: e for e in entries}
    assert len(entries) == len(by_path) == 32
    synthetic = [e for e in entries if e["path"].startswith(PREFIX + "/")]
    real = [e for e in entries if not e["path"].startswith(PREFIX + "/")]
    assert len(synthetic) == 29 and len(real) == 3

    assert stats["ref"] == ref
    assert stats["source_sha"] == source_sha
    assert stats["commit_sha"] == _rev_parse(bare, ref)
    assert stats["tree_sha"] == _rev_parse(bare, ref + "^{tree}")
    assert stats["git_tracked_paths"] == 32
    assert stats["visible_paths"] == 32
    assert stats["real_paths"] == 3
    assert stats["synthetic_paths"] == 29
    assert stats["synthetic_ratio"] == round(29 / 32, 6)
    assert stats["unique_blobs"] == len({e["oid"] for e in entries}) == 32
    assert stats["total_bytes"] == sum(e["size"] for e in entries)
    assert stats["disk_free_bytes"] > 0
    assert stats["generator_version"] == GENERATOR_VERSION == "scale-tools-v1"
    assert stats["seed"] == SEED
    json.dumps(stats)
    assert _rev_parse(bare, ref + "^") == source_sha

    dirs: set[str] = set()
    for path in by_path:
        parts = path.split("/")
        for k in range(1, len(parts)):
            dirs.add("/".join(parts[:k]))
    assert stats["dir_count"] == len(dirs)

    assert stats["size_buckets"]["small"] > 0
    assert stats["size_buckets"]["medium"] > 0
    assert stats["size_buckets"]["large"] > 0
    assert sum(stats["size_buckets"].values()) == 32
    expected_buckets = Counter(
        "small" if e["size"] < 2048 else ("medium" if e["size"] < 32768 else "large")
        for e in entries
    )
    assert stats["size_buckets"] == {k: expected_buckets[k] for k in ("small", "medium", "large")}

    depths = Counter(len(e["path"].split("/")) for e in synthetic)
    assert set(depths) == {3, 4, 5}
    assert stats["depth_distribution"] == {str(k): depths[k] for k in sorted(depths)}
    assert sum(stats["depth_distribution"].values()) == 29

    path_pattern = re.compile(
        rf"^{re.escape(PREFIX)}/pkg_\d{{3}}/(?:sub_\d{{2}}/)?(?:deep_\d{{2}}/)?"
        r"mod_\d{4}\.(py|ts|json|md)$"
    )
    all_paths = set(by_path)
    py_imports: list[tuple[str, str]] = []
    ts_imports: list[tuple[str, str]] = []
    py_sources: dict[str, str] = {}
    ts_sources: dict[str, str] = {}
    for entry in synthetic:
        path = entry["path"]
        assert path_pattern.match(path), path
        data = _blob_bytes(bare, entry["oid"])
        assert data and entry["size"] == len(data)
        content = data.decode("utf-8")
        assert str(SEED) in content
        suffix = path.rsplit(".", 1)[-1]
        if suffix == "py":
            py_sources[path] = content
            tree = ast.parse(content, filename=path)
            for node in ast.walk(tree):
                if isinstance(node, ast.ImportFrom) and node.level >= 1 and node.module:
                    target = posixpath.join(
                        posixpath.dirname(path), node.module.replace(".", "/") + ".py"
                    )
                    py_imports.append((path, target))
                    assert target in all_paths, f"{path} imports missing {target}"
        elif suffix == "json":
            obj = json.loads(content)
            assert obj["seed"] == SEED and obj["uid"] and obj["path"] == path
        elif suffix == "md":
            assert content.startswith("# ")
        elif suffix == "ts":
            ts_sources[path] = content
            assert "export " in content
            for target in re.findall(r'from\s+"\./([^"]+)"', content):
                resolved = posixpath.join(posixpath.dirname(path), target)
                if resolved not in all_paths and resolved + ".ts" in all_paths:
                    resolved = resolved + ".ts"
                ts_imports.append((path, resolved))
                assert resolved in all_paths, f"{path} imports missing {resolved}"

    assert any(
        "def render_" in py_sources[src] and "def compute_" in py_sources[target]
        for src, target in py_imports
    )
    assert any(
        "def test_group_" in py_sources[src] and "def render_" in py_sources[target]
        for src, target in py_imports
    )
    assert any(
        "export function render_" in ts_sources[src]
        and "export function compute_" in ts_sources[target]
        for src, target in ts_imports
    )
    assert any(
        "export function test_group_" in ts_sources[src]
        and "export function render_" in ts_sources[target]
        for src, target in ts_imports
    )


def test_seed_cli_out_writes_json(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    bare, source = _init_bare(tmp_path)
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd")
    assert register_seed_parser(sub) is not None
    out = tmp_path / "out" / "seed.json"
    args = parser.parse_args(
        [
            "seed",
            str(bare),
            "--ref",
            ALLOWED_REF_PREFIX + "cli/seed",
            "--source-sha",
            source,
            "--target-count",
            "10",
            "--seed",
            "7",
            "--out",
            str(out),
        ]
    )
    assert args.func(args) == 0
    printed = json.loads(capsys.readouterr().out)
    written = json.loads(out.read_text(encoding="utf-8"))
    assert printed == written
    assert printed["synthetic_paths"] == 7
    assert printed["git_tracked_paths"] == 10
    assert printed["seed"] == 7


def test_seed_rejects_existing_ref(seeded: dict) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    before = _rev_parse(bare, ref)
    with pytest.raises(ValueError, match="already exists"):
        seed_repo(bare, ref, seeded["stats"]["source_sha"], 64, 1)
    assert _rev_parse(bare, ref) == before


def test_seed_rejects_disallowed_ref(tmp_path: Path) -> None:
    bare, source = _init_bare(tmp_path)
    bad_refs = [
        "refs/heads/main",
        ALLOWED_REF_PREFIX,
        ALLOWED_REF_PREFIX + "../escape",
        ALLOWED_REF_PREFIX + "has space",
        ALLOWED_REF_PREFIX + "bad\x01ctl",
        "refs/heads/qa/path-b/other",
    ]
    for bad_ref in bad_refs:
        with pytest.raises(ValueError):
            seed_repo(bare, bad_ref, source, 5, 1)
    refs = (
        run_git(bare, ["for-each-ref", "--format=%(refname)"], git_bin=GIT)
        .stdout.decode("utf-8")
        .split()
    )
    assert refs == ["refs/heads/main"]


def test_seed_target_not_greater_than_existing(tmp_path: Path) -> None:
    bare, source = _init_bare(tmp_path)

    ref_small = ALLOWED_REF_PREFIX + "scale/small-target"
    stats = seed_repo(bare, ref_small, source, 2, 11)
    assert stats["commit_sha"] == source
    assert stats["tree_sha"] == _rev_parse(bare, source + "^{tree}")
    assert stats["git_tracked_paths"] == 3
    assert stats["visible_paths"] == 3
    assert stats["real_paths"] == 3
    assert stats["synthetic_paths"] == 0
    assert stats["synthetic_ratio"] == 0.0
    assert stats["depth_distribution"] == {}
    assert _rev_parse(bare, ref_small) == source

    ref_equal = ALLOWED_REF_PREFIX + "scale/equal-target"
    stats_eq = seed_repo(bare, ref_equal, source, 3, 12)
    assert stats_eq["commit_sha"] == source
    assert stats_eq["synthetic_paths"] == 0
    assert _rev_parse(bare, ref_equal) == source

    ref_ext = ALLOWED_REF_PREFIX + "scale/extend"
    stats_ext = seed_repo(bare, ref_ext, source, 40, 99)
    assert stats_ext["git_tracked_paths"] == 40
    assert stats_ext["real_paths"] == 3
    assert stats_ext["synthetic_paths"] == 37
    assert stats_ext["unique_blobs"] == 40
    assert _rev_parse(bare, ref_ext + "^") == source

    ref_more = ALLOWED_REF_PREFIX + "scale/extend-more"
    stats_more = seed_repo(bare, ref_more, stats_ext["commit_sha"], 45, 100)
    assert stats_more["source_sha"] == stats_ext["commit_sha"]
    assert stats_more["git_tracked_paths"] == 45
    assert stats_more["real_paths"] == 3
    assert stats_more["synthetic_paths"] == 42
    assert stats_more["unique_blobs"] == 45
    paths = [e["path"] for e in ls_tree_entries(bare, ref_more, git_bin=GIT)]
    assert len(paths) == len(set(paths)) == 45
    assert _rev_parse(bare, ref_more + "^") == stats_ext["commit_sha"]


def test_advance_noop_same_tree(seeded: dict) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    old_sha: str = seeded["stats"]["commit_sha"]
    old_tree: str = seeded["stats"]["tree_sha"]

    res = advance_repo(bare, ref, old_sha, "noop_same_tree", seed=101, git_bin=GIT)
    assert res["ref"] == ref and res["mode"] == "noop_same_tree"
    assert res["old_sha"] == old_sha
    assert res["new_sha"] != old_sha
    assert res["old_tree"] == res["new_tree"] == old_tree
    assert res["changed_paths_count"] == 0 and res["changes"] == []
    assert res["ops_summary"] == {"same_tree": 1}
    assert res["advanced_at_utc_ms"] > 0
    json.dumps(res)
    assert _rev_parse(bare, ref) == res["new_sha"]
    assert _rev_parse(bare, ref + "^") == old_sha

    with pytest.raises(BaselineMismatchError):
        advance_repo(bare, ref, old_sha, "noop_same_tree", seed=102, git_bin=GIT)
    assert _rev_parse(bare, ref) == res["new_sha"]


def test_advance_pure_replace(seeded: dict) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    old_sha: str = seeded["stats"]["commit_sha"]
    old_entries = _entries_by_path(bare, old_sha)

    res = advance_repo(bare, ref, old_sha, "pure_replace", k=5, seed=99, git_bin=GIT)
    assert res["ops_summary"] == {"replace": 5}
    assert res["changed_paths_count"] == 5
    assert len(res["changes"]) == 5
    assert res["new_tree"] != res["old_tree"]
    new_entries = _entries_by_path(bare, res["new_sha"])
    new_contents: list[bytes] = []
    for change in res["changes"]:
        assert change["status"] == "M"
        assert change["old_mode"] == change["new_mode"] == "100644"
        assert change["old_oid"] != change["new_oid"]
        assert change["old_oid"] == old_entries[change["path"]]["oid"]
        assert new_entries[change["path"]]["oid"] == change["new_oid"]
        new_contents.append(_blob_bytes(bare, change["new_oid"]))
        assert new_contents[-1] != _blob_bytes(bare, change["old_oid"])
    assert len(set(new_contents)) == 5
    assert _rev_parse(bare, ref) == res["new_sha"]
    assert _rev_parse(bare, ref + "^") == old_sha
    assert _rev_parse(bare, ref + "^{tree}") == res["new_tree"]

    with pytest.raises(BaselineMismatchError):
        advance_repo(bare, ref, old_sha, "pure_replace", k=5, seed=100, git_bin=GIT)
    assert _rev_parse(bare, ref) == res["new_sha"]


def test_advance_mixed(seeded: dict) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    old_sha: str = seeded["stats"]["commit_sha"]
    old_entries = _entries_by_path(bare, old_sha)

    res = advance_repo(bare, ref, old_sha, "mixed", k=10, seed=7, git_bin=GIT)
    assert res["ops_summary"] == {
        "replace": 2,
        "add": 2,
        "delete": 2,
        "mode": 2,
        "rename": 2,
    }
    changes = res["changes"]
    assert res["changed_paths_count"] == len(changes) == 12
    by_status: dict[str, list[dict]] = {"A": [], "D": [], "M": []}
    for change in changes:
        by_status[change["status"]].append(change)
    assert len(by_status["A"]) == 4
    assert len(by_status["D"]) == 4
    assert len(by_status["M"]) == 4

    modified = by_status["M"]
    content_changes = [c for c in modified if c["old_oid"] != c["new_oid"]]
    mode_changes = [
        c for c in modified if c["old_oid"] == c["new_oid"] and c["old_mode"] != c["new_mode"]
    ]
    assert len(content_changes) == 2
    assert len(mode_changes) == 2
    for change in mode_changes:
        assert {change["old_mode"], change["new_mode"]} == {"100644", "100755"}

    old_oids = {e["oid"] for e in old_entries.values()}
    renamed_adds = [c for c in by_status["A"] if c["new_oid"] in old_oids]
    fresh_adds = [c for c in by_status["A"] if c["new_oid"] not in old_oids]
    assert len(renamed_adds) == 2 and len(fresh_adds) == 2
    deleted_oids = {c["old_oid"] for c in by_status["D"]}
    for change in renamed_adds:
        assert change["new_oid"] in deleted_oids
    for change in by_status["A"]:
        assert change["old_oid"].startswith("0000")
        assert change["path"].startswith(PREFIX + "/advance/")
    for change in by_status["D"]:
        assert change["new_oid"].startswith("0000")
        assert change["old_oid"] == old_entries[change["path"]]["oid"]

    new_entries = _entries_by_path(bare, res["new_sha"])
    for change in by_status["D"]:
        assert change["path"] not in new_entries
    for change in by_status["A"]:
        assert new_entries[change["path"]]["oid"] == change["new_oid"]
    assert _rev_parse(bare, ref) == res["new_sha"]
    assert _rev_parse(bare, ref + "^") == old_sha

    with pytest.raises(BaselineMismatchError):
        advance_repo(bare, ref, old_sha, "mixed", k=5, seed=8, git_bin=GIT)
    assert _rev_parse(bare, ref) == res["new_sha"]


def test_advance_delete_recreate(seeded: dict) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    old_sha: str = seeded["stats"]["commit_sha"]

    res = advance_repo(bare, ref, old_sha, "delete_recreate", k=4, seed=5, git_bin=GIT)
    assert res["ops_summary"]["added"] == 4
    deleted_count = res["ops_summary"]["deleted"]
    assert deleted_count > 0
    changes = res["changes"]
    deleted = [c for c in changes if c["status"] == "D"]
    added = [c for c in changes if c["status"] == "A"]
    assert len(deleted) == deleted_count
    assert len(added) == 4
    assert len(changes) == deleted_count + 4

    dirs = {posixpath.dirname(c["path"]) for c in added}
    assert len(dirs) == 1
    recreated_dir = dirs.pop()
    old_entries = _entries_by_path(bare, old_sha)
    expected_deleted = sorted(p for p in old_entries if p.startswith(recreated_dir + "/"))
    assert sorted(c["path"] for c in deleted) == expected_deleted
    new_entries = _entries_by_path(bare, res["new_sha"])
    for path in expected_deleted:
        assert path not in new_entries
    for change in added:
        assert change["path"].startswith(recreated_dir + "/rebuilt_")
        assert change["path"] in new_entries
    under_dir = [p for p in new_entries if p.startswith(recreated_dir + "/")]
    assert sorted(under_dir) == sorted(c["path"] for c in added)
    assert _rev_parse(bare, ref) == res["new_sha"]
    assert _rev_parse(bare, ref + "^") == old_sha

    second = advance_repo(
        bare, ref, res["new_sha"], "delete_recreate", k=3, seed=6, subdir=PREFIX + "/pkg_002", git_bin=GIT
    )
    assert second["ops_summary"] == {"deleted": 8, "added": 3}
    assert {c["status"] for c in second["changes"]} == {"A", "D"}
    assert all(
        c["path"].startswith(PREFIX + "/pkg_002/") for c in second["changes"]
    )
    assert _rev_parse(bare, ref + "^") == res["new_sha"]


def test_advance_patch_success_and_guards(seeded: dict, tmp_path: Path) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    old_sha: str = seeded["stats"]["commit_sha"]

    work = tmp_path / "work"
    run_git(
        tmp_path,
        ["-c", "core.autocrlf=false", "clone", "--quiet", "--no-checkout", str(bare), str(work)],
        git_bin=GIT,
    )
    run_git(
        work,
        ["-c", "core.autocrlf=false", "checkout", "--quiet", "--detach", old_sha],
        git_bin=GIT,
    )
    readme = work / "README.md"
    readme.write_bytes(readme.read_bytes() + b"\nPatched line from scale tools.\n")
    new_file = work / "docs" / "patched_note.md"
    new_file.parent.mkdir(parents=True, exist_ok=True)
    new_file.write_bytes(b"# Patched note\n\nAdded by the patch test.\n")
    run_git(work, ["-c", "core.autocrlf=false", "add", "-A"], git_bin=GIT)
    patch_bytes = run_git(
        work,
        [
            "-c",
            "core.autocrlf=false",
            "diff",
            "--cached",
            "--no-color",
            "--no-ext-diff",
            "--binary",
        ],
        git_bin=GIT,
    ).stdout
    assert b"README.md" in patch_bytes and b"patched_note.md" in patch_bytes
    patch_file = tmp_path / "advance.patch"
    patch_file.write_bytes(patch_bytes)
    patch_sha = sha256_file(patch_file)

    idx_dir = tmp_path / "scratch-index"
    idx_dir.mkdir()
    env = os.environ.copy()
    env["GIT_INDEX_FILE"] = str(idx_dir / "index")

    def _scratch(*args: str, input_bytes: bytes | None = None) -> bytes:
        proc = subprocess.run(
            [GIT, "-C", str(bare), *args],
            input=input_bytes,
            capture_output=True,
            env=env,
        )
        assert proc.returncode == 0, proc.stderr.decode("utf-8", "replace")
        return proc.stdout

    _scratch("read-tree", old_sha)
    _scratch("apply", "--cached", "--whitespace=error", "-", input_bytes=patch_bytes)
    expected_tree = _scratch("write-tree").decode("ascii").strip()
    assert expected_tree != seeded["stats"]["tree_sha"]

    with pytest.raises(PatchShaMismatchError):
        advance_repo(
            bare,
            ref,
            old_sha,
            "patch",
            seed=3,
            patch=patch_file,
            patch_sha256="0" * 64,
            expected_tree=expected_tree,
            git_bin=GIT,
        )
    assert _rev_parse(bare, ref) == old_sha

    with pytest.raises(BaselineMismatchError):
        advance_repo(
            bare,
            ref,
            seeded["source_sha"],
            "patch",
            seed=3,
            patch=patch_file,
            patch_sha256=patch_sha,
            expected_tree=expected_tree,
            git_bin=GIT,
        )
    assert _rev_parse(bare, ref) == old_sha

    with pytest.raises(TreeMismatchError):
        advance_repo(
            bare,
            ref,
            old_sha,
            "patch",
            seed=3,
            patch=patch_file,
            patch_sha256=patch_sha,
            expected_tree=seeded["stats"]["tree_sha"],
            git_bin=GIT,
        )
    assert _rev_parse(bare, ref) == old_sha

    bad_patch = tmp_path / "broken.patch"
    bad_patch.write_bytes(
        b"diff --git a/README.md b/README.md\n"
        b"--- a/README.md\n"
        b"+++ b/README.md\n"
        b"@@ -1,2 +1,2 @@\n"
        b"-nope\n"
        b"+still nope\n"
    )
    with pytest.raises(GitError):
        advance_repo(
            bare,
            ref,
            old_sha,
            "patch",
            seed=3,
            patch=bad_patch,
            patch_sha256=sha256_file(bad_patch),
            git_bin=GIT,
        )
    assert _rev_parse(bare, ref) == old_sha

    res = advance_repo(
        bare,
        ref,
        old_sha,
        "patch",
        seed=3,
        patch=patch_file,
        patch_sha256=patch_sha,
        expected_tree=expected_tree,
        git_bin=GIT,
    )
    assert res["new_tree"] == expected_tree
    assert res["old_tree"] == seeded["stats"]["tree_sha"]
    assert res["changed_paths_count"] == 2
    statuses = {c["path"]: c["status"] for c in res["changes"]}
    assert statuses == {"README.md": "M", "docs/patched_note.md": "A"}
    assert res["ops_summary"] == {"added": 1, "deleted": 0, "modified": 1, "other": 0}
    assert _rev_parse(bare, ref) == res["new_sha"]
    assert _rev_parse(bare, ref + "^") == old_sha
    new_entries = _entries_by_path(bare, res["new_sha"])
    assert b"Patched line from scale tools." in _blob_bytes(bare, new_entries["README.md"]["oid"])
    assert (
        _blob_bytes(bare, new_entries["docs/patched_note.md"]["oid"])
        == b"# Patched note\n\nAdded by the patch test.\n"
    )


def test_advance_rejects_invalid_ref_and_missing_ref(seeded: dict) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    old_sha: str = seeded["stats"]["commit_sha"]
    main_before = _rev_parse(bare, "refs/heads/main")

    for bad_ref in (
        "refs/heads/main",
        ALLOWED_REF_PREFIX,
        ALLOWED_REF_PREFIX + "../escape",
        ALLOWED_REF_PREFIX + "has space",
        "refs/heads/qa/path-b/other",
    ):
        with pytest.raises(ValueError):
            advance_repo(bare, bad_ref, old_sha, "noop_same_tree", git_bin=GIT)
        with pytest.raises(ValueError):
            advance_repo(bare, bad_ref, old_sha, "pure_replace", k=1, git_bin=GIT)
    assert _rev_parse(bare, "refs/heads/main") == main_before
    assert _rev_parse(bare, ref) == old_sha

    with pytest.raises(ValueError):
        advance_repo(bare, ref, old_sha, "not-a-mode", git_bin=GIT)
    with pytest.raises(AdvanceError):
        advance_repo(
            bare, ALLOWED_REF_PREFIX + "scale/does-not-exist", old_sha, "noop_same_tree", git_bin=GIT
        )
    assert _rev_parse(bare, ref) == old_sha


def test_advance_cli_parser(seeded: dict, tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    bare: Path = seeded["bare"]
    ref: str = seeded["ref"]
    old_sha: str = seeded["stats"]["commit_sha"]
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd")
    assert register_advance_parser(sub) is not None
    out = tmp_path / "advance.json"
    args = parser.parse_args(
        [
            "advance",
            str(bare),
            "--ref",
            ref,
            "--expected-old",
            old_sha,
            "--mode",
            "noop_same_tree",
            "--seed",
            "5",
            "--out",
            str(out),
        ]
    )
    assert args.func(args) == 0
    printed = json.loads(capsys.readouterr().out)
    written = json.loads(out.read_text(encoding="utf-8"))
    assert printed == written
    assert printed["mode"] == "noop_same_tree"
    assert printed["old_sha"] == old_sha
    assert _rev_parse(bare, ref) == printed["new_sha"]

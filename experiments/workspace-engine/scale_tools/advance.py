"""Advance a QA git ref with controlled, conditional mutations."""

from __future__ import annotations

import argparse
import json
import os
import random
import re
import shutil
import tempfile
import uuid
from pathlib import Path
from typing import Iterator

from .common import (
    ls_tree_entries,
    parse_diff_tree_z,
    run_fast_import,
    run_git,
    sha256_file,
    utc_ms,
    validate_qa_ref,
    validate_rel_prefix,
)
from .seed import (
    COMMITTER_EMAIL,
    COMMITTER_NAME,
    EXTENSIONS,
    SIZE_BUCKETS,
    make_synthetic_content,
)

MODES = ("noop_same_tree", "pure_replace", "mixed", "delete_recreate", "patch")


class AdvanceError(RuntimeError):
    """Base error for rejected or failed advance operations."""


class BaselineMismatchError(AdvanceError):
    """The ref does not point at the expected old commit."""


class PatchShaMismatchError(AdvanceError):
    """The patch file does not match the expected SHA-256."""


class TreeMismatchError(AdvanceError):
    """The resulting tree does not match the expected tree."""


def _git_data(data: bytes) -> bytes:
    if not data.endswith(b"\n"):
        data = data + b"\n"
    return b"data %d\n" % len(data) + data


def _identity_env(ts: int) -> dict[str, str]:
    date = f"{ts} +0000"
    return {
        "GIT_AUTHOR_NAME": COMMITTER_NAME,
        "GIT_AUTHOR_EMAIL": COMMITTER_EMAIL,
        "GIT_AUTHOR_DATE": date,
        "GIT_COMMITTER_NAME": COMMITTER_NAME,
        "GIT_COMMITTER_EMAIL": COMMITTER_EMAIL,
        "GIT_COMMITTER_DATE": date,
    }


def _rev_parse(bare: Path, rev: str, git_bin: str) -> str:
    res = run_git(bare, ["rev-parse", "--verify", "--quiet", rev], git_bin=git_bin, check=False)
    if res.returncode != 0:
        raise AdvanceError(f"cannot resolve revision {rev!r}")
    return res.stdout.decode("ascii", "replace").strip()


def _resolve_tree(bare: Path, rev: str, git_bin: str) -> str:
    res = run_git(
        bare,
        ["rev-parse", "--verify", "--quiet", f"{rev}^{{tree}}"],
        git_bin=git_bin,
        check=False,
    )
    if res.returncode != 0:
        raise AdvanceError(f"cannot resolve tree for {rev!r}")
    return res.stdout.decode("ascii", "replace").strip()


def _commit_tree(bare: Path, tree: str, parent: str, message: str, git_bin: str) -> str:
    env = _identity_env(utc_ms() // 1000)
    res = run_git(
        bare,
        ["commit-tree", tree, "-p", parent, "-m", message],
        env_extra=env,
        git_bin=git_bin,
    )
    return res.stdout.decode("ascii", "replace").strip()


def _conditional_update_ref(
    bare: Path, ref: str, new_sha: str, expected_old: str, git_bin: str
) -> None:
    res = run_git(
        bare, ["update-ref", ref, new_sha, expected_old], git_bin=git_bin, check=False
    )
    if res.returncode != 0:
        stderr = res.stderr.decode("utf-8", "replace").strip()
        raise BaselineMismatchError(
            f"conditional update-ref failed for {ref} (expected old {expected_old}): {stderr}"
        )


def _read_blob(bare: Path, oid: str, git_bin: str) -> bytes:
    return run_git(bare, ["cat-file", "blob", oid], git_bin=git_bin).stdout


def _mutable_blobs(entries: list[dict]) -> list[dict]:
    return [
        e for e in entries if e["kind"] == "blob" and e["mode"] in ("100644", "100755")
    ]


def _fast_import_commit(
    bare: Path,
    *,
    old_sha: str,
    ops: list[dict],
    message: str,
    git_bin: str,
) -> str:
    """Create a commit on top of ``old_sha`` using fast-import on a temp ref."""
    tmp_ref = f"refs/scale-tools/tmp/{os.getpid()}-{uuid.uuid4().hex[:12]}"
    ts = utc_ms() // 1000

    def _chunks() -> Iterator[bytes]:
        yield (
            f"commit {tmp_ref}\n"
            f"committer {COMMITTER_NAME} <{COMMITTER_EMAIL}> {ts} +0000\n"
        ).encode("utf-8") + _git_data(message.encode("utf-8")) + f"from {old_sha}\n".encode(
            "utf-8"
        )
        for op in ops:
            kind = op["op"]
            if kind == "delete":
                yield f"D {op['path']}\n".encode("utf-8")
            elif kind == "write":
                yield f"M {op['mode']} inline {op['path']}\n".encode("utf-8") + _git_data(
                    op["content"]
                )
            else:
                raise AdvanceError(f"unknown fast-import op: {kind!r}")
        yield b"done\n"

    try:
        run_fast_import(bare, _chunks(), git_bin=git_bin)
        return _rev_parse(bare, tmp_ref, git_bin)
    finally:
        run_git(bare, ["update-ref", "-d", tmp_ref], git_bin=git_bin, check=False)


def _plan_pure_replace(
    bare: Path,
    entries: list[dict],
    *,
    k: int,
    seed: int,
    prefix: str,
    git_bin: str,
) -> tuple[list[dict], dict]:
    candidates = _mutable_blobs(entries)
    if len(candidates) < k:
        raise AdvanceError(f"pure_replace needs {k} existing blob paths, found {len(candidates)}")
    prefix_slash = prefix + "/"
    synthetic = sorted(
        (e for e in candidates if e["path"].startswith(prefix_slash)),
        key=lambda e: e["path"],
    )
    others = sorted(
        (e for e in candidates if not e["path"].startswith(prefix_slash)),
        key=lambda e: e["path"],
    )
    rng = random.Random(seed)
    chosen: list[dict] = []
    if synthetic:
        chosen.extend(rng.sample(synthetic, min(k, len(synthetic))))
    remaining = k - len(chosen)
    if remaining > 0:
        if len(others) < remaining:
            raise AdvanceError(
                f"pure_replace needs {k} existing blob paths, found {len(candidates)}"
            )
        chosen.extend(rng.sample(others, remaining))

    ops: list[dict] = []
    for i, entry in enumerate(chosen):
        path = entry["path"]
        old_bytes = _read_blob(bare, entry["oid"], git_bin)
        content = make_synthetic_content(
            path,
            seed=seed,
            index=i,
            bucket=SIZE_BUCKETS[i % 3],
            tag="advance_pure_replace",
            extra_nonce=entry["oid"],
        )
        if content == old_bytes:
            content += f"\n# nonce {seed}:{i}:{entry['oid']}\n".encode("utf-8")
        ops.append({"op": "write", "path": path, "mode": entry["mode"], "content": content})
    return ops, {"replace": len(ops)}


def _free_path(candidate: str, taken: set[str], *, suffix_fmt: str = "{base}.r{bump}") -> str:
    path = candidate
    bump = 0
    while path in taken:
        bump += 1
        path = suffix_fmt.format(base=candidate, bump=bump)
    taken.add(path)
    return path


def _plan_mixed(
    bare: Path,
    entries: list[dict],
    *,
    k: int,
    seed: int,
    prefix: str,
    git_bin: str,
) -> tuple[list[dict], dict]:
    op_names = ("replace", "add", "delete", "mode", "rename")
    plan = [op_names[j % len(op_names)] for j in range(k)]
    counts = {name: 0 for name in op_names}
    for name in plan:
        counts[name] += 1
    candidates = sorted(_mutable_blobs(entries), key=lambda e: e["path"])
    need_existing = sum(1 for name in plan if name != "add")
    if len(candidates) < need_existing:
        raise AdvanceError(
            f"mixed mode needs {need_existing} existing blob paths, found {len(candidates)}"
        )
    rng = random.Random(seed ^ 0x5A17)
    sampled = rng.sample(candidates, need_existing)
    taken = {e["path"] for e in entries}
    added: set[str] = set()
    sample_idx = 0
    ops: list[dict] = []
    tag_prefix = seed % 100000
    for j, name in enumerate(plan):
        if name == "add":
            ext = EXTENSIONS[j % len(EXTENSIONS)]
            base = f"{prefix}/advance/added_{tag_prefix:05d}_{j:03d}{ext}"
            new_path = _free_path(base, taken)
            added.add(new_path)
            content = make_synthetic_content(
                new_path,
                seed=seed,
                index=j,
                bucket=SIZE_BUCKETS[j % 3],
                tag="advance_mixed_add",
            )
            ops.append({"op": "write", "path": new_path, "mode": "100644", "content": content})
            continue
        entry = sampled[sample_idx]
        sample_idx += 1
        if name == "replace":
            old_bytes = _read_blob(bare, entry["oid"], git_bin)
            content = make_synthetic_content(
                entry["path"],
                seed=seed,
                index=j,
                bucket=SIZE_BUCKETS[j % 3],
                tag="advance_mixed_replace",
                extra_nonce=entry["oid"],
            )
            if content == old_bytes:
                content += f"\n# nonce {seed}:{j}:{entry['oid']}\n".encode("utf-8")
            ops.append(
                {"op": "write", "path": entry["path"], "mode": entry["mode"], "content": content}
            )
        elif name == "delete":
            ops.append({"op": "delete", "path": entry["path"]})
        elif name == "mode":
            new_mode = "100755" if entry["mode"] == "100644" else "100644"
            content = _read_blob(bare, entry["oid"], git_bin)
            ops.append(
                {"op": "write", "path": entry["path"], "mode": new_mode, "content": content}
            )
        elif name == "rename":
            ext = EXTENSIONS[j % len(EXTENSIONS)]
            base = f"{prefix}/advance/renamed_{tag_prefix:05d}_{j:03d}{ext}"
            new_path = _free_path(base, taken)
            added.add(new_path)
            content = _read_blob(bare, entry["oid"], git_bin)
            ops.append({"op": "delete", "path": entry["path"]})
            ops.append(
                {"op": "write", "path": new_path, "mode": entry["mode"], "content": content}
            )
    return ops, counts


def _pick_recreate_dir(blobs: list[dict], prefix: str) -> str:
    prefix_parts = prefix.split("/")
    counts: dict[str, int] = {}
    for entry in blobs:
        parts = entry["path"].split("/")
        if len(parts) >= len(prefix_parts) + 2 and parts[: len(prefix_parts)] == prefix_parts:
            directory = "/".join(parts[: len(prefix_parts) + 1])
            counts[directory] = counts.get(directory, 0) + 1
    if not counts:
        for entry in blobs:
            parts = entry["path"].split("/")
            if len(parts) >= 2:
                counts[parts[0]] = counts.get(parts[0], 0) + 1
    if not counts:
        raise AdvanceError("delete_recreate requires at least one directory with tracked files")
    return sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))[0][0]


def _plan_delete_recreate(
    entries: list[dict],
    *,
    k: int,
    seed: int,
    prefix: str,
    subdir: str | None,
) -> tuple[list[dict], dict]:
    blobs = [e for e in entries if e["kind"] == "blob"]
    if subdir is not None:
        directory = validate_rel_prefix(subdir)
        deleted = sorted(e["path"] for e in blobs if e["path"].startswith(directory + "/"))
        if not deleted:
            raise AdvanceError(f"no tracked files under subdir {directory!r}")
    else:
        directory = _pick_recreate_dir(blobs, prefix)
        deleted = sorted(e["path"] for e in blobs if e["path"].startswith(directory + "/"))
        if not deleted:
            raise AdvanceError(f"no tracked files under subdir {directory!r}")
    taken = {e["path"] for e in blobs}
    ops = [{"op": "delete", "path": path} for path in deleted]
    new_count = max(3, k)
    added: list[str] = []
    tag_prefix = seed % 100000
    for idx in range(new_count):
        ext = EXTENSIONS[idx % len(EXTENSIONS)]
        base = f"{directory}/rebuilt_{tag_prefix:05d}_{idx:03d}{ext}"
        new_path = _free_path(base, taken)
        added.append(new_path)
        content = make_synthetic_content(
            new_path,
            seed=seed,
            index=idx,
            bucket=SIZE_BUCKETS[idx % 2],
            tag="advance_delete_recreate",
            extra_nonce=directory,
        )
        ops.append({"op": "write", "path": new_path, "mode": "100644", "content": content})
    return ops, {"deleted": len(deleted), "added": len(added)}


def _apply_patch(
    bare: Path,
    *,
    expected_old: str,
    patch: Path | str | None,
    patch_sha256: str | None,
    expected_tree: str | None,
    git_bin: str,
) -> str:
    if patch is None:
        raise AdvanceError("patch mode requires --patch")
    if not patch_sha256:
        raise AdvanceError("patch mode requires --patch-sha256")
    patch_path = Path(patch)
    if not patch_path.is_file():
        raise AdvanceError(f"patch file does not exist: {patch_path}")
    actual = sha256_file(patch_path)
    if actual != patch_sha256.strip().lower():
        raise PatchShaMismatchError(
            f"patch sha256 mismatch: expected {patch_sha256.strip().lower()}, actual {actual}"
        )
    patch_bytes = patch_path.read_bytes()
    tmp_dir = tempfile.mkdtemp(prefix="scale-tools-patch-")
    try:
        index_path = Path(tmp_dir) / "index"
        env_extra = {"GIT_INDEX_FILE": str(index_path)}
        run_git(bare, ["read-tree", expected_old], git_bin=git_bin, env_extra=env_extra)
        run_git(
            bare,
            ["apply", "--cached", "--whitespace=error", "-"],
            git_bin=git_bin,
            input_bytes=patch_bytes,
            env_extra=env_extra,
        )
        new_tree = (
            run_git(bare, ["write-tree"], git_bin=git_bin, env_extra=env_extra)
            .stdout.decode("ascii", "replace")
            .strip()
        )
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)
    if expected_tree:
        want = _resolve_tree(bare, expected_tree.strip(), git_bin)
        if want != new_tree:
            raise TreeMismatchError(f"expected tree {want}, got {new_tree}")
    return new_tree


def advance_repo(
    bare: Path,
    ref: str,
    expected_old: str,
    mode: str,
    *,
    k: int = 1,
    seed: int = 0,
    prefix: str = "qa_scale_gen",
    subdir: str | None = None,
    patch: Path | str | None = None,
    patch_sha256: str | None = None,
    expected_tree: str | None = None,
    git_bin: str = "git",
) -> dict:
    """Advance ``ref`` from ``expected_old`` using the requested mutation mode."""
    bare = Path(bare)
    validate_qa_ref(ref)
    prefix = validate_rel_prefix(prefix)
    if mode not in MODES:
        raise ValueError(f"unsupported mode {mode!r}; expected one of {MODES}")
    if not isinstance(k, int) or k < 1:
        raise ValueError("k must be a positive integer")
    if not isinstance(seed, int):
        raise ValueError("seed must be an integer")
    if not bare.is_dir():
        raise ValueError(f"bare repository directory does not exist: {bare}")

    expected_old = str(expected_old).strip()
    cur_res = run_git(
        bare, ["rev-parse", "--verify", "--quiet", ref], git_bin=git_bin, check=False
    )
    if cur_res.returncode != 0:
        raise AdvanceError(f"ref not found: {ref}")
    current = cur_res.stdout.decode("ascii", "replace").strip()
    if current != expected_old:
        raise BaselineMismatchError(
            f"ref {ref} is at {current}, expected old commit {expected_old}"
        )

    advanced_at = utc_ms()
    old_tree = _resolve_tree(bare, expected_old, git_bin)
    entries = ls_tree_entries(bare, expected_old, git_bin=git_bin)
    new_sha: str

    if mode == "noop_same_tree":
        new_sha = _commit_tree(
            bare,
            old_tree,
            expected_old,
            f"scale-tools: noop_same_tree (seed={seed})",
            git_bin,
        )
        _conditional_update_ref(bare, ref, new_sha, expected_old, git_bin)
        new_tree = old_tree
        ops_summary: dict = {"same_tree": 1}
    elif mode == "pure_replace":
        ops, ops_summary = _plan_pure_replace(
            bare, entries, k=k, seed=seed, prefix=prefix, git_bin=git_bin
        )
        new_sha = _fast_import_commit(
            bare,
            old_sha=expected_old,
            ops=ops,
            message=f"scale-tools: pure_replace k={k} (seed={seed})",
            git_bin=git_bin,
        )
        _conditional_update_ref(bare, ref, new_sha, expected_old, git_bin)
        new_tree = _resolve_tree(bare, new_sha, git_bin)
    elif mode == "mixed":
        ops, ops_summary = _plan_mixed(
            bare, entries, k=k, seed=seed, prefix=prefix, git_bin=git_bin
        )
        new_sha = _fast_import_commit(
            bare,
            old_sha=expected_old,
            ops=ops,
            message=f"scale-tools: mixed k={k} (seed={seed})",
            git_bin=git_bin,
        )
        _conditional_update_ref(bare, ref, new_sha, expected_old, git_bin)
        new_tree = _resolve_tree(bare, new_sha, git_bin)
    elif mode == "delete_recreate":
        ops, ops_summary = _plan_delete_recreate(
            entries, k=k, seed=seed, prefix=prefix, subdir=subdir
        )
        new_sha = _fast_import_commit(
            bare,
            old_sha=expected_old,
            ops=ops,
            message=f"scale-tools: delete_recreate k={k} (seed={seed})",
            git_bin=git_bin,
        )
        _conditional_update_ref(bare, ref, new_sha, expected_old, git_bin)
        new_tree = _resolve_tree(bare, new_sha, git_bin)
    else:  # patch
        new_tree = _apply_patch(
            bare,
            expected_old=expected_old,
            patch=patch,
            patch_sha256=patch_sha256,
            expected_tree=expected_tree,
            git_bin=git_bin,
        )
        new_sha = _commit_tree(
            bare,
            new_tree,
            expected_old,
            f"scale-tools: patch (seed={seed})",
            git_bin,
        )
        _conditional_update_ref(bare, ref, new_sha, expected_old, git_bin)
        ops_summary = {}

    raw_diff = run_git(
        bare,
        [
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--raw",
            "-z",
            "--no-renames",
            expected_old,
            new_sha,
        ],
        git_bin=git_bin,
    ).stdout
    changes = parse_diff_tree_z(raw_diff)
    if mode == "patch":
        summary = {"added": 0, "deleted": 0, "modified": 0, "other": 0}
        for change in changes:
            status = change["status"]
            if status == "A":
                summary["added"] += 1
            elif status == "D":
                summary["deleted"] += 1
            elif status == "M":
                summary["modified"] += 1
            else:
                summary["other"] += 1
        ops_summary = summary

    return {
        "ref": ref,
        "mode": mode,
        "old_sha": expected_old,
        "new_sha": new_sha,
        "old_tree": old_tree,
        "new_tree": new_tree,
        "advanced_at_utc_ms": advanced_at,
        "changed_paths_count": len(changes),
        "ops_summary": ops_summary,
        "changes": changes,
    }


def run_advance_cli(args: argparse.Namespace) -> int:
    result = advance_repo(
        Path(args.bare),
        args.ref,
        args.expected_old,
        args.mode,
        k=args.k,
        seed=args.seed,
        prefix=args.prefix,
        subdir=args.subdir,
        patch=args.patch,
        patch_sha256=args.patch_sha256,
        expected_tree=args.expected_tree,
        git_bin=args.git_bin,
    )
    payload = json.dumps(result, indent=2, sort_keys=True, ensure_ascii=True)
    if getattr(args, "out", None):
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(payload + "\n", encoding="utf-8")
    print(payload)
    return 0


def main(args: argparse.Namespace) -> int:
    """Entry point used by ``scale_tools.cli`` fallback dispatch."""
    return run_advance_cli(args)


def register_parser(subparsers: argparse._SubParsersAction) -> argparse.ArgumentParser:
    parser = subparsers.add_parser("advance", help="advance a QA ref with one mutation")
    parser.add_argument("bare", type=Path, help="path to the bare git repository")
    parser.add_argument("--ref", required=True, help="QA ref under refs/heads/qa/path-a/")
    parser.add_argument("--expected-old", required=True, help="expected current commit id")
    parser.add_argument("--mode", required=True, choices=MODES, help="mutation mode")
    parser.add_argument("--k", type=int, default=1, help="number of logical changes / new files")
    parser.add_argument("--seed", type=int, default=0, help="deterministic seed")
    parser.add_argument("--prefix", default="qa_scale_gen", help="relative synthetic prefix")
    parser.add_argument("--subdir", default=None, help="subdirectory for delete_recreate")
    parser.add_argument("--patch", type=Path, default=None, help="patch file for patch mode")
    parser.add_argument("--patch-sha256", default=None, help="expected patch file SHA-256")
    parser.add_argument("--expected-tree", default=None, help="expected resulting tree id")
    parser.add_argument("--out", type=Path, default=None, help="optional JSON result output file")
    parser.add_argument("--git-bin", default="git", help="git executable")
    parser.set_defaults(func=run_advance_cli)
    return parser

"""Seed a QA git ref with deterministic synthetic files via git fast-import."""

from __future__ import annotations

import argparse
import hashlib
import json
import random
import re
import shutil
from pathlib import Path
from typing import Iterator

from . import GENERATOR_VERSION
from .common import (
    ZERO_OID,
    ls_tree_entries,
    run_fast_import,
    run_git,
    utc_ms,
    validate_qa_ref,
    validate_rel_prefix,
)

COMMITTER_NAME = "Scale Tools"
COMMITTER_EMAIL = "scale-tools@example.invalid"

SIZE_BUCKETS = ("small", "medium", "large")
SMALL_LIMIT = 2048
MEDIUM_LIMIT = 32 * 1024
EXTENSIONS = (".py", ".ts", ".json", ".md")

# (role, extension) emitted in this order per group so that every import only
# references files emitted earlier in the same directory.  All files are named
# ``mod_<index>.{py,ts,json,md}`` under ``<prefix>/pkg_XXX[/sub_YY[/deep_ZZ]]``.
GROUP_ROLES = (
    ("py_impl", ".py"),
    ("py_caller", ".py"),
    ("py_test", ".py"),
    ("ts_impl", ".ts"),
    ("ts_caller", ".ts"),
    ("ts_test", ".ts"),
    ("json_manifest", ".json"),
    ("md_doc", ".md"),
)
GROUP_SIZE = len(GROUP_ROLES)


def _uid(*parts: object) -> str:
    return hashlib.sha256("|".join(str(p) for p in parts).encode("utf-8")).hexdigest()[:32]


def _bucket_target(seed: int, index: int, bucket: str) -> int:
    rng = random.Random((seed * 1_000_003) ^ (index * 97_409) ^ 0x51A7)
    if bucket == "small":
        return rng.randint(650, 1200)
    if bucket == "medium":
        return rng.randint(6000, 14000)
    if bucket == "large":
        return rng.randint(42000, 64000)
    raise ValueError(f"unknown size bucket: {bucket!r}")


def _append_padding(text: str, target: int, uid: str, *, prefix: str, subject: str) -> str:
    i = 0
    while len(text.encode("utf-8")) < target:
        text += (
            f"{prefix}{subject} pad {i:05d} uid={uid} payload="
            f"{'abcdefghij' * 4} {i * 7919 % 100000:05d}\n"
        )
        i += 1
    return text


def _json_content(obj: dict, target: int, uid: str) -> str:
    pad: list[str] = []
    while True:
        payload = dict(obj)
        payload["padding"] = pad
        text = json.dumps(payload, indent=2, sort_keys=True) + "\n"
        if len(text.encode("utf-8")) >= target:
            return text
        pad.append(
            f"{uid}:{len(pad):05d}:synthetic padding payload for scale fixtures "
            f"{len(pad) * 7919 % 100000:05d}"
        )


def _group_content(
    *,
    path: str,
    role: str,
    group: int,
    base_index: int,
    seed: int,
    index: int,
    uid: str,
    target: int,
    bucket: str,
) -> str:
    b = base_index
    if role == "py_impl":
        text = (
            f'"""Synthetic python implementation for group {group:04d} (seed={seed}, uid={uid})."""\n'
            "\n"
            f'VALUE_{b:04d} = "{uid}"\n'
            f'ITEMS_{b:04d} = ("{uid}", "{path}", {seed})\n'
            "\n"
            "\n"
            f"def compute_{b:04d}(scale: int = 1) -> int:\n"
            f'    """Return a deterministic checksum for seed {seed}."""\n'
            f"    total = {seed} + {index}\n"
            f"    for item in ITEMS_{b:04d}:\n"
            "        total += sum(ord(ch) for ch in str(item))\n"
            "    return total * scale\n"
        )
        return _append_padding(text, target, uid, prefix="# ", subject="synthetic")
    if role == "py_caller":
        text = (
            f'"""Synthetic python caller importing mod_{b:04d} (seed={seed}, uid={uid})."""\n'
            "\n"
            f"from .mod_{b:04d} import ITEMS_{b:04d}, VALUE_{b:04d}, compute_{b:04d}\n"
            "\n"
            f'CALLER_UID_{b + 1:04d} = "{uid}"\n'
            "\n"
            "\n"
            f"def render_{b + 1:04d}(scale: int = 1) -> str:\n"
            f'    """Render values from mod_{b:04d} (seed {seed})."""\n'
            f'    return f"{{VALUE_{b:04d}}}:{{compute_{b:04d}(scale)}}:{{len(ITEMS_{b:04d})}}"\n'
        )
        return _append_padding(text, target, uid, prefix="# ", subject="synthetic")
    if role == "py_test":
        text = (
            f'"""Synthetic python test covering mod_{b + 1:04d} / mod_{b:04d} '
            f'(seed={seed}, uid={uid})."""\n'
            "\n"
            f"from .mod_{b + 1:04d} import render_{b + 1:04d}\n"
            f"from .mod_{b:04d} import VALUE_{b:04d}, compute_{b:04d}\n"
            "\n"
            f'TEST_UID_{b + 2:04d} = "{uid}"\n'
            "\n"
            "\n"
            f"def test_group_{b:04d}() -> None:\n"
            f"    assert compute_{b:04d}(1) > 0\n"
            f"    assert VALUE_{b:04d} in render_{b + 1:04d}(1)\n"
            f"    assert TEST_UID_{b + 2:04d} != VALUE_{b:04d}\n"
        )
        return _append_padding(text, target, uid, prefix="# ", subject="synthetic")
    if role == "ts_impl":
        ib = b + 3
        text = (
            f"// Synthetic TypeScript implementation for group {group:04d} (seed={seed}, uid={uid}).\n"
            f'export const VALUE_{ib:04d}: string = "{uid}";\n'
            f'export const ITEMS_{ib:04d}: readonly string[] = ["{uid}", "{path}", "{seed}"];\n'
            "\n"
            f"export function compute_{ib:04d}(scale: number = 1): number {{\n"
            "  let total: number = 0;\n"
            f"  for (const item of ITEMS_{ib:04d}) {{\n"
            "    for (const ch of item) {\n"
            "      total += ch.charCodeAt(0);\n"
            "    }\n"
            "  }\n"
            "  return total * scale;\n"
            "}\n"
        )
        return _append_padding(text, target, uid, prefix="// ", subject="synthetic")
    if role == "ts_caller":
        ib = b + 3
        cb = b + 4
        text = (
            f"// Synthetic TypeScript caller importing ./mod_{ib:04d} (seed={seed}, uid={uid}).\n"
            f'import {{ ITEMS_{ib:04d}, VALUE_{ib:04d}, compute_{ib:04d} }} from "./mod_{ib:04d}";\n'
            "\n"
            f'export const CALLER_UID_{cb:04d}: string = "{uid}";\n'
            "\n"
            f"export function render_{cb:04d}(scale: number = 1): string {{\n"
            f"  return `${{VALUE_{ib:04d}}}:${{compute_{ib:04d}(scale)}}:${{ITEMS_{ib:04d}.length}}`;\n"
            "}\n"
        )
        return _append_padding(text, target, uid, prefix="// ", subject="synthetic")
    if role == "ts_test":
        ib = b + 3
        cb = b + 4
        tb = b + 5
        text = (
            f"// Synthetic TypeScript test covering mod_{cb:04d} / mod_{ib:04d} "
            f"(seed={seed}, uid={uid}).\n"
            f'import {{ render_{cb:04d} }} from "./mod_{cb:04d}";\n'
            f'import {{ VALUE_{ib:04d}, compute_{ib:04d} }} from "./mod_{ib:04d}";\n'
            "\n"
            f'export const TEST_UID_{tb:04d}: string = "{uid}";\n'
            "\n"
            f"export function test_group_{b:04d}(): boolean {{\n"
            f"  return compute_{ib:04d}(1) > 0 && render_{cb:04d}(1).includes(VALUE_{ib:04d});\n"
            "}\n"
        )
        return _append_padding(text, target, uid, prefix="// ", subject="synthetic")
    if role == "json_manifest":
        obj = {
            "uid": uid,
            "seed": seed,
            "index": index,
            "group": group,
            "path": path,
            "size_bucket": bucket,
            "python_impl": f"mod_{b:04d}.py",
            "python_caller": f"mod_{b + 1:04d}.py",
            "python_test": f"mod_{b + 2:04d}.py",
            "typescript_impl": f"mod_{b + 3:04d}.ts",
            "typescript_caller": f"mod_{b + 4:04d}.ts",
            "typescript_test": f"mod_{b + 5:04d}.ts",
        }
        return _json_content(obj, target, uid)
    if role == "md_doc":
        text = (
            f"# Synthetic module group {group:04d}\n"
            "\n"
            f"- seed: {seed}\n"
            f"- uid: {uid}\n"
            f"- path: `{path}`\n"
            f"- python_impl: `mod_{b:04d}.py`\n"
            f"- python_caller: `mod_{b + 1:04d}.py`\n"
            f"- python_test: `mod_{b + 2:04d}.py`\n"
            f"- typescript_impl: `mod_{b + 3:04d}.ts`\n"
            f"- typescript_caller: `mod_{b + 4:04d}.ts`\n"
            f"- typescript_test: `mod_{b + 5:04d}.ts`\n"
            "\n"
            "## Notes\n"
            "\n"
            "Caller and test modules import the implementation module in the same directory.\n"
            "\n"
        )
        return _append_padding(text, target, uid, prefix="- ", subject="doc")
    raise ValueError(f"unknown group role: {role!r}")


def _standalone_content(
    *,
    path: str,
    ext: str,
    seed: int,
    index: int,
    uid: str,
    target: int,
    bucket: str,
    tag: str,
    nonce: str,
) -> str:
    q_path = json.dumps(path)
    q_uid = json.dumps(uid)
    q_tag = json.dumps(tag)
    q_nonce = json.dumps(nonce)
    q_bucket = json.dumps(bucket)
    if ext == "py":
        text = (
            f'"""Synthetic python module for {q_path} (tag={tag}, seed={seed}, uid={uid})."""\n'
            "\n"
            f"VALUE = {q_uid}\n"
            f"META = {{'path': {q_path}, 'seed': {seed}, 'index': {index}, "
            f"'tag': {q_tag}, 'nonce': {q_nonce}, 'bucket': {q_bucket}}}\n"
            "\n"
            "\n"
            "def compute(scale: int = 1) -> int:\n"
            f'    """Return a deterministic checksum for seed {seed}."""\n'
            f"    return (sum(ord(ch) for ch in VALUE) + {seed} + {index}) * scale\n"
        )
        return _append_padding(text, target, uid, prefix="# ", subject="synthetic")
    if ext == "ts":
        text = (
            f"// Synthetic TypeScript module for {path} (tag={tag}, seed={seed}, uid={uid}).\n"
            f"export const VALUE: string = {q_uid};\n"
            f"export const META = {{ path: {q_path}, seed: {seed}, index: {index}, "
            f"tag: {q_tag}, nonce: {q_nonce} }};\n"
            "\n"
            "export function compute(scale: number = 1): number {\n"
            "  let total: number = 0;\n"
            "  for (const ch of VALUE) {\n"
            "    total += ch.charCodeAt(0);\n"
            "  }\n"
            "  return total * scale;\n"
            "}\n"
        )
        return _append_padding(text, target, uid, prefix="// ", subject="synthetic")
    if ext == "json":
        obj = {
            "uid": uid,
            "path": path,
            "seed": seed,
            "index": index,
            "tag": tag,
            "nonce": nonce,
            "bucket": bucket,
        }
        return _json_content(obj, target, uid)
    if ext == "md":
        text = (
            f"# Synthetic file {path}\n"
            "\n"
            f"- tag: `{tag}`\n"
            f"- seed: {seed}\n"
            f"- index: {index}\n"
            f"- uid: `{uid}`\n"
            f"- bucket: `{bucket}`\n"
            f"- nonce: `{nonce}`\n"
            "\n"
            "## Notes\n"
            "\n"
            "Deterministic synthetic content for scale fixtures.\n"
            "\n"
        )
        return _append_padding(text, target, uid, prefix="- ", subject="doc")
    text = (
        f"Synthetic replacement for {path} (tag={tag}, seed={seed}, index={index}, "
        f"uid={uid}, nonce={nonce}, bucket={bucket}).\n"
        "\n"
    )
    return _append_padding(text, target, uid, prefix="", subject="synthetic")


def make_synthetic_content(
    path: str,
    *,
    seed: int,
    index: int,
    bucket: str = "small",
    group: int | None = None,
    role: str | None = None,
    base_index: int | None = None,
    tag: str = "seed",
    extra_nonce: str = "",
) -> bytes:
    """Build deterministic, syntactically valid synthetic content for ``path``."""
    if bucket not in SIZE_BUCKETS:
        raise ValueError(f"unknown size bucket: {bucket!r}")
    filename = path.rsplit("/", 1)[-1]
    ext = filename.rsplit(".", 1)[-1].lower() if "." in filename else ""
    uid = _uid(tag, seed, index, path, role or "", extra_nonce)
    target = _bucket_target(seed, index, bucket)
    if group is not None and role is not None and base_index is not None:
        text = _group_content(
            path=path,
            role=role,
            group=group,
            base_index=base_index,
            seed=seed,
            index=index,
            uid=uid,
            target=target,
            bucket=bucket,
        )
    else:
        text = _standalone_content(
            path=path,
            ext=ext,
            seed=seed,
            index=index,
            uid=uid,
            target=target,
            bucket=bucket,
            tag=tag,
            nonce=extra_nonce,
        )
    data = text.encode("utf-8")
    if not data.endswith(b"\n"):
        data += b"\n"
    return data


def _git_data(data: bytes) -> bytes:
    if not data.endswith(b"\n"):
        data = data + b"\n"
    return b"data %d\n" % len(data) + data


def _size_bucket(size: int) -> str:
    if size < SMALL_LIMIT:
        return "small"
    if size < MEDIUM_LIMIT:
        return "medium"
    return "large"


def _existing_pkg_offset(existing_entries: list[dict], prefix: str) -> int:
    pattern = re.compile(r"^" + re.escape(prefix) + r"/pkg_(\d+)/")
    max_pkg = -1
    for entry in existing_entries:
        match = pattern.match(entry["path"])
        if match:
            max_pkg = max(max_pkg, int(match.group(1)))
    return max_pkg + 1


def _iter_seed_files(
    to_add: int, prefix: str, seed: int, start_group: int
) -> Iterator[dict]:
    remaining = to_add
    group = start_group
    while remaining > 0:
        depth = 3 + (group % 3)
        if depth == 3:
            directory = f"{prefix}/pkg_{group:03d}"
        elif depth == 4:
            directory = f"{prefix}/pkg_{group:03d}/sub_{group % 5:02d}"
        else:
            directory = (
                f"{prefix}/pkg_{group:03d}/sub_{group % 5:02d}/deep_{group % 7:02d}"
            )
        base_index = (group - start_group) * GROUP_SIZE
        for offset, (role, ext) in enumerate(GROUP_ROLES):
            if remaining <= 0:
                return
            index = base_index + offset
            path = f"{directory}/mod_{index:04d}{ext}"
            yield {
                "path": path,
                "role": role,
                "ext": ext,
                "group": group,
                "base_index": base_index,
                "index": index,
                "bucket": SIZE_BUCKETS[index % 3],
            }
            remaining -= 1
        group += 1


def _collect_stats(
    bare: Path,
    *,
    ref: str,
    source_sha: str,
    commit_sha: str,
    tree_sha: str,
    seed: int,
    prefix: str,
    git_bin: str,
) -> dict:
    entries = ls_tree_entries(bare, ref, git_bin=git_bin)
    blobs = [e for e in entries if e["kind"] == "blob"]
    prefix_slash = prefix + "/"
    synthetic = [e for e in blobs if e["path"].startswith(prefix_slash)]
    real = [e for e in blobs if not e["path"].startswith(prefix_slash)]
    total = len(blobs)
    size_buckets = {name: 0 for name in SIZE_BUCKETS}
    dirs: set[str] = set()
    for entry in blobs:
        size = int(entry["size"] or 0)
        size_buckets[_size_bucket(size)] += 1
        parts = entry["path"].split("/")
        for k in range(1, len(parts)):
            dirs.add("/".join(parts[:k]))
    depth_counts: dict[int, int] = {}
    for entry in synthetic:
        depth = len(entry["path"].split("/"))
        depth_counts[depth] = depth_counts.get(depth, 0) + 1
    depth_distribution = {str(k): depth_counts[k] for k in sorted(depth_counts)}
    return {
        "ref": ref,
        "source_sha": source_sha,
        "commit_sha": commit_sha,
        "tree_sha": tree_sha,
        "git_tracked_paths": len(entries),
        "visible_paths": total,
        "real_paths": len(real),
        "synthetic_paths": len(synthetic),
        "synthetic_ratio": round(len(synthetic) / total, 6) if total else 0.0,
        "dir_count": len(dirs),
        "total_bytes": sum(int(e["size"] or 0) for e in blobs),
        "unique_blobs": len({e["oid"] for e in blobs}),
        "size_buckets": size_buckets,
        "depth_distribution": depth_distribution,
        "disk_free_bytes": int(shutil.disk_usage(bare).free),
        "generator_version": GENERATOR_VERSION,
        "seed": seed,
    }


def _rev_parse(bare: Path, rev: str, git_bin: str) -> str:
    res = run_git(
        bare, ["rev-parse", "--verify", "--quiet", rev], git_bin=git_bin, check=False
    )
    if res.returncode != 0:
        raise ValueError(f"cannot resolve revision {rev!r}")
    return res.stdout.decode("ascii", "replace").strip()


def seed_repo(
    bare: Path,
    ref: str,
    source_sha: str,
    target_count: int,
    seed: int,
    *,
    prefix: str = "qa_scale_gen",
    git_bin: str = "git",
) -> dict:
    """Create ``ref`` from ``source_sha`` with at least ``target_count`` paths."""
    bare = Path(bare)
    validate_qa_ref(ref)
    prefix = validate_rel_prefix(prefix)
    if not bare.is_dir():
        raise ValueError(f"bare repository directory does not exist: {bare}")
    if not isinstance(target_count, int) or target_count < 0:
        raise ValueError("target_count must be a non-negative integer")
    if not isinstance(seed, int):
        raise ValueError("seed must be an integer")
    if not isinstance(source_sha, str) or not re.fullmatch(r"[0-9a-fA-F]{4,64}", source_sha):
        raise ValueError(f"source_sha must be a hexadecimal commit id: {source_sha!r}")

    existing_ref = run_git(
        bare, ["rev-parse", "--verify", "--quiet", ref], git_bin=git_bin, check=False
    )
    if existing_ref.returncode == 0:
        raise ValueError(f"ref already exists: {ref}")

    resolved_source = _rev_parse(bare, f"{source_sha}^{{commit}}", git_bin)
    existing = ls_tree_entries(bare, resolved_source, git_bin=git_bin)
    existing_paths = {entry["path"] for entry in existing}
    to_add = max(0, target_count - len(existing))

    if to_add == 0:
        res = run_git(
            bare,
            ["update-ref", ref, resolved_source, ZERO_OID],
            git_bin=git_bin,
            check=False,
        )
        if res.returncode != 0:
            raise RuntimeError(
                f"failed to create ref {ref}: {res.stderr.decode('utf-8', 'replace').strip()}"
            )
        commit_sha = resolved_source
    else:
        start_group = _existing_pkg_offset(existing, prefix)
        ts = utc_ms() // 1000
        message = f"seed: add {to_add} synthetic files (seed={seed}, prefix={prefix})"

        def _chunks() -> Iterator[bytes]:
            yield (
                f"commit {ref}\n"
                f"committer {COMMITTER_NAME} <{COMMITTER_EMAIL}> {ts} +0000\n"
            ).encode("utf-8") + _git_data(message.encode("utf-8")) + f"from {resolved_source}\n".encode(
                "utf-8"
            )
            for spec in _iter_seed_files(to_add, prefix, seed, start_group):
                path = spec["path"]
                if path in existing_paths:
                    raise RuntimeError(f"planned synthetic path collides with source tree: {path}")
                content = make_synthetic_content(
                    path,
                    seed=seed,
                    index=spec["index"],
                    bucket=spec["bucket"],
                    group=spec["group"],
                    role=spec["role"],
                    base_index=spec["base_index"],
                    tag="seed",
                )
                yield f"M 100644 inline {path}\n".encode("utf-8") + _git_data(content)
            yield b"done\n"

        run_fast_import(bare, _chunks(), git_bin=git_bin)
        commit_sha = _rev_parse(bare, ref, git_bin)

    tree_sha = _rev_parse(bare, f"{commit_sha}^{{tree}}", git_bin)
    return _collect_stats(
        bare,
        ref=ref,
        source_sha=resolved_source,
        commit_sha=commit_sha,
        tree_sha=tree_sha,
        seed=seed,
        prefix=prefix,
        git_bin=git_bin,
    )


def run_seed_cli(args: argparse.Namespace) -> int:
    stats = seed_repo(
        Path(args.bare),
        args.ref,
        args.source_sha,
        args.target_count,
        args.seed,
        prefix=args.prefix,
        git_bin=args.git_bin,
    )
    payload = json.dumps(stats, indent=2, sort_keys=True, ensure_ascii=True)
    if getattr(args, "out", None):
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(payload + "\n", encoding="utf-8")
    print(payload)
    return 0


def main(args: argparse.Namespace) -> int:
    """Entry point used by ``scale_tools.cli`` fallback dispatch."""
    return run_seed_cli(args)


def register_parser(subparsers: argparse._SubParsersAction) -> argparse.ArgumentParser:
    parser = subparsers.add_parser("seed", help="seed a QA ref with synthetic files")
    parser.add_argument("bare", type=Path, help="path to the bare git repository")
    parser.add_argument("--ref", required=True, help="QA ref under refs/heads/qa/path-a/")
    parser.add_argument(
        "--source-sha", "--source", dest="source_sha", required=True, help="source commit id"
    )
    parser.add_argument("--target-count", type=int, required=True, help="minimum tracked path count")
    parser.add_argument("--seed", type=int, required=True, help="deterministic seed")
    parser.add_argument("--prefix", default="qa_scale_gen", help="relative synthetic prefix")
    parser.add_argument("--out", type=Path, default=None, help="optional JSON stats output file")
    parser.add_argument("--git-bin", default="git", help="git executable")
    parser.set_defaults(func=run_seed_cli)
    return parser

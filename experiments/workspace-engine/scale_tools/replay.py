"""Replay independent or ordered patches on an isolated Git index.

Every patch is applied with ``git apply --cached --whitespace=error`` against a
fresh temporary ``GIT_INDEX_FILE`` seeded from ``base_sha`` through
``git read-tree``.  Nothing touches a working tree, an existing index or refs.
"""

from __future__ import annotations

import argparse
import hashlib
import itertools
import json
import os
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Iterable, Sequence

_GIT_ENV_STRIP = (
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
)

_NON_CONFIRMING_FAILURES = {
    "sha256_mismatch",
    "patch_missing",
    "missing_expected_sha256",
    "invalid_descriptor",
    "unreadable_patch",
    "read_tree_failed",
    "write_tree_failed",
    "diff_failed",
    "git_unavailable",
    "base_missing",
    "bare_missing",
    "expected_final_tree_mismatch",
    "tree_mismatch",
    "missing_patch",
    "empty_order",
    "duplicate_patch_name",
    "git_timeout",
}


def _decode_path(raw: bytes) -> str:
    return raw.decode("utf-8", "surrogateescape")


def _text(raw: bytes | None) -> str:
    if raw is None:
        return ""
    if isinstance(raw, str):
        return raw
    return raw.decode("utf-8", "replace")


def _git_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = os.environ.copy()
    for key in _GIT_ENV_STRIP:
        env.pop(key, None)
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["LC_ALL"] = "C"
    env["LANG"] = "C"
    if extra:
        env.update(extra)
    return env


def _git_command(git_bin: str, bare: str | Path, args: Sequence[str]) -> list[str]:
    bare_path = Path(bare).resolve()
    return [
        git_bin,
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.safecrlf=false",
        "-c",
        f"safe.directory={bare_path.as_posix()}",
        "--git-dir",
        str(bare_path),
        *args,
    ]


def _run_git(
    git_bin: str,
    bare: str | Path,
    args: Sequence[str],
    *,
    input_bytes: bytes | None = None,
    env: dict[str, str] | None = None,
    cwd: str | Path | None = None,
    timeout: float = 120.0,
) -> subprocess.CompletedProcess:
    cmd = _git_command(git_bin, bare, args)
    try:
        return subprocess.run(
            cmd,
            input=input_bytes,
            capture_output=True,
            env=env if env is not None else _git_env(),
            cwd=str(cwd) if cwd is not None else None,
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError as exc:
        return subprocess.CompletedProcess(cmd, 127, b"", f"git executable not found: {exc}".encode("utf-8"))
    except subprocess.TimeoutExpired:
        return subprocess.CompletedProcess(
            cmd, 124, b"", f"git command timed out after {timeout}s: {' '.join(args)}".encode("utf-8")
        )
    except OSError as exc:
        return subprocess.CompletedProcess(cmd, 126, b"", f"failed to start git: {exc}".encode("utf-8"))


# ---------------------------------------------------------------------------
# patch loading and low-level replays
# ---------------------------------------------------------------------------


def _load_patch_descriptor(desc: Any, index: int) -> dict[str, Any]:
    if not isinstance(desc, dict):
        return {
            "ok": False,
            "status": "invalid_descriptor",
            "name": f"__invalid_{index}",
            "error": "patch descriptor must be a JSON object",
            "descriptor": {},
        }
    name = desc.get("name")
    if not isinstance(name, str) or not name.strip():
        return {
            "ok": False,
            "status": "invalid_descriptor",
            "name": f"__invalid_{index}",
            "error": "patch descriptor requires a non-empty string 'name'",
            "descriptor": desc,
        }
    name = name.strip()
    patch_path = desc.get("patch_path")
    if not isinstance(patch_path, (str, os.PathLike)) or not str(patch_path):
        return {
            "ok": False,
            "status": "invalid_descriptor",
            "name": name,
            "error": "patch descriptor requires 'patch_path'",
            "descriptor": desc,
        }
    expected_sha = desc.get("expected_sha256")
    if not isinstance(expected_sha, str) or not expected_sha.strip():
        return {
            "ok": False,
            "status": "missing_expected_sha256",
            "name": name,
            "error": "patch descriptor requires 'expected_sha256'",
            "descriptor": desc,
            "patch_path": str(patch_path),
        }
    path = Path(patch_path)
    try:
        data = path.read_bytes()
    except OSError as exc:
        return {
            "ok": False,
            "status": "patch_missing",
            "name": name,
            "error": f"cannot read patch {str(path)!r}: {exc}",
            "descriptor": desc,
            "patch_path": str(path),
        }
    actual_sha = hashlib.sha256(data).hexdigest()
    if actual_sha.lower() != expected_sha.strip().lower():
        return {
            "ok": False,
            "status": "sha256_mismatch",
            "name": name,
            "error": f"sha256 mismatch for {str(path)!r}: expected {expected_sha.strip().lower()}, got {actual_sha}",
            "expected_sha256": expected_sha.strip().lower(),
            "actual_sha256": actual_sha,
            "descriptor": desc,
            "patch_path": str(path),
        }
    return {
        "ok": True,
        "name": name,
        "data": data,
        "sha256": actual_sha,
        "patch_path": str(path),
        "descriptor": desc,
    }


def _expected_paths_for(patch: dict[str, Any]) -> set[str] | None:
    desc = patch.get("descriptor") or {}
    if "expected_paths" not in desc or desc.get("expected_paths") is None:
        return None
    raw = desc.get("expected_paths")
    if isinstance(raw, (str, bytes)) or not isinstance(raw, Iterable):
        return {str(raw)}
    return {str(item) for item in raw}


def _expected_tree_for(patch: dict[str, Any]) -> str | None:
    desc = patch.get("descriptor") or {}
    value = desc.get("expected_tree")
    if value is None:
        return None
    text = str(value).strip()
    return text or None


def _classify_apply_failure(stderr: str, stdout: str) -> str:
    combined = f"{stderr}\n{stdout}".lower()
    if "whitespace" in combined or "trailing whitespace" in combined:
        return "whitespace_error"
    conflict_markers = (
        "patch does not apply",
        "patch failed",
        "does not match index",
        "does not exist in index",
        "already exists in index",
        "already exists",
        "no such file",
        "cannot apply",
        "does not match",
        "removed in",
        "unmerged",
        "corrupt patch",
        "malformed patch",
    )
    if any(marker in combined for marker in conflict_markers):
        return "conflict"
    return "apply_failed"


def _diff_paths(
    bare: Path,
    git_bin: str,
    old_tree: str,
    new_tree: str,
) -> tuple[list[str] | None, dict[str, Any] | None]:
    cp = _run_git(
        git_bin,
        bare,
        ["diff-tree", "-r", "--no-commit-id", "--name-only", "-z", "--no-renames", old_tree, new_tree],
    )
    if cp.returncode != 0:
        err = _text(cp.stderr).strip() or f"git diff-tree exited {cp.returncode}"
        return None, {"status": "diff_failed", "error": err, "stderr": _text(cp.stderr)}
    paths = [name for name in (_decode_path(part) for part in cp.stdout.split(b"\0")) if name]
    return paths, None


def _apply_step(
    bare: Path,
    git_bin: str,
    env: dict[str, str],
    cwd: str,
    base_tree: str,
    patch: dict[str, Any],
) -> dict[str, Any]:
    """Run read-tree + apply + write-tree for one fresh index."""
    cp = _run_git(git_bin, bare, ["read-tree", base_tree], env=env, cwd=cwd)
    if cp.returncode != 0:
        return {
            "status": "read_tree_failed",
            "error": _text(cp.stderr).strip() or f"git read-tree exited {cp.returncode}",
            "stderr": _text(cp.stderr),
        }
    cp = _run_git(
        git_bin,
        bare,
        ["apply", "--cached", "--whitespace=error", "-"],
        input_bytes=patch["data"],
        env=env,
        cwd=cwd,
    )
    if cp.returncode != 0:
        stderr = _text(cp.stderr)
        stdout = _text(cp.stdout)
        status = _classify_apply_failure(stderr, stdout)
        return {
            "status": status,
            "error": stderr.strip() or stdout.strip() or f"git apply exited {cp.returncode}",
            "stderr": stderr,
            "stdout": stdout,
        }
    cp = _run_git(git_bin, bare, ["write-tree"], env=env, cwd=cwd)
    if cp.returncode != 0:
        return {
            "status": "write_tree_failed",
            "error": _text(cp.stderr).strip() or f"git write-tree exited {cp.returncode}",
            "stderr": _text(cp.stderr),
        }
    tree = _text(cp.stdout).strip()
    if not tree:
        return {"status": "write_tree_failed", "error": "git write-tree returned an empty tree oid"}
    return {"ok": True, "tree": tree}


def _standalone_tree_check(
    bare: Path,
    git_bin: str,
    base_tree: str,
    patch: dict[str, Any],
) -> dict[str, Any]:
    """Apply one patch alone on base and compare with ``expected_tree``."""
    name = patch["name"]
    expected = _expected_tree_for(patch)
    with tempfile.TemporaryDirectory(prefix="scale-replay-single-") as td:
        index = Path(td) / "index"
        env = _git_env({"GIT_INDEX_FILE": str(index)})
        outcome = _apply_step(bare, git_bin, env, td, base_tree, patch)
    if not outcome.get("ok"):
        return {
            "ok": False,
            "status": outcome["status"],
            "patch": name,
            "step": 1,
            "failed_patch": name,
            "error": f"standalone apply of {name} failed: {outcome.get('error', '')}",
            "stderr": outcome.get("stderr", ""),
            "expected_tree": expected,
            "tree": None,
        }
    tree = outcome["tree"]
    if expected is not None and tree != expected:
        return {
            "ok": False,
            "status": "tree_mismatch",
            "patch": name,
            "step": 1,
            "failed_patch": name,
            "error": f"standalone tree mismatch for {name}: expected {expected}, got {tree}",
            "expected_tree": expected,
            "tree": tree,
        }
    return {"ok": True, "status": "ok", "patch": name, "tree": tree, "expected_tree": expected}


# ---------------------------------------------------------------------------
# public replay API
# ---------------------------------------------------------------------------


def replay_patches(
    bare: Path,
    base_sha: str,
    patches: list[dict],
    *,
    orders: list[list[str]] | None = None,
    permutations: bool = False,
    forbidden_orders: list[list[str]] | None = None,
    git_bin: str = "git",
    expected_final_tree: str | None = None,
    out_path: str | Path | None = None,
) -> list[dict]:
    """Replay patches on isolated indexes and return one record per sequence.

    Patch descriptors: ``name``, ``patch_path``, ``expected_sha256``, optional
    ``expected_paths`` (the exact path set the patch may change) and optional
    ``expected_tree`` (the tree OID produced by applying the patch alone on
    ``base_sha``).

    Sequence records contain ``order``, ``kind``, ``ok``, ``status``, ``tree``,
    ``steps`` and failure details.  ``forbidden_orders`` are expected to be
    rejected by apply conflicts, pollution checks or missing context; a clean
    apply of a forbidden order is ``ok: False`` with status
    ``forbidden_order_applied``.
    """
    bare_path = Path(bare)
    base_sha_text = str(base_sha).strip() if base_sha is not None else ""
    final_expected = str(expected_final_tree).strip() if expected_final_tree else None

    def _emit(records: list[dict]) -> list[dict]:
        if out_path is not None:
            _write_jsonl(records, out_path)
        return records

    if not bare_path.exists():
        return _emit(
            [
                {
                    "order": [],
                    "kind": "error",
                    "ok": False,
                    "status": "bare_missing",
                    "error": f"bare repository not found: {str(bare_path)!r}",
                }
            ]
        )
    if not base_sha_text:
        return _emit(
            [
                {
                    "order": [],
                    "kind": "error",
                    "ok": False,
                    "status": "base_missing",
                    "error": "base_sha is required",
                }
            ]
        )

    cp = _run_git(git_bin, bare_path, ["rev-parse", "--verify", f"{base_sha_text}^{{tree}}"])
    if cp.returncode != 0:
        if cp.returncode == 127:
            status = "git_unavailable"
        elif cp.returncode == 124:
            status = "git_timeout"
        else:
            status = "base_missing"
        return _emit(
            [
                {
                    "order": [],
                    "kind": "error",
                    "ok": False,
                    "status": status,
                    "base_sha": base_sha_text,
                    "error": _text(cp.stderr).strip() or f"cannot resolve base {base_sha_text!r}",
                    "stderr": _text(cp.stderr),
                }
            ]
        )
    base_tree = _text(cp.stdout).strip()

    loaded: dict[str, dict[str, Any]] = {}
    names: list[str] = []
    duplicate: str | None = None
    for idx, desc in enumerate(patches or []):
        patch = _load_patch_descriptor(desc, idx)
        name = patch["name"]
        if name in loaded:
            duplicate = name
        loaded[name] = patch
        names.append(name)
    if duplicate is not None:
        return _emit(
            [
                {
                    "order": [],
                    "kind": "error",
                    "ok": False,
                    "status": "duplicate_patch_name",
                    "base_sha": base_sha_text,
                    "base_tree": base_tree,
                    "error": f"duplicate patch name: {duplicate!r}",
                }
            ]
        )

    # Standalone expected_tree verification (only for patches that declare one).
    standalone_checks: dict[str, dict[str, Any]] = {}
    for name in names:
        patch = loaded[name]
        if patch["ok"] and _expected_tree_for(patch) is not None:
            standalone_checks[name] = _standalone_tree_check(bare_path, git_bin, base_tree, patch)

    forbidden_lists: list[list[str]] = [[str(x) for x in seq] for seq in (forbidden_orders or [])]
    forbidden_set = {tuple(seq) for seq in forbidden_lists}

    sequences: list[tuple[list[str], str]] = []
    seen: set[tuple[str, ...]] = set()
    if permutations:
        for perm in itertools.permutations(names):
            key = tuple(perm)
            if key not in seen:
                sequences.append((list(perm), "single" if len(perm) == 1 else "permutation"))
                seen.add(key)
    if orders is not None:
        for seq in orders:
            order = [str(x) for x in seq]
            key = tuple(order)
            if key not in seen:
                sequences.append((order, "single" if len(order) == 1 else "order"))
                seen.add(key)
    elif not permutations:
        for name in names:
            key = (name,)
            if key not in seen:
                sequences.append(([name], "single"))
                seen.add(key)
    for seq in forbidden_lists:
        key = tuple(seq)
        if key not in seen:
            sequences.append((list(seq), "forbidden"))
            seen.add(key)

    results: list[dict] = []
    for order, kind_hint in sequences:
        expect_failure = tuple(order) in forbidden_set
        kind = "forbidden" if expect_failure else kind_hint
        record = _replay_sequence(
            bare_path,
            git_bin,
            base_sha_text,
            base_tree,
            order,
            loaded,
            standalone_checks,
            expect_failure=expect_failure,
            kind=kind,
            expected_final_tree=final_expected,
        )
        results.append(record)
    return _emit(results)


def _replay_sequence(
    bare: Path,
    git_bin: str,
    base_sha: str,
    base_tree: str,
    order: list[str],
    loaded: dict[str, dict[str, Any]],
    standalone_checks: dict[str, dict[str, Any]],
    *,
    expect_failure: bool,
    kind: str,
    expected_final_tree: str | None,
) -> dict[str, Any]:
    steps: list[dict[str, Any]] = []
    applied: list[str] = []
    failure: dict[str, Any] | None = None
    final_tree = base_tree
    relevant_standalone: dict[str, dict[str, Any]] = {}

    if not order:
        failure = {"status": "empty_order", "step": 0, "failed_patch": None, "error": "order is empty"}
    for step_idx, name in enumerate(order):
        if failure is not None:
            break
        patch = loaded.get(name)
        if patch is None:
            failure = {
                "status": "missing_patch",
                "step": step_idx + 1,
                "failed_patch": name,
                "error": f"unknown patch name in order: {name!r}",
            }
            steps.append(
                {
                    "patch": name,
                    "step": step_idx + 1,
                    "tree": final_tree,
                    "changed_paths": [],
                    "unexpected_paths": [],
                    "missing_expected_paths": [],
                    "ok": False,
                    "status": failure["status"],
                    "error": failure["error"],
                }
            )
            break
        if not patch["ok"]:
            failure = {
                "status": patch["status"],
                "step": step_idx + 1,
                "failed_patch": name,
                "error": patch.get("error", "invalid patch"),
            }
            for key in ("expected_sha256", "actual_sha256", "patch_path"):
                if key in patch:
                    failure[key] = patch[key]
            steps.append(
                {
                    "patch": name,
                    "step": step_idx + 1,
                    "tree": final_tree,
                    "changed_paths": [],
                    "unexpected_paths": [],
                    "missing_expected_paths": [],
                    "ok": False,
                    "status": failure["status"],
                    "error": failure["error"],
                }
            )
            break

        with tempfile.TemporaryDirectory(prefix="scale-replay-") as td:
            index = Path(td) / "index"
            env = _git_env({"GIT_INDEX_FILE": str(index)})
            outcome = _apply_step(bare, git_bin, env, td, final_tree, patch)
            if outcome.get("ok"):
                new_tree = outcome["tree"]
                changed, diff_error = _diff_paths(bare, git_bin, final_tree, new_tree)
                if diff_error is not None:
                    failure = {
                        **diff_error,
                        "step": step_idx + 1,
                        "failed_patch": name,
                    }
                    break
                assert changed is not None
                expected_paths = _expected_paths_for(patch)
                if expected_paths is None:
                    unexpected: list[str] = []
                    missing: list[str] = []
                else:
                    changed_set = set(changed)
                    unexpected = sorted(changed_set - expected_paths)
                    missing = sorted(expected_paths - changed_set)
                step_rec: dict[str, Any] = {
                    "patch": name,
                    "step": step_idx + 1,
                    "tree": new_tree,
                    "changed_paths": changed,
                    "unexpected_paths": unexpected,
                    "missing_expected_paths": missing,
                    "ok": True,
                }
                steps.append(step_rec)
                if unexpected:
                    step_rec["ok"] = False
                    failure = {
                        "status": "unexpected_paths",
                        "step": step_idx + 1,
                        "failed_patch": name,
                        "unexpected_paths": unexpected,
                        "missing_expected_paths": missing,
                        "changed_paths": changed,
                        "tree": new_tree,
                        "error": f"patch {name!r} changed unexpected paths: {unexpected}",
                    }
                    final_tree = new_tree
                    break
                if missing:
                    step_rec["ok"] = False
                    failure = {
                        "status": "missing_expected_paths",
                        "step": step_idx + 1,
                        "failed_patch": name,
                        "unexpected_paths": unexpected,
                        "missing_expected_paths": missing,
                        "changed_paths": changed,
                        "tree": new_tree,
                        "error": f"patch {name!r} did not change expected paths: {missing}",
                    }
                    final_tree = new_tree
                    break
                final_tree = new_tree
                applied.append(name)
            else:
                failure = {
                    "status": outcome["status"],
                    "step": step_idx + 1,
                    "failed_patch": name,
                    "error": outcome.get("error", "git apply failed"),
                    "stderr": outcome.get("stderr", ""),
                }
                steps.append(
                    {
                        "patch": name,
                        "step": step_idx + 1,
                        "tree": final_tree,
                        "changed_paths": [],
                        "unexpected_paths": [],
                        "missing_expected_paths": [],
                        "ok": False,
                        "status": failure["status"],
                        "error": failure["error"],
                        "stderr": failure.get("stderr", ""),
                    }
                )
                break

    # Standalone expected_tree checks for patches in this sequence.
    for name in order:
        if name in standalone_checks:
            relevant_standalone[name] = standalone_checks[name]
    if failure is None:
        for name in order:
            chk = standalone_checks.get(name)
            if chk is not None and not chk["ok"]:
                failure = {
                    "status": chk["status"],
                    "step": None,
                    "failed_patch": name,
                    "error": chk.get("error", f"standalone check failed for {name!r}"),
                    "expected_tree": chk.get("expected_tree"),
                    "tree": chk.get("tree"),
                    "unexpected_paths": [],
                    "missing_expected_paths": [],
                }
                break

    if failure is None and expected_final_tree is not None and final_tree != expected_final_tree:
        failure = {
            "status": "expected_final_tree_mismatch",
            "step": len(order),
            "failed_patch": order[-1] if order else None,
            "error": f"final tree mismatch: expected {expected_final_tree}, got {final_tree}",
            "expected_final_tree": expected_final_tree,
            "unexpected_paths": [],
            "missing_expected_paths": [],
        }

    valid_expected_tree = None
    if len(order) == 1 and order[0] in loaded and loaded[order[0]]["ok"]:
        valid_expected_tree = _expected_tree_for(loaded[order[0]])

    record: dict[str, Any] = {
        "order": list(order),
        "kind": kind,
        "expect_failure": expect_failure,
        "base_sha": base_sha,
        "base_tree": base_tree,
        "tree": final_tree,
        "applied": applied,
        "steps": steps,
        "standalone": relevant_standalone,
        "failed_patch": None,
        "step": None,
        "status": "ok",
        "ok": True,
        "error": None,
        "stderr": None,
        "unexpected_paths": [],
        "missing_expected_paths": [],
    }
    if valid_expected_tree is not None:
        record["expected_tree"] = valid_expected_tree
    if expected_final_tree is not None:
        record["expected_final_tree"] = expected_final_tree

    if not expect_failure:
        if failure is not None:
            record.update(
                {
                    "ok": False,
                    "status": failure["status"],
                    "failed_patch": failure.get("failed_patch"),
                    "step": failure.get("step"),
                    "error": failure.get("error"),
                    "stderr": failure.get("stderr"),
                    "unexpected_paths": failure.get("unexpected_paths", []),
                    "missing_expected_paths": failure.get("missing_expected_paths", []),
                }
            )
            if failure.get("status") == "tree_mismatch":
                record["expected_tree"] = failure.get("expected_tree")
                record["observed_tree"] = failure.get("tree")
            if failure.get("status") == "sha256_mismatch":
                record["expected_sha256"] = failure.get("expected_sha256")
                record["actual_sha256"] = failure.get("actual_sha256")
        return record

    # Forbidden order: failure is the expected outcome.
    if failure is None:
        record.update(
            {
                "ok": False,
                "status": "forbidden_order_applied",
                "error": "order listed as forbidden applied cleanly",
            }
        )
        return record
    status = failure["status"]
    if status in _NON_CONFIRMING_FAILURES:
        record.update(
            {
                "ok": False,
                "status": status,
                "failed_patch": failure.get("failed_patch"),
                "step": failure.get("step"),
                "error": failure.get("error"),
                "stderr": failure.get("stderr"),
                "unexpected_paths": failure.get("unexpected_paths", []),
                "missing_expected_paths": failure.get("missing_expected_paths", []),
            }
        )
        return record
    record.update(
        {
            "ok": True,
            "status": "forbidden_order_rejected",
            "reason": status,
            "failed_patch": failure.get("failed_patch"),
            "step": failure.get("step"),
            "error": failure.get("error"),
            "stderr": failure.get("stderr"),
            "unexpected_paths": failure.get("unexpected_paths", []),
            "missing_expected_paths": failure.get("missing_expected_paths", []),
        }
    )
    return record


def _write_jsonl(records: Iterable[dict[str, Any]], out_path: str | Path) -> None:
    path = Path(out_path)
    if path.parent and str(path.parent) not in ("", "."):
        path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as fp:
        for record in records:
            fp.write(json.dumps(record, ensure_ascii=False, sort_keys=True) + "\n")


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _parse_named(value: str) -> tuple[str, str]:
    name, sep, rest = value.partition("=")
    if not sep or not name.strip() or not rest.strip():
        raise ValueError(f"expected NAME=VALUE, got {value!r}")
    return name.strip(), rest.strip()


def _parse_order(value: str) -> list[str]:
    return [item.strip() for item in value.split(",") if item.strip()]


def run_replay_cli(args: argparse.Namespace) -> int:
    manifest: dict[str, Any] = {}
    manifest_dir = Path.cwd()
    if getattr(args, "manifest", None):
        manifest_path = Path(args.manifest)
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            print(f"replay: cannot read manifest {manifest_path}: {exc}")
            return 2
        if not isinstance(manifest, dict):
            print("replay: manifest must be a JSON object")
            return 2
        manifest_dir = manifest_path.resolve().parent

    patches: list[dict[str, Any]] = []
    raw_patches = manifest.get("patches") or []
    if isinstance(raw_patches, dict):
        raw_patches = [
            {"name": name, **(value if isinstance(value, dict) else {"patch_path": value})}
            for name, value in raw_patches.items()
        ]
    if not isinstance(raw_patches, list):
        print("replay: manifest 'patches' must be a list")
        return 2
    for item in raw_patches:
        if not isinstance(item, dict):
            patches.append(item)
            continue
        desc = dict(item)
        patch_path = desc.get("patch_path")
        if isinstance(patch_path, str) and patch_path and not Path(patch_path).is_absolute():
            candidate = manifest_dir / patch_path
            if candidate.exists() or not Path(patch_path).exists():
                desc["patch_path"] = str(candidate if candidate.exists() else Path(patch_path).resolve())
        patches.append(desc)

    expected_shas: dict[str, str] = {}
    for item in getattr(args, "expected_sha", None) or []:
        try:
            name, value = _parse_named(item)
        except ValueError as exc:
            print(f"replay: {exc}")
            return 2
        expected_shas[name] = value

    for item in getattr(args, "patch", None) or []:
        try:
            name, path = _parse_named(item)
        except ValueError as exc:
            print(f"replay: {exc}")
            return 2
        desc = {"name": name, "patch_path": path}
        if name in expected_shas:
            desc["expected_sha256"] = expected_shas[name]
        patches.append(desc)

    if expected_shas:
        for desc in patches:
            if isinstance(desc, dict) and desc.get("name") in expected_shas and not desc.get("expected_sha256"):
                desc["expected_sha256"] = expected_shas[desc["name"]]

    base = getattr(args, "base", None) or manifest.get("base_sha") or manifest.get("base")
    if not base and len(patches) == 1 and isinstance(patches[0], dict):
        base = patches[0].get("base_sha")
    if not base:
        print("replay: --base or manifest base_sha is required")
        return 2
    bare = getattr(args, "bare", None) or manifest.get("bare")
    if not bare:
        print("replay: --bare is required")
        return 2

    orders: list[list[str]] | None = None
    if getattr(args, "order", None):
        orders = [_parse_order(value) for value in args.order]
    elif manifest.get("orders") is not None:
        orders = [list(seq) for seq in manifest.get("orders") or []]

    forbidden_orders: list[list[str]] = [list(seq) for seq in manifest.get("forbidden_orders") or []]
    for value in getattr(args, "forbidden_order", None) or []:
        forbidden_orders.append(_parse_order(value))

    permutations = bool(getattr(args, "permutations", False) or manifest.get("permutations", False))
    expected_final = getattr(args, "expected_final_tree", None) or manifest.get("expected_final_tree")

    out = getattr(args, "out", None)
    if not out:
        run_dir = manifest.get("run_dir")
        out = str(Path(run_dir) / "replay.jsonl") if run_dir else "replay.jsonl"

    results = replay_patches(
        Path(bare),
        str(base),
        patches,
        orders=orders,
        permutations=permutations,
        forbidden_orders=forbidden_orders or None,
        git_bin=getattr(args, "git_bin", "git"),
        expected_final_tree=expected_final,
        out_path=None,
    )
    case_id = getattr(args, "case_id", None)
    trace_id = getattr(args, "trace_id", None)
    if case_id is not None or trace_id is not None:
        for record in results:
            if case_id is not None:
                record["case_id"] = case_id
            if trace_id is not None:
                record["trace_id"] = trace_id
    _write_jsonl(results, out)

    ok_count = sum(1 for record in results if record.get("ok"))
    for record in results:
        order_text = ",".join(record.get("order") or []) or "-"
        extra = ""
        if record.get("failed_patch") and record.get("expect_failure"):
            extra = f" failed_patch={record['failed_patch']} reason={record.get('reason') or record.get('status')}"
        elif record.get("failed_patch"):
            extra = f" failed_patch={record['failed_patch']}"
        print(f"replay: [{record.get('status')}] order={order_text} ok={record.get('ok')}{extra}")
    print(f"replay: {ok_count}/{len(results)} sequences ok; wrote {out}")
    return 0 if results and ok_count == len(results) else 1


def register_parser(subparsers: argparse._SubParsersAction) -> argparse.ArgumentParser:
    parser = subparsers.add_parser(
        "replay",
        help="Replay patches on isolated Git indexes (paths, trees, conflicts)",
        description="Apply patches with git apply --cached on a throwaway GIT_INDEX_FILE.",
    )
    parser.add_argument("--bare", help="bare repository path (or manifest 'bare')")
    parser.add_argument("--base", help="base commit/tree SHA (or manifest 'base_sha')")
    parser.add_argument("--manifest", help="JSON manifest with base_sha, bare, patches, orders, forbidden_orders")
    parser.add_argument("--patch", action="append", metavar="NAME=PATCH", help="add a patch file (repeatable)")
    parser.add_argument("--expected-sha", action="append", metavar="NAME=SHA256", help="expected patch SHA-256")
    parser.add_argument("--order", action="append", metavar="A,B,C", help="explicit replay order (repeatable)")
    parser.add_argument("--forbidden-order", action="append", metavar="A,B", help="order expected to be rejected (repeatable)")
    parser.add_argument("--permutations", action="store_true", help="replay every permutation of all patches")
    parser.add_argument("--expected-final-tree", help="tree OID every successful normal order must produce")
    parser.add_argument("--case-id", help="case identifier recorded in replay.jsonl for summarize joins")
    parser.add_argument("--trace-id", help="trace identifier recorded in replay.jsonl for summarize joins")
    parser.add_argument("--out", help="output replay.jsonl path (default: replay.jsonl)")
    parser.add_argument("--git-bin", default="git", help="git executable")
    parser.set_defaults(func=run_replay_cli)
    return parser

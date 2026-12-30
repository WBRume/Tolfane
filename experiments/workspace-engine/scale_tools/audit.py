"""Offline full-tree consistency audit: bare commit vs an actual directory.

Reads every tracked entry from ``ls-tree -r -z``, hashes blob contents through
``git cat-file --batch`` and compares paths, SHA-256 content, and POSIX modes
(regular/executable/symlink) against the directory on disk.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import stat
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Iterator, Sequence

try:  # package-relative import
    from .replay import _decode_path, _git_env, _run_git, _text
except ImportError:  # executed/imported as a top-level module
    from replay import _decode_path, _git_env, _run_git, _text  # type: ignore

DEFAULT_IGNORE_PREFIXES: tuple[str, ...] = (".git/", ".workspace-meta/")
HASH_CHUNK = 1024 * 1024


# ---------------------------------------------------------------------------
# bare repository reading
# ---------------------------------------------------------------------------


def _parse_ls_tree(raw: bytes) -> list[dict[str, str]]:
    entries: list[dict[str, str]] = []
    for item in raw.split(b"\0"):
        if not item:
            continue
        meta, sep, path_raw = item.partition(b"\t")
        if not sep:
            continue
        fields = meta.decode("ascii", "replace").split()
        if len(fields) < 3:
            continue
        mode, obj_type, oid = fields[0], fields[1], fields[2]
        entries.append(
            {
                "mode": mode,
                "type": obj_type,
                "oid": oid,
                "path": _decode_path(path_raw),
            }
        )
    return entries


def _iter_blob_sha256(
    bare: Path,
    git_bin: str,
    oids: Sequence[str],
) -> Iterator[tuple[str, str | None, str | None]]:
    """Yield ``(oid, sha256_hex, error)`` for unique blob OIDs.

    Input is written to a temporary file so feeding ``git cat-file --batch``
    cannot deadlock on a full stdin pipe.
    """
    if not oids:
        return
    with tempfile.TemporaryFile() as oid_file:
        for oid in oids:
            oid_file.write(oid.encode("ascii") + b"\n")
        oid_file.seek(0)
        cmd = [
            git_bin,
            "-c",
            "core.autocrlf=false",
            "-c",
            f"safe.directory={bare.resolve().as_posix()}",
            "--git-dir",
            str(bare.resolve()),
            "cat-file",
            "--batch",
        ]
        try:
            proc = subprocess.Popen(
                cmd,
                stdin=oid_file,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=_git_env(),
            )
        except OSError as exc:
            for oid in oids:
                yield oid, None, f"cannot start git cat-file: {exc}"
            return
        assert proc.stdout is not None and proc.stderr is not None
        try:
            for oid in oids:
                header = proc.stdout.readline()
                if not header:
                    yield oid, None, "git cat-file closed stdout early"
                    break
                parts = header.rstrip(b"\n").split()
                if len(parts) < 3:
                    yield oid, None, f"unexpected cat-file header: {header!r}"
                    break
                if parts[1] == b"missing" or parts[0].endswith(b"missing"):
                    yield oid, None, f"blob {oid} missing from object database"
                    break
                size = int(parts[2])
                digest = hashlib.sha256()
                remaining = size
                while remaining > 0:
                    chunk = proc.stdout.read(min(HASH_CHUNK, remaining))
                    if not chunk:
                        break
                    digest.update(chunk)
                    remaining -= len(chunk)
                proc.stdout.readline()  # trailing LF after object payload
                if remaining != 0:
                    yield oid, None, f"short read for blob {oid}: {remaining} bytes missing"
                    break
                yield oid, digest.hexdigest(), None
        finally:
            try:
                proc.stdout.close()
            except OSError:
                pass
            stderr = b""
            if proc.stderr is not None:
                try:
                    stderr = proc.stderr.read()
                except OSError:
                    pass
                proc.stderr.close()
            try:
                returncode = proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
                returncode = proc.wait()
            if returncode != 0:
                # Any remaining oids were never yielded; mark them failed.
                pass


def _blob_hashes(
    bare: Path,
    git_bin: str,
    oids: Sequence[str],
) -> tuple[dict[str, str], list[str]]:
    errors: list[str] = []
    hashes: dict[str, str] = {}
    for oid, digest, error in _iter_blob_sha256(bare, git_bin, oids):
        if error:
            errors.append(error)
        elif digest is not None:
            hashes[oid] = digest
    return hashes, errors


def _read_bare_tree(
    bare: Path,
    commit: str,
    git_bin: str,
) -> dict[str, Any]:
    cp = _run_git(git_bin, bare, ["rev-parse", "--verify", f"{commit}^{{commit}}"])
    if cp.returncode != 0:
        status = "git_unavailable" if cp.returncode == 127 else "invalid_commit"
        return {
            "ok": False,
            "status": status,
            "error": _text(cp.stderr).strip() or f"cannot resolve commit {commit!r}",
        }
    commit_oid = _text(cp.stdout).strip()
    cp = _run_git(git_bin, bare, ["ls-tree", "-r", "-z", "--full-tree", commit_oid])
    if cp.returncode != 0:
        return {
            "ok": False,
            "status": "ls_tree_failed",
            "commit_oid": commit_oid,
            "error": _text(cp.stderr).strip() or f"git ls-tree exited {cp.returncode}",
        }
    entries = _parse_ls_tree(cp.stdout)
    return {"ok": True, "commit_oid": commit_oid, "entries": entries}


# ---------------------------------------------------------------------------
# actual directory traversal
# ---------------------------------------------------------------------------


def _normalize_prefixes(ignore_prefixes: Sequence[str]) -> tuple[str, ...]:
    normalized: list[str] = []
    for prefix in ignore_prefixes or ():
        text = str(prefix).replace("\\", "/")
        if text and text not in normalized:
            normalized.append(text)
    return tuple(normalized)


def _is_ignored(rel_posix: str, prefixes: Sequence[str], *, is_dir: bool = False) -> bool:
    probe = rel_posix + "/" if is_dir and not rel_posix.endswith("/") else rel_posix
    for prefix in prefixes:
        bare_prefix = prefix.rstrip("/")
        if not bare_prefix:
            continue
        if probe == bare_prefix or probe.startswith(bare_prefix + "/"):
            return True
        if prefix.endswith("/") and probe.startswith(prefix):
            return True
    return False


def _hash_file(path: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as fp:
        while True:
            chunk = fp.read(HASH_CHUNK)
            if not chunk:
                break
            digest.update(chunk)
            size += len(chunk)
    return digest.hexdigest(), size


def _scan_actual_dir(
    actual_dir: Path,
    ignore_prefixes: Sequence[str],
) -> dict[str, Any]:
    prefixes = _normalize_prefixes(ignore_prefixes)
    entries: dict[str, dict[str, Any]] = {}
    errors: list[str] = []
    ignored_count = 0

    def _on_error(exc: OSError) -> None:
        errors.append(f"{exc.filename}: {exc}")

    for dirpath, dirnames, filenames in os.walk(actual_dir, topdown=True, followlinks=False, onerror=_on_error):
        rel_dir = os.path.relpath(dirpath, actual_dir)
        rel_prefix = "" if rel_dir in (".", "") else rel_dir.replace(os.sep, "/") + "/"

        keep_dirs: list[str] = []
        for name in sorted(dirnames):
            full = os.path.join(dirpath, name)
            rel = rel_prefix + name
            if _is_ignored(rel, prefixes, is_dir=True):
                ignored_count += 1
                continue
            if os.path.islink(full):
                # A symlink to a directory is compared as a symlink entry.
                try:
                    target = os.readlink(full)
                except OSError as exc:
                    errors.append(f"{rel}: cannot read symlink: {exc}")
                    continue
                content = os.fsencode(target)
                entries[rel] = {
                    "mode": "120000",
                    "kind": "symlink",
                    "sha256": hashlib.sha256(content).hexdigest(),
                    "size": len(content),
                }
                continue
            keep_dirs.append(name)
        dirnames[:] = keep_dirs

        for name in sorted(filenames):
            rel = rel_prefix + name
            if _is_ignored(rel, prefixes, is_dir=False):
                ignored_count += 1
                continue
            full = os.path.join(dirpath, name)
            try:
                st = os.lstat(full)
            except OSError as exc:
                errors.append(f"{rel}: {exc}")
                continue
            mode_bits = stat.S_IMODE(st.st_mode)
            if stat.S_ISLNK(st.st_mode):
                try:
                    target = os.readlink(full)
                except OSError as exc:
                    errors.append(f"{rel}: cannot read symlink: {exc}")
                    continue
                content = os.fsencode(target)
                entries[rel] = {
                    "mode": "120000",
                    "kind": "symlink",
                    "sha256": hashlib.sha256(content).hexdigest(),
                    "size": len(content),
                }
            elif stat.S_ISREG(st.st_mode):
                mode = "100755" if (mode_bits & 0o111) else "100644"
                try:
                    sha256_hex, size = _hash_file(Path(full))
                except OSError as exc:
                    errors.append(f"{rel}: cannot read: {exc}")
                    continue
                entries[rel] = {
                    "mode": mode,
                    "kind": "file",
                    "sha256": sha256_hex,
                    "size": size,
                    "posix_mode": f"{mode_bits:04o}",
                }
            else:
                entries[rel] = {
                    "mode": "special",
                    "kind": "special",
                    "sha256": None,
                    "size": st.st_size,
                    "posix_mode": f"{mode_bits:04o}",
                }
    return {"entries": entries, "errors": errors, "ignored_count": ignored_count}


# ---------------------------------------------------------------------------
# public audit API
# ---------------------------------------------------------------------------


def audit_directory(
    bare: Path,
    commit: str,
    actual_dir: Path,
    *,
    ignore_prefixes: tuple[str, ...] = DEFAULT_IGNORE_PREFIXES,
    git_bin: str = "git",
) -> dict:
    """Compare every tracked path at ``commit`` in ``bare`` with ``actual_dir``.

    Returns a JSON-serialisable dict.  ``ok`` is True only when the path set,
    file contents (SHA-256 of each blob / symlink target), modes, and blob reads
    all match exactly.
    """
    bare_path = Path(bare)
    actual_path = Path(actual_dir)
    base_result: dict[str, Any] = {
        "ok": False,
        "status": "error",
        "bare": str(bare_path),
        "commit": str(commit),
        "commit_oid": None,
        "actual_dir": str(actual_path),
        "ignore_prefixes": list(ignore_prefixes),
    }
    if not bare_path.exists():
        return {**base_result, "status": "bare_missing", "error": f"bare repository not found: {str(bare_path)!r}"}
    if not actual_path.is_dir():
        return {
            **base_result,
            "status": "actual_missing",
            "error": f"actual directory not found: {str(actual_path)!r}",
        }

    tree = _read_bare_tree(bare_path, str(commit), git_bin)
    if not tree.get("ok"):
        return {**base_result, "status": tree.get("status", "invalid_commit"), "error": tree.get("error")}
    commit_oid = tree["commit_oid"]
    base_result["commit_oid"] = commit_oid

    git_entries: list[dict[str, str]] = tree["entries"]
    unsupported: list[dict[str, Any]] = []
    blobs: list[dict[str, str]] = []
    for entry in git_entries:
        if entry["type"] == "blob":
            blobs.append(entry)
        else:
            unsupported.append(
                {
                    "path": entry["path"],
                    "mode": entry["mode"],
                    "type": entry["type"],
                    "oid": entry["oid"],
                }
            )

    unique_oids = list(dict.fromkeys(entry["oid"] for entry in blobs))
    hashes, blob_errors = _blob_hashes(bare_path, git_bin, unique_oids)

    expected: dict[str, dict[str, Any]] = {}
    for entry in blobs:
        expected[entry["path"]] = {
            "mode": entry["mode"],
            "oid": entry["oid"],
            "sha256": hashes.get(entry["oid"]),
        }

    scan = _scan_actual_dir(actual_path, ignore_prefixes)
    actual_entries: dict[str, dict[str, Any]] = scan["entries"]
    errors: list[str] = list(scan["errors"]) + blob_errors

    differences: list[dict[str, Any]] = []
    missing: list[dict[str, Any]] = []
    extra: list[dict[str, Any]] = []
    content_mismatches: list[dict[str, Any]] = []
    mode_mismatches: list[dict[str, Any]] = []
    matched = 0

    all_paths = sorted(set(expected) | set(actual_entries))
    for path in all_paths:
        exp = expected.get(path)
        act = actual_entries.get(path)
        if exp is None:
            diff = {
                "path": path,
                "kind": "extra",
                "actual_mode": act["mode"],
                "actual_sha256": act["sha256"],
                "actual_size": act["size"],
            }
            extra.append(diff)
            differences.append(diff)
            continue
        if act is None:
            diff = {
                "path": path,
                "kind": "missing",
                "expected_mode": exp["mode"],
                "expected_oid": exp["oid"],
                "expected_sha256": exp["sha256"],
            }
            missing.append(diff)
            differences.append(diff)
            continue
        path_ok = True
        if exp["mode"] != act["mode"]:
            path_ok = False
            diff = {
                "path": path,
                "kind": "mode_mismatch",
                "expected_mode": exp["mode"],
                "actual_mode": act["mode"],
                "expected_oid": exp["oid"],
                "expected_sha256": exp["sha256"],
                "actual_sha256": act["sha256"],
            }
            mode_mismatches.append(diff)
            differences.append(diff)
        exp_sha = exp["sha256"]
        act_sha = act["sha256"]
        if exp_sha is None or act_sha is None or exp_sha != act_sha:
            path_ok = False
            diff = {
                "path": path,
                "kind": "content_mismatch",
                "expected_mode": exp["mode"],
                "actual_mode": act["mode"],
                "expected_oid": exp["oid"],
                "expected_sha256": exp_sha,
                "actual_sha256": act_sha,
                "actual_size": act.get("size"),
            }
            content_mismatches.append(diff)
            differences.append(diff)
        if path_ok:
            matched += 1

    ok = (
        not differences
        and not unsupported
        and not errors
        and matched == len(expected) == len(actual_entries)
    )
    status = "ok" if ok else "mismatch"
    if differences and not errors and not unsupported:
        status = "mismatch"
    elif errors and not differences:
        status = "read_error"

    return {
        **base_result,
        "ok": ok,
        "status": status,
        "expected_count": len(expected),
        "actual_count": len(actual_entries),
        "matched_count": matched,
        "ignored_count": scan["ignored_count"],
        "difference_count": len(differences),
        "missing_count": len(missing),
        "extra_count": len(extra),
        "content_mismatch_count": len(content_mismatches),
        "mode_mismatch_count": len(mode_mismatches),
        "unsupported_entries": unsupported,
        "missing": missing,
        "extra": extra,
        "content_mismatches": content_mismatches,
        "mode_mismatches": mode_mismatches,
        "differences": differences,
        "errors": errors,
    }


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def run_audit_cli(args: argparse.Namespace) -> int:
    prefixes = tuple(args.ignore_prefix) if getattr(args, "ignore_prefix", None) else DEFAULT_IGNORE_PREFIXES
    result = audit_directory(
        Path(args.bare),
        args.commit,
        Path(args.actual),
        ignore_prefixes=prefixes,
        git_bin=args.git_bin,
    )
    text = json.dumps(result, ensure_ascii=False, indent=2, sort_keys=True)
    if getattr(args, "out", None):
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0 if result.get("ok") else 1


def register_parser(subparsers: argparse._SubParsersAction) -> argparse.ArgumentParser:
    parser = subparsers.add_parser(
        "audit",
        help="Offline full-tree comparison of a bare commit against an actual directory",
        description="Verify paths, SHA-256 content and executable/symlink modes against ls-tree + cat-file.",
    )
    parser.add_argument("--bare", required=True, help="bare repository path")
    parser.add_argument("--commit", required=True, help="commit (or rev) to audit")
    parser.add_argument("--actual", required=True, help="actual materialized directory to compare")
    parser.add_argument(
        "--ignore-prefix",
        action="append",
        help="prefix under actual dir to ignore (repeatable; default: .git/, .workspace-meta/)",
    )
    parser.add_argument("--out", help="also write the JSON report to this path")
    parser.add_argument("--git-bin", default="git", help="git executable")
    parser.set_defaults(func=run_audit_cli)
    return parser

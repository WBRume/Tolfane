"""Git object-library trial merges and operation-scoped refs.

Baseline advancement never materialises a candidate worktree. The source
repository object database holds the task tree, remote target and merge result;
a one-shot temporary index is used for tree computation and path resolution,
and operation refs under ``refs/workspace/ops/<op>/<repo>`` protect every input
and result object until the operation is discarded or installed.
"""

from __future__ import annotations

import os
import re
import shutil
import tempfile
from contextlib import nullcontext
from pathlib import Path, PurePosixPath
from uuid import UUID, uuid4

from app.core.git_failures import SSH_HOST_KEY_MESSAGES, ssh_host_key_failure
from app.core.subprocess_runner import GIT_REPOSITORY_ENV_VARS, run_git


class UpdateError(ValueError):
    def __init__(self, message: str, code: str = "REPOSITORY_UPDATE_FAILED"):
        super().__init__(message)
        self.code = code
        self.status_code = 409


def command(root: Path, *args: str, data: bytes | None = None, env=None, allowed=(0,)):
    result = run_git(
        [
            "-c",
            "core.longpaths=true",
            "-c",
            f"core.hooksPath={os.devnull}",
            "-c",
            "user.name=Tolfane",
            "-c",
            "user.email=workspace@localhost",
            *args,
        ],
        cwd=str(root),
        timeout_seconds=120,
        decode_text=False,
        input_data=data,
        env_extra=env,
        unset_env=GIT_REPOSITORY_ENV_VARS,
    )
    if result.returncode not in allowed:
        if code := ssh_host_key_failure(result.stderr.decode("utf-8", "replace")):
            raise UpdateError(SSH_HOST_KEY_MESSAGES[code], code)
        # Git output can include credential-bearing remote URLs. Keep API errors
        # actionable without reflecting them or the entire local command line.
        raise UpdateError(f"Git {args[0]} 执行失败（退出码 {result.returncode}），请检查远端访问权限和仓库状态。")
    return result


def git(root: Path, *args: str, **kwargs) -> str:
    return command(root, *args, **kwargs).stdout.decode("utf-8").strip()


def _validate_relative(relative: str) -> PurePosixPath:
    parts = PurePosixPath(relative).parts
    if (
        not parts
        or "\\" in relative
        or ":" in relative
        or relative.startswith("/")
        or any(p in {"", ".", ".."} or p.casefold() == ".git" for p in parts)
    ):
        raise UpdateError("无效的仓库文件路径", "INVALID_PATH")
    return PurePosixPath(relative)


def safe_file(root: Path, relative: str) -> Path:
    _validate_relative(relative)
    path = root.joinpath(*PurePosixPath(relative).parts)
    # The leaf may be a versioned symlink, but its parents must stay in the repo.
    if not path.parent.resolve().is_relative_to(root.resolve()):
        raise UpdateError("文件路径越过仓库边界", "INVALID_PATH")
    return path


def tree(root: Path) -> str:
    """Include committed, staged, unstaged and untracked, non-ignored output."""
    with tempfile.TemporaryDirectory(prefix="repo-update-index-") as directory:
        temporary = Path(directory) / "index"
        live = Path(git(root, "rev-parse", "--path-format=absolute", "--git-path", "index"))
        env = {"GIT_INDEX_FILE": str(temporary)}
        if live.is_file() and not git(root, "ls-files", "-u"):
            shutil.copyfile(live, temporary)
            git(root, "update-index", "--no-split-index", env=env)
        else:
            git(root, "read-tree", "HEAD", env=env)
        git(root, "add", "-A", "--", ".", env=env)
        return git(root, "write-tree", env=env)


def entries(root: Path, revision: str) -> dict[str, dict]:
    result = {}
    for record in command(root, "ls-tree", "-r", "-z", revision).stdout.split(b"\0"):
        if not record:
            continue
        header, path = record.split(b"\t", 1)
        mode, kind, oid = header.decode().split()
        result[path.decode("utf-8")] = {"mode": mode, "kind": kind, "oid": oid}
    return result


def conflicts(root: Path) -> dict[str, dict]:
    """Index conflict stages in a real worktree (used by adaptation checkouts)."""
    result: dict[str, dict] = {}
    for record in command(root, "ls-files", "-u", "-z").stdout.split(b"\0"):
        if not record:
            continue
        header, path = record.split(b"\t", 1)
        mode, oid, stage = header.decode().split()
        side = {"1": "base", "2": "remote", "3": "task"}[stage]
        result.setdefault(path.decode("utf-8"), {})[side] = {
            "mode": mode,
            "oid": oid,
            "kind": "commit" if mode == "160000" else "blob",
        }
    return result


def repo_key(repo: dict) -> str:
    raw = str(repo.get("id") or repo.get("rel_path") or repo.get("name") or "repository")
    key = re.sub(r"[^A-Za-z0-9._-]+", "-", raw).strip(".")
    return key or "repository"


def operation_ref(repo: dict, name: str) -> str:
    operation_id = str(repo.get("operation_id") or "").strip()
    if not operation_id:
        raise UpdateError("缺少代码更新操作标识。", "UPDATE_CHANGED")
    return f"refs/workspace/ops/{operation_id}/{repo_key(repo)}/{name}"


def candidate_ref(repo: dict, name: str) -> str:
    """Ref exposed inside an adaptation checkout for the pinned task/base."""
    if repo.get("operation_id"):
        return operation_ref(repo, name)
    return "refs/workspace/" + name


def fetch_target(
    root: Path, url: str, branch: str, *, ref_type: str = "BRANCH", ref: str = "refs/workspace/remote"
) -> str:
    if not url or url.startswith("-") or not branch or branch.startswith("-"):
        raise UpdateError("任务未配置有效的远端仓库和分支")
    namespace = "refs/tags/" if ref_type == "TAG" else "refs/heads/"
    upstream = branch if branch.startswith(namespace) else namespace + branch
    git(root, "check-ref-format", upstream)
    options = ["--no-write-fetch-head"] if ref.startswith("refs/workspace/") else []
    git(root, "fetch", "--no-tags", "--no-recurse-submodules", *options, "--", url, f"+{upstream}:{ref}")
    return git(root, "rev-parse", ref + "^{commit}")


def parse_merge_tree(raw: bytes) -> tuple[str, dict[str, dict], list[dict]]:
    """Parse ``git merge-tree --write-tree -z --messages`` raw NUL records."""
    fields = raw.split(b"\0")
    if len(fields) < 2 or not fields[0]:
        raise UpdateError("Git 对象库试合输出不完整。", "OBJECT_MERGE_FAILED")
    try:
        result_tree = fields[0].decode("ascii")
    except UnicodeDecodeError as exc:
        raise UpdateError("Git 对象库试合输出无效。", "OBJECT_MERGE_FAILED") from exc
    if not re.fullmatch(r"[0-9a-f]{40,64}", result_tree):
        raise UpdateError("Git 对象库试合结果树无效。", "OBJECT_MERGE_FAILED")
    conflicts: dict[str, dict] = {}
    index = 1
    while index < len(fields):
        record = fields[index]
        if record == b"":
            index += 1
            break
        index += 1
        if b"\t" not in record:
            raise UpdateError("Git 冲突文件记录无效。", "OBJECT_MERGE_FAILED")
        header, path = record.split(b"\t", 1)
        columns = header.decode("ascii", "replace").split()
        if len(columns) != 3:
            raise UpdateError("Git 冲突文件记录无效。", "OBJECT_MERGE_FAILED")
        mode, oid, stage = columns
        side = {"1": "base", "2": "remote", "3": "task"}.get(stage)
        if side is None:
            raise UpdateError("Git 冲突阶段无效。", "OBJECT_MERGE_FAILED")
        key = path.decode("utf-8", "surrogateescape")
        conflicts.setdefault(key, {})[side] = {
            "mode": mode,
            "oid": oid,
            "kind": "commit" if mode == "160000" else "blob",
        }
    messages: list[dict] = []
    while index < len(fields):
        field = fields[index]
        if field == b"":
            index += 1
            continue
        try:
            count = int(field.decode("ascii"))
        except (UnicodeDecodeError, ValueError) as exc:
            raise UpdateError("Git 试合消息记录无效。", "OBJECT_MERGE_FAILED") from exc
        if count < 0 or index + 1 + count + 2 > len(fields):
            raise UpdateError("Git 试合消息记录不完整。", "OBJECT_MERGE_FAILED")
        index += 1
        paths = [item.decode("utf-8", "replace") for item in fields[index : index + count]]
        index += count
        kind = fields[index].decode("utf-8", "replace")
        index += 1
        text = fields[index].decode("utf-8", "replace").rstrip("\n")
        index += 1
        messages.append({"paths": paths, "type": kind, "message": text})
    return result_tree, conflicts, messages


def _changed_paths(root: Path, old: str, new: str) -> set[str]:
    raw = command(root, "diff-tree", "-r", "-z", "--no-renames", "--name-only", old, new).stdout
    return {item.decode("utf-8", "surrogateescape") for item in raw.split(b"\0") if item}


def _rename_destinations(root: Path, old: str, new: str) -> dict[str, str]:
    fields = command(root, "diff-tree", "-r", "-z", "-M", "--name-status", old, new).stdout.split(b"\0")
    result: dict[str, str] = {}
    index = 0
    while index < len(fields):
        status = fields[index].decode("ascii", "replace")
        index += 1
        if not status:
            continue
        if status.startswith(("R", "C")):
            if index + 1 >= len(fields):
                break
            old_path = fields[index].decode("utf-8", "surrogateescape")
            new_path = fields[index + 1].decode("utf-8", "surrogateescape")
            index += 2
            result[old_path] = new_path
        else:
            index += 1
    return result


def _verify_boundary(root: Path, base: str, target: str, task_commit: str, result_tree: str) -> None:
    base_entries = entries(root, base)
    task_entries = entries(root, task_commit)
    task_paths = {
        path for path in base_entries.keys() | task_entries.keys() if base_entries.get(path) != task_entries.get(path)
    }
    allowed = set(task_paths)
    for old, new in _rename_destinations(root, base, target).items():
        if old in task_paths:
            allowed.add(new)
    extra = _changed_paths(root, target, result_tree) - allowed
    if extra:
        raise UpdateError(
            f"Git 对象库试合结果超出任务改动范围：{sorted(extra)[0]}",
            "OBJECT_MERGE_BOUNDARY",
        )


def _verify_operation_refs(root: Path, repo: dict) -> None:
    for name, field in (("task", "task_commit"), ("base", "base"), ("remote", "target")):
        result = command(root, "rev-parse", "--verify", "--quiet", operation_ref(repo, name), allowed=(0, 1))
        if result.returncode or result.stdout.decode().strip() != repo[field]:
            raise UpdateError("代码更新操作引用已变化，请重新检查。", "UPDATE_CHANGED")


def _pin_result(root: Path, repo: dict, result_tree: str, *, lock_repo=nullcontext) -> str:
    target = repo["target"]
    target_tree = git(root, "rev-parse", f"{target}^{{tree}}")
    if result_tree == target_tree:
        value = target
    else:
        value = git(root, "commit-tree", result_tree, "-p", target, data=b"Tolfane task merge result\n")
    with lock_repo():
        git(root, "update-ref", operation_ref(repo, "result"), value)
    return value


def _commit_exists(root: Path, oid: str) -> bool:
    return command(root, "rev-parse", "--verify", "--quiet", f"{oid}^{{commit}}", allowed=(0, 1)).returncode == 0


def compare(root: Path, repo: dict) -> bool:
    return git(root, "rev-parse", "HEAD") == repo["source_head"] and tree(root) == repo["source_tree"]


def _trial_merge(source: Path, target: str, task_commit: str):
    """Run merge-tree with system/global config, attributes and hooks disabled."""
    with tempfile.TemporaryDirectory(prefix="repo-update-merge-") as directory:
        root = Path(directory)
        empty_config = root / "empty-config"
        empty_config.write_bytes(b"")
        attributes = root / "attributes"
        attributes.write_bytes(b"")
        safe_env = {
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": str(empty_config),
            "GIT_ATTR_NOSYSTEM": "1",
        }
        drivers = command(
            source,
            "config",
            "--local",
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^merge\..*\.(driver|recursive)$",
            env=safe_env,
            allowed=(0, 1),
        )
        if drivers.returncode == 0 and drivers.stdout.strip():
            raise UpdateError(
                "仓库配置了未受信任的 Git 合并驱动，已拒绝对象库试合。",
                "UNSUPPORTED_REPOSITORY",
            )
        return command(
            source,
            "-c",
            "merge.default=text",
            "-c",
            f"core.attributesFile={attributes}",
            "merge-tree",
            "--write-tree",
            "-z",
            "--messages",
            target,
            task_commit,
            env=safe_env,
            allowed=(0, 1),
        )


def _unique_base(source: Path, target: str, task_commit: str, baseline: str) -> str:
    result = command(source, "merge-base", "--all", target, task_commit, allowed=(0, 1))
    bases = [line.strip() for line in result.stdout.decode().splitlines() if line.strip()]
    if not bases:
        raise UpdateError("远端与任务没有共同 Git 基线，请检查任务绑定的分支和仓库。", "NO_COMMON_BASE")
    if len(bases) != 1:
        raise UpdateError("远端与任务存在多个共同 Git 基线，历史已分叉或重写。", "AMBIGUOUS_BASE")
    if bases[0] != baseline:
        raise UpdateError("远端分支已被重写或与任务基线分叉，请重新检查更新。", "BASELINE_CHANGED")
    return bases[0]


def prepare(
    source: Path,
    destination: Path,
    *,
    url: str,
    branch: str,
    baseline: str,
    ref_type: str = "BRANCH",
    operation_id: str | None = None,
    repo: dict | None = None,
    lock_repo=nullcontext,
) -> dict:
    """Trial-merge source output and remote target purely in the object DB."""
    head = git(source, "rev-parse", "HEAD")
    source_tree = tree(source)
    before_tree = git(source, "rev-parse", f"{baseline}^{{tree}}")
    has_output = source_tree != before_tree
    # A synthetic child of the actual HEAD retains the full task history for
    # merge-base selection, including commits made by the Agent.
    task_commit = git(source, "commit-tree", source_tree, "-p", head, data=b"Tolfane task output\n")
    identity = {
        **(repo or {}),
        "operation_id": operation_id or (repo or {}).get("operation_id") or str(uuid4()),
    }
    try:
        target = fetch_target(source, url, branch, ref_type=ref_type, ref=operation_ref(identity, "remote"))
        from app.core.source_validation import validate_commit
        from app.domains.task.services.git_worktree_service import GitWorktreeError

        try:
            validate_commit(str(source), task_commit, guard_links=False)
            validate_commit(str(source), target, guard_links=False)
        except GitWorktreeError as exc:
            raise UpdateError(str(exc), "UNSUPPORTED_REPOSITORY") from exc
        base = _unique_base(source, target, task_commit, baseline)
        with lock_repo():
            git(
                source,
                "update-ref",
                "--stdin",
                data=(
                    f"update {operation_ref(identity, 'task')} {task_commit}\n"
                    f"update {operation_ref(identity, 'base')} {base}\n"
                    f"update {operation_ref(identity, 'remote')} {target}\n"
                ).encode(),
            )
        merged = _trial_merge(source, target, task_commit)
        if merged.returncode not in (0, 1):
            raise UpdateError("Git 对象库试合执行失败，原任务代码保持不变。", "OBJECT_MERGE_FAILED")
        result_tree, unresolved, messages = parse_merge_tree(merged.stdout)
        target_tree = git(source, "rev-parse", f"{target}^{{tree}}")
        absorbed = False
        if merged.returncode == 0:
            has_conflicts = bool(unresolved)
            if not has_conflicts:
                if result_tree == target_tree:
                    absorbed = bool(has_output)
                else:
                    _verify_boundary(source, base, target, task_commit, result_tree)
        else:
            # A directory/file or message-only conflict can have no stage rows.
            has_conflicts = True
        identity["target"] = target
        _pin_result(source, identity, result_tree, lock_repo=lock_repo)
        return {
            "object_candidate": True,
            "source_head": head,
            "source_tree": source_tree,
            "task_commit": task_commit,
            "target": target,
            "base": base,
            "baseline": baseline,
            "result_tree": result_tree,
            "has_output": has_output,
            "absorbed": absorbed,
            "has_conflicts": has_conflicts,
            "conflicts": unresolved,
            "conflict_messages": messages,
            "resolved": [],
            "mode": "OBJECT_MERGE",
        }
    except Exception:
        try:
            discard_operation(source, identity["operation_id"])
        except Exception:
            pass
        raise


def file_list(root: Path, repo: dict) -> list[dict]:
    sides = {
        "base": entries(root, repo["base"]),
        "task": entries(root, repo["task_commit"]),
        "remote": entries(root, repo["target"]),
        "result": entries(root, repo["result_tree"]),
    }
    known_conflicts = repo.get("conflicts") or {}
    resolved = set(repo.get("resolved") or [])
    paths = sorted(set().union(*(set(v) for v in sides.values()), set(known_conflicts)))
    result = []
    for path in paths:
        versions = {side: items.get(path) for side, items in sides.items()}
        for side, entry in known_conflicts.get(path, {}).items():
            versions[side] = entry
        was_conflict = path in known_conflicts
        if not was_conflict and all(value == versions["base"] for value in versions.values()):
            continue
        result.append(
            {
                "path": path,
                "conflict": was_conflict and path not in resolved,
                "was_conflict": was_conflict,
                "resolved": path in resolved,
                "versions": versions,
            }
        )
    return sorted(result, key=lambda file: (not file["conflict"], file["path"]))


def read_versions(root: Path, versions: dict[str, dict | None]) -> dict[str, dict]:
    """Read distinct review blobs in two bounded Git batches, including binary data."""
    oids = list(dict.fromkeys(entry["oid"] for entry in versions.values() if entry and entry["mode"] != "160000"))
    sizes = {}
    if oids:
        rows = command(
            root,
            "cat-file",
            "--batch-check=%(objectname) %(objecttype) %(objectsize)",
            data="".join(oid + "\n" for oid in oids).encode(),
        ).stdout.splitlines()
        if len(rows) != len(oids):
            raise UpdateError("Git 文件版本信息不完整。")
        for oid, row in zip(oids, rows, strict=True):
            fields = row.split()
            if len(fields) != 3 or fields[:2] != [oid.encode(), b"blob"]:
                raise UpdateError("Git 文件版本不可用。")
            sizes[oid] = int(fields[2])
    selected = [oid for oid in oids if sizes[oid] <= 2 * 1024 * 1024]
    blobs = {}
    if selected:
        raw = command(root, "cat-file", "--batch", data="".join(oid + "\n" for oid in selected).encode()).stdout
        offset = 0
        for oid in selected:
            end = raw.find(b"\n", offset)
            size = sizes[oid]
            if end < offset or raw[offset:end] != f"{oid} blob {size}".encode():
                raise UpdateError("Git 文件版本内容不完整。")
            offset = end + 1
            data = raw[offset : offset + size]
            if len(data) != size or raw[offset + size : offset + size + 1] != b"\n":
                raise UpdateError("Git 文件版本内容不完整。")
            blobs[oid] = data
            offset += size + 1
        if offset != len(raw):
            raise UpdateError("Git 文件版本内容无效。")
    result = {}
    for side, entry in versions.items():
        value = {"exists": entry is not None, "text": "", "binary": False, "mode": entry["mode"] if entry else None}
        if entry:
            if entry["mode"] == "160000":
                value.update(text=entry["oid"], binary=True)
            elif entry["oid"] not in blobs:
                value["binary"] = True
            else:
                data = blobs[entry["oid"]]
                try:
                    text = data.decode("utf-8")
                    value.update(text=text if b"\0" not in data else "", binary=b"\0" in data)
                except UnicodeDecodeError:
                    value["binary"] = True
        result[side] = value
    return result


def unresolved(repo: dict) -> bool:
    if not repo.get("has_conflicts"):
        return False
    known_conflicts = repo.get("conflicts") or {}
    if not known_conflicts:
        # Exit code 1 without per-stage rows (for example directory/file
        # conflicts) must remain blocking until explicitly handled.
        return True
    resolved = set(repo.get("resolved") or [])
    return any(path not in resolved for path in known_conflicts)


def resolve(root: Path, repo: dict, path: str, choice: str, text: str | None):
    _validate_relative(path)
    known = next((f for f in file_list(root, repo) if f["path"] == path), None)
    if not known or not known["was_conflict"]:
        raise UpdateError("文件不在冲突清单中，请刷新后重试。")
    three_ways = {side: known["versions"].get(side) for side in ("base", "task", "remote")}
    entry = None
    if choice == "edit":
        if (
            text is None
            or any(v and v["mode"] in {"120000", "160000"} for v in three_ways.values())
            or any(v["binary"] for v in read_versions(root, three_ways).values())
        ):
            raise UpdateError("此文件只能选择完整版本，不能编辑文本。")
        if re.search(r"^<<<<<<< .+", text, re.MULTILINE) and re.search(r"^>>>>>>> .+", text, re.MULTILINE):
            raise UpdateError("请先处理合并结果中的 Git 冲突标记，再确认此文件。")
        oid = git(root, "hash-object", "-w", "--stdin", data=text.encode())
        entry = {
            "mode": (three_ways["task"] or three_ways["remote"] or {}).get("mode", "100644"),
            "oid": oid,
        }
    elif choice == "delete":
        entry = None
    elif choice in {"task", "base", "remote"}:
        entry = known["versions"].get(choice)
    else:
        raise UpdateError("无效的冲突解决方式。")
    if entry is not None and entry["mode"] not in {"100644", "100755", "120000"}:
        raise UpdateError("此文件版本类型不支持应用到任务代码。", "UNSUPPORTED_REPOSITORY")
    with tempfile.TemporaryDirectory(prefix="repo-update-resolve-") as directory:
        env = {"GIT_INDEX_FILE": str(Path(directory) / "index")}
        git(root, "read-tree", repo["result_tree"], env=env)
        git(root, "update-index", "--force-remove", "--", path, env=env)
        if entry is not None:
            git(
                root,
                "update-index",
                "--add",
                "--cacheinfo",
                entry["mode"],
                entry["oid"],
                path,
                env=env,
            )
        result_tree = git(root, "write-tree", env=env)
    repo["result_tree"] = result_tree
    resolved = list(repo.get("resolved") or [])
    if path not in resolved:
        resolved.append(path)
    repo["resolved"] = resolved
    repo["has_conflicts"] = unresolved(repo)
    _pin_result(root, repo, result_tree)
    return repo


def finish_candidate(root: Path, repo: dict, *, lock_repo=nullcontext) -> str:
    if unresolved(repo):
        raise UpdateError("请先处理全部仓库的冲突。", "CONFLICTS_REMAIN")
    _verify_operation_refs(root, repo)
    result_tree = repo.get("result_tree")
    if not result_tree:
        raise UpdateError("更新预演缺少合并结果树。", "UPDATE_STORAGE_MISSING")
    if command(root, "cat-file", "-t", result_tree, allowed=(0, 1)).stdout.strip() != b"tree":
        raise UpdateError("更新预演的合并结果树不存在。", "UPDATE_STORAGE_MISSING")
    target = repo["target"]
    target_tree = git(root, "rev-parse", f"{target}^{{tree}}")
    # Fully absorbed output already matches target exactly: advance the
    # baseline without creating an empty commit object.
    commit = (
        target
        if result_tree == target_tree
        else git(root, "commit-tree", result_tree, "-p", target, data=b"Tolfane reviewed candidate\n")
    )
    with lock_repo():
        git(root, "update-ref", operation_ref(repo, "result"), commit)
    return commit


def install(source: Path, staging: Path, repo: dict, candidate: str, *, lock_repo=nullcontext):
    # Preflight verified the complete input tree before any repo is changed.
    # A checkpoint covers compensation; hidden refs retain committed history.
    _verify_operation_refs(source, repo)
    ref = operation_ref(repo, "result")
    result = command(source, "rev-parse", "--verify", "--quiet", ref, allowed=(0, 1))
    staged = staging is not None and (Path(staging) / ".git").exists()
    if not _commit_exists(source, candidate) or result.returncode or result.stdout.decode().strip() != candidate:
        if not staged:
            if not _commit_exists(source, candidate):
                raise UpdateError("候选合并提交不在源仓库中。", "UPDATE_STORAGE_MISSING")
            raise UpdateError("候选合并结果已变化，请重新检查更新。", "UPDATE_CHANGED")
        git(source, "fetch", "--no-tags", "--no-recurse-submodules", "--", str(staging), f"+{ref}:{ref}")
        if not _commit_exists(source, candidate):
            raise UpdateError("候选合并提交无法从适配目录读取。", "UPDATE_STORAGE_MISSING")
        result = command(source, "rev-parse", "--verify", "--quiet", ref, allowed=(0, 1))
    if result.returncode or result.stdout.decode().strip() != candidate:
        raise UpdateError("候选合并结果已变化，请重新检查更新。", "UPDATE_CHANGED")
    from app.core.source_validation import validate_commit
    from app.domains.task.services.git_worktree_service import GitWorktreeError

    try:
        validate_commit(str(source), candidate, guard_links=True)
    except GitWorktreeError as exc:
        raise UpdateError(str(exc), "UNSUPPORTED_REPOSITORY") from exc
    if not compare(source, repo):
        raise UpdateError("任务代码在预览后发生变化，请重新检查远端更新。", "SOURCE_CHANGED")
    _verify_operation_refs(source, repo)
    probe_ref = f"{operation_ref(repo, 'remote')}-check-{uuid4().hex[:8]}"
    try:
        observed = fetch_target(
            source,
            repo["url"],
            repo["branch"],
            ref_type=repo.get("ref_type") or "BRANCH",
            ref=probe_ref,
        )
    finally:
        command(source, "update-ref", "-d", probe_ref, allowed=(0, 1))
    if observed != repo["target"]:
        raise UpdateError("远端分支在预览后再次推进，请重新检查更新。", "TARGET_CHANGED")
    with lock_repo():
        git(
            source,
            "update-ref",
            "--stdin",
            data=(
                f"update refs/workspace/updates/{candidate}/before {repo['source_head']}\n"
                f"update refs/workspace/updates/{candidate}/result {candidate}\n"
                f"update {operation_ref(repo, 'result')} {candidate}\n"
            ).encode(),
        )
    git(source, "read-tree", "--reset", "-u", candidate)
    with lock_repo():
        git(source, "update-ref", "HEAD", repo["target"], repo["source_head"])
    git(source, "read-tree", repo["target"])


def discard_operation(root: Path, operation_id: str) -> None:
    try:
        operation = str(UUID(str(operation_id)))
    except ValueError as exc:
        raise UpdateError("无效的代码更新记录") from exc
    prefix = f"refs/workspace/ops/{operation}/"
    listed = command(root, "for-each-ref", "--format=%(refname)", prefix, allowed=(0, 1))
    refs = [line for line in listed.stdout.decode("utf-8", "surrogateescape").splitlines() if line]
    if not refs:
        return
    git(root, "update-ref", "--stdin", data="".join(f"delete {ref}\n" for ref in refs).encode())

"""Object-library update operations and on-demand adaptation checkouts."""

from contextlib import nullcontext
from pathlib import Path

from . import git
from .git import UpdateError


def file_detail(root: Path, repo: dict, path: str) -> dict:
    file = next((item for item in git.file_list(root, repo) if item["path"] == path), None)
    if not file:
        raise UpdateError("文件不在本次变更中。")
    return {**file, "versions": git.read_versions(root, file["versions"])}


def _is_adaptation_checkout(original: Path, root: Path | None) -> bool:
    if root is None:
        return False
    try:
        candidate = Path(root).resolve()
        source = Path(original).resolve()
    except OSError:
        return False
    return candidate != source and (candidate / ".git").exists()


def _check_adaptation_result(candidate: Path, repo: dict) -> None:
    if git.git(candidate, "rev-parse", git.operation_ref(repo, "task")) != repo["task_commit"]:
        raise UpdateError("适配过程修改了原成果引用，请重新检查。")
    if git.git(candidate, "rev-parse", git.operation_ref(repo, "base")) != repo["base"]:
        raise UpdateError("适配过程修改了共同基线引用，请重新检查。")
    if git.git(candidate, "rev-parse", git.operation_ref(repo, "remote")) != repo["target"]:
        raise UpdateError("适配过程修改了目标分支引用，请重新检查。")
    if git.conflicts(candidate):
        raise UpdateError("Agent 适配仍有未解决的 Git 冲突。")
    git.git(candidate, "add", "-A", "--", ".")
    checked = git.command(
        candidate,
        "-c",
        "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab",
        "diff",
        "--cached",
        "--check",
        repo["target"],
        allowed=(0, 2),
    )
    if checked.returncode:
        raise UpdateError("Agent 适配结果仍有冲突标记，未应用到任务代码。", "CONFLICTS_REMAIN")


def finish(original: Path, root: Path, repo: dict, *, lock_repo=nullcontext) -> str:
    adapted = repo.get("mode") == "ADAPTED" or _is_adaptation_checkout(original, root)
    if adapted:
        _check_adaptation_result(root, repo)
        result_tree = git.git(root, "write-tree")
        target = repo["target"]
        target_tree = git.git(root, "rev-parse", f"{target}^{{tree}}")
        candidate = (
            target
            if result_tree == target_tree
            else git.git(root, "commit-tree", result_tree, "-p", target, data=b"Tolfane reviewed candidate\n")
        )
        with lock_repo():
            git.git(root, "update-ref", git.operation_ref(repo, "result"), candidate)
        object_root = root
    else:
        candidate = git.finish_candidate(original, repo, lock_repo=lock_repo)
        object_root = original
    before = git.entries(object_root, repo["task_commit"])
    after = git.entries(object_root, candidate)
    for path in after.keys() - before.keys():
        destination = git.safe_file(original, path)
        obstructed = any(
            p.is_file() or p.is_symlink() for p in destination.parents if p != original and p.is_relative_to(original)
        )
        if destination.exists() or destination.is_symlink() or obstructed:
            raise UpdateError(f"远端新增文件与任务目录中的未纳管文件重名：{repo['name']}/{path}")
    return candidate


def create_adaptation(
    source: Path,
    destination: Path,
    repo: dict,
    *,
    operation_id: str | None = None,
) -> None:
    identity = {**repo, "operation_id": operation_id or repo.get("operation_id")}
    if not identity.get("operation_id"):
        raise UpdateError("缺少代码更新操作标识。", "UPDATE_CHANGED")
    for name, field in (("task", "task_commit"), ("base", "base"), ("remote", "target")):
        ref = git.operation_ref(identity, name)
        observed = git.git(source, "rev-parse", "--verify", ref + "^{commit}")
        if observed != identity[field]:
            raise UpdateError("代码更新操作引用已变化，请重新检查。", "UPDATE_CHANGED")
    destination.parent.mkdir(parents=True, exist_ok=True)
    git.git(
        source,
        "clone",
        "-c",
        "core.longpaths=true",
        "--no-hardlinks",
        "--no-checkout",
        "--",
        str(source),
        str(destination),
    )
    git.git(destination, "config", "core.longpaths", "true")
    refs = []
    for name in ("task", "base", "remote"):
        ref = git.operation_ref(identity, name)
        refs.append(f"+{ref}:{ref}")
    git.git(
        destination,
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--",
        str(source),
        *refs,
    )
    git.git(destination, "checkout", "--detach", identity["target"])


def validate_adaptation(candidate: Path, repo: dict) -> None:
    _check_adaptation_result(candidate, repo)


def execute(action: str, original: Path, root: Path, repo: dict, options: dict, *, lock_repo=nullcontext):
    identity = {**repo, "operation_id": repo.get("operation_id") or options.get("operation_id")}
    if action == "prepare":
        return git.prepare(
            original,
            root,
            url=identity["url"],
            branch=identity["branch"],
            baseline=identity["baseline"],
            ref_type=identity.get("ref_type") or "BRANCH",
            operation_id=identity["operation_id"],
            repo=identity,
            lock_repo=lock_repo,
        )
    if action == "compare":
        return git.compare(original, identity)
    if action == "list":
        return git.file_list(original, identity)
    if action == "detail":
        return file_detail(original, identity, options["path"])
    if action == "resolve":
        git.resolve(original, identity, options["path"], options["choice"], options.get("text"))
        return identity
    if action == "conflicts":
        return git.unresolved(identity)
    if action == "finish":
        return finish(original, root, identity, lock_repo=lock_repo)
    if action == "install":
        git.install(original, root, identity, identity["candidate"], lock_repo=lock_repo)
        return None
    if action == "discard":
        git.discard_operation(original, options.get("operation_id") or identity.get("operation_id"))
        return None
    raise UpdateError("无效的代码更新操作。")

"""Disposable Git index and object database. Never move a user's HEAD or refs."""

import re
import time
from pathlib import Path

from app.core.subprocess_runner import ProcessTimeoutError, run_git

from ..repository import allowed_url, git
from . import trees


class Budget(Exception):
    pass


def _run(root, args, deadline, data=None, env=None, allowed=(0,)):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise Budget
    try:
        result = run_git(
            list(args),
            cwd=str(root),
            input_data=data,
            env_extra=env,
            decode_text=False,
            timeout_seconds=max(0.1, min(remaining, 10)),
        )
    except ProcessTimeoutError as exc:
        raise Budget from exc
    if result.returncode not in allowed:
        raise ValueError("Cannot prove Git delivery")
    return result


def remote(layout, repo, deadline):
    url = allowed_url(layout, repo["repo_url"])
    ref = "refs/heads/" + repo["branch_name"]
    _run(layout.root, ["check-ref-format", ref], deadline)
    out = _run(layout.root, ["ls-remote", "--exit-code", "--refs", "--", url, ref], deadline).stdout
    sha, actual = out.decode().strip().split("\t")
    if actual != ref or not re.fullmatch("[0-9a-f]{40}(?:[0-9a-f]{24})?", sha):
        raise ValueError("Unknown target")
    return sha


class Trial:
    def __init__(self, folder, layout, owner, repo, target, deadline):
        self.folder = folder
        self.deadline = deadline
        self.base = repo["base_commit_sha"]
        self.target = target
        self.prefix = Path(repo["rel_path"])
        source = layout.task(owner["id"]) / self.prefix
        objects = git(source, "rev-parse", "--path-format=absolute", "--git-path", "objects")
        self.env = {
            "GIT_ALTERNATE_OBJECT_DIRECTORIES": objects,
            "GIT_AUTHOR_NAME": "Delivery",
            "GIT_AUTHOR_EMAIL": "delivery@example.invalid",
            "GIT_COMMITTER_NAME": "Delivery",
            "GIT_COMMITTER_EMAIL": "delivery@example.invalid",
            "GIT_INDEX_FILE": str(folder / "trial.index"),
        }
        _run(
            folder, ["init", "-q", "--bare", "--object-format=" + ("sha1" if len(target) == 40 else "sha256")], deadline
        )
        if target != self.base:
            self.run("fetch", "--no-tags", "--no-write-fetch-head", "--", allowed_url(layout, repo["repo_url"]), target)
            self.run("merge-base", "--is-ancestor", self.base, target)
        self.cache = {}
        self.rev(target)

    def run(self, *args, data=None, allowed=(0,)):
        return _run(self.folder, args, self.deadline, data, self.env, allowed)

    def text(self, *args, data=None):
        return self.run(*args, data=data).stdout.decode().strip()

    def rev(self, commit):
        return self.text("rev-parse", "--verify", commit + "^{tree}")

    def paths(self, old, new):
        names = self.run("diff", "--name-only", "--no-renames", "-z", old, new).stdout
        return {(self.prefix / n.decode()).as_posix() for n in names.split(b"\0") if n}

    def blob(self, rev, key):
        relative = Path(trees.check_name(key)).relative_to(self.prefix).as_posix()
        raw = self.run("--literal-pathspecs", "ls-tree", "-z", rev, "--", relative).stdout
        if not raw:
            return None
        header, name = raw.rstrip(b"\0").split(b"\t", 1)
        mode, kind, oid = header.split()
        if name.decode() != relative or mode not in (b"100644", b"100755") or kind != b"blob":
            raise ValueError("Non-regular Git change")
        if int(self.text("cat-file", "-s", oid.decode())) > 8_388_608:
            raise Budget
        return self.run("cat-file", "blob", oid.decode()).stdout, mode == b"100755"

    def tree(self, start, values):
        if not values:
            return self.rev(start)
        self.run("read-tree", start)
        entries = bytearray()
        for name, value in sorted(values.items()):
            path = Path(trees.check_name(name)).relative_to(self.prefix).as_posix().encode()
            oid, mode = "0" * len(self.base), "0"
            if value is not None:
                body, executable = value
                oid = self.text("hash-object", "-w", "--stdin", data=body)
                mode = "100755" if executable else "100644"
            entries.extend(f"{mode} {oid}\t".encode() + path + b"\0")
        self.run("update-index", "-z", "--index-info", data=bytes(entries))
        return self.text("write-tree")

    def commit(self, tree, *parents):
        return self.text("commit-tree", tree, *(s for p in parents for s in ("-p", p)), data=b"trial\n")

    def merge(self, left, right):
        pair = left, right
        if pair not in self.cache:
            result = self.run("merge-tree", "--write-tree", "--name-only", "-z", left, right, allowed=(0, 1))
            fields = result.stdout.split(b"\0")
            conflicts = []
            for name in fields[1:]:
                if not name:
                    break
                conflicts.append(name.decode())
            self.cache[pair] = (None, conflicts) if result.returncode else (fields[0].decode(), [])
        return self.cache[pair]

    def transplant(self, values):
        """Only accept the same content in both merge directions for unowned upstream edits."""
        proposed = self.commit(self.tree(self.base, values), self.base)
        tree, files = self.merge(self.target, proposed)
        if not tree or self.merge(proposed, self.target)[0] != tree:
            from .compose import Conflict

            raise Conflict("Remote edit overlaps " + ", ".join(files[:5]))
        return {key: self.blob(tree, key) for key in values}

    def patch(self, tree):
        patch = self.run(
            "diff", "--binary", "--full-index", "--no-renames", "--no-ext-diff", "--no-textconv", self.target, tree
        ).stdout
        if len(patch) > 4_194_304:
            raise Budget
        self.run("read-tree", self.target)
        self.run("apply", "--cached", "--whitespace=nowarn", "-", data=patch)
        if self.text("write-tree") != tree:
            raise ValueError("Patch verification failed")
        return patch

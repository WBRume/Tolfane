"""Verify sealed patches and shared-file composition without executing project code."""

import os
import subprocess
import tempfile
import time
from pathlib import Path

from ..layout import read_json, write_json
from . import compose, languages, trees

POLICY = "merge-integrity-1"


def replay(base, own, paths, temp):
    """Use a sparse Git diff, including additions, deletions and executable bits."""
    for folder in ("a", "b", "check"):
        (temp / folder).mkdir()
    for key in paths:
        before = trees.value(base, key)
        if before:
            for folder in ("a", "check"):
                trees.replace(temp / folder, key, before)
        after = trees.value(own, key)
        if after:
            trees.replace(temp / "b", key, after)

    def git(*args, data=None):
        return subprocess.run(
            ["git", "-c", "core.autocrlf=false", *args],
            input=data,
            cwd=temp,
            capture_output=True,
            timeout=15,
            env={
                "PATH": os.environ["PATH"],
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_CEILING_DIRECTORIES": str(temp.parent),
            },
        )

    patch = git("diff", "--no-index", "--binary", "--no-ext-diff", "--no-textconv", "--no-renames", "a", "b")
    if patch.returncode != 1 or not patch.stdout:
        return False
    applied = git("apply", "--no-index", "--whitespace=nowarn", "-p2", "--directory=check", "-", data=patch.stdout)
    return applied.returncode == 0 and trees.files(temp / "check") == trees.files(temp / "b")


class Superseded(Exception):
    """The active member vector changed. Only a fresh plan can publish evidence."""


def independent(root, member, paths, fresh):
    if not fresh():
        raise Superseded
    store = root / member["id"]
    # Only this immutable pair determines replay. Peer revisions still invalidate composition.
    key = trees.digest([POLICY, member["base"], member["head"]])
    cache = store / "records" / ("replay-" + key + ".json")
    if cached := read_json(cache):
        return cached
    base, _ = trees.version(store, member["base"])
    own, _ = trees.version(store, member["head"])
    started = time.monotonic()
    with tempfile.TemporaryDirectory(dir=store) as tmp:
        passed = replay(base, own, paths, Path(tmp))
    if not fresh():
        raise Superseded
    result = {
        "label": "replay",
        "status": "passed" if passed else "failed",
        "count": len(paths),
        "elapsed_ms": round((time.monotonic() - started) * 1000),
    }
    if passed:
        write_json(cache, result)
    return result


def changed(root, member):
    store = root / member["id"]
    _, old = trees.version(store, member["base"])
    _, head = trees.version(store, member["head"])
    return trees.changes(old, head)


def evaluate(root, owner, members, *, fresh=lambda: True):
    runs = []
    touched = changed(root, owner)
    visible = [name for name in touched if name not in owner["private"]]
    peers = [m for m in members if m["id"] != owner["id"] and changed(root, m)]
    result = {
        "runs": runs,
        "paths": visible[:40],
        "independent": "unchanged",
    }
    if not touched:
        # A peer's work does not make an empty task independently deliverable.
        return dict(result, status="unfinished" if peers else "verified")
    check = independent(root, owner, touched, fresh)
    runs.append(check)
    result["independent"] = check["status"]
    if check["status"] != "passed":
        return dict(result, status="independent_failed")
    if not fresh():
        raise Superseded
    try:
        # Prove shared files against their actual authors, including reverse order.
        # Unrelated peer files must not veto an independent task.
        relevant = set(visible)
        layers = compose.layers(root, [owner, *peers], owner, prove=relevant, only=relevant)
        shared = [key for key in visible if key in layers and len(layers[key].owners) > 1]
        if shared:
            for key in shared:
                value = layers[key].value
                if value and languages.supported(key):
                    languages.validate(key, value[0])
            runs.append({"label": "composition", "status": "passed", "count": len(shared)})
    except (compose.Conflict, SyntaxError, UnicodeError) as exc:
        runs.append({"label": "composition", "status": "failed", "count": len(visible)})
        return dict(result, status="overlap" if isinstance(exc, compose.Conflict) else "syntax")
    return dict(result, status="verified")

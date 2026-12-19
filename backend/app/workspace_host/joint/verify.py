"""Run immutable suites on independent, joint and leave-one-out candidate trees."""

import re
import shlex
import tempfile
from pathlib import Path

from ..reflink import clone_tree
from . import checks as constraints
from . import compose, probe, sandbox, trees


def changed(root, member):
    store = root / member["id"]
    _, old = trees.version(store, member["base"])
    _, head = trees.version(store, member["head"])
    return trees.changes(old, head)


def checks(tree, scope):
    directory = tree / scope
    tests = sorted(
        path.relative_to(directory).as_posix()
        for path in directory.rglob("test*.py")
        if path.name.startswith("test_") or path.name == "tests.py"
    )
    if not tests:
        return {"status": "unknown", "count": 0}
    # No shell fragment comes from the model. Tests run without host secrets, network or shared writable paths.
    names = shlex.join(tests)
    code, output, _ = sandbox.run(tree, "python3 -B -m unittest -v " + names, cwd=scope, timeout=25)
    counts = re.findall(r"^Ran (\d+) tests? in ", output, re.M)
    count = int(counts[-1]) if counts else 0
    status = "failed" if code else "passed" if count else "unknown"
    if "skipped=" in output or "expected failures=" in output:
        status = "unknown" if not code else "failed"
    facts = re.findall(r"^AssertionError: (-?\d{1,12}(?:\.\d{1,8})?) != (-?\d{1,12}(?:\.\d{1,8})?)$", output, re.M)
    return {"status": status, "count": count, "differences": [list(pair) for pair in facts[:3]]}


def _record(runs, label, candidate, scope):
    result = checks(candidate, scope)
    runs.append(dict(label=label, tree=trees.digest(trees.files(candidate)), **result))
    return result


def _unchanged(base, own, paths):
    for name in paths:
        if not name.endswith(".py") or not (base / name).is_file() or not (own / name).is_file():
            return False
        if not constraints.non_behavior((base / name).read_bytes(), (own / name).read_bytes()):
            return False
        if (base / name).stat().st_mode != (own / name).stat().st_mode:
            return False
    return True


def evaluate(root, owner, members):
    runs = []
    touched = changed(root, owner)
    base, _ = trees.version(root / owner["id"], owner["base"])
    own, _ = trees.version(root / owner["id"], owner["head"])
    result = {"status": "unknown", "runs": runs, "paths": touched[:40], "affected": [], "independent": "unknown"}
    if not touched:
        # A requirement may already be satisfied by a peer in the live view.
        # Their implementation cannot stand in for this task's delivery.
        peers = [m["id"] for m in members if m["id"] != owner["id"] and changed(root, m)]
        return dict(result, status="unfinished" if peers else "verified", affected=peers, independent="unchanged")
    try:
        with tempfile.TemporaryDirectory(dir=root / owner["id"]) as temp:
            tmp = Path(temp)
            for name in touched:
                if name.endswith(".py") and (own / name).is_file():
                    compile((own / name).read_bytes(), name, "exec")
            peers = [m for m in members if m["id"] != owner["id"] and changed(root, m)]
            paths = set(touched)
            active = [owner, *peers]
            result["affected"] = [m["id"] for m in peers]
            if not constraints.protected(root / owner["id"], owner):
                return dict(result, status="weakened")
            same = _unchanged(base, own, touched)
            trusted = True
            for index, repo in enumerate(owner["repositories"]):
                scope = repo["rel_path"]
                if not any(Path(p).is_relative_to(scope) for p in paths):
                    continue
                original = _record(runs, "base", base, scope)
                independent = _record(runs, "owner", own, scope)
                if independent["status"] == "failed":
                    return dict(result, status="independent_failed", independent="failed")
                frozen = tmp / f"frozen-{index}"
                clone_tree(own, frozen)
                compose.freeze_tests(base, frozen)
                protected = _record(runs, "frozen", frozen, scope)
                if (
                    original["status"] == "failed"
                    or protected["status"] == "failed"
                    or original["count"] > min(protected["count"], independent["count"])
                ):
                    return dict(result, status="regression", independent="failed")
                trusted &= all(x["status"] == "passed" for x in (original, independent, protected))
                if not peers:
                    probe.compare(runs, scope, touched, base, own)
                    continue
                forward = tmp / f"joint-{index}"
                reverse = tmp / f"reverse-{index}"
                compose.build(root, active, owner, forward)
                compose.build(root, list(reversed(active)), owner, reverse)
                if trees.files(forward) != trees.files(reverse):
                    return dict(result, status="order_conflict")
                _record(runs, "reverse", reverse, scope)
                _record(runs, "joint", forward, scope)
                for n, member in enumerate(active):
                    without = tmp / f"without-{index}-{n}"
                    compose.build(root, [m for m in active if m != member], owner, without)
                    _record(runs, "without-" + str(n), without, scope)
                    fixed = tmp / f"protected-{index}-{n}"
                    clone_tree(forward, fixed)
                    compose.freeze_tests(without, fixed)
                    _record(runs, "protected-" + str(n), fixed, scope)
                if any(r["status"] == "failed" for r in runs):
                    return dict(result, status="semantic_conflict", independent=independent["status"])
                probe.compare(runs, scope, touched, base, own, forward)
            trusted &= all(r["status"] in {"passed", "equal"} for r in runs)
            result["independent"] = "passed" if trusted else "unknown"
            # Passing a finite suite does not certify an unknown behavior change.
            result["status"] = "verified" if trusted and same else "review"
    except compose.Conflict:
        result["status"] = "overlap"
    except SyntaxError:
        result["status"] = "syntax"
    return result

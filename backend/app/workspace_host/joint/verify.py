"""Run immutable suites on independent, joint and leave-one-out candidate trees."""

import re
import shlex
import tempfile
from pathlib import Path

from ..reflink import clone_tree
from . import behavior, compose, languages, probe, sandbox, trees
from . import checks as constraints


def changed(root, member):
    store = root / member["id"]
    _, old = trees.version(store, member["base"])
    _, head = trees.version(store, member["head"])
    return trees.changes(old, head)


def checks(tree, scope, *, anchor=None, timeout=25):
    directory = tree / scope
    tests = sorted(
        path.relative_to(directory).as_posix()
        for path in directory.rglob("test*.py")
        if path.name.startswith("test_") or path.name == "tests.py"
    )
    if anchor:
        tests = sorted(
            set(tests)
            | {
                p.relative_to(anchor / scope).as_posix()
                for p in (anchor / scope).rglob("test*.py")
                if p.name.startswith("test_") or p.name == "tests.py"
            }
        )
    if not tests:
        return {"status": "unknown", "count": 0}
    # No shell fragment comes from the model. Tests run without host secrets, network or shared writable paths.
    names = shlex.join(tests)
    code, output, _ = sandbox.run(tree, "python3 -B -m unittest -v " + names, cwd=scope, timeout=timeout, anchor=anchor)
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


def _structural(root, owner, members, result, verification):
    """Run independent and cross-task contracts without changing any author tree."""
    runs = result["runs"]
    active = [owner, *[m for m in members if m["id"] != owner["id"] and changed(root, m)]]
    result["affected"] = [m["id"] for m in active[1:]]
    reference = None
    failures = set()
    groups = [("owner", [owner]), ("joint", active), ("reverse", list(reversed(active)))]
    if 1 < len(active) <= 6:
        groups.extend(("without-" + str(i), [m for m in active if m != item]) for i, item in enumerate(active))
    for label, group in groups:
        if not verification.fresh():
            raise behavior.Superseded
        layers = compose.layers(root, group, owner)
        current = {k: layer.value for k, layer in layers.items()}
        count = 0
        for key, value in current.items():
            if value and languages.supported(key):
                languages.validate(key, value[0])
                count += 1
        if label == "joint":
            reference = current
        if label == "reverse" and current != reference:
            return dict(result, status="order_conflict")
        runs.append({"label": label, "status": "syntax_checked" if count else "unknown", "count": count})
        if label == "reverse" or label == "joint" and len(active) == 1:
            continue
        performed = verification.execute(label, current, compile_sources=label in {"owner", "joint"})
        runs.extend(performed)
        if any(run["status"] == "failed" for run in performed):
            failures.add(label)
        if label == "owner":
            if label in failures:
                return dict(result, status="independent_failed", independent="failed")
            if any(r["label"] == "owner_tests" for r in performed) and all(r["status"] == "passed" for r in performed):
                result["independent"] = "passed"
    if failures:
        return dict(result, status="semantic_conflict")
    return dict(result, status="review")


def evaluate(root, owner, members, *, fresh=lambda: True):
    runs = []
    touched = changed(root, owner)
    base, _ = trees.version(root / owner["id"], owner["base"])
    own, _ = trees.version(root / owner["id"], owner["head"])
    visible = [name for name in touched if name not in owner["private"]]
    result = {"status": "unknown", "runs": runs, "paths": visible[:40], "affected": [], "independent": "unknown"}
    try:
        if not constraints.protected(root / owner["id"], owner):
            return dict(result, status="weakened")
    except (SyntaxError, UnicodeError):
        return dict(result, status="syntax")
    if not touched:
        # A requirement may already be satisfied by a peer in the live view.
        # Their implementation cannot stand in for this task's delivery.
        peers = [m["id"] for m in members if m["id"] != owner["id"] and changed(root, m)]
        return dict(result, status="unfinished" if peers else "verified", affected=peers, independent="unchanged")
    try:
        for name in touched:
            if compose.is_test(name) and not name.endswith(".py") and (base / name).exists():
                return dict(result, status="weakened")
            if (own / name).is_file() and languages.grammar(name):
                languages.validate(name, (own / name).read_bytes())
        has_python = any(name.endswith(".py") for name in touched)
        verification = behavior.Verification(root, owner, fresh)
        replay = verification.independent(own, touched)
        runs.append(dict(label="replay", **replay))
        if replay["status"] != "passed":
            return dict(result, status="independent_failed", independent="failed")
        if has_python and _overlay_possible(root, members):
            return _overlay_python(root, owner, members, result, verification, touched)
        if not has_python or any(languages.grammar(name) for name in touched):
            structure = _structural(root, owner, members, result, verification)
            if not has_python or structure["status"] != "review":
                return structure
        return _python(root, owner, members, touched, base, own, result)
    except compose.Conflict:
        result["status"] = "overlap"
    except (SyntaxError, UnicodeError):
        result["status"] = "syntax"
    return result


def _overlay_possible(root, members):
    # A stable suite can run on the sealed lower layer. Modified tests still
    # require freezing and deletions must never reappear through the lower.
    for member in members:
        store = root / member["id"]
        _, old = trees.version(store, member["base"])
        _, head = trees.version(store, member["head"])
        if old.keys() - head.keys() or any(compose.is_test(p) for p in trees.changes(old, head)):
            return False
    return True


def _overlay_python(root, owner, members, result, verification, touched):
    """Compare both orders and all subsets as immutable deltas. Keep real execution probes."""
    result = _structural(root, owner, members, result, verification)
    if result["status"] != "review":
        return result
    with tempfile.TemporaryDirectory(dir=root / owner["id"]) as temp:
        own, combined = Path(temp) / "own", Path(temp) / "joint"
        for directory, group in [(own, [owner]), (combined, members)]:
            directory.mkdir()
            for name, layer in compose.layers(root, group, owner).items():
                trees.replace(directory, name, layer.value)
        for repo in owner["repositories"]:
            if not verification.fresh():
                raise behavior.Superseded
            scope = repo["rel_path"]
            if not any(Path(p).is_relative_to(scope) for p in touched):
                continue
            empty = Path(temp) / "base"
            empty.mkdir(exist_ok=True)
            groups = [("base", empty), ("owner", own), ("joint", combined)]
            if 1 < len(members) <= 6:
                for n, omitted in enumerate(members):
                    other = Path(temp) / f"without-{n}"
                    other.mkdir(exist_ok=True)
                    for name, layer in compose.layers(root, [m for m in members if m != omitted], owner).items():
                        trees.replace(other, name, layer.value)
                    groups.append((f"without-{n}", other))
            for label, directory in groups:
                if not verification.fresh():
                    raise behavior.Superseded
                run = checks(directory, scope, anchor=verification.base)
                if run["count"] or run["status"] == "failed":
                    result["runs"].append(dict(label=label, **run))
                if run["status"] == "failed":
                    status = {"base": "regression", "owner": "independent_failed"}.get(label, "semantic_conflict")
                    return dict(result, status=status)
                if label == "owner":
                    result["independent"] = run["status"]
            probe.compare(result["runs"], scope, touched, verification.base, own, combined, overlay=True)
    return result


def _python(root, owner, members, touched, base, own, result):
    runs = result["runs"]
    with tempfile.TemporaryDirectory(dir=root / owner["id"]) as temp:
        tmp = Path(temp)
        trees.materialize(own, tmp / "own")
        own = tmp / "own"
        for name in touched:
            if name.endswith(".py") and (own / name).is_file():
                compile((own / name).read_bytes(), name, "exec")
        peers = [m for m in members if m["id"] != owner["id"] and changed(root, m)]
        paths = set(touched)
        active = [owner, *peers]
        result["affected"] = [m["id"] for m in peers]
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
    return result

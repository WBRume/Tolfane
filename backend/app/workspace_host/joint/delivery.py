"""PR plans are derived from sealed heads and a live, pinned branch tip."""

import base64
import logging
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from itertools import combinations, permutations
from pathlib import Path
from threading import Lock

from ..layout import read_json, write_json
from ..reflink import clone_tree
from ..repository import git_bytes
from . import behavior, compose, languages, ownership, trees, verify
from .git_trial import Budget, Trial, remote

_pool = ThreadPoolExecutor(max_workers=2, thread_name_prefix="pr-check")
_pending = {}
_lock = Lock()
SECONDS = 25
POLICY = "pr-5"


def _checkout_only(source, path, before, after):
    """Ignore a checkout conversion only if Git would store the identical blob."""
    if not before or not after or before[1] != after[1] or b"\r\n" not in after[0]:
        return False
    if after[0].replace(b"\r\n", b"\n") != before[0]:
        return False
    return git_bytes(source, "hash-object", "--path=" + path, "--stdin", data=after[0]) == git_bytes(
        source, "hash-object", "--no-filters", "--stdin", data=before[0]
    )


def _edits(node, owner, members, repo):
    result = {}
    for member in members:
        mapping = next((r for r in member["repositories"] if compose.identity(r) == compose.identity(repo)), None)
        if not mapping:
            continue
        store = node.root / member["id"]
        base, old = trees.version(store, member["base"])
        head, new = trees.version(store, member["head"])
        prefix = Path(mapping["rel_path"])
        entries = {}
        for path in trees.changes(old, new):
            if not Path(path).is_relative_to(prefix):
                continue
            name = (Path(repo["rel_path"]) / Path(path).relative_to(prefix)).as_posix()
            if member != owner and (path in member["private"] or name in owner["private"]):
                continue
            before, after = trees.value(base, path), trees.value(head, path)
            if path in member["private"] and _checkout_only(
                node.layout.task(member["id"]) / prefix, Path(path).relative_to(prefix).as_posix(), before, after
            ):
                continue
            entries[name] = before, after
        if entries:
            result[member["id"]] = entries
    return result


def _combined(node, owner, indexed, ids, names):
    paths = {p for i in ids for p in names[i]}
    layers = compose.layers(node.root, [indexed[i] for i in ids], owner, prove=paths)
    return {p: layers[p].value for p in paths}


def _absorbed(trial, ordered, edits, combine):
    if trial.base == trial.target:
        return []
    changed = trial.paths(trial.base, trial.target)
    candidates = [i for i in ordered if set(edits[i]) <= changed]
    # A commit message, a branch name or a partial match cannot prove incorporation.
    current = {k: trial.blob(trial.target, k) for k in {p for i in candidates for p in edits[i]}}
    if len(candidates) > 5:
        # Test only successive prefixes of the published order, never 2**N subsets.
        for end in range(len(candidates), 0, -1):
            if time.monotonic() >= trial.deadline:
                raise Budget
            ids = candidates[:end]
            if all(current[k] == v for k, v in combine(ids).items()):
                return ids
        return []
    best = []
    for size in range(len(candidates), 0, -1):
        for ids in combinations(candidates, size):
            values = combine(ids)
            if all(current[k] == v for k, v in values.items()):
                best.append(ids)
        if best:
            if len(best) != 1:
                raise compose.Conflict("Ambiguous upstream changes")
            return list(best[0])
    return []


def _validate(trial, node, owner, candidate, scratch, memo):
    if candidate in memo:
        return memo[candidate]
    affected = trial.paths(trial.base, candidate)
    if len(affected) > 128:
        raise Budget
    edits = {k: trial.blob(candidate, k) for k in affected}
    for path, value in edits.items():
        if value and languages.supported(path):
            languages.validate(path, value[0])
    verification = behavior.Verification(node.root, owner, lambda: time.monotonic() < trial.deadline)
    runs = verification.execute("delivery", edits)
    if any(p.endswith(".py") for p in edits):
        # Reuse the exact immutable Python inputs for each unique prefix.
        directory = scratch / "source"
        if not directory.exists():
            directory.mkdir()
        previous = memo.get("paths", set())
        for key in previous - affected:
            trees.replace(directory, key, None)
        for key, value in edits.items():
            trees.replace(directory, key, value)
        memo["paths"] = affected
        anchor = verification.base
        if any(v is None for v in edits.values()):
            # Overlay lower files are immutable, including deleted files.
            with tempfile.TemporaryDirectory(dir=scratch) as temp:
                full = Path(temp) / "tree"
                clone_tree(anchor, full)
                for key, value in edits.items():
                    trees.replace(full, key, value)
                runs.append(verify.checks(full, trial.prefix.as_posix()))
        else:
            runs.append(
                verify.checks(
                    directory,
                    trial.prefix.as_posix(),
                    anchor=anchor,
                    timeout=max(1, int(trial.deadline - time.monotonic())),
                )
            )
    if time.monotonic() > trial.deadline:
        raise Budget
    status = (
        "failed"
        if any(r["status"] == "failed" for r in runs)
        else (
            "passed"
            if runs
            and all(r["status"] == "passed" for r in runs)
            and any(r.get("label", "").endswith("_tests") or "differences" in r for r in runs)
            else "unknown"
        )
    )
    memo[candidate] = status
    return status


def _orders(trial, order, commits, expected, check, evidence):
    for sequence in permutations(order):
        left = trial.target
        result = {"order": sequence, "status": "clean", "tests": "passed"}
        for n, task in enumerate(sequence, 1):
            tree, files = trial.merge(left, commits[task])
            if not tree:
                result.update(status="conflict", files=files[:6], at=task)
                break
            if tree != expected(sequence[:n]):
                result.update(status="different", at=task)
                break
            status = check(tree)
            if status != "passed":
                result["tests"] = status
            if status == "failed":
                result.update(status="failed", at=task)
                break
            if n < len(sequence):
                left = trial.commit(tree, left, commits[task])
        evidence.append(result)


def _permutations(row, trial, pending, weights, expected, check):
    if len(pending) <= 3 and sum(weights.values()) <= 800:
        try:
            commits = {i: trial.commit(expected([i]), trial.target) for i in pending}
            _orders(trial, pending, commits, expected, check, row["trials"])
        except (Budget, behavior.Superseded):
            row["limited"] = True
    else:
        row["limited"] = True


def _gate(row, pending, task):
    # Neither the fallback order nor a successful text merge excuses a failed test.
    if any(t["status"] in {"failed", "different"} for t in row["trials"]):
        row["status"] = "failed"
        return
    if row["limited"] or any(t["status"] == "conflict" for t in row["trials"]):
        row["waiting"] = pending[: pending.index(task)]
    row["status"] = "waiting" if row["waiting"] else "ready"


def _changed_callers(trial, edits, paths):
    sources = sorted(path for path in paths if languages.supported(path))
    if len(sources) > 128:
        raise Budget
    if not sources:
        return {}
    return ownership.changed_callers(
        edits, {p: (trial.blob(trial.base, p), trial.blob(trial.target, p)) for p in sources}
    )


def _repo(node, owner, members, repo, target, folder, deadline):
    task = owner["id"]
    edits = _edits(node, owner, members, repo)
    if task not in edits:
        return None
    rules = [rule for m in members for rule in m.get("rules", [])]
    weights, edges = ownership.analyze(edits, rules)
    order, cycle = ownership.schedule(weights, edges)
    row = {
        "repository": repo["task_repository_id"],
        "branch": repo["branch_name"],
        "base": repo["base_commit_sha"],
        "target": target,
        "order": order,
        "weights": weights,
        "edges": sorted(edges),
        "merged": [],
        "trials": [],
        "status": "checking",
        "tests": "unknown",
        "limited": False,
        "files": [],
        "waiting": [],
    }
    indexed = {m["id"]: m for m in members}
    try:
        if cycle:
            return dict(row, status="cycle")
        trial = Trial(folder, node.layout, owner, repo, target, deadline)

        def combine(ids):
            return _combined(node, owner, indexed, ids, edits)

        merged = _absorbed(trial, order, edits, combine)
        row["merged"] = merged
        if task in merged:
            return dict(row, status="merged")
        pending = [t for t in order if t not in merged]
        row["waiting"] = [a for a, b, _ in sorted(edges) if b == task and a not in merged]
        upstream = trial.paths(trial.base, target) if target != trial.base else set()
        prior = combine(merged) if merged else {}
        if callers := _changed_callers(trial, edits[task], upstream - prior.keys()):
            return dict(row, status="conflict", callers=callers, files=list(callers)[:20])
        cache = {}

        def expected(group):
            key = tuple(sorted(group))
            if key not in cache:
                values = combine([*merged, *key])
                delta = {p: v for p, v in values.items() if p not in prior or prior[p] != v}
                # Never restore an old file over an unrelated remote change.
                unknown = (set(delta) & upstream) - set(prior)
                if unknown:
                    row["files"] = sorted(unknown)[:20]
                    delta.update(trial.transplant({p: delta[p] for p in unknown}))
                cache[key] = trial.tree(target, delta)
            return cache[key]

        checks = {}

        def check(tree):
            return _validate(trial, node, owner, tree, folder, checks)

        candidate = expected([task])
        changed = trial.paths(target, candidate)
        if not changed or not changed <= set(edits[task]):
            return dict(row, status="conflict")
        row["files"] = sorted(changed)[:20]
        row["tree"] = candidate
        row["tests"] = check(candidate)
        if row["tests"] == "failed":
            return dict(row, status="failed")
        patch = trial.patch(candidate)
        row["patch"] = base64.b64encode(patch).decode()
        _permutations(row, trial, pending, weights, expected, check)
        _gate(row, pending, task)
    except (Budget, behavior.Superseded):
        row.update(status="budget", limited=True)
    except (compose.Conflict, SyntaxError, UnicodeError):
        row.update(status="conflict")
    return row


def _build(node, owner, members, targets, key, deadline):
    rows = []
    for repo, target in zip(owner["repositories"], targets, strict=True):
        with tempfile.TemporaryDirectory(dir=node.root / owner["id"]) as tmp:
            row = _repo(node, owner, members, repo, target, Path(tmp), deadline)
        if row:
            rows.append(row)
    _coordinate(rows, owner["id"])
    return {"version": key, "repositories": rows}


def _coordinate(rows, task):
    """Reconcile cross-repository precedence before issuing one atomic grant."""
    if len(rows) < 2:
        return
    weights = {}
    edges = set()
    for row in rows:
        for t, weight in row["weights"].items():
            weights[t] = weights.get(t, 0) + weight
        edges.update(tuple(edge) for edge in row["edges"])
    order, cycle = ownership.schedule(weights, edges)
    for row in rows:
        row["order"] = [t for t in order if t in row["weights"]]
        if row["status"] not in {"ready", "waiting"}:
            continue
        if cycle:
            row["status"] = "cycle"
            continue
        _gate(row, [i for i in row["order"] if i not in row["merged"]], task)


def _probe(node, owner, members, vector, root):
    deadline = time.monotonic() + SECONDS
    targets = [remote(node.layout, r, deadline) for r in owner["repositories"]]
    key = trees.digest([POLICY, vector, targets])
    path = root / ("delivery-" + key + ".json")
    result = read_json(path)
    if not result:
        result = _build(node, owner, members, targets, key, deadline)
        if node.plan(owner["id"])[2] != vector:
            return
        if all(r["status"] != "budget" for r in result["repositories"]):
            write_json(path, result)
    write_json(root / "delivery.json", {"vector": vector, "checked": time.time(), "result": result})


def assess(node, task_id, vector, issue=False):
    owner, members, current = node.plan(task_id)
    pending = {"status": "checking", "repositories": [], "version": vector}
    if current != vector or any(m["open"] for m in members):
        return pending
    root = node.root / task_id / "records"
    tag = str(root), vector
    cached = read_json(root / "delivery.json")
    if not cached or cached["vector"] != vector or time.time() - cached["checked"] > 15:
        with _lock:
            future = _pending.get(tag)
            if not future:
                if len(_pending) >= 16:
                    return pending
                future = _pool.submit(_probe, node, owner, members, vector, root)
                _pending[tag] = future

        def finish(f):
            with _lock:
                if _pending.get(tag) is f:
                    del _pending[tag]
            if f.exception():
                logging.getLogger(__name__).warning(
                    "Delivery check failed for %s: %s", task_id, type(f.exception()).__name__
                )
                write_json(
                    root / "delivery.json",
                    {"vector": vector, "checked": time.time(), "result": dict(pending, status="unavailable")},
                )

        future.add_done_callback(finish)
        if not cached or cached["vector"] != vector or time.time() - cached["checked"] > 45:
            return pending
    result = cached["result"]
    if "status" in result:
        return result
    repos = result["repositories"]
    states = {r["status"] for r in repos}
    status = next((k for k in ("cycle", "failed", "budget", "conflict", "waiting", "merged") if k in states), "ready")
    if not repos or "merged" in states and "ready" in states:
        status = "conflict"
    if issue and status == "ready":
        deadline = time.monotonic() + 10
        try:
            tips = {r["task_repository_id"]: remote(node.layout, r, deadline) for r in owner["repositories"]}
        except (Budget, ValueError, OSError):
            return dict(pending, status="unavailable")
        if any(tips[r["repository"]] != r["target"] for r in repos) or node.plan(task_id)[2] != vector:
            return pending
    if not issue:
        repos = [{k: v for k, v in row.items() if k != "patch"} for row in repos]
    return dict(result, status=status, repositories=repos)

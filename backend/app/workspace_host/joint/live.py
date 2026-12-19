"""Pin one combined tree per tool and atomically advance both projections."""

import ast
import os
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from ..reflink import clone_tree
from . import compose, rebase, trees


class Stale(ValueError):
    def __init__(self):
        super().__init__("SOURCE_CHANGED: read the latest joint source before editing; no changes were published")


def pin(node, state, members, vector):
    """Persist the exact tree used by Read, Edit and the OverlayFS lower."""
    store = node.root / state["id"]
    work = node.views / state["id"]
    current, inventory = trees.version(store, state["view"])
    if trees.files(work) != inventory:
        raise ValueError("Unsealed workspace changes")
    if state.get("pinned") == vector:
        return inventory
    with tempfile.TemporaryDirectory(dir=store) as temp:
        target = Path(temp) / "joint"
        compose.build(node.root, members, state, target)
        updated = trees.files(target)
        if updated != inventory:
            revision = trees.seal(store, target, None, state["id"], "joint:" + vector, updated)
            # Keep the directory inode stable for OpenCode. No tool can run
            # while this session's view is changing.
            try:
                for name in trees.changes(inventory, updated):
                    trees.replace(work, name, trees.value(target, name))
                trees.editable(work, node.uid)
                if trees.files(work) != updated:
                    raise Stale
            except Exception:
                trees.reset_view(current, work, node.uid)
                raise
            state["view"] = revision
    state["pinned"] = vector
    node.save(state)
    return updated


def _symbols(value):
    if not value:
        return set(), set()
    try:
        module = ast.parse(value[0])
    except (SyntaxError, ValueError):
        return set(), set()
    writes, reads = set(), set()
    for n in ast.walk(module):
        if isinstance(n, ast.Name):
            (reads if isinstance(n.ctx, ast.Load) else writes).add(n.id)
        if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            writes.add(n.name)
        if isinstance(n, ast.alias):
            writes.add(n.asname or n.name.split(".")[0])
    return writes, reads


def _dependencies(layers, own, candidate, paths):
    peer_names = set()
    peer_blobs = set()
    for key, layer in layers.items():
        local = trees.value(own, key)
        if layer.value and layer.value != local and layer.value[0]:
            peer_blobs.add(layer.value[0])
        if key.endswith(".py"):
            peer_names |= _symbols(layer.value)[0] - _symbols(local)[0]
    for key in paths:
        value = trees.value(candidate, key)
        if value and value[0] in peer_blobs:
            raise compose.Conflict("Copied joint content is not an independent change")
        if not key.endswith(".py"):
            continue
        definitions, reads = _symbols(value)
        if (reads - _symbols(trees.value(own, key))[1] - definitions) & peer_names:
            raise compose.Conflict("New reference depends on a peer definition")


def _candidate(node, state, members, paths, work, vector):
    """A candidate must reproduce the real postimage byte-for-byte on composition."""
    task = state["id"]
    store = node.root / task
    base, _ = trees.version(store, state["base"])
    own, _ = trees.version(store, state["head"])
    previous, _ = trees.version(store, state["view"])
    layers = compose.layers(node.root, members, state)
    positions = state["positions"].copy()
    call = state["call"]
    if call["tool"] == "shell" and call["vector"] != vector:
        raise Stale
    projected = {}
    rebased = False
    with tempfile.TemporaryDirectory(dir=store) as temp:
        candidate = Path(temp) / "independent"
        clone_tree(own, candidate)
        for key in paths:
            layer = layers.get(key) or compose.File(key, trees.value(base, key))
            original = trees.value(previous, key)
            output = trees.value(work, key)
            if call["expected"] and (not output or trees.digest([output[0].hex(), output[1]]) != call["expected"]):
                raise Stale
            if call["previous"] and not call["expected"]:
                original = trees.value(store / "versions" / call["previous"], key)
            if layer.value != original:
                if call["tool"] != "edit":
                    raise Stale
                try:
                    output = rebase.combine(key, original, layer.value, output)
                except compose.Conflict:
                    raise Stale from None
                rebased = True
            projected[key] = output
            value, order = layer.extract(task, trees.value(own, key), positions.get(key), output)
            trees.replace(candidate, key, value)
            positions.pop(key, None)
            if order is not None and value != layer.base:
                positions[key] = order
        _dependencies(layers, own, candidate, paths)
        head = trees.seal(store, candidate, state["head"], task, state["call"]["id"])
    proposed = dict(state, head=head, positions=positions)
    resulting = compose.layers(node.root, [proposed, *members[1:]], proposed, prove=set(paths))
    for key in paths:
        value = resulting[key].value if key in resulting else trees.value(base, key)
        if value != projected[key]:
            raise compose.Conflict("Projection cannot reproduce the joint edit")
    return proposed, projected[call["key"]] if rebased else None


def _corrected_view(store, raw, task, key, value):
    # Keep the original tool output immutable. The next native Edit must
    # match the exact text we returned, even if no Read happens in between.
    with tempfile.TemporaryDirectory(dir=store) as temp:
        target = Path(temp) / "aligned"
        clone_tree(store / "versions" / raw, target)
        trees.replace(target, key, value)
        return trees.seal(store, target, raw, task, "rebase")


def _wait_for_script(node, state):
    # A script cannot safely be replayed. Allow a running overlay a short
    # opportunity to finish before a competing Edit. No commit lock is held.
    until = time.monotonic() + 0.45
    while time.monotonic() < until:
        peers = node.members(state)[1:]
        if not any(
            m["call"] and m["call"].get("executed") and time.time() - m["call"]["executed"] < 0.45 for m in peers
        ):
            break
        time.sleep(0.015)


def _commit(node, state, paths, raw, after):
    task = state["id"]
    call = state["call"]
    output, _ = trees.version(node.root / task, raw)
    if call.get("exit"):
        raise compose.Conflict("Script failed; its write set was isolated")
    if call["tool"] == "edit":
        _wait_for_script(node, state)
    # Serialize publication only for overlapping repository paths, in a
    # stable order across workspaces with different local directory names.
    locks = set()
    for key in paths:
        for repo in state["repositories"]:
            if Path(key).is_relative_to(repo["rel_path"]):
                locks.add(trees.digest([compose.identity(repo), Path(key).relative_to(repo["rel_path"]).as_posix()]))
    with ExitStack() as stack:
        for lock in sorted(locks):
            stack.enter_context(node.layout.lock("joint-path", state["workspace"], lock))
        for _ in range(3):
            _, members, vector = node.plan(task)
            candidate, corrected = _candidate(node, state, members, paths, output, vector)
            view = raw
            inventory = after
            if corrected is not None:
                store = node.root / task
                view = _corrected_view(store, raw, task, call["key"], corrected)
                _, inventory = trees.version(store, view)
            with node.gate(state):
                if node.plan(task)[2] != vector:
                    continue
                outstanding = sorted(set(state["disputed"]) - set(paths))
                candidate.update(
                    view=view,
                    pinned=None,
                    disputed=outstanding,
                    failed_call=state.get("failed_call") if outstanding else None,
                    call=None,
                )
                if call["tool"] in ("edit", "write"):
                    candidate["seen"][call["key"]] = {"entry": inventory.get(call["key"]), "revision": view}
                if corrected is not None:
                    work = node.views / task
                    trees.replace(work, call["key"], corrected)
                    os.chown(work / call["key"], node.uid, -1, follow_symlinks=False)
                    if trees.value(work, call["key"]) != corrected:
                        raise Stale
                    call["merged"] = True
                node.save(candidate)
                state.update(candidate)
                return corrected is not None, vector
    raise Stale


def publish(node, state, after):
    task = state["id"]
    store = node.root / task
    call = state["call"]
    _, before = trees.version(store, call["view"])
    paths = trees.changes(before, after)
    if not paths:
        return []
    for name in paths:
        if not any(Path(name).is_relative_to(r["rel_path"]) for r in state["repositories"]):
            raise ValueError("File outside bound repositories")
    # Seal before attribution. Even a rejected multi-file script is recoverable
    # without ever running the command again or making it an independent head.
    work = node.views / task
    raw = trees.seal(store, work, call["view"], task, "tool:" + call["id"], after)
    try:
        rebased, vector = _commit(node, state, paths, raw, after)
    except (Stale, compose.Conflict) as error:
        node.event(task, event="isolated", call=call["id"], draft=raw, paths=paths, reason=str(error))
        raise
    node.event(
        task,
        event="seal",
        rebased=rebased,
        retargeted=bool(call["expected"]),
        vector=vector,
        revision=state["head"],
        view=raw,
        aligned=state["view"],
        paths=paths,
        call=call["id"],
        parent=call["view"],
    )
    return paths

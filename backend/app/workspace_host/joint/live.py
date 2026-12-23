"""Pin one combined tree per tool and atomically advance both projections."""

import ast
import os
import time
from contextlib import ExitStack
from pathlib import Path

from . import alignment, compose, disputes, languages, markdown, rebase, trees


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
    layers = compose.layers(node.root, members, state)
    alignment.check_view(state, layers)
    edits = {key: layer.value for key, layer in layers.items()}
    revision = trees.derive(store, state["base"], state["id"], "joint:" + vector, edits)
    target, updated = trees.version(store, revision)
    if updated != inventory:
        try:
            for name in trees.changes(inventory, updated):
                trees.replace(work, name, trees.value(target, name))
                if name in updated:
                    os.chown(work / name, node.uid, -1, follow_symlinks=False)
            if trees.files(work) != updated:
                raise Stale
        except Exception:
            trees.reset_view(current, work, node.uid)
            raise
        state["view"] = revision
    state["pinned"] = vector
    node.save(state)
    return updated


def _symbols(key, value):
    if languages.grammar(key):
        return languages.symbols(key, value)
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
    private_names = {}
    exported = set()
    peer_blobs = set()
    for key, layer in layers.items():
        local = trees.value(own, key)
        if layer.value and layer.value != local and layer.value[0]:
            peer_blobs.add(layer.value[0])
        if languages.supported(key):
            added = _symbols(key, layer.value)[0] - _symbols(key, local)[0]
            public = languages.module_exports(key, layer.value)
            if public is None:
                peer_names |= added
            else:
                private_names[key] = added
                exported |= public - (languages.module_exports(key, local) or set())
    for key in paths:
        value = candidate[key]
        if value and value[0] in peer_blobs:
            raise compose.Conflict("Copied joint content is not an independent change")
        if not languages.supported(key):
            continue
        definitions, reads = _symbols(key, value)
        new_reads = reads - _symbols(key, trees.value(own, key))[1]
        if new_reads & exported or (new_reads - definitions) & (peer_names | private_names.get(key, set())):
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
    corrections = {}
    proposals = dict(state.get("proposals", {}))
    candidate = {}
    for key in paths:
        layer = layers.get(key) or compose.file_layer(key, trees.value(base, key))
        original = trees.value(previous, key)
        output = trees.value(work, key)
        if call["expected"] and (not output or trees.digest([output[0].hex(), output[1]]) != call["expected"]):
            raise Stale
        if call["previous"] and not call["expected"]:
            original = trees.value(trees.version(store, call["previous"])[0], key)
        if layer.value != original:
            if call["tool"] != "edit":
                raise Stale
            try:
                output = rebase.combine(key, original, layer.value, output)
            except compose.Conflict:
                raise Stale from None
            corrections[key] = output
        if isinstance(layer, markdown.Chapters) and not state.get("rules"):
            clean, rewrites = layer.separate(task, output)
            if clean != output:
                corrections[key] = output = clean
            proposals.update(
                {
                    trees.digest([key, rewrite["section"]]): dict(rewrite, key=key, call=call["id"])
                    for rewrite in rewrites
                }
            )
            call["proposed"] = bool(rewrites) or call.get("proposed", False)
        projected[key] = output
        if state.get("document"):
            markdown.parse(output)
        value, order = layer.extract(task, trees.value(own, key), positions.get(key), output)
        if isinstance(layer, markdown.Chapters):
            layer.validate_continuation(state, trees.value(own, key), value)
        candidate[key] = value
        positions.pop(key, None)
        if order is not None and value != layer.base:
            positions[key] = order
    _dependencies(layers, own, candidate, paths)
    head = trees.derive(store, state["head"], task, state["call"]["id"], candidate)
    proposed = dict(state, head=head, positions=positions, proposals=proposals)
    alignment.validate(node, proposed)
    resulting = compose.layers(node.root, [proposed, *members[1:]], proposed, prove=set(paths))
    alignment.check_view(state, resulting)
    for key in paths:
        value = resulting[key].value if key in resulting else trees.value(base, key)
        if value != projected[key]:
            raise compose.Conflict("Projection cannot reproduce the joint edit")
    return proposed, corrections


def _corrected_view(store, raw, task, edits):
    # Keep the original tool output immutable. The next native Edit must
    # match the exact text we returned, even if no Read happens in between.
    return trees.derive(store, raw, task, "rebase", edits)


def _wait_for_script(node, state):
    # A script cannot safely be replayed. Allow a running overlay a short
    # opportunity to finish before a competing Edit. No commit lock is held.
    # Snapshot the contenders once. A stream of new scripts cannot extend
    # the wait. Large checkouts need time for both inventory passes.
    def active():
        for peer in node.members(state)[1:]:
            call = peer["call"] or peer.get("preparing_shell")
            if not call or call.get("tool", "shell") != "shell":
                continue
            if time.time() - call.get("executed", call["started"]) < 8:
                yield peer["id"], call["id"]

    pending = set(active())
    until = time.monotonic() + 8
    while pending and time.monotonic() < until:
        time.sleep(0.05)
        pending.intersection_update(active())


def _commit(node, state, paths, raw, after):
    task = state["id"]
    call = state["call"]
    output, _ = trees.version(node.root / task, raw)
    if call.get("exit"):
        raise compose.Conflict("Script failed; its write set was isolated")
    if call["tool"] in {"edit", "write"}:
        _wait_for_script(node, state)
    # Serialize publication only for overlapping repository paths, in a
    # stable order across workspaces with different local directory names.
    locks = set()
    for key in paths:
        if state.get("document"):
            locks.add(trees.digest(["document", state["workspace"], key]))
            continue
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
            if corrected:
                store = node.root / task
                view = _corrected_view(store, raw, task, corrected)
                _, inventory = trees.version(store, view)
            with node.gate(state):
                if node.plan(task)[2] != vector:
                    continue
                outstanding = sorted(set(state["disputed"]) - set(paths))
                candidate.update(
                    view=view,
                    pinned=None,
                    disputed=outstanding,
                    clashes={k: v for k, v in state["clashes"].items() if v["key"] not in paths},
                    failed_call=state.get("failed_call") if outstanding else None,
                    call=None,
                )
                if call["tool"] in ("edit", "write"):
                    candidate["seen"][call["key"]] = {"entry": inventory.get(call["key"]), "revision": view}
                for key, value in corrected.items():
                    work = node.views / task
                    trees.replace(work, key, value)
                    if value:
                        os.chown(work / key, node.uid, -1, follow_symlinks=False)
                    if trees.value(work, key) != value:
                        raise Stale
                    call["merged"] = True
                node.save(candidate)
                state.update(candidate)
                return bool(corrected), vector
    raise Stale


def publish(node, state, after):
    task = state["id"]
    store = node.root / task
    call = state["call"]
    _, before = trees.version(store, call["view"])
    paths = trees.changes(before, after)
    if not paths:
        return []
    from . import editorial

    editorial.check_writes(state, paths)
    contracts = [r for r in state.get("rules", []) if "contract" in r]
    if contracts:
        from .contracts import location

        writable = {location(state, f) for r in contracts if r["winner"] == task for f in r["contract"]["owned"][task]}
        if not set(paths) <= writable:
            raise ValueError("Expert continuation cannot change another task or its acceptance evidence")
    for name in paths:
        if name == state.get("document"):
            continue
        if name in state["links"]:
            raise ValueError("Tracked links are read-only")
        if not any(Path(name).is_relative_to(r["rel_path"]) for r in state["repositories"]):
            raise ValueError("File outside bound repositories")
    # Seal before attribution. Even a rejected multi-file script is recoverable
    # without ever running the command again or making it an independent head.
    work = node.views / task
    raw = trees.seal(store, work, call["view"], task, "tool:" + call["id"], after)
    try:
        rebased, vector = _commit(node, state, paths, raw, after)
    except (Stale, compose.Conflict) as error:
        if isinstance(error, compose.Conflict):
            disputes.record(node, state, call, raw, paths)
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

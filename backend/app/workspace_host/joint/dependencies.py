"""Incremental dependency slices for pinned, repository-relative changes."""

import re
from collections import defaultdict
from functools import lru_cache
from pathlib import PurePosixPath

from . import compose, languages, trees

# Keep edges typed. A SQL table called 'users' is not an HTTP route or a JS export.
_ROUTE = re.compile(
    r"""(?:fetch|axios(?:\.\w+)?|@\w*Mapping|@Path|(?:app|router)\.\w+)\s*\(\s*(?:path\s*=\s*)?['"\x60](/[^'"\x60?\s]+)"""
)
_TABLE = re.compile(r"""(?:\b(?:update|from|join|into)\s+|@Table\s*\(\s*name\s*=\s*["'])([\w.]+)""", re.I)
_IMPORT = re.compile(r"""(?:\bfrom\s*|\b(?:import|require)\s*\(?\s*)['"]([^'"]+)['"]""")
_DECL = re.compile(r"\b(?:class|interface|enum|record|object|function|def|type|const|let|var)\s+([A-Za-z_$]\w*)")
_TOKEN = re.compile(r"\b[A-Za-z_$][\w$]{3,}\b")


@lru_cache(maxsize=192)
def references(name, raw):
    text = raw.decode("utf-8", "replace")
    path = PurePosixPath(name)
    stem = path.stem
    exposed = set(_DECL.findall(text))
    if stem not in {"index", "main", "app", "types", "utils", "service", "config"}:
        exposed.add(stem)
    refs = set(_TOKEN.findall(text))
    resources = {"api:" + re.sub(r"/(?:\{[^}]+\}|:\w+|\$\{[^}]+\})", "/{}", r) for r in _ROUTE.findall(text)}
    resources.update("sql:" + t.lower() for t in _TABLE.findall(text) if t.lower() not in {"java", "typing"})
    refs.update(PurePosixPath(m).stem for m in _IMPORT.findall(text))
    return exposed, refs, resources


def slice_for(node, owner, members):
    """Only public deltas from identical checkouts can enter a shared analysis."""
    targets = {compose.identity(r): r["rel_path"] for r in owner["repositories"]}
    grouped = defaultdict(dict)
    for member in members:
        store = node.root / member["id"]
        before, baseline = trees.version(store, member["base"])
        head, inventory = trees.version(store, member["head"])
        for name in trees.changes(baseline, inventory):
            if name in member["private"]:
                continue
            if not languages.supported(name) and not name.endswith((".xml", ".sql")):
                continue
            for repo in member["repositories"]:
                target = targets.get(compose.identity(repo))
                if not target or not PurePosixPath(name).is_relative_to(repo["rel_path"]):
                    continue
                key = (PurePosixPath(target) / PurePosixPath(name).relative_to(repo["rel_path"])).as_posix()
                if key in owner["private"]:
                    continue
                value = trees.value(head, name) or trees.value(before, name)
                if value and len(value[0]) <= 256_000:
                    grouped[member["id"]][key] = references(key, value[0])
    return grouped


def components(grouped):
    graph = {k: set() for k in grouped}
    for a, left in grouped.items():
        for b, right in grouped.items():
            if a >= b:
                continue
            if left.keys() & right.keys() or any(
                (x & v or y & u or z & w) for x, y, z in left.values() for u, v, w in right.values()
            ):
                graph[a].add(b)
                graph[b].add(a)
    while graph:
        pending = {min(graph)}
        found = set()
        while pending:
            key = pending.pop()
            found.add(key)
            pending.update(graph.pop(key) - found)
        if len(found) > 1:
            yield sorted(found)

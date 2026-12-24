"""Infer delivery precedence from the actual changes, not file names or model votes."""

import ast
import re
from collections import defaultdict
from difflib import SequenceMatcher

from . import languages


def _lines(before, after):
    left = (before[0] if before else b"").splitlines()
    right = (after[0] if after else b"").splitlines()
    if len(left) + len(right) > 12000:
        return set(), len(left) + len(right)
    rows = set()
    cost = 0
    for op, i, j, start, stop in SequenceMatcher(None, left, right).get_opcodes():
        if op != "equal":
            rows.update(range(start + 1, stop + 1))
            cost += max(j - i, stop - start)
    return rows, cost


def _python(raw, changed):
    module = ast.parse(raw)
    writes, reads = set(), set()
    # Only facts in modified statements participate. In particular a common return
    # statement must not turn every pair of changes into a cyclic dependency.
    for node in ast.walk(module):
        if not isinstance(node, ast.Name) or node.lineno not in changed:
            continue
        (writes if isinstance(node.ctx, ast.Store) else reads).add(node.id)
    return writes, reads - writes


def changes(before, after, path):
    rows, cost = _lines(before, after)
    if not after or not rows or not languages.supported(path):
        return set(), set(), cost
    raw = after[0]
    if path.endswith(".py"):
        writes, reads = _python(raw, rows)
    else:
        lines = raw.decode().splitlines()
        fragment = "\n".join(lines[i - 1] for i in sorted(rows) if i <= len(lines))
        definitions, _ = languages.symbols(path, after)
        names = set(re.findall(r"[a-zA-Z_$][\w$]*", fragment))
        writes = definitions & names & set(re.findall(r"([\w$]+)\s*(?:=(?!=)|:)", fragment))
        writes.update(re.findall(r"\b([a-zA-Z_$][\w$]*)\s*(?:[-+*/%]?=)(?!=|>)", fragment))
        reads = names - writes
    return writes, reads, cost


def _capabilities(path, value, rows):
    """Track changed method definitions and changed calls, including existing APIs."""
    provides, uses = set(), set()
    if not value or not rows or not languages.supported(path):
        return provides, uses
    if path.endswith(".py"):
        for node in ast.walk(ast.parse(value[0])):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and any(
                node.lineno <= i <= node.end_lineno for i in rows
            ):
                provides.add(node.name)
            if isinstance(node, ast.Call) and node.lineno in rows:
                if isinstance(node.func, ast.Name):
                    uses.add(node.func.id)
                elif isinstance(node.func, ast.Attribute):
                    uses.add(node.func.attr)
        return provides, uses
    methods = {"function_declaration", "method_declaration", "method_definition", "function_definition"}
    calls = {"call_expression", "method_invocation", "invocation_expression", "function_call_expression"}
    for root in languages.roots(path, value[0]):
        queue = [root]
        while queue:
            node = queue.pop()
            queue.extend(node.named_children)
            if node.type in methods and any(node.start_point[0] + 1 <= i <= node.end_point[0] + 1 for i in rows):
                name = node.child_by_field_name("name")
                if name:
                    provides.add(name.text.decode())
            if node.type in calls and node.start_point[0] + 1 in rows:
                name = node.child_by_field_name("name") or node.child_by_field_name("function")
                if name:
                    uses.add(name.text.decode().rsplit(".", 1)[-1])
    return provides, uses


def changed_callers(edits, upstream):
    """Look in both versions so a removed or redirected call also counts."""
    definitions = set()
    for path, (before, after) in edits.items():
        for old, new in ((before, after), (after, before)):
            provides, _ = _capabilities(path, new, _lines(old, new)[0])
            definitions.update(provides)
    if not definitions:
        return {}
    risks = {}
    for path, (before, after) in upstream.items():
        calls = set()
        for old, new in ((before, after), (after, before)):
            _, uses = _capabilities(path, new, _lines(old, new)[0])
            calls.update(uses)
        if overlap := calls & definitions:
            risks[path] = sorted(overlap)
    return risks


def analyze(deltas, rules):
    writers = defaultdict(set)
    readers = defaultdict(set)
    weights = {}
    for task, edits in deltas.items():
        weight = 4 * len(edits)
        for path, (old, new) in edits.items():
            writes, reads, cost = changes(old, new, path)
            weight += cost + 2 * len(writes)
            definitions, calls = _capabilities(path, new, _lines(old, new)[0])
            for symbol in definitions:
                writers[None, symbol].add(task)
            for symbol in calls:
                readers[None, symbol].add(task)
            for name in writes:
                writers[path, name].add(task)
            for name in reads:
                readers[path, name].add(task)
        weights[task] = weight
    edges = set()
    for (path, name), providers in writers.items():
        if len(providers) == 1:
            provider = next(iter(providers))
            for consumer in readers[path, name] - providers:
                edges.add((provider, consumer, name))
    for rule in rules:
        winner = rule["winner"]
        if winner in deltas:
            for peer in rule.get("heads", rule.get("jobs", {})):
                if peer != winner and peer in deltas:
                    edges.add((winner, peer, "专家验收"))
    return weights, edges


def schedule(weights, edges):
    """Prefer upstream tasks, then the smallest independently reviewable change."""
    pending = set(weights)
    requires = {t: {a for a, b, _ in edges if b == t} for t in weights}
    dependents = {t: {b for a, b, _ in edges if a == t} for t in weights}
    ordered = []
    while pending:
        ready = [t for t in pending if not requires[t] & pending]

        def rank(t):
            return (-len(dependents[t] & pending), weights[t], t)

        if not ready:
            return ordered + sorted(pending, key=rank), True
        task = min(ready, key=rank)
        ordered.append(task)
        pending.remove(task)
    return ordered, False

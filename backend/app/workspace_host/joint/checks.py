"""Conservative positive evidence and assertion history for owner revisions."""

import ast
import io
import marshal
import re
import tokenize
from collections import Counter

from . import compose, languages, trees

_PLAIN = re.compile(r"^# [\w ,.'!?，。！？、-]+$")
_DIRECTIVE = re.compile(
    r"\b(noqa|pylint|ruff|fmt|isort|nosec|skip|type|pragma|coverage|coding|generated|mypy|region|pyright|doctest)\b",
    re.I,
)


def non_behavior(before, after):
    if len(before.splitlines()) != len(after.splitlines()):
        return False
    try:
        a, b = (list(tokenize.tokenize(io.BytesIO(data).readline)) for data in (before, after))
        if len(a) != len(b):
            return False
        for left, right in zip(a, b, strict=True):
            if left[:4] == right[:4] or left.type == right.type == tokenize.NL and left.string == right.string:
                continue
            if left.type != right.type or left.start != right.start:
                return False
            if left.type == tokenize.COMMENT:
                if any(
                    t.line.strip() != t.string or not _PLAIN.fullmatch(t.string) or _DIRECTIVE.search(t.string)
                    for t in (left, right)
                ):
                    return False
            elif left.type == tokenize.STRING:
                if left.end != right.end or any(
                    t.string[0] not in "'\"" or t.string[:3] in ("'''", '"""') for t in (left, right)
                ):
                    return False
                if left.string[1:-1] != right.string[1:-1] or left.string[0] == right.string[0]:
                    return False
            else:
                return False

        def fingerprint(data):
            tree = ast.parse(data, type_comments=True)
            return ast.dump(tree, include_attributes=True), marshal.dumps(
                compile(data, "source", "exec", dont_inherit=True)
            )

        return fingerprint(before) == fingerprint(after)
    except (tokenize.TokenError, SyntaxError, ValueError):
        return False


def obligations(tree, paths):
    result = Counter()
    for name in paths:
        if not compose.is_test(name) or not (tree / name).is_file():
            continue
        if languages.grammar(name) in {"typescript", "javascript", "tsx"}:
            raw = (tree / name).read_bytes()
            if b"node:test" in raw:
                for assertion in languages.node_assertions(name, raw):
                    result[trees.digest([name, assertion])] += 1
            continue
        if not name.endswith(".py"):
            continue
        try:
            module = ast.parse((tree / name).read_bytes())
        except SyntaxError:
            continue
        for func in ast.walk(module):
            if not isinstance(func, (ast.FunctionDef, ast.AsyncFunctionDef)) or not func.name.startswith("test"):
                continue
            # Hash only existing assertions. Adding tests does not invalidate a protected check.
            for node in ast.walk(func):
                if isinstance(node, ast.Assert) or (
                    isinstance(node, ast.Call) and getattr(node.func, "attr", "").startswith("assert")
                ):
                    result[trees.digest([name, func.name, ast.dump(node)])] += 1
    return result


def protected(store, owner):
    rev = owner["head"]
    required = Counter()
    changed = set()
    latest_tree, _ = trees.version(store, rev)
    while rev:
        tree, _ = trees.version(store, rev)
        if rev == owner["base"]:
            required |= obligations(tree, changed)
            return not (required - obligations(latest_tree, changed))
        # Every revision is a flat delta relative to the Git anchor. Avoid
        # parsing thousands of unrelated tests for every tool invocation.
        changed.update(tree.delta)
        required |= obligations(tree, tree.delta)
        from ..layout import read_json

        parent = read_json(store / "records" / (rev + ".json"))
        if parent["author"] != owner["id"]:
            return False
        rev = parent["parent"]
    return False

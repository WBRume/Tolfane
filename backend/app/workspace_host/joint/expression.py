"""Three-way edits of single Python expressions, with no business-specific precedence rules."""

import ast
import copy
from dataclasses import dataclass


class Conflict(ValueError):
    pass


def _equal(a, b):
    return ast.dump(a) == ast.dump(b)


def _parts(node):
    if isinstance(node, ast.BinOp):
        return ("op", type(node.op)), [node.left, node.right]
    if isinstance(node, ast.IfExp):
        return ("if",), [node.test, node.body, node.orelse]
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and not node.keywords:
        return ("call", node.func.id, len(node.args)), node.args
    if isinstance(node, ast.Compare):
        return ("compare", *(type(op) for op in node.ops)), [node.left, *node.comparators]
    if isinstance(node, ast.BoolOp):
        return ("bool", type(node.op), len(node.values)), node.values
    return None, []


def _replace(node, children):
    result = copy.copy(node)
    if isinstance(node, ast.BinOp):
        result.left, result.right = children
    elif isinstance(node, ast.IfExp):
        result.test, result.body, result.orelse = children
    elif isinstance(node, ast.Call):
        result.args = children
    elif isinstance(node, ast.Compare):
        result.left, *result.comparators = children
    elif isinstance(node, ast.BoolOp):
        result.values = children
    else:
        raise Conflict("Unrecognized expression")
    return result


def _merge(base, left, right):
    if _equal(base, left):
        return right
    if _equal(base, right):
        return left
    key, old = _parts(base)
    a, first = _parts(left)
    b, second = _parts(right)
    if key and key == a == b:
        return _replace(base, [_merge(*parts) for parts in zip(old, first, second, strict=True)])
    # A wrapper may enclose a changed descendant only if the input occurs
    # exactly once. Two new wrappers at the same node have no implied order.
    if key and key == b:
        return _boundary(base, left, right, old, second)
    if key and key == a:
        return _boundary(base, right, left, old, first)
    raise Conflict("Competing changes to the same expression")


def _anchors(node, shape):
    """Count possible inputs through calls only. Never cross a branch or an operator."""
    kind, parts = _parts(node)
    if kind == shape:
        return 1
    if isinstance(node, ast.Call):
        return sum(_anchors(child, shape) for child in parts)
    return 0


def _boundary(base, outer, inner, old, updated):
    if isinstance(outer, ast.Call) and isinstance(outer.func, ast.Name) and not outer.keywords:
        # The enclosing call may already carry a sibling's change. Descend
        # through a unique operand with the original operator, never by index.
        anchor = _parts(base)[0]
        counts = [_anchors(n, anchor) for n in outer.args]
        if sum(counts) == 1 and sum(_equal(n, base) for n in ast.walk(outer)) <= 1:
            children = list(outer.args)
            i = counts.index(1)
            children[i] = _merge(base, children[i], inner)
            return _replace(outer, children)
    # Inverse projection: remove the peer's wrapper while retaining an
    # edit *inside* its unique input. No argument of the wrapper may change.
    if isinstance(base, ast.Call):
        changed = [i for i, (a, b) in enumerate(zip(old, updated, strict=True)) if not _equal(a, b)]
        if len(changed) == 1:
            i = changed[0]
            shape = _parts(outer)[0]
            if shape and _anchors(old[i], shape) == 1 and sum(_anchors(n, shape) for n in old) == 1:
                return _merge(old[i], outer, updated[i])
            if not shape and _equal(old[i], outer) and sum(_equal(n, outer) for n in old) == 1:
                return _merge(old[i], outer, updated[i])
    raise Conflict("Cannot attribute a wrapper or its operand")


@dataclass(frozen=True)
class Line:
    prefix: bytes
    value: ast.expr
    suffix: bytes
    source: bytes

    @classmethod
    def parse(cls, raw):
        if len(raw) > 8192:
            return None
        line = raw.lstrip(b" \t")
        try:
            body = ast.parse(line.decode()).body
        except (SyntaxError, UnicodeError, ValueError, RecursionError):
            return None
        if len(body) != 1 or not isinstance(body[0], (ast.Return, ast.Assign, ast.AnnAssign)):
            return None
        value = body[0].value
        if value is None or value.end_lineno != 1:
            return None
        start = len(raw) - len(line)
        return cls(raw[: start + value.col_offset], value, raw[start + value.end_col_offset :], line)

    def render(self, expr, inputs):
        # Use Python's precedence rules to place parentheses, then put back
        # the exact bytes of each intact operand. Copied parents from _replace
        # have no source span in this map, even if their locations coincide.
        sources = {n: line.source for line in inputs for n in ast.walk(line.value) if isinstance(n, ast.expr)}
        raw = ast.unparse(expr).encode()
        rendered = ast.parse(raw, mode="eval").body
        if not _equal(rendered, expr):
            raise Conflict("Cannot render expression")
        edits = []
        pending = [(expr, rendered)]
        while pending:
            node, span = pending.pop()
            if node in sources:
                code = sources[node][node.col_offset : node.end_col_offset]
                edits.append((span.col_offset, span.end_col_offset, code))
            else:
                pending.extend(zip(_parts(node)[1], _parts(span)[1], strict=True))
        for start, end, code in sorted(edits, reverse=True):
            raw = raw[:start] + code + raw[end:]
        return self.prefix + raw + self.suffix


def validate(value):
    for node in ast.walk(value):
        if isinstance(node, ast.Call) and (
            node.keywords or not isinstance(node.func, ast.Name) or node.func.id not in {"max", "min", "abs", "round"}
        ):
            raise Conflict("Cannot rebase unknown calls")
        if isinstance(
            node,
            (
                ast.Attribute,
                ast.Subscript,
                ast.NamedExpr,
                ast.Lambda,
                ast.Await,
                ast.Yield,
                ast.comprehension,
                ast.Starred,
                ast.YieldFrom,
            ),
        ):
            raise Conflict("Cannot rebase dynamic operations")


def merge(base, left, right, lexical):
    """Check even token-disjoint edits for changes to binding or grouping."""
    lines = [Line.parse(raw) for raw in (base, left, right)]
    if not any(lines):
        return lexical()
    if not all(lines) or len({(line.prefix, line.suffix) for line in lines}) != 1:
        raise Conflict("Statement boundaries changed")
    try:
        for line in lines:
            validate(line.value)
        result = _merge(*(line.value for line in lines))
        try:
            raw = lexical()
            parsed = Line.parse(raw)
            if parsed and _equal(parsed.value, result):
                return raw
        except Conflict:
            pass
        raw = lines[0].render(result, lines)
        parsed = Line.parse(raw)
        if not parsed or not _equal(parsed.value, result):
            raise Conflict("Expression did not round-trip")
        return raw
    except (RecursionError, SyntaxError) as exc:
        raise Conflict("Cannot render expression safely") from exc

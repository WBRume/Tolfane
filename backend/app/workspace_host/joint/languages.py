"""Source-preserving three-way projection for browser and server languages."""

import importlib
import re
from dataclasses import dataclass
from functools import lru_cache
from pathlib import PurePosixPath

from .expression import Conflict

GRAMMARS = {
    ".ts": "typescript",
    ".mts": "typescript",
    ".cts": "typescript",
    ".tsx": "tsx",
    ".js": "javascript",
    ".jsx": "javascript",
    ".mjs": "javascript",
    ".cjs": "javascript",
    ".java": "java",
    ".kt": "kotlin",
    ".kts": "kotlin",
    ".go": "go",
    ".cs": "c_sharp",
    ".php": "php_only",
    ".vue": "vue",
}
_FACTORIES = {
    "typescript": ("typescript", "language_typescript"),
    "tsx": ("typescript", "language_tsx"),
    "php_only": ("php", "language_php_only"),
    "php": ("php", "language_php"),
}
_CONTEXTS = {
    "java": (b"class C { Object f(){\n", b"\n}}"),
    "c_sharp": (b"class C { object F(){\n", b"\n}}"),
    "go": (b"package p\nfunc f(){\n", b"\n}"),
    "kotlin": (b"fun f(){\n", b"\n}"),
    "php_only": (b"function f(){\n", b"\n}"),
}
_CALLS = {"call_expression", "method_invocation", "function_call_expression", "invocation_expression"}
_ARGUMENTS = {"argument_list", "arguments", "value_arguments"}
_BOX = {"argument", "value_argument", "parenthesized_expression"}
_PURE = re.compile(
    rb"(?:(?:Math|MathF|Number|Double|Integer|StrictMath)\.)?(?:abs|min|max|round|floor|ceil|trunc|isFinite|isNaN|Min|Max|Round|Ceiling|Floor|Abs|minOf|maxOf)"
)
_UNSAFE = {
    "assignment_expression",
    "assignment",
    "augmented_assignment_expression",
    "assignment_statement",
    "update_expression",
    "prefix_update_expression",
    "postfix_update_expression",
    "arrow_function",
    "lambda_expression",
    "function_expression",
    "unary_update_expression",
    "annotated_lambda",
    "await_expression",
    "yield_expression",
    "postfix_unary_expression",
    "object_creation_expression",
    "new_expression",
    "throw_expression",
    "spread_element",
    "lambda_literal",
    "subscript_expression",
    "element_access_expression",
    "index_expression",
    "regex",
    "comment",
    "line_comment",
    "block_comment",
    "import_statement",
}


def grammar(key):
    return GRAMMARS.get(PurePosixPath(key).suffix.lower())


def supported(key):
    return key.endswith(".py") or grammar(key) is not None


@lru_cache
def _language(name):
    from tree_sitter import Language

    package, factory = _FACTORIES.get(name, (name, "language"))
    return Language(getattr(importlib.import_module("tree_sitter_" + package), factory)())


def _parse(name, raw):
    from tree_sitter import Parser

    raw.decode("utf-8")
    root = Parser(_language(name)).parse(raw).root_node
    if root.has_error:
        raise SyntaxError(f"Invalid {name} syntax")
    return root


def _nodes(node):
    todo = [node]
    while todo:
        n = todo.pop()
        yield n
        todo.extend(n.named_children)


def roots(key, raw):
    name = grammar(key)
    if not name:
        return
    if name != "vue":
        yield _parse("php" if name == "php_only" and b"<?" in raw else name, raw)
        return
    document = _parse("html", raw)
    for n in _nodes(document):
        if n.type == "script_element":
            tag = n.named_children[0].text
            lang = re.search(rb"""\blang\s*=\s*['"]([^'"]+)['"]""", tag)
            script = grammar("x." + lang[1].decode()) if lang else "javascript"
            if script not in {"typescript", "javascript", "tsx"}:
                raise SyntaxError("Unsupported Vue script language")
            for child in n.named_children:
                if child.type == "raw_text":
                    yield _parse(script, child.text)
        if n.type == "element" and n.named_children and n.named_children[0].text.startswith(b"<template"):
            for expr in re.findall(rb"\{\{(.*?)\}\}", n.text, re.S):
                yield _parse("typescript", b"(" + expr + b")")


def validate(key, raw):
    if key.endswith(".py"):
        compile(raw, key, "exec")
    else:
        for _ in roots(key, raw):
            pass


def node_assertions(key, raw):
    """Preserve Node assertions even when a later revision removes the entire file."""
    for root in roots(key, raw):
        names = {"assert"}
        for statement in root.named_children:
            if statement.type == "import_statement" and b"node:assert" in statement.text:
                names.update(n.text.decode() for n in _nodes(statement) if n.type == "identifier")
        for node in _nodes(root):
            if node.type != "call_expression":
                continue
            func = node.child_by_field_name("function")
            if func and func.text.decode().split(".", 1)[0] in names:
                yield node.text.decode()


def module_exports(key, value):
    """Names visible to other files. Script globals still use the conservative symbol check."""
    if not value or grammar(key) not in {"typescript", "tsx", "javascript"}:
        return None
    try:
        statements = next(roots(key, value[0])).named_children
        if not any(n.type in {"import_statement", "export_statement"} for n in statements):
            return None
        names = set()
        for statement in statements:
            if statement.type != "export_statement":
                continue
            for child in statement.named_children:
                entries = (
                    child.named_children
                    if child.type in {"lexical_declaration", "variable_declaration", "export_clause"}
                    else [child]
                )
                for entry in entries:
                    name = entry.child_by_field_name("alias") or entry.child_by_field_name("name")
                    if name is None:
                        return None
                    names.add(name.text.decode())
        return names
    except (SyntaxError, UnicodeError):
        return None


def symbols(key, value):
    writes, reads = set(), set()
    if value:
        try:
            for root in roots(key, value[0]):
                for n in _nodes(root):
                    if n.type in {
                        "identifier",
                        "type_identifier",
                        "variable_name",
                        "property_identifier",
                        "field_identifier",
                        "simple_identifier",
                    }:
                        text = n.text.decode()
                        reads.add(text)
                        p = n.parent
                        if p and (
                            p.child_by_field_name("name") == n
                            or "import" in p.type
                            or p.type in {"variable_declaration", "short_var_declaration"}
                        ):
                            writes.add(text)
        except (SyntaxError, UnicodeError):
            pass
    return writes, reads


@dataclass(frozen=True, slots=True)
class Part:
    kind: str
    gaps: tuple[bytes, ...]
    children: tuple["Part", ...]

    def render(self):
        return self.gaps[0] + b"".join(
            child.render() + tail for child, tail in zip(self.children, self.gaps[1:], strict=True)
        )

    @property
    def shape(self):
        return (self.kind, self.gaps)

    def replace(self, i, part):
        return Part(self.kind, self.gaps, (*self.children[:i], part, *self.children[i + 1 :]))


def _part(n, raw):
    if (
        n.type in _UNSAFE
        or n.type.endswith("_call")
        or (n.type in {"unary_expression", "prefix_unary_expression"} and n.text.startswith((b"++", b"--", b"delete")))
    ):
        raise Conflict("Effectful or opaque operation")
    children = n.named_children
    if n.type in {
        "member_expression",
        "member_access_expression",
        "field_access",
        "selector_expression",
        "navigation_expression",
    }:
        # Do not combine a changed receiver with a changed field name.
        for child in children:
            _part(child, raw)
        children = []
    if n.type in _CALLS:
        args = [item for item in children if item.type in _ARGUMENTS]
        if len(args) != 1 or not _PURE.fullmatch(raw[n.start_byte : args[0].start_byte].strip()):
            raise Conflict("Cannot attribute dynamic calls")
        children = args
    edges = [n.start_byte] + [v.end_byte for v in children]
    ends = [v.start_byte for v in children] + [n.end_byte]
    gaps = tuple(raw[i:j] for i, j in zip(edges, ends, strict=True))
    return Part(n.type, gaps, tuple(_part(v, raw) for v in children))


def _anchors(tree, shape):
    if tree.shape == shape:
        yield ()
    elif tree.kind in _CALLS | _ARGUMENTS | _BOX:
        for i, child in enumerate(tree.children):
            for path in _anchors(child, shape):
                yield (i, *path)


def _inside(container, path, base, other):
    if not path:
        return _merge(base, container, other)
    i, *rest = path
    return container.replace(i, _inside(container.children[i], rest, base, other))


def _unwrap(base, edited, path):
    for i in path:
        if (
            base.shape != edited.shape
            or base.children[:i] + base.children[i + 1 :] != edited.children[:i] + edited.children[i + 1 :]
        ):
            raise Conflict("Wrapper also changed")
        base, edited = base.children[i], edited.children[i]
    return base, edited


def _scaled_operand(container, operand):
    """Locate an intact expression inside a single-input numeric conversion.

    The outer and inner nodes can both be multiplications. Following matching
    operators alone would conflate e.g. scaling the result with scaling its input.
    """
    if not operand.children or operand.kind != "binary_expression":
        return ()
    path = []
    while container != operand:
        unary = container.kind in _CALLS | _ARGUMENTS | _BOX and len(container.children) == 1
        scale = (
            container.kind == "binary_expression"
            and len(container.children) == 2
            and container.gaps[1].strip() in {b"*", b"/"}
            and re.fullmatch(rb"[1-9][0-9]*", container.children[1].render())
        )
        if not (unary or scale):
            return ()
        path.append(0)
        container = container.children[0]
    return tuple(path)


def _merge(base, left, right):
    if base == left:
        return right
    if base == right:
        return left
    # Test exact containment before matching the outer operator. In the
    # reverse direction require the entire conversion to be unchanged.
    for outer, inner in ((left, right), (right, left)):
        if inner.shape != base.shape:
            continue
        if path := _scaled_operand(outer, base):
            return _inside(outer, path, base, inner)
        if path := _scaled_operand(base, outer):
            before, after = _unwrap(base, inner, path)
            return _merge(before, outer, after)
    if base.shape == left.shape == right.shape:
        return Part(
            base.kind,
            base.gaps,
            tuple(_merge(*items) for items in zip(base.children, left.children, right.children, strict=True)),
        )
    for outer, inner in ((left, right), (right, left)):
        if inner.shape != base.shape:
            continue
        paths = list(_anchors(outer, base.shape))
        if len(paths) == 1 and paths[0] and base.children:
            return _inside(outer, paths[0], base, inner)
        paths = list(_anchors(base, outer.shape))
        if len(paths) == 1 and paths[0] and outer.children:
            before, after = _unwrap(base, inner, paths[0])
            return _merge(before, outer, after)
    raise Conflict("Competing changes to an expression")


def _initializer(root, code, start, end):
    declared = [n for n in _nodes(root) if n.type == "variable_declarator"]
    if len(declared) != 1:
        raise Conflict("Expected one return or initializer")
    expr = declared[0].child_by_field_name("value")
    if expr and expr.type == "arrow_function":
        expr = expr.child_by_field_name("body")
    if (
        not expr
        or expr.type == "statement_block"
        or expr.start_byte <= start
        or code[expr.end_byte : end].strip() not in {b"", b";"}
    ):
        raise Conflict("Unsupported initializer")
    head, tail = code[start : expr.start_byte], code[expr.end_byte : end]
    if any(token in head for token in (b";", b"{", b"}", b"/*", b"//", b"\n")):
        raise Conflict("Ambiguous declaration")
    return Part("source", (head, tail), (_part(expr, code),)), 0, 0


def _line(key, raw):
    if not raw or len(raw) > 8192:
        raise Conflict("Not a bounded expression")
    name = grammar(key)
    prefix, suffix = _CONTEXTS.get(name, (b"function f(){\n", b"\n}"))
    head = tail = b""
    if name == "vue":
        name = "typescript"
        match = re.fullmatch(rb"([^{}]*\{\{)([^{}]+)(\}\}[^{}]*)", raw)
        if match:
            head, raw, tail = match.groups()
            prefix, suffix = b"const value=(", b")"
    code = prefix + raw + suffix
    root = _parse(name, code)
    if not head:
        statements = [n for n in _nodes(root) if n.type in {"return_statement", "return_expression"}]
        if len(statements) != 1 or code[statements[0].start_byte : statements[0].end_byte].strip().rstrip(
            b";"
        ) != raw.strip().rstrip(b";"):
            return _initializer(root, code, len(prefix), len(code) - len(suffix))
    body = _part(root, code)
    return Part("source", (head, tail), (body,)), len(prefix), len(suffix)


def check_line(key, raw):
    try:
        return _line(key, raw)[0].gaps
    except (SyntaxError, UnicodeError, RecursionError) as e:
        raise Conflict("Not an isolated expression") from e


def merge(key, base, left, right):
    if not grammar(key):
        raise Conflict("No expression grammar")
    try:
        lines = [_line(key, x) for x in (base, left, right)]
        if len({x[0].gaps for x in lines}) != 1:
            raise Conflict("Vue template boundaries changed")
        result = _merge(*(x[0] for x in lines))
        _, start, end = lines[0]
        raw = result.gaps[0] + result.children[0].render()[start : -end or None] + result.gaps[1]
        if _line(key, raw)[0] != result:
            raise Conflict("Expression changed binding")
        return raw
    except (SyntaxError, UnicodeError, RecursionError) as e:
        raise Conflict("Unsupported statement or syntax") from e


def unused_parameters(key, raw):
    """Conservative TypeScript hints. Exclude overloads and destructuring."""
    if grammar(key) not in {"typescript", "tsx"}:
        return set()
    found = set()
    for root in roots(key, raw):
        for fn in _nodes(root):
            if fn.type not in {"function_declaration", "method_definition"}:
                continue
            body = fn.child_by_field_name("body")
            params = fn.child_by_field_name("parameters")
            name = fn.child_by_field_name("name")
            if not body or not params or not name:
                continue
            used = {n.text for n in _nodes(body) if n.type in {"identifier", "shorthand_property_identifier"}}
            for param in params.named_children:
                arg = param.child_by_field_name("pattern")
                if arg and arg.type == "identifier" and not arg.text.startswith(b"_") and arg.text not in used:
                    found.add((name.text.decode(), arg.text.decode()))
    return found

"""Bidirectional projection between an ordered joint view and owner-only revisions.

Integral positions refer to Git lines. Insertions get rational positions between
their actual neighbours, so removing an author never renumbers another's rows.
Only changed files need a position map. Content stays in immutable trees.
"""

import io
import tokenize
from difflib import SequenceMatcher
from fractions import Fraction
from pathlib import Path

from ..reflink import clone_tree
from . import expression, languages, markdown, trees
from .expression import Conflict as Conflict


def identity(repo):
    return repo["repository_id"], repo["branch_name"], repo["repo_url"], repo["base_commit_sha"]


def is_test(name):
    path = Path(name)
    if languages.grammar(name):
        stem = path.stem.lower()
        return bool({"test", "tests", "__tests__", "spec"}.intersection(path.parts)) or stem.endswith(
            (".spec", ".test", "_test", "tests", "test")
        )
    return (
        path.name == "tests.py"
        or path.name.startswith("test_")
        or path.name.endswith("_test.py")
        or "tests" in path.parts
    )


def _tokens(line):
    text = line.decode()
    pieces = []
    pos = 0
    for token in tokenize.generate_tokens(io.StringIO(text).readline):
        if not token.string:
            continue
        if token.start[1] > pos:
            pieces.append(text[pos : token.start[1]])
        pieces.append(token.string)
        pos = token.end[1]
    if "".join(pieces) != text or len(pieces) > 1024:
        raise Conflict("Cannot map source tokens")
    return pieces


def merge_row(name, base, left, right):
    if base == right:
        return left
    if base == left:
        return right
    if None in (base, left, right):
        raise Conflict("Overlapping line ownership")
    if not name.endswith(".py"):
        return languages.merge(name, base, left, right)
    return expression.merge(base, left, right, lambda: _lexical(base, left, right))


def _lexical(base, left, right):
    # Only disjoint token spans may commute. Preserve comments and spacing.
    try:
        old, a, b = map(_tokens, (base, left, right))
        edits = []
        for side in (a, b):
            for tag, i, j, u, v in SequenceMatcher(None, old, side, autojunk=False).get_opcodes():
                if tag != "equal":
                    edits.append((i, j, side[u:v]))
        result = old.copy()
        limit = len(old) + 1
        for start, end, replacement in sorted(edits, reverse=True):
            if end >= limit:
                raise Conflict("Overlapping token")
            result[start:end] = replacement
            limit = start
        raw = "".join(result).encode()
        if _tokens(raw) != result:
            raise Conflict("Token boundaries changed")
        return raw
    except (tokenize.TokenError, SyntaxError, UnicodeError) as exc:
        raise Conflict("Cannot align tokens") from exc


def _rows(value, positions=None):
    if value is None:
        return {}
    lines = value[0].splitlines(keepends=True)
    keys = range(1, len(lines) + 1) if positions is None else map(Fraction, positions)
    return dict(zip(keys, lines, strict=True))


def _encode(rows, mode):
    return b"".join(rows[k] for k in sorted(rows)), mode


def _edit(before, value, reserved):
    """Map the actual tool delta. Never infer a change from the command text."""
    keys = sorted(before)
    lines = value[0].splitlines(keepends=True)
    if len(keys) + len(lines) > 30000:
        raise Conflict("File too large for line attribution")
    result = {}
    for tag, i, j, u, v in SequenceMatcher(None, [before[k] for k in keys], lines).get_opcodes():
        if tag == "delete":
            continue
        count = min(j - i, v - u)
        result.update(zip(keys[i : i + count], lines[u : u + count], strict=True))
        if u + count == v:
            continue
        low = keys[j - 1] if j else 0
        high = keys[j] if j < len(keys) else low + 1
        total = v - u - count
        step = Fraction(high - low, total + 1)
        for index, line in enumerate(lines[u + count : v], 1):
            key = low + index * step
            floor = key - step
            while key in reserved or key.denominator == 1 or key in result:
                key = (floor + key) / 2
            if key.denominator.bit_length() > 512:
                raise Conflict("Position precision exhausted")
            result[key] = line
    return result


def _text(value):
    return value is not None and b"\0" not in value[0] and len(value[0]) <= 1024**2


class File:
    def __init__(self, name, base):
        self.name = name
        self.base = self.value = base
        self.original = self.rows = _rows(base) if _text(base) else {}
        self.owners = set()
        self.reserved = set(self.original)

    def apply(self, author, value, positions):
        if value == self.base:
            return
        if not self.owners:
            self.value = value
            self.rows = _rows(value, positions) if _text(value) else {}
        else:
            if not all(map(_text, (self.base, self.value, value))) or len({self.base[1], self.value[1], value[1]}) != 1:
                raise Conflict("Exclusive file change")
            other = _rows(value, positions)
            merged = self.rows.copy()
            for key in self.original.keys() | other.keys():
                row = merge_row(self.name, self.original.get(key), self.rows.get(key), other.get(key))
                if row is None:
                    merged.pop(key, None)
                else:
                    merged[key] = row
            self.rows = merged
            self.value = _encode(merged, value[1])
        self.reserved.update(self.rows)
        self.owners.add(author)

    def extract(self, owner, own, positions, output):
        """Change only lines written by this call. Never adopt a peer's row."""
        shared = bool(self.owners - {owner})
        if not all(map(_text, (self.base, own, self.value, output))):
            if shared:
                raise Conflict("Foreign file or structural change")
            return output, None
        if shared and self.value[1] != output[1]:
            raise Conflict("Shared executable mode")
        changed = _edit(self.rows, output, self.reserved)
        result = _rows(own, positions)
        for key in changed.keys() | self.rows.keys():
            before = self.rows.get(key)
            after = changed.get(key)
            if before == after:
                continue
            row = merge_row(self.name, before, result.get(key), after)
            if row is None:
                result.pop(key, None)
            else:
                result[key] = row
        independent = _encode(result, output[1])
        if not shared and independent != output:
            raise Conflict("Ambiguous line order")
        return independent, [str(k) for k in sorted(result)]


def file_layer(name, base):
    if base is None and markdown.supported(name):
        return markdown.Chapters(name)
    return File(name, base)


def _check_orders(layer, edits):
    """Exercise the real owner-first and reverse orders before exposing a head."""
    if len(edits) < 2:
        return
    for author in sorted(edits):
        order = [author, *sorted(edits.keys() - {author})]
        for keys in (order, reversed(order)):
            replay = file_layer(layer.name, layer.base)
            for key in keys:
                if key == author and replay.owners and isinstance(replay, File):
                    # The other contributors alone plus this owner's original patch
                    # must account for the entire row, even for nested expressions.
                    independent, _ = replay.extract(author, replay.base, None, layer.value)
                    if independent != edits[author][0]:
                        raise Conflict("Joint change cannot be attributed to its author")
                replay.apply(key, *edits[key])
            if replay.value != layer.value:
                raise Conflict("Owner views disagree on composition")


def layers(root, members, owner, *, prove=(), only=None):
    """Translate repository-relative names only within the same pinned commit."""
    targets = {identity(r): Path(r["rel_path"]) for r in owner["repositories"]}
    base, _ = trees.version(root / owner["id"], owner["base"])
    files = {}
    proof = {}
    for member in members:
        store = root / member["id"]
        head, inv = trees.version(store, member["head"])
        _, old = trees.version(store, member["base"])
        if key := owner.get("document"):
            if member.get("document") != key or member["workspace"] != owner["workspace"]:
                raise Conflict("Document membership changed")
            if key in inv:
                edit = trees.value(head, key), member["positions"].get(key)
                files.setdefault(key, markdown.Chapters(key)).apply(member["id"], *edit)
                if key in prove:
                    proof.setdefault(key, {})[member["id"]] = edit
            continue
        for repo in member["repositories"]:
            target = targets.get(identity(repo))
            if target is None:
                continue
            prefix = Path(repo["rel_path"])
            for name in trees.changes(old, inv):
                if not Path(name).is_relative_to(prefix):
                    continue
                key = (target / Path(name).relative_to(prefix)).as_posix()
                if only is not None and key not in only:
                    continue
                if member["id"] != owner["id"] and (name in member["private"] or key in owner["private"]):
                    continue
                if key not in files:
                    files[key] = file_layer(key, trees.value(base, key))
                edit = trees.value(head, name), member["positions"].get(name)
                files[key].apply(member["id"], *edit)
                if key in prove:
                    proof.setdefault(key, {})[member["id"]] = edit
    for key, edits in proof.items():
        _check_orders(files[key], edits)
    return files


def build(root, members, owner, destination):
    base, _ = trees.version(root / owner["id"], owner["base"])
    clone_tree(base, destination)
    for key, layer in layers(root, members, owner).items():
        trees.replace(destination, key, layer.value)

"""Bounded optimistic rebase of one previously read source expression.

A rebase must be invertible in both directions. Scripts and full-file Write
never enter this path. The original tool output stays in the audit trail.
"""

from . import compose, expression, languages, trees


def _operand(key, row):
    if languages.grammar(key):
        return languages.check_line(key, row)
    line = expression.Line.parse(row)
    if not line:
        raise compose.Conflict("Not an expression")
    expression.validate(line.value)
    return line.prefix


def _single(key, old, new):
    rows = new.splitlines(keepends=True)
    if len(old) != len(rows):
        raise compose.Conflict("Line count changed")
    changes = [i for i, (a, b) in enumerate(zip(old, rows, strict=True)) if a != b]
    if len(changes) != 1:
        raise compose.Conflict("Expected one edited expression")
    i = changes[0]
    if _operand(key, old[i]) != _operand(key, rows[i]):
        raise compose.Conflict("Target changed")
    return i, rows[i]


def _input(key, base, current):
    if (
        not languages.supported(key)
        or not base
        or not current
        or base[1] != current[1]
        or max(len(base[0]), len(current[0])) > 1024**2
    ):
        raise compose.Conflict("Not a bounded source edit")
    rows = base[0].splitlines(keepends=True)
    i, peer = _single(key, rows, current[0])
    return rows, i, peer


def preview(key, own, current):
    if not own or not current or own == current or max(len(own[0]), len(current[0])) > 1024**2:
        return None
    rows = own[0].splitlines(keepends=True)
    try:
        i, peer = _single(key, rows, current[0])
        if max(len(rows[i]), len(peer)) <= 350:
            return rows[i].strip().decode(), peer.strip().decode()
    except (compose.Conflict, UnicodeError):
        pass
    return None


def combine(key, base, current, output):
    rows, i, peer = _input(key, base, current)
    if not output or output[1] != base[1]:
        raise compose.Conflict("Structural write")
    j, own = _single(key, rows, output[0])
    if i != j:
        raise compose.Conflict("Different contexts")
    original = rows[i]
    combined = compose.merge_row(key, original, peer, own)
    if (
        compose.merge_row(key, peer, combined, original) != own
        or compose.merge_row(key, own, combined, original) != peer
    ):
        raise compose.Conflict("Non-invertible edit")
    rows[i] = combined
    return b"".join(rows), base[1]


def retarget(store, revision, work, key, args):
    base = trees.value(trees.version(store, revision)[0], key)
    current = trees.value(work, key)
    _, i, latest = _input(key, base, current)
    old = args.get("oldString")
    new = args.get("newString")
    if old is None and new is None:
        # An opaque edit must prove the actual delta against the last read
        # during publication. Never infer intent from a full file overwrite.
        return None, None
    if not old or not isinstance(new, str) or args.get("replaceAll") or base[0].count(old.encode()) != 1:
        raise compose.Conflict("Ambiguous selection")
    expected = (base[0].replace(old.encode(), new.encode(), 1), base[1])
    merged = combine(key, base, current, expected)
    source = latest.rstrip(b"\r\n")
    if not source or current[0].count(source) != 1:
        raise compose.Conflict("Ambiguous expression")
    replacement = merged[0].splitlines()[i]
    if current[0].replace(source, replacement, 1) != merged[0]:
        raise compose.Conflict("Nonlocal edit")
    return {"oldString": source.decode(), "newString": replacement.decode()}, trees.digest([merged[0].hex(), merged[1]])

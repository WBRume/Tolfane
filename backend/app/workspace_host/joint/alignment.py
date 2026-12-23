"""Turn a signed-in expert's row selection into version-fenced author inputs.

The previous installed tree stays the checkpoint base. A peer which has
not started yet contributes its deterministic projection to reads only.
"""

from pathlib import Path

from . import compose, contracts, trees


def key_for(state, rule):
    for repo in state["repositories"]:
        if trees.digest([compose.identity(repo), rule["path"], rule["line"]]) == rule["slot"]:
            return (Path(repo["rel_path"]) / rule["path"]).as_posix()
    raise compose.Conflict("The reviewed repository has changed")


def _rows(store, state, rule, edits):
    name = key_for(state, rule)
    base = trees.value(trees.version(store, state["base"])[0], name)
    value = edits.get(name) or trees.value(trees.version(store, state["head"])[0], name)
    if name in state["private"] or not base or not value:
        raise compose.Conflict("Reviewed source is unavailable")
    lines = compose._rows(value, state["positions"].get(name))
    pos = rule["line"]
    if pos not in lines:
        raise compose.Conflict("Reviewed source moved")
    original = compose._rows(base)[pos]
    approved = rule["source"].encode()
    if len(approved.splitlines()) != 1 or b"\r" in approved or b"\n" in approved or b"\x00" in approved:
        raise compose.Conflict("Review must refer to one source row")
    expected = approved + original[len(original.rstrip(b"\r\n")) :] if rule["winner"] == state["id"] else original
    return name, lines, value[1], expected


def project(node, state, rules):
    relevant = [r for r in rules if state["id"] in r["heads"]]
    if not relevant:
        return state
    if all(r in state.get("rules", []) for r in relevant):
        return state
    store = node.root / state["id"]
    edits = {}
    positions = dict(state["positions"])
    for rule in relevant:
        if (
            state["open"]
            or not state["participating"]
            or state["head"] != rule["heads"][state["id"]]
            or state["job"] != rule["jobs"][state["id"]]
        ):
            raise compose.Conflict("The reviewed input has advanced")
        if "contract" in rule or "editorial" in rule:
            continue
        name, lines, mode, expected = _rows(store, state, rule, edits)
        lines[rule["line"]] = expected
        edits[name] = compose._encode(lines, mode)
        positions[name] = [str(k) for k in sorted(lines)]
    if not edits:
        return dict(state, rules=relevant, clashes={})
    with node.layout.lock("joint-projection", state["id"]):
        head = trees.derive(store, state["head"], state["id"], "review:" + trees.digest(relevant), edits)
    return dict(state, head=head, positions=positions, rules=relevant, clashes={})


def validate(node, state):
    for rule in state.get("rules", []):
        if "contract" in rule or "editorial" in rule:
            continue
        _, lines, _, expected = _rows(node.root / state["id"], state, rule, {})
        if lines[rule["line"]] != expected:
            raise compose.Conflict("The expert decision is pinned for this continuation")


def required(state, rule):
    if "editorial" in rule:
        return set(rule["editorial"]["reads"][state["id"]])
    if "contract" in rule:
        return contracts.reads(state, rule)
    return {key_for(state, rule)}


def reads(state):
    return set().union(*(required(state, r) for r in state.get("rules", [])))


def check_view(state, layers):
    for rule in state.get("rules", []):
        if "contract" in rule or "editorial" in rule:
            continue
        layer = layers.get(key_for(state, rule))
        if not layer or layer.rows.get(rule["line"], b"").rstrip(b"\r\n") != rule["source"].encode():
            raise compose.Conflict("The approved joint source is no longer available")


def diagnostics(node, state):
    """Only the approved owner may fix newly orphaned parameters at its own boundary."""
    from . import languages

    if state["open"]:
        return []
    store = node.root / state["id"]
    findings = []
    for key in sorted(
        {
            key_for(state, r)
            for r in state.get("rules", [])
            if "contract" not in r and "editorial" not in r and r["winner"] == state["id"]
        }
    ):
        if languages.grammar(key) not in {"typescript", "tsx"}:
            continue
        try:
            old, new = [
                languages.unused_parameters(key, trees.value(trees.version(store, state[k])[0], key)[0])
                for k in ("base", "head")
            ]
        except (SyntaxError, UnicodeError):
            continue
        findings.extend({"path": key, "function": fn, "parameter": arg} for fn, arg in sorted(new - old))
    return findings[:10]

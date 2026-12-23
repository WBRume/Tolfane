"""Record collisions against an exact, shared Git row, without installing rejected output."""

from pathlib import Path

from . import compose, markdown, trees


def record(node, state, call, draft, paths):
    if call.get("exit") or not paths:
        return
    members = node.members(state)
    if call["members"] != {m["id"]: m["head"] for m in members}:
        return
    store = node.root / state["id"]
    before, _ = trees.version(store, call["view"])
    after, _ = trees.version(store, draft)
    layers = compose.layers(node.root, members, state)
    for key in paths:
        if key in state["private"]:
            continue
        prior = trees.value(before, key)
        candidate = trees.value(after, key)
        if not prior or not candidate or max(len(prior[0]), len(candidate[0])) > 1024**2:
            continue
        old, new = prior[0].splitlines(), candidate[0].splitlines()
        if len(old) != len(new):
            continue
        layer = layers.get(key)
        if not layer or isinstance(layer, markdown.Chapters) or layer.value != prior or len(layer.rows) != len(old):
            continue
        for pos, a, b in zip(sorted(layer.rows), old, new, strict=True):
            if a != b and pos.denominator == 1 and len(b) <= 8192:
                _record_row(node, state, members, key, int(pos), b, draft)


def _record_row(node, state, members, key, pos, proposed, draft):
    for repo in state["repositories"]:
        prefix = Path(repo["rel_path"])
        if not Path(key).is_relative_to(prefix):
            continue
        path = Path(key).relative_to(prefix)
        ident = compose.identity(repo)
        peers = {}
        for other in members[1:]:
            target = next((r for r in other["repositories"] if compose.identity(r) == ident), None)
            if not target:
                continue
            name = (Path(target["rel_path"]) / path).as_posix()
            positions = other["positions"].get(name, [])
            if name in other["private"] or str(pos) not in positions:
                continue
            root = node.root / other["id"]
            base = trees.value(trees.version(root, other["base"])[0], name)
            head = trees.value(trees.version(root, other["head"])[0], name)
            if not base or not head:
                continue
            prior = head[0].splitlines()[positions.index(str(pos))]
            if prior != base[0].splitlines()[pos - 1]:
                peers[other["id"]] = [other["head"], prior.decode(errors="replace")]
        if peers:
            slot = trees.digest([ident, path.as_posix(), pos])
            state["clashes"][slot] = {
                "key": key,
                "path": path.as_posix(),
                "line": pos,
                "peers": peers,
                "draft": draft,
                "proposed": proposed.decode(errors="replace"),
            }


def _option(actor, revision, line, isolated):
    return {
        "head": actor["head"],
        "revision": revision,
        "source": line,
        "isolated": isolated,
        "generation": actor["generation"],
        "job": actor["job"],
        "open": actor["open"],
        "stale": not isolated and revision != actor["head"],
    }


def groups(task, members):
    participants = {m["id"]: m for m in members if m["participating"]}
    result = {}
    for author, m in sorted(participants.items()):
        for slot, item in m["clashes"].items():
            peers = participants.keys() & item["peers"].keys()
            if not peers:
                continue
            entry = result.setdefault(slot, {"slot": slot, "path": item["path"], "line": item["line"], "choices": {}})
            choices = entry["choices"]
            for peer in peers:
                rev, prior = item["peers"][peer]
                choices.setdefault(peer, _option(participants[peer], rev, prior, False))
            choices[author] = _option(m, item["draft"], item["proposed"], True)
    return [result[k] for k in sorted(result) if task in result[k]["choices"]]

"""Evidence is descriptive until an authenticated decision pins its acceptance condition."""

import operator
from pathlib import PurePosixPath

from . import compose, scenarios, trees

COMPARATORS = {"lte": operator.le, "gte": operator.ge, "eq": operator.eq}


def relative(state, key):
    for repo in state["repositories"]:
        if PurePosixPath(key).is_relative_to(repo["rel_path"]):
            return {
                "repository": trees.digest(compose.identity(repo)),
                "path": str(PurePosixPath(key).relative_to(repo["rel_path"])),
            }
    raise compose.Conflict("Missing contract repository")


def location(state, ref):
    for repo in state["repositories"]:
        if trees.digest(compose.identity(repo)) == ref["repository"]:
            return trees.check_name(str(PurePosixPath(repo["rel_path"]) / trees.check_name(ref["path"])))
    raise compose.Conflict("Contract baseline changed")


def reads(state, rule):
    return {location(state, ref) for ref in rule["contract"]["files"]}


def bind(case, task_id, comparison, target, instruction):
    """Clients may only choose the bound, never the witness, member set or executable."""
    contract = case["contract"]
    probe = contract.get("probe")
    if task_id not in contract["authors"]:
        raise ValueError("请选择可调整的任务")
    if probe and scenarios.finite(probe["actual"]):
        if comparison not in COMPARATORS or not scenarios.finite(target):
            raise ValueError("请确认验收条件和数值")
    elif probe and type(probe["actual"]) is bool:
        if comparison != "eq" or type(target) is not bool:
            raise ValueError("请选择预期业务结果")
    elif target is not None or comparison != "recheck":
        raise ValueError("请按原始业务检查重新验证")
    if comparison == "recheck" and not instruction:
        raise ValueError("请明确需要满足的业务要求")
    return dict(contract, comparison=comparison, target=target, instruction=instruction)


def matches(probe, comparison, bound, value):
    if type(bound) is bool:
        return comparison == "eq" and value is bound
    if not scenarios.finite(value) or comparison not in COMPARATORS or not scenarios.finite(bound):
        return False
    return bool(probe and COMPARATORS[comparison](value, bound))


def public_edits(node, state, members):
    return {
        k: layer.value for k, layer in compose.layers(node.root, members, state).items() if k not in state["private"]
    }


def check(node, state, members, rule, result):
    """Re-execute on the latest actual composition, independently from the agent response."""
    contract = rule["contract"]
    current = {m["id"]: m for m in members}
    for ident, head in rule["heads"].items():
        member = current.get(ident)
        if not member or not member["participating"]:
            raise compose.Conflict("Contract participant left")
        signed = any(r["version"] == rule["version"] for r in member.get("rules", []))
        if not signed and (member["head"] != head or member["job"] != rule["jobs"][ident]):
            raise compose.Conflict("Contract participant advanced")
    for prior in contract.get("preserve", []):
        if not _replay(node, state, members, current, {**prior, "origin": "observation"}, prior["version"], result):
            return False
    return _replay(node, state, members, current, contract, rule["version"], result)


def _replay(node, state, members, current, contract, version, result):
    probe = contract.get("probe")
    if contract["comparison"] == "recheck":
        # No AI-generated approval. Missing evidence still requires an explicit human review.
        passed = bool(contract["failed_tests"]) and any(
            r["label"] in {"joint_tests", "joint"} and r["status"] == "passed" and r.get("count", 0) > 0
            for r in result["runs"]
        )
        if passed:
            result.setdefault("observations", []).append({"version": version, "comparison": "recheck", "actual": True})
        return passed
    store = node.root / state["id"]
    base, _ = trees.version(store, state["base"])
    path = location(state, probe["file"])
    if contract["origin"] == "reference":
        members = [current[probe["author"]]]
    edits = public_edits(node, state, members)
    key = [path, probe["name"], probe["args"]]
    value = scenarios.execute(store, base, edits, [key])[0]
    passed = matches(probe, contract["comparison"], contract["target"], value)
    result["runs"].append(
        {
            "label": "contract",
            "status": "passed" if passed else "failed",
            "count": 1,
            "differences": [[str(contract["target"]), str(value)]] if not passed else [],
        }
    )
    result.setdefault("observations", []).append(
        {
            "version": version,
            "actual": value,
            "target": contract["target"],
            "comparison": contract["comparison"],
        }
    )
    return passed

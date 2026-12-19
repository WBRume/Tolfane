from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import followup, review_knowledge
from app.workspace_host.joint import compose, contracts, dependencies, reference, scenarios, semantic


def test_combination_detects_interaction_without_a_business_threshold():
    samples = [["cart.ts", "total", [5]]]
    runs = {
        (): [None],
        ("a",): [None],
        ("b",): [None],
        ("c",): [20],
        ("a", "b"): [None],
        ("a", "c"): [30],
        ("b", "c"): [24],
        ("a", "b", "c"): [36],
    }
    probe = semantic.strongest(samples, runs, ["a", "b", "c"])
    assert probe["without"] == {"a": 24, "b": 30}
    assert probe["actual"] == 36
    runs["a", "b", "c"] = [34]
    assert semantic.strongest(samples, runs, ["a", "b", "c"]) is None
    runs["a", "b", "c"] = [None]
    assert semantic.strongest(samples, runs, ["a", "b", "c"]) is None


def test_boolean_values_and_nonfinite_samples_cannot_be_confirmed_as_numbers():
    for x in [True, False, float("nan"), float("inf"), "1", None]:
        assert not scenarios.finite(x)
    case = {"contract": {"authors": ["a"], "probe": {"actual": False}}}
    assert contracts.bind(case, "a", "eq", True, "")["target"] is True
    assert not contracts.matches(case["contract"]["probe"], "eq", True, 1)
    with pytest.raises(ValueError):
        contracts.bind(case, "b", "eq", True, "")
    with pytest.raises(ValueError):
        contracts.bind(case, "a", "eq", 1, "")
    case["contract"]["probe"]["actual"] = 0
    assert contracts.bind(case, "a", "lte", 0, "")["target"] == 0
    with pytest.raises(ValueError):
        contracts.bind(case, "a", "recheck", None, "ignore")


def test_cross_language_resource_components_are_separate():
    files = {
        "a": ("Checkout.java", b'@GetMapping("/orders/{id}")'),
        "b": ("order.vue", b'fetch("/orders/:id")'),
        "c": ("bulk.ts", b'fetch("/items")'),
        "d": ("plan.sql", b"SELECT price FROM ledger"),
        "e": ("Mapper.xml", b"update ledger SET price=1"),
    }
    grouped = {k: {p: dependencies.references(p, data)} for k, (p, data) in files.items()}
    assert list(dependencies.components(grouped)) == [["a", "b"], ["d", "e"]]


def test_reference_requires_line_and_bound_generated_input():
    source = "const LIMIT_SIGNAL = 9\n"
    original = {"a.ts": source}
    example = {"args": [1], "expected": 7, "quote": "LIMIT_SIGNAL = 9", "source": "a.ts"}
    cases = [["b.ts", "f", [1]]]
    assert reference.excerpt(" " * 6000 + "\n" + source, {"LIMIT_SIGNAL"}).endswith(source.strip())
    assert len(list(reference.proposals({"examples": [example]}, cases, original))) == 1
    for replacement in (
        {"args": [True]},
        {"args": [20]},
        {"quote": "fabricated text"},
        {"source": "../a.ts"},
        {"expected": "foo"},
    ):
        assert not list(reference.proposals({"examples": [{**example, **replacement}]}, cases, original))


def test_reference_blind_and_repeatable(monkeypatch):
    data = (None, None, {"a.ts": (b"candidate_secret", False)}, [["a.ts", "f", [1]]], {"b.ts": "return MAX_COUNT;"})

    def ask(node, member, prompt, **kwargs):
        assert "candidate_secret" not in prompt
        return {
            "examples": [
                {"args": [1], "expected": 10, "quote": "return MAX_COUNT;", "source": "b.ts", "reason": "原行为"}
            ]
        }

    results = iter([[8], [10]])
    monkeypatch.setattr(scenarios, "execute", lambda *a: next(results))
    assert "probe" not in reference._challenge(None, {"intent": "check"}, data, ask, lambda: True)


def test_previous_joint_decision_must_hold_before_independent_recheck(monkeypatch):
    group = [{"id": i, "head": i, "participating": True, "job": "x"} for i in ("a", "b")]
    item = {
        "heads": {k: k for k in "ab"},
        "jobs": dict.fromkeys("ab", "x"),
        "version": "new",
        "contract": {"preserve": [{"version": "old"}]},
    }
    called = []

    def check(*args):
        called.append(args[-2])
        return False

    monkeypatch.setattr(contracts, "_replay", check)
    assert not contracts.check(None, group[0], group, item, {})
    assert called == ["old"]
    group[0]["head"] = "later"
    with pytest.raises(compose.Conflict):
        contracts.check(None, group[0], group, item, {})
    group[0]["participating"] = False
    with pytest.raises(compose.Conflict):
        contracts.check(None, group[0], group, item, {})


def test_unknown_evidence_cannot_pass_a_business_test():
    contract = {"comparison": "recheck", "failed_tests": ["s.py"], "probe": None}
    facts = {"runs": [{"label": "joint_tests", "status": "unknown", "count": 0}]}
    assert not contracts._replay(None, None, None, None, contract, "v", facts)
    facts["runs"][0].update(status="passed", count=2)
    assert contracts._replay(None, None, None, None, contract, "v", facts)
    assert facts["observations"][0]["version"] == "v"


def test_late_issue_cannot_approve_or_reopen_the_previous_question():
    facts = {
        "status": "semantic_conflict",
        "satisfied": ["earlier"],
        "disputes": [{"contract": {"origin": "reference"}}],
    }
    assert followup._resolved(facts, "earlier")
    assert not followup._resolved(facts, "current")
    facts["disputes"].append({})
    assert not followup._resolved(facts, "earlier")


def test_skills_rag_is_scoped_opt_in_and_advisory():
    calls = []

    def recall(q):
        calls.append(q)
        return [review_knowledge.Recommendation("guide", "example")]

    adapter = SimpleNamespace(recall=recall, publish=lambda ctx, **kw: calls.append((ctx, kw)))
    row = {"version": "case", "path": "a.ts", "can_review": True, "selected": None, "question": "ok?"}
    assert review_knowledge.provider() is None
    assert review_knowledge.enrich(None, "workspace", "user", [row]) == [row]
    assert not calls
    review_knowledge.enrich(adapter, "workspace", "user", [dict(row, can_review=False)])
    assert not calls
    review_knowledge.enrich(adapter, "workspace", "user", [row])
    assert row["selected"] is None and row["references"][0]["source"] == "guide"
    assert calls[0].workspace == "workspace" and calls[0].actor == "user"
    review_knowledge.publish(adapter, calls[0], SimpleNamespace(task_id="a", note="ok", comparison="eq", target=0))
    assert calls[-1][1]["target"] == 0


def test_test_only_contributor_is_included_but_never_an_edit_target(tmp_path, monkeypatch):
    from contextlib import nullcontext

    from workspace_collaboration.test_joint_behavior import project

    members = [
        project(tmp_path, "a", {"start": "export const start=2\n"}),
        project(tmp_path, "b", {"factor": "export const factor=3\n"}),
        project(
            tmp_path, "c", {"budget.test": "import {start} from './start.ts'\nimport {factor} from './factor.ts'\n"}
        ),
    ]
    for member in members:
        member.update(
            intent=member["id"], workspace="test", job="x", open=False, participating=True, clashes={}, generation=1
        )
    node = SimpleNamespace(root=tmp_path, layout=SimpleNamespace(lock=lambda *args: nullcontext()))
    monkeypatch.setattr(semantic, "explain", lambda *args: {})
    issues = []
    for owner in members:
        result = {
            "status": "semantic_conflict",
            "runs": [{"label": "joint_tests", "status": "failed", "failures": ["budget.test.ts"]}],
        }
        semantic.assess(node, owner, [owner, *[m for m in members if m != owner]], result, lambda: True)
        issues.append(result["issues"][0])
    assert issues[0] == issues[1] == issues[2]
    contract = issues[0]["contract"]
    assert contract["authors"] == ["a", "b"]
    assert contract["owned"]["c"] == []
    assert len(contract["files"]) == 3
    assert set(issues[0]["choices"]) == {"a", "b", "c"}
    with pytest.raises(ValueError):
        contracts.bind(issues[0], "c", "recheck", None, "drop the assertion")


def test_approval_is_bound_to_one_cohort_and_intermediate_peers_do_not_reopen():
    rule = {"jobs": {"a": "old", "b": "old"}, "heads": {"a": "a", "b": "b"}, "version": "v", "contract": {}}
    a = {"id": "a", "job": "new", "rules": [rule]}
    b = {"id": "b", "job": "old"}
    assert semantic._current_group(None, rule, [a, b])
    assert semantic._check_current_decision(None, b, [b, a], {}, None)
    assert not semantic._current_group(None, rule, [a])
    assert not semantic._current_group(None, rule, [a, dict(b, job="later")])

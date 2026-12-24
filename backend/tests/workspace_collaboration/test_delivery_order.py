"""Real branch tips and independent author trees. No provider or shared database required."""

import base64
import subprocess
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace

import pytest

from app.workspace_host.joint import delivery, ownership, trees
from app.workspace_host.joint.git_trial import Budget, remote
from app.workspace_host.layout import Layout


def change(before, after):
    return (before.encode(), False), (after.encode(), False)


@pytest.mark.parametrize(
    "path,source",
    [
        ("s.py", "def fee():\n    freight = 10\n    due = freight - 3\n    return due\n"),
        ("Fee.java", "class Fee { int price() {\nint freight = 10;\nint due = freight - 3;\nreturn due;\n} }\n"),
        ("s.ts", "function fee(){\nlet freight = 10;\nlet due = freight - 3;\nreturn due;\n}\n"),
        ("s.tsx", "function Fee(){\nlet freight = 10;\nlet due = freight - 3;\nreturn <div>{due}</div>;\n}\n"),
        ("s.vue", '<script setup lang="ts">\nlet freight = 10;\nlet due = freight - 3;\n</script>\n'),
    ],
)
def test_provider_before_customer(path, source):
    weights, edges = ownership.analyze(
        {
            "customer": {path: change(source, source.replace("- 3", "- 5"))},
            "provider": {path: change(source, source.replace("10", "12"))},
        },
        [],
    )
    assert ("provider", "customer", "freight") in edges
    assert ownership.schedule(weights, edges) == (["provider", "customer"], False)


def test_cross_file_change_in_existing_contract():
    a = "def taxable(order):\n    return order.total\n"
    b = "from price import taxable\ncharge = 0\n"
    _, edges = ownership.analyze(
        {
            "supplier": {"price.py": change(a, a.replace("order.total", "order.total - order.credit"))},
            "user": {"checkout.py": change(b, b.replace("0", "taxable(order)"))},
        },
        [],
    )
    assert edges == {("supplier", "user", "taxable")}


def test_expert_precedence_and_cycle():
    _, edges = ownership.analyze({"a": {}, "b": {}}, [{"winner": "b", "jobs": {"a": "x", "b": "y"}}])
    assert ownership.schedule({"a": 1, "b": 20}, edges) == (["b", "a"], False)
    assert ownership.schedule({"a": 1, "b": 20}, edges | {("a", "b", "amount")})[1]


def git(root, *args, data=None):
    return (
        subprocess.check_output(
            ["git", "-C", str(root), "-c", "user.name=Test", "-c", "user.email=test@example.invalid", *args], input=data
        )
        .decode()
        .strip()
    )


@pytest.fixture
def workspace(tmp_path):
    layout = Layout(str(tmp_path / "lab"))
    source = layout.root / "imports" / "upstream"
    source.mkdir(parents=True)
    git(source, "init", "-b", "main")
    git(source, "config", "core.autocrlf", "false")
    baseline = b"one\ntwo\nthree\n" + b"other\n" * 10 + b"tail\n"
    (source / "file.txt").write_bytes(baseline)
    git(source, "add", ".")
    git(source, "commit", "-m", "base")
    node = SimpleNamespace(layout=layout, root=layout.root / "state" / "joint")

    def build(changes):
        members = []
        for i, delta in enumerate(changes):
            task = str(i)
            store = node.root / task
            for folder in ("records", "versions", "input"):
                (store / folder).mkdir(parents=True)
            trees.replace(store / "input", "repo/file.txt", (baseline, False))
            version = trees.seal(store, store / "input", None, task, "git")
            head = trees.derive(store, version, task, "edit", {"repo/" + p: (v, False) for p, v in delta.items()})
            git(source, "clone", str(source), str(layout.task(task) / "repo"))
            repo = {
                "rel_path": "repo",
                "repository_id": "demo",
                "task_repository_id": "r" + task,
                "repo_url": str(source),
                "branch_name": "main",
                "base_commit_sha": git(source, "rev-parse", "HEAD"),
            }
            members.append(
                {"id": task, "head": head, "base": version, "repositories": [repo], "private": [], "positions": {}}
            )

        def probe(i=0):
            with tempfile.TemporaryDirectory(dir=tmp_path) as folder:
                repo = members[i]["repositories"][0]
                limit = time.monotonic() + 20
                target = remote(layout, repo, limit)
                return delivery._repo(node, members[i], members, repo, target, Path(folder), limit)

        return probe

    return source, baseline, build


def update(repo, value):
    (repo / "file.txt").write_bytes(value)
    git(repo, "commit", "-am", "advance")


def test_six_clean_orders(workspace):
    _, _, build = workspace
    plan = build([{f"{i}.txt": b"yes"} for i in range(3)])()
    assert len(plan["trials"]) == 6
    assert all(r["status"] == "clean" and "tests" not in r for r in plan["trials"])


def test_adjacent_orders_and_reprojection(workspace):
    repo, base, build = workspace
    probe = build([{"file.txt": base.replace(k, k.upper())} for k in [b"one", b"two", b"three"]])
    initial = probe(1)
    assert len(initial["trials"]) == 6 and initial["status"] == "waiting"
    assert initial["waiting"] == ["0"]
    update(repo, base.replace(b"one", b"ONE"))
    plan = probe(1)
    assert plan["status"] == "ready" and plan["merged"] == ["0"]
    git(repo, "apply", "--check", "-", data=base64.b64decode(plan["patch"]))
    assert b"+TWO" in base64.b64decode(plan["patch"])
    assert b"+ONE" not in base64.b64decode(plan["patch"])
    assert probe(0)["status"] == "merged"


def test_unknown_upstream_edit_is_not_replaced(workspace):
    repo, base, build = workspace
    probe = build([{"file.txt": base.replace(b"one", b"new")}])
    update(repo, base.replace(b"one", b"different"))
    plan = probe()
    assert plan["status"] == "conflict" and "patch" not in plan


def test_disjoint_upstream_edit_preserved(workspace):
    repo, base, build = workspace
    probe = build([{"file.txt": base.replace(b"one", b"new")}])
    update(repo, base.replace(b"tail", b"remote"))
    plan = probe()
    assert plan["status"] == "ready"
    git(repo, "apply", "-", data=base64.b64decode(plan["patch"]))
    assert (repo / "file.txt").read_bytes() == base.replace(b"one", b"new").replace(b"tail", b"remote")


def test_many_tasks_no_factorial(workspace, monkeypatch):
    _, _, build = workspace
    probe = build([{f"change{i}.txt": b"line\n" * (12 - i)} for i in range(10)])
    monkeypatch.setattr(delivery, "permutations", lambda *_: pytest.fail("unbounded enumeration"))
    plan = probe()
    assert plan["limited"] and plan["status"] == "waiting" and plan["order"][0] == "9"
    assert probe(9)["status"] == "ready"


def test_expired_optional_trials_do_not_bypass_order(workspace, monkeypatch):
    _, _, build = workspace
    probe = build([{f"item{i}": b"value"} for i in range(3)])

    def expired(*args):
        raise Budget

    monkeypatch.setattr(delivery, "_orders", expired)
    assert probe(1)["waiting"] == ["0"]
    assert probe(0)["limited"]


def test_required_check_must_not_be_skipped(workspace, monkeypatch):
    _, _, build = workspace
    probe = build([{"x.txt": b"new"}])

    def expired(*args):
        raise Budget

    monkeypatch.setattr(delivery, "_validate", expired)
    plan = probe()
    assert plan["status"] == "budget" and "patch" not in plan


def test_tree_mismatch_is_not_downgraded_to_order_advice():
    row = {"limited": True, "trials": [{"status": "different"}]}
    delivery._gate(row, ["a", "b"], "a")
    assert row["status"] == "failed"


def test_two_repositories_cannot_recommend_opposite_orders():
    def repo(cost):
        return {
            "weights": cost,
            "edges": [],
            "status": "ready",
            "limited": True,
            "trials": [],
            "merged": [],
            "waiting": [],
        }

    rows = [repo({"a": 10, "b": 1}), repo({"a": 1, "b": 3})]
    delivery._coordinate(rows, "a")
    assert [r["waiting"] for r in rows] == [["b"], ["b"]]


def test_state_and_permit_immediately_discard_stale_branch(tmp_path, monkeypatch):
    state = {"id": "a", "open": False, "repositories": [{"task_repository_id": "r"}]}
    node = SimpleNamespace(root=tmp_path, plan=lambda _: (state, [state], "current"), layout=None)
    key = delivery.trees.digest([delivery.POLICY, "current", ["old"]])
    result = {
        "version": key,
        "repositories": [{"status": "ready", "repository": "r", "target": "old", "patch": "sensitive"}],
    }
    scheduled = []
    monkeypatch.setattr(delivery, "read_json", lambda path: result if key in path.name else None)
    monkeypatch.setattr(delivery, "_schedule", lambda *args: scheduled.append(args[4]))
    monkeypatch.setattr(delivery, "remote", lambda *_: "old")
    assert "patch" not in delivery.assess(node, "a", "current")["repositories"][0]
    assert delivery.assess(node, "a", "current", issue=True)["repositories"][0]["patch"] == "sensitive"
    monkeypatch.setattr(delivery, "remote", lambda *_: "new")
    for issue in (False, True):
        pending = delivery.assess(node, "a", "current", issue=issue)
        assert pending["status"] == "checking" and not pending["repositories"] and pending["version"] != key
    assert scheduled == [["new"], ["new"]]
    assert delivery.assess(node, "a", "stale", issue=True)["status"] == "checking"


def test_checkout_only_requires_a_proven_git_eol_conversion(workspace):
    root, _, _ = workspace
    (root / ".gitattributes").write_text("*.cmd text eol=crlf\n*.bin -text\n")
    old = (b"cmd\n", False)
    checkout = (b"cmd\r\n", False)
    assert delivery._checkout_only(root, "thing.cmd", old, checkout)
    assert not delivery._checkout_only(root, "thing.bin", old, checkout)
    assert not delivery._checkout_only(root, "thing.cmd", old, (b"edit\r\n", False))
    assert not delivery._checkout_only(root, "thing.cmd", old, (checkout[0], True))


def test_changed_caller_on_remote_branch_is_detected():
    defined = "function backoff(n: number) { return n * 2 }"
    caller = "const limit = backoff(n)"
    edits = {"policy.ts": change(defined, defined.replace("* 2", "* 3"))}
    remote = {"run.ts": change(caller, "const limit = backoff(n + 1)")}
    assert ownership.changed_callers(edits, remote) == {"run.ts": ["backoff"]}
    assert ownership.changed_callers(edits, {"run.ts": change(caller, "const limit = 100")}) == {"run.ts": ["backoff"]}
    assert not ownership.changed_callers(edits, {"run.ts": change("const v = 0", "const v = 2")})


def test_delivery_never_invokes_project_tests(workspace, monkeypatch):
    from app.workspace_host.joint import sandbox

    _, _, build = workspace
    monkeypatch.setattr(sandbox, "run", lambda *a, **kw: pytest.fail("ran a project command"))
    probe = build([{"test_shop.py": b"raise AssertionError('agent test')\n"}, {"shop.ts": b"export const x=1"}])
    for index in (0, 1):
        result = probe(index)
        assert result["status"] == "ready" and result["patch"]
        assert "tests" not in result
